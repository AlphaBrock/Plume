//! Windows 原生 WASAPI 音频采集与会议进程探测（零虚拟声卡、兼容 Server 2016 / Win10 / Win11）：
//! - 麦克风采集（`eCapture`）
//! - 系统输出回环（`eRender` + `AUDCLNT_STREAMFLAGS_LOOPBACK`，支持 `eConsole` 与 `eCommunications`）
//! - 进程级回环（Win10 Build 20348+ / Win11 `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`，可只录腾讯会议 / Teams / Zoom / 浏览器，过滤系统提示音）
//! - 实时经由 [`crate::asr::resample::StreamResampler`] 转为 16 kHz 单声道 `f32` + RMS 电平

#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, AudioSessionStateActive, DEVICE_STATE_ACTIVE, EDataFlow, ERole,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    IAudioRenderClient, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eCommunications, eConsole,
    eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoIncrementMTAUsage,
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IAgileObject, IAgileObject_Impl, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, OpenProcess, PROCESS_SYNCHRONIZE, SetThreadPriority,
    THREAD_PRIORITY_ABOVE_NORMAL,
    THREAD_PRIORITY_BELOW_NORMAL, WaitForSingleObject,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Ref, implement, w};

use crate::asr::resample::{SampleFormat, StreamResampler};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// 音频端点角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioRole {
    /// 常规播放/采集设备（`eConsole`）
    Console,
    /// 通信设备（`eCommunications`，Teams / 语音软件常路由至此）
    Communications,
}

impl AudioRole {
    fn to_win32(self) -> ERole {
        match self {
            Self::Console => eConsole,
            Self::Communications => eCommunications,
        }
    }
}

/// 枚举设备类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioEndpointKind {
    Capture,
    Render,
}

impl AudioEndpointKind {
    fn to_win32(self) -> EDataFlow {
        match self {
            Self::Capture => eCapture,
            Self::Render => eRender,
        }
    }
}

/// 本机已激活的音频设备摘要。
#[derive(Clone, Debug)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// 探测到的运行中会议软件 / 浏览器进程。
#[derive(Clone, Debug)]
pub struct MeetingAppProcess {
    pub pid: u32,
    pub exe_name: String,
    pub display_name: &'static str,
    /// 该进程或它的子进程正在播放声音
    pub audible: bool,
}

/// 采集源配置。
#[derive(Clone, Debug)]
pub enum CaptureSource {
    /// 本机麦克风（`device_id = None` 时使用系统默认采集设备）
    Microphone {
        device_id: Option<String>,
        role: AudioRole,
    },
    /// 系统音频输出回环（捕获指定输出端点的全部混音，支持全版本 Win10/11/Server 2016+）
    SystemLoopback {
        device_id: Option<String>,
        role: AudioRole,
    },
    /// 指定进程树音频回环（需 Windows 10 Build 20348+ / Windows 11）
    ProcessLoopback {
        pid: u32,
        include_tree: bool,
    },
}

/// 采集线程投递出的 16 kHz 单声道 `f32` 音频块。
#[derive(Clone, Debug)]
pub struct AudioChunk {
    pub samples_16k: Vec<f32>,
    pub rms: f32,
    pub captured_frames: u32,
    pub silent: bool,
}

/// 当前 Windows 版本是否支持进程级回环（`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`，Build ≥ 20348）。
pub fn supports_process_loopback() -> bool {
    super::build_number() >= 20348
}

/// 将当前推理工作线程设为较低优先级，避免后台识别任务与 GPUI 120–180 Hz 主渲染线程争抢大核。
pub fn set_current_thread_below_normal() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// 打开 Windows 系统「隐私与安全性 → 麦克风」设置页（当用户被系统拒绝麦克风访问时一键跳转）。
pub fn open_microphone_privacy_settings() {
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("ms-settings:privacy-microphone"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub(super) struct ComGuard(bool);
impl ComGuard {
    pub(super) fn init_mta() -> Self {
        // 保持进程级 MTA 稳定常驻（Windows 8 / Server 2012+ 原生 API，零额外线程），
        // 避免后台线程池线程短周期 CoInitializeEx(MTA) + CoUninitialize() 反复将进程 MTA
        // 从 1 拆回 0，撞毁并发执行中的 Shell (`ILCreateFromPathW`) 或 MMDevApi COM 调用。
        static MTA_PINNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        MTA_PINNED.get_or_init(|| unsafe {
            let _ = CoIncrementMTAUsage();
        });
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self(ok)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn read_device_friendly_name(dev: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = dev.OpenPropertyStore(STGM_READ) else {
            return String::new();
        };
        let Ok(prop) = store.GetValue(&PKEY_Device_FriendlyName) else {
            return String::new();
        };
        // `windows 0.62` 的 `PROPVARIANT` 已实现 `Drop` 自动调用 `PropVariantClear`，禁止手动二次释放
        prop.to_string()
    }
}

fn read_device_id(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let pwstr = dev.GetId().ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0.cast()));
        s
    }
}

