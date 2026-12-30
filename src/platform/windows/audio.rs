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
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, DEVICE_STATE_ACTIVE, EDataFlow, ERole,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eCommunications, eConsole,
    eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IAgileObject, IAgileObject_Impl, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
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

struct ComGuard(bool);
impl ComGuard {
    fn init_mta() -> Self {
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
        let Ok(mut prop) = store.GetValue(&PKEY_Device_FriendlyName) else {
            return String::new();
        };
        let name = prop.to_string();
        let _ = PropVariantClear(&mut prop);
        name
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

/// 扫描当前运行中的常见远程会议软件与浏览器进程（供进程级回环选择）。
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

    let mut out = Vec::new();
    let mut seen_exe = std::collections::HashSet::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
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
                let exe = String::from_utf16_lossy(&entry.szExeFile[..nul]);
                let lower = exe.to_ascii_lowercase();
                if let Some(&(_, display)) = KNOWN.iter().find(|&&(k, _)| k == lower) {
                    // 优先保留根/最早枚举到的进程，避免 Chromium 多子进程刷屏
                    if seen_exe.insert(lower) {
                        out.push(MeetingAppProcess {
                            pid: entry.th32ProcessID,
                            exe_name: exe,
                            display_name: display,
                        });
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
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
    let init_res = init_audio_client(source);
    let (client, capture, event, sample_fmt, channels, sample_rate, summary) = match init_res {
        Ok(v) => {
            let _ = ready_tx.send(Ok(v.6.clone()));
            v
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return Ok(());
        }
    };

    let mut resampler = StreamResampler::to_16k(sample_rate).map_err(|e| anyhow!(e))?;
    let bytes_per_frame = usize::from(channels)
        * match sample_fmt {
            SampleFormat::F32 | SampleFormat::I32 => 4,
            SampleFormat::I24 => 3,
            SampleFormat::I16 => 2,
        };

    unsafe {
        let _ = client.Start();
    }

    let mut out_16k = Vec::with_capacity(640);
    let mut silence_scratch = Vec::new();
    let is_loopback = matches!(
        source,
        CaptureSource::SystemLoopback { .. } | CaptureSource::ProcessLoopback { .. }
    );
    let mut last_packet_at = std::time::Instant::now();

    while !stop.load(Ordering::Acquire) {
        if let Some(ref ev) = event {
            let wait = unsafe { WaitForSingleObject(ev.0, 25) };
            let _ = wait == WAIT_OBJECT_0;
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut got_packet = false;
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let packet_frames = match unsafe { capture.GetNextPacketSize() } {
                Ok(n) => n,
                Err(_) => break,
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
                capture.GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)
            }
            .is_err()
            {
                break;
            }

            let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
            out_16k.clear();
            let rms = if silent {
                silence_scratch.clear();
                silence_scratch.resize(frames_read as usize, 0.0);
                resampler.push_mono(&silence_scratch, &mut out_16k);
                0.0
            } else {
                let raw_len = (frames_read as usize).saturating_mul(bytes_per_frame);
                let raw = unsafe { std::slice::from_raw_parts(data_ptr, raw_len) };
                resampler.push_interleaved(raw, sample_fmt, channels, &mut out_16k)
            };

            let _ = unsafe { capture.ReleaseBuffer(frames_read) };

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
                let _ = unsafe { client.Stop() };
                return Ok(());
            }
        }

        // Windows WASAPI Loopback 在没有应用播放音频时不会推送新包；
        // 每 40 ms 合成一帧静音推进 VAD / EOU 停顿计时器，确保对方静音时句子能及时定稿。
        if is_loopback && !got_packet && last_packet_at.elapsed() >= Duration::from_millis(40) {
            last_packet_at = std::time::Instant::now();
            if tx
                .send(AudioChunk {
                    samples_16k: vec![0.0f32; 640],
                    rms: 0.0,
                    captured_frames: 0,
                    silent: true,
                })
                .is_err()
            {
                let _ = unsafe { client.Stop() };
                return Ok(());
            }
        }
    }

    let _ = unsafe { client.Stop() };
    let _ = summary;
    Ok(())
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
            Ok((client, capture, Some(ev), sample_fmt, channels, rate, summary))
        }
        CaptureSource::Microphone { device_id, role }
        | CaptureSource::SystemLoopback { device_id, role } => {
            let is_loopback = matches!(source, CaptureSource::SystemLoopback { .. });
            let flow = if is_loopback { eRender } else { eCapture };
            unsafe {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                        .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
                let device: IMMDevice = if let Some(id) = device_id {
                    enumerator
                        .GetDevice(&HSTRING::from(id.as_str()))
                        .with_context(|| format!("GetDevice({id}) failed"))?
                } else {
                    enumerator
                        .GetDefaultAudioEndpoint(flow, role.to_win32())
                        .with_context(|| {
                            format!(
                                "GetDefaultAudioEndpoint({flow:?}, {role:?}) failed (no device or permission denied)"
                            )
                        })?
                };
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
                Ok((client, capture, ev, sample_fmt, channels, rate, summary))
            }
        }
    }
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
}