/// 枚举本机所有已激活的麦克风或输出设备。
pub fn enumerate_audio_devices(kind: AudioEndpointKind) -> anyhow::Result<Vec<AudioDeviceInfo>> {
    let _com = ComGuard::init_mta();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let default_id = enumerator
            .GetDefaultAudioEndpoint(kind.to_win32(), eConsole)
            .ok()
            .and_then(|d| read_device_id(&d));
        let col = enumerator
            .EnumAudioEndpoints(kind.to_win32(), DEVICE_STATE_ACTIVE)
            .context("EnumAudioEndpoints failed")?;
        let count = col.GetCount().context("IMMDeviceCollection::GetCount failed")?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = col.Item(i) else { continue };
            let Some(id) = read_device_id(&dev) else { continue };
            let name = read_device_friendly_name(&dev);
            let is_default = default_id.as_deref() == Some(id.as_str());
            let name = if name.is_empty() { id.clone() } else { name };
            out.push(AudioDeviceInfo {
                id,
                name,
                is_default,
            });
        }
        Ok(out)
    }
}

/// 正在播放声音的进程（遍历所有输出设备上处于活动状态的音频会话）。
fn audible_process_ids() -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return out;
        };
        let Ok(devices) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return out;
        };
        for i in 0..devices.GetCount().unwrap_or(0) {
            let Ok(sessions) = devices
                .Item(i)
                .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                .and_then(|m| m.GetSessionEnumerator())
            else {
                continue;
            };
            for s in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(s) else { continue };
                if session.GetState().is_ok_and(|st| st == AudioSessionStateActive)
                    && let Ok(control) = session.cast::<IAudioSessionControl2>()
                    && let Ok(pid) = control.GetProcessId()
                    && pid != 0
                {
                    out.push(pid);
                }
            }
        }
    }
    out
}

/// 进程快照中的一项。
struct ProcessEntry {
    pid: u32,
    parent: u32,
    exe: String,
}

/// `pid` 是否就是 `root` 或在它的进程树里。
fn in_process_tree(procs: &[ProcessEntry], mut pid: u32, root: u32) -> bool {
    for _ in 0..16 {
        if pid == root {
            return true;
        }
        match procs.iter().find(|p| p.pid == pid) {
            Some(p) if p.parent != 0 && p.parent != pid => pid = p.parent,
            _ => return false,
        }
    }
    false
}

/// 按 `known` 的先后顺序挑出每种软件的根进程；同名的有多棵进程树时取正在出声的那棵。
fn pick_meeting_apps(
    procs: &[ProcessEntry],
    known: &[(&str, &'static str)],
    audible: &[u32],
) -> Vec<MeetingAppProcess> {
    known
        .iter()
        .filter_map(|&(exe, display_name)| {
            let same: Vec<&ProcessEntry> =
                procs.iter().filter(|p| p.exe.eq_ignore_ascii_case(exe)).collect();
            same.iter()
                .filter(|p| !same.iter().any(|q| q.pid == p.parent && q.pid != p.pid))
                .map(|p| MeetingAppProcess {
                    pid: p.pid,
                    exe_name: p.exe.clone(),
                    display_name,
                    audible: audible.iter().any(|&a| in_process_tree(procs, a, p.pid)),
                })
                .reduce(|best, next| if next.audible && !best.audible { next } else { best })
        })
        .collect()
}

/// 扫描当前运行中的常见远程会议软件与浏览器进程（供进程级回环选择），原生会议软件排在浏览器前面。
pub fn detect_meeting_processes() -> Vec<MeetingAppProcess> {
    const KNOWN: &[(&str, &str)] = &[
        ("wemeetapp.exe", "腾讯会议"),
        ("tencentmeeting.exe", "腾讯会议"),
        ("ms-teams.exe", "Microsoft Teams"),
        ("teams.exe", "Microsoft Teams"),
        ("zoom.exe", "Zoom"),
        ("feishu.exe", "飞书会议"),
        ("lark.exe", "Lark"),
        ("dingtalk.exe", "钉钉"),
        ("webexmta.exe", "Webex"),
        ("ciscocollabhost.exe", "Webex"),
        ("discord.exe", "Discord"),
        ("chrome.exe", "Google Chrome (Google Meet / Web)"),
        ("msedge.exe", "Microsoft Edge (Google Meet / Web)"),
        ("firefox.exe", "Firefox (Web 会议)"),
    ];

    let _com = ComGuard::init_mta();
    let mut procs = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let nul = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                procs.push(ProcessEntry {
                    pid: entry.th32ProcessID,
                    parent: entry.th32ParentProcessID,
                    exe: String::from_utf16_lossy(&entry.szExeFile[..nul]),
                });
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    pick_meeting_apps(&procs, KNOWN, &audible_process_ids())
}

/// MTA（多线程单元）下激活出的 `IAudioClient` 可安全跨 MTA 线程移交所有权。
struct SendAudioClient(IAudioClient);
unsafe impl Send for SendAudioClient {}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ProcessLoopbackHandler {
    done: Arc<(Mutex<Option<anyhow::Result<SendAudioClient>>>, Condvar)>,
}

impl IAgileObject_Impl for ProcessLoopbackHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackHandler_Impl {
    fn ActivateCompleted(
        &self,
        op: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let res = (|| -> anyhow::Result<SendAudioClient> {
            let op = op
                .as_ref()
                .ok_or_else(|| anyhow!("ActivateCompleted received null operation"))?;
            let mut hr = windows::core::HRESULT(0);
            let mut unk = None;
            unsafe { op.GetActivateResult(&mut hr, &mut unk)? };
            hr.ok().context("Process Loopback ActivateResult failed")?;
            let unk = unk.ok_or_else(|| anyhow!("ActivateResult returned null IUnknown"))?;
            let client: IAudioClient = unk
                .cast()
                .context("Activated interface does not implement IAudioClient")?;
            Ok(SendAudioClient(client))
        })();
        let (lock, cv) = &*self.done;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(res);
        cv.notify_all();
        Ok(())
    }
}

fn activate_process_loopback_client(pid: u32, include_tree: bool) -> anyhow::Result<IAudioClient> {
    if !supports_process_loopback() {
        bail!(
            "Process Loopback requires Windows 10 Build 20348+ / Windows 11 (current build: {})",
            super::build_number()
        );
    }
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: if include_tree {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };
    // 关键：`PROPVARIANT` 在 `windows 0.62` 中自带 `Drop`（调用 `PropVariantClear` -> `CoTaskMemFree`）。
    // 此处 `pBlobData` 指向栈上的 `params`，必须包进 `ManuallyDrop` 防止析构时对栈地址执行 `CoTaskMemFree`！
    let prop = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                    },
                },
            }),
        },
    });

    let done = Arc::new((Mutex::new(None), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler =
        ProcessLoopbackHandler { done: Arc::clone(&done) }.into();

    let _op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &handler,
        )
    }
    .context("ActivateAudioInterfaceAsync(ProcessLoopback) failed")?;

    let (lock, cv) = &*done;
    let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let timeout = Duration::from_secs(5);
    while guard.is_none() {
        let (next, wait_res) = cv
            .wait_timeout(guard, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next;
        if wait_res.timed_out() && guard.is_none() {
            bail!("Process Loopback activation timed out");
        }
    }
    guard
        .take()
        .ok_or_else(|| anyhow!("missing Process Loopback activation result"))?
        .map(|c| c.0)
}

fn parse_wave_format(fmt: *const WAVEFORMATEX) -> anyhow::Result<(SampleFormat, u16, u32)> {
    let wf = unsafe { &*fmt };
    let channels = wf.nChannels;
    let rate = wf.nSamplesPerSec;
    let bits = wf.wBitsPerSample;
    let tag = u32::from(wf.wFormatTag);

    let sample_fmt = if tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        SampleFormat::F32
    } else if tag == WAVE_FORMAT_PCM {
        match bits {
            16 => SampleFormat::I16,
            24 => SampleFormat::I24,
            32 => SampleFormat::I32,
            _ => bail!("unsupported PCM bit depth: {bits}"),
        }
    } else if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { &*(fmt.cast::<WAVEFORMATEXTENSIBLE>()) };
        let sub = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
            SampleFormat::F32
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
            match bits {
                16 => SampleFormat::I16,
                24 => SampleFormat::I24,
                32 => SampleFormat::I32,
                _ => bail!("unsupported extensible PCM bit depth: {bits}"),
            }
        } else {
            bail!("unsupported WAVEFORMATEXTENSIBLE SubFormat: {sub:?} ({bits} bits)");
        }
    } else {
        bail!("unsupported WAVEFORMATEX tag={tag}, bits={bits}");
    };

    Ok((sample_fmt, channels, rate))
}

fn make_f32_waveformat(sample_rate: u32, channels: u16) -> WAVEFORMATEX {
    let block_align = channels * 4;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: channels,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// 活跃的 WASAPI 后台采集流句柄；`stop()` 或 `Drop` 时安全停止并回收线程。
pub struct AudioCaptureStream {
    stop_flag: Arc<AtomicBool>,
    format_summary: String,
    thread: Option<JoinHandle<()>>,
}

impl AudioCaptureStream {
    /// 启动指定音频源采集，返回流句柄与 16 kHz 单声道音频块接收端。
    pub fn start(source: CaptureSource) -> anyhow::Result<(Self, mpsc::Receiver<AudioChunk>)> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let (tx, rx) = mpsc::channel::<AudioChunk>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<anyhow::Result<String>>(1);

        let thread = std::thread::Builder::new()
            .name("plume-wasapi-capture".into())
            .spawn(move || {
                let _com = ComGuard::init_mta();
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                }
                if let Err(err) = run_capture_loop(&source, &stop_bg, &tx, ready_tx) {
                    // 若初始化失败已在 ready_tx 返回，这里仅兜底忽略发送错误
                    let _ = err;
                }
            })
            .context("failed to spawn WASAPI capture thread")?;

        match ready_rx.recv() {
            Ok(Ok(format_summary)) => Ok((
                Self {
                    stop_flag,
                    format_summary,
                    thread: Some(thread),
                },
                rx,
            )),
            Ok(Err(err)) => {
                stop_flag.store(true, Ordering::Release);
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = thread.join();
                bail!("WASAPI capture thread terminated before initialization")
            }
        }
    }

    pub fn format_summary(&self) -> &str {
        &self.format_summary
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioCaptureStream {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

struct EventHandle(HANDLE);
impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn run_capture_loop(
    source: &CaptureSource,
    stop: &AtomicBool,
    tx: &mpsc::Sender<AudioChunk>,
    ready_tx: mpsc::SyncSender<anyhow::Result<String>>,
) -> anyhow::Result<()> {
    let mut audio = match open_audio_client(source) {
        Ok(opened) => {
            let _ = ready_tx.send(Ok(opened.summary.clone()));
            opened
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return Ok(());
        }
    };
    // 默认设备、目标进程的变化不会让旧客户端报错，要自己查
    let device_enumerator: Option<IMMDeviceEnumerator> =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
    let target_process = match source {
        CaptureSource::ProcessLoopback { pid, .. } => {
            unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, *pid) }.ok().map(EventHandle)
        }
        _ => None,
    };
    let mut source_checked_at = std::time::Instant::now();

    let mut out_16k = Vec::with_capacity(640);
    let mut silence_scratch = Vec::new();
    let is_loopback = matches!(
        source,
        CaptureSource::SystemLoopback { .. } | CaptureSource::ProcessLoopback { .. }
    );
    let mut last_packet_at = std::time::Instant::now();

    while !stop.load(Ordering::Acquire) {
        if let Some(ref ev) = audio.event {
            let wait = unsafe { WaitForSingleObject(ev.0, 25) };
            let _ = wait == WAIT_OBJECT_0;
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut got_packet = false;
        let mut needs_rebuild = false;
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let packet_frames = match unsafe { audio.capture.GetNextPacketSize() } {
                Ok(n) => n,
                Err(_) => {
                    needs_rebuild = true;
                    break;
                }
            };
            if packet_frames == 0 {
                break;
            }
            got_packet = true;
            last_packet_at = std::time::Instant::now();
            let mut data_ptr = std::ptr::null_mut();
            let mut frames_read = 0u32;
            let mut flags = 0u32;
            if unsafe {
                audio.capture.GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
            }
            .is_err()
            {
                needs_rebuild = true;
                break;
            }

            let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
            out_16k.clear();
            let rms = if silent {
                silence_scratch.clear();
                silence_scratch.resize(frames_read as usize, 0.0);
                audio.resampler.push_mono(&silence_scratch, &mut out_16k);
                0.0
            } else {
                let raw_len = (frames_read as usize).saturating_mul(audio.bytes_per_frame);
                let raw = unsafe { std::slice::from_raw_parts(data_ptr, raw_len) };
                audio.resampler.push_interleaved(raw, audio.sample_fmt, audio.channels, &mut out_16k)
            };

            let _ = unsafe { audio.capture.ReleaseBuffer(frames_read) };

            if !out_16k.is_empty()
                && tx
                    .send(AudioChunk {
                        samples_16k: std::mem::take(&mut out_16k),
                        rms,
                        captured_frames: frames_read,
                        silent,
                    })
                    .is_err()
            {
                let _ = unsafe { audio.client.Stop() };
                return Ok(());
            }
        }

        if source_checked_at.elapsed() >= Duration::from_secs(1) {
            source_checked_at = std::time::Instant::now();
            // 目标进程已退出：结束采集，由调用方改听系统输出
            if target_process
                .as_ref()
                .is_some_and(|p| unsafe { WaitForSingleObject(p.0, 0) } == WAIT_OBJECT_0)
            {
                break;
            }
            // 默认设备换了（例如连上蓝牙耳机），或选定的麦克风重新插上：旧端点仍有效但没有声音
            if let Some(enumerator) = &device_enumerator
                && let Some(wanted) = resolve_endpoint(enumerator, source)
                && read_device_id(&wanted) != audio.endpoint_id
            {
                needs_rebuild = true;
            }
        }

        // 蓝牙 HFP 切换、默认设备变化或采集出错时自动重建 WASAPI 客户端与重采样器，避免会议中途断流
        if needs_rebuild && !stop.load(Ordering::Acquire) {
            let _ = unsafe { audio.client.Stop() };
            let mut reconnected = false;
            for _attempt in 0..6 {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(250));
                if let Ok(next) = open_audio_client(source) {
                    audio = next;
                    last_packet_at = std::time::Instant::now();
                    reconnected = true;
                    break;
                }
            }
            if !reconnected {
                return Ok(());
            }
            continue;
        }

        // Windows WASAPI Loopback 在没有应用播放音频时不会推送新包；
        // 仅在真正超过 120 ms 无包（避开浏览器/WebRTC 正常 10–60 ms 抖动，绝不在人声中插静音洞）后，
        // 按 40 ms 步长合成静音推进 VAD / EOU 停顿计时器，确保对方静音时句子能及时定稿。
        if is_loopback && !got_packet && last_packet_at.elapsed() >= Duration::from_millis(120) {
            // 下一次每 40 ms 继续推进静音帧，直到重新收到真实音频包
            last_packet_at = std::time::Instant::now() - Duration::from_millis(80);
            if tx
                .send(AudioChunk {
                    samples_16k: vec![0.0f32; 640],
                    rms: 0.0,
                    captured_frames: 0,
                    silent: true,
                })
                .is_err()
            {
                let _ = unsafe { audio.client.Stop() };
                return Ok(());
            }
        }
    }

    let _ = unsafe { audio.client.Stop() };
    Ok(())
}

/// 已启动的 WASAPI 采集客户端。
struct OpenedAudio {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Option<EventHandle>,
    sample_fmt: SampleFormat,
    channels: u16,
    bytes_per_frame: usize,
    resampler: StreamResampler,
    summary: String,
    /// 实际打开的端点（进程回环没有端点）
    endpoint_id: Option<String>,
}

/// 打开并启动采集；`Start()` 失败也算打不开。
fn open_audio_client(source: &CaptureSource) -> anyhow::Result<OpenedAudio> {
    let (client, capture, event, sample_fmt, channels, sample_rate, summary, endpoint_id) =
        init_audio_client(source)?;
    let resampler = StreamResampler::to_16k(sample_rate).map_err(|e| anyhow!(e))?;
    let bytes_per_frame = usize::from(channels)
        * match sample_fmt {
            SampleFormat::F32 | SampleFormat::I32 => 4,
            SampleFormat::I24 => 3,
            SampleFormat::I16 => 2,
        };
    unsafe { client.Start() }.context("IAudioClient::Start failed")?;
    Ok(OpenedAudio {
        client,
        capture,
        event,
        sample_fmt,
        channels,
        bytes_per_frame,
        resampler,
        summary,
        endpoint_id,
    })
}

/// 采集源此刻应该使用的端点：指定的设备在用就用它，拔掉或停用时退回系统默认设备。
fn resolve_endpoint(enumerator: &IMMDeviceEnumerator, source: &CaptureSource) -> Option<IMMDevice> {
    let (device_id, role, flow) = match source {
        CaptureSource::Microphone { device_id, role } => (device_id, role, eCapture),
        CaptureSource::SystemLoopback { device_id, role } => (device_id, role, eRender),
        CaptureSource::ProcessLoopback { .. } => return None,
    };
    unsafe {
        device_id
            .as_ref()
            .and_then(|id| enumerator.GetDevice(&HSTRING::from(id.as_str())).ok())
            .filter(|d| d.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE))
            .or_else(|| enumerator.GetDefaultAudioEndpoint(flow, role.to_win32()).ok())
    }
}

#[allow(clippy::type_complexity)]
fn init_audio_client(
    source: &CaptureSource,
) -> anyhow::Result<(
    IAudioClient,
    IAudioCaptureClient,
    Option<EventHandle>,
    SampleFormat,
    u16,
    u32,
    String,
    Option<String>,
)> {
    // 100 ms 缓冲（单位 100 ns）
    const BUFFER_DURATION_100NS: i64 = 1_000_000;

    match source {
        CaptureSource::ProcessLoopback { pid, include_tree } => {
            let client = activate_process_loopback_client(*pid, *include_tree)?;
            // 进程回环不实现 GetMixFormat()，由调用方指定目标 PCM 格式（直接请求 16 kHz mono f32，失败则回退 48 kHz 立体声）
            let ev_raw = unsafe { CreateEventW(None, false, false, None) }
                .context("CreateEventW failed")?;
            let ev = EventHandle(ev_raw);
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;

            let wf_16k = make_f32_waveformat(16_000, 1);
            let (sample_fmt, channels, rate) = if unsafe {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    BUFFER_DURATION_100NS,
                    0,
                    &wf_16k,
                    None,
                )
            }
            .is_ok()
            {
                (SampleFormat::F32, 1, 16_000)
            } else {
                let wf_48k = make_f32_waveformat(48_000, 2);
                unsafe {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        flags,
                        BUFFER_DURATION_100NS,
                        0,
                        &wf_48k,
                        None,
                    )
                }
                .context("Process Loopback IAudioClient::Initialize failed")?;
                (SampleFormat::F32, 2, 48_000)
            };
            unsafe { client.SetEventHandle(ev.0) }.context("SetEventHandle failed")?;
            let capture: IAudioCaptureClient = unsafe { client.GetService() }
                .context("GetService(IAudioCaptureClient) failed")?;
            let summary = format!("ProcessLoopback(pid={pid}, {rate}Hz, {channels}ch, {sample_fmt:?})");
            Ok((client, capture, Some(ev), sample_fmt, channels, rate, summary, None))
        }
        CaptureSource::Microphone { role, .. } | CaptureSource::SystemLoopback { role, .. } => {
            let is_loopback = matches!(source, CaptureSource::SystemLoopback { .. });
            let flow = if is_loopback { eRender } else { eCapture };
            unsafe {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                        .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
                let device: IMMDevice = match resolve_endpoint(&enumerator, source) {
                    Some(device) => device,
                    // 再取一次默认设备，把系统给出的错误原因带给调用方
                    None => enumerator
                        .GetDefaultAudioEndpoint(flow, role.to_win32())
                        .with_context(|| {
                            format!(
                                "GetDefaultAudioEndpoint({flow:?}, {role:?}) failed (no device or permission denied)"
                            )
                        })?,
                };
                let endpoint_id = read_device_id(&device);
                let dev_name = read_device_friendly_name(&device);
                let client: IAudioClient = device
                    .Activate(CLSCTX_ALL, None)
                    .context("IMMDevice::Activate(IAudioClient) failed")?;
                let mix_ptr = client.GetMixFormat().context("GetMixFormat failed")?;
                let parsed = parse_wave_format(mix_ptr);
                let (sample_fmt, channels, rate) = match parsed {
                    Ok(v) => v,
                    Err(e) => {
                        CoTaskMemFree(Some(mix_ptr.cast()));
                        return Err(e);
                    }
                };
                // Device Loopback 在无声音播放时不触发 EVENTCALLBACK，采用 10ms 轮询以稳定持续输出静音帧供 VAD 推进
                let (flags, ev) = if is_loopback {
                    (AUDCLNT_STREAMFLAGS_LOOPBACK, None)
                } else {
                    let ev_raw = CreateEventW(None, false, false, None)
                        .context("CreateEventW failed")?;
                    (AUDCLNT_STREAMFLAGS_EVENTCALLBACK, Some(EventHandle(ev_raw)))
                };
                let init_r = client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    BUFFER_DURATION_100NS,
                    0,
                    mix_ptr,
                    None,
                );
                CoTaskMemFree(Some(mix_ptr.cast()));
                init_r.context("IAudioClient::Initialize failed")?;
                if let Some(ref e) = ev {
                    client.SetEventHandle(e.0).context("SetEventHandle failed")?;
                }
                let capture: IAudioCaptureClient =
                    client.GetService().context("GetService(IAudioCaptureClient) failed")?;
                let kind_label = if is_loopback { "SystemLoopback" } else { "Microphone" };
                let summary =
                    format!("{kind_label}('{dev_name}', {rate}Hz, {channels}ch, {sample_fmt:?})");
                Ok((client, capture, ev, sample_fmt, channels, rate, summary, endpoint_id))
            }
        }
    }
}

/// 轻量级原生 WASAPI 单声道 PCM 音频播放句柄（用于会议页点击 `[mm:ss]` 时间戳即时回放）。
pub struct AudioPlaybackHandle {
    stop_flag: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioPlaybackHandle {
    /// 启动后台播放一段单声道 `f32` PCM 音频（自动线性插值到系统混音采样率，零外部编解码器）。
    pub fn play_mono_f32(sample_rate: u32, samples: Vec<f32>) -> anyhow::Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let fin_bg = Arc::clone(&finished);

        let thread = std::thread::Builder::new()
            .name("plume-audio-playback".into())
            .spawn(move || {
                let _com = ComGuard::init_mta();
                let _ = run_playback_loop(sample_rate, &samples, &stop_bg);
                fin_bg.store(true, Ordering::Release);
            })
            .context("failed to spawn audio playback thread")?;

        Ok(Self {
            stop_flag,
            finished,
            thread: Some(thread),
        })
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioPlaybackHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn run_playback_loop(
    src_rate: u32,
    samples: &[f32],
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    if samples.is_empty() {
        return Ok(());
    }
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device: IMMDevice = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix_ptr = client.GetMixFormat()?;
        let parsed = parse_wave_format(mix_ptr);
        let (fmt, channels, dst_rate) = match parsed {
            Ok(v) => v,
            Err(e) => {
                CoTaskMemFree(Some(mix_ptr.cast()));
                return Err(e);
            }
        };
        const BUFFER_100NS: i64 = 1_000_000;
        let init_r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_100NS, 0, mix_ptr, None);
        CoTaskMemFree(Some(mix_ptr.cast()));
        init_r?;

        let buf_frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;

        let ratio = f64::from(src_rate.max(8_000)) / f64::from(dst_rate.max(8_000));
        let mut src_pos = 0.0f64;
        let max_src = samples.len() as f64;
        let ch = usize::from(channels.max(1));

        while !stop.load(Ordering::Acquire) && src_pos < max_src {
            let padding = client.GetCurrentPadding().unwrap_or(0);
            let avail = buf_frames.saturating_sub(padding);
            if avail == 0 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let remaining_dst = ((max_src - src_pos) / ratio).ceil().max(1.0) as u32;
            let write_frames = avail.min(remaining_dst);
            let ptr = render.GetBuffer(write_frames)?;
            match fmt {
                SampleFormat::F32 => {
                    let out = std::slice::from_raw_parts_mut(
                        ptr.cast::<f32>(),
                        (write_frames as usize) * ch,
                    );
                    for f in 0..write_frames as usize {
                        let s = sample_linear(samples, src_pos);
                        src_pos += ratio;
                        for c in 0..ch {
                            out[f * ch + c] = s;
                        }
                    }
                }
                SampleFormat::I16 => {
                    let out = std::slice::from_raw_parts_mut(
                        ptr.cast::<i16>(),
                        (write_frames as usize) * ch,
                    );
                    for f in 0..write_frames as usize {
                        let s = (sample_linear(samples, src_pos).clamp(-1.0, 1.0) * 32767.0) as i16;
                        src_pos += ratio;
                        for c in 0..ch {
                            out[f * ch + c] = s;
                        }
                    }
                }
                SampleFormat::I32 => {
                    let out = std::slice::from_raw_parts_mut(
                        ptr.cast::<i32>(),
                        (write_frames as usize) * ch,
                    );
                    for f in 0..write_frames as usize {
                        let s = (sample_linear(samples, src_pos).clamp(-1.0, 1.0)
                            * 2_147_483_647.0) as i32;
                        src_pos += ratio;
                        for c in 0..ch {
                            out[f * ch + c] = s;
                        }
                    }
                }
                SampleFormat::I24 => {
                    let out = std::slice::from_raw_parts_mut(ptr, (write_frames as usize) * ch * 3);
                    for f in 0..write_frames as usize {
                        let v = (sample_linear(samples, src_pos).clamp(-1.0, 1.0) * 8_388_607.0)
                            as i32;
                        let b = v.to_le_bytes();
                        src_pos += ratio;
                        for c in 0..ch {
                            let base = (f * ch + c) * 3;
                            out[base] = b[0];
                            out[base + 1] = b[1];
                            out[base + 2] = b[2];
                        }
                    }
                }
            }
            render.ReleaseBuffer(write_frames, 0)?;
        }

        // 等最后缓冲播放完（不超过 120 ms）
        if !stop.load(Ordering::Acquire) {
            for _ in 0..12 {
                if stop.load(Ordering::Acquire)
                    || client.GetCurrentPadding().unwrap_or(0) == 0
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = client.Stop();
    }
    Ok(())
}

fn sample_linear(samples: &[f32], pos: f64) -> f32 {
    let idx = pos as usize;
    if idx >= samples.len() {
        return 0.0;
    }
    let frac = (pos - idx as f64) as f32;
    let a = samples[idx];
    let b = samples.get(idx + 1).copied().unwrap_or(a);
    a + (b - a) * frac
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_audio_and_meeting_processes_never_panics() {
        let _ = supports_process_loopback();
        let _ = enumerate_audio_devices(AudioEndpointKind::Capture);
        let _ = enumerate_audio_devices(AudioEndpointKind::Render);
        let _ = detect_meeting_processes();
    }

    #[test]
    fn meeting_apps_follow_known_order_and_report_audible_tree() {
        let proc = |pid, parent, exe: &str| ProcessEntry { pid, parent, exe: exe.into() };
        let known = [("zoom.exe", "Zoom"), ("chrome.exe", "Chrome")];
        let procs = [
            proc(10, 1, "chrome.exe"),
            proc(11, 10, "chrome.exe"),
            proc(20, 1, "Zoom.exe"),
            proc(21, 20, "helper.exe"),
            proc(30, 1, "chrome.exe"),
            proc(31, 30, "chrome.exe"),
        ];
        let apps = pick_meeting_apps(&procs, &known, &[21, 31]);
        let got: Vec<_> = apps.iter().map(|a| (a.pid, a.display_name, a.audible)).collect();
        assert_eq!(got, [(20, "Zoom", true), (30, "Chrome", true)]);
        assert!(pick_meeting_apps(&procs, &known, &[]).iter().all(|a| !a.audible));
    }
}
