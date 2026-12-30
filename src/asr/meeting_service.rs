//! 会议模式双轨实时语音识别后台服务：
//! - 懒启动独立低优先级线程 `plume-meeting-worker`，与编辑器单轨听写互不干扰；
//! - 单份只读 `LoadedAsrModels` 同时驱动本地麦克风（`LocalMic`）与远端会议回环（`RemoteLoopback`）两条 `Session`，
//!   第 2 轨仅多占 ~9.2 MB；
//! - 远端源支持：自动优先 Process Loopback（腾讯会议 / Teams / Zoom / 飞书 / Chrome / Edge）回退系统输出、
//!   显式指定进程、`eConsole` 系统输出、`eCommunications` 通信设备，以及纯麦克风模式；
//! - 默认不写音频文件；仅当传入 `save_audio_path` 时流式混音落盘 16 kHz WAV；
//! - 支持听写中途动态热更新 `DocContext`（左侧纪要新词 + 右侧人工修正错别字即时回灌）。

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures::channel::mpsc as async_mpsc;
use tinyasr::Event;

use crate::asr::engine::{DocContext, DualTrackMeeting, LoadedAsrModels, MeetingTrack, join_words};
use crate::asr::models::{AsrLanguage, AsrModelId, resolved_paths_for};
use crate::asr::wav::StreamingWavWriter;

/// 会议模式停止后模型热保留时长（超时自动卸载归还 ~73 MB 内存）。
const MEETING_IDLE_UNLOAD: Duration = Duration::from_secs(120);

/// 会议模式远端音频来源策略。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RemoteAudioTarget {
    /// 自动优先监听已探测到的会议进程（Win11/Win10 20348+），无可用进程时回退系统默认播放输出
    #[default]
    Auto,
    /// 锁定指定会议进程树（WASAPI Process Loopback）
    Process { pid: u32, label: String },
    /// 系统默认播放设备回环（`eConsole`）
    SystemConsole,
    /// 系统默认通信设备回环（`eCommunications`，适配 Teams/Zoom 独立通信通道）
    SystemCommunications,
    /// 仅麦克风（线下会议室或个人口述，不开启系统回环）
    MicOnly,
}

/// 会议模式后台服务向 UI 推送的事件。
#[derive(Clone, Debug)]
pub enum MeetingEvent {
    LoadingModel(AsrLanguage),
    Started {
        lang: AsrLanguage,
        local_ok: bool,
        remote_active: bool,
        remote_label: String,
    },
    /// 节流后的双通道实时 RMS 电平（~16 Hz）
    Levels {
        local: f32,
        remote: f32,
    },
    /// 未定稿实时识别结果
    Partial {
        track: MeetingTrack,
        open: String,
        tail: String,
        offset_secs: u64,
    },
    /// 定稿发言
    Commit {
        track: MeetingTrack,
        text: String,
        start_secs: u64,
    },
    /// 检测到多次疑似外放串音，提醒用户佩戴耳机效果更佳
    SpeakerLeakWarning,
    Paused(bool),
    Stopped {
        audio_path: Option<PathBuf>,
    },
    Error(MeetingError),
}

#[derive(Clone, Debug)]
pub enum MeetingError {
    ModelMissing(AsrLanguage),
    NoAudioSource(String),
    Other(String),
}

/// 启动一次会议双轨监听的完整配置。
pub struct MeetingStartConfig {
    pub lang: AsrLanguage,
    pub mic_device_id: Option<String>,
    pub remote_target: RemoteAudioTarget,
    pub context: Option<DocContext>,
    /// `None` 表示默认不存录音；`Some(path)` 表示流式保存 16 kHz WAV 以支持点击时间戳回放。
    pub save_audio_path: Option<PathBuf>,
    /// 已有会议已持续秒数（续录时时间戳接续累加）
    pub base_offset_secs: u64,
}

enum WorkerCmd {
    Start {
        config: MeetingStartConfig,
        reply: async_mpsc::UnboundedSender<MeetingEvent>,
    },
    UpdateContext(DocContext),
    SetPaused(bool),
    Stop,
    UnloadIfIdle,
    Shutdown,
}

/// 挂在 `MarkdownWorkspace` 上的轻量会议识别控制器。
#[derive(Default)]
pub struct MeetingService {
    cmd_tx: Option<std_mpsc::Sender<WorkerCmd>>,
    worker: Option<JoinHandle<()>>,
}

impl MeetingService {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_worker(&mut self) -> &std_mpsc::Sender<WorkerCmd> {
        let alive = self.worker.as_ref().is_some_and(|h| !h.is_finished());
        if !alive {
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
            let (tx, rx) = std_mpsc::channel();
            let handle = std::thread::Builder::new()
                .name("plume-meeting-worker".into())
                .spawn(move || worker_main(rx))
                .expect("failed to spawn plume-meeting-worker");
            self.cmd_tx = Some(tx);
            self.worker = Some(handle);
        }
        self.cmd_tx.as_ref().expect("meeting worker tx")
    }

    pub fn start(
        &mut self,
        config: MeetingStartConfig,
    ) -> async_mpsc::UnboundedReceiver<MeetingEvent> {
        let (ev_tx, ev_rx) = async_mpsc::unbounded();
        let tx = self.ensure_worker();
        let _ = tx.send(WorkerCmd::Start {
            config,
            reply: ev_tx,
        });
        ev_rx
    }

    /// 会议进行中动态更新双轨热词上下文（手工改错字或左侧写了新术语时调用）。
    pub fn update_context(&self, context: DocContext) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::UpdateContext(context));
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::SetPaused(paused));
        }
    }

    pub fn stop(&self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Stop);
        }
    }

    pub fn unload_if_idle(&self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::UnloadIfIdle);
        }
    }
}

impl Drop for MeetingService {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

struct CachedModel {
    model_id: AsrModelId,
    asr_path: PathBuf,
    loaded: LoadedAsrModels,
    last_used: Instant,
}

fn worker_main(cmd_rx: std_mpsc::Receiver<WorkerCmd>) {
    #[cfg(windows)]
    crate::platform::audio::set_current_thread_below_normal();

    let mut cache: Option<CachedModel> = None;

    loop {
        let wait = if cache.is_some() {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(3600)
        };
        let cmd = match cmd_rx.recv_timeout(wait) {
            Ok(c) => c,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                if cache
                    .as_ref()
                    .is_some_and(|c| c.last_used.elapsed() >= MEETING_IDLE_UNLOAD)
                {
                    unload_cached(&mut cache);
                }
                continue;
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            WorkerCmd::Shutdown => {
                unload_cached(&mut cache);
                break;
            }
            WorkerCmd::UnloadIfIdle => unload_cached(&mut cache),
            WorkerCmd::Stop | WorkerCmd::SetPaused(_) | WorkerCmd::UpdateContext(_) => {}
            WorkerCmd::Start { config, reply } => {
                run_meeting_session(&mut cache, config, &reply, &cmd_rx);
                if let Some(c) = cache.as_mut() {
                    c.last_used = Instant::now();
                }
            }
        }
    }
}

fn unload_cached(cache: &mut Option<CachedModel>) {
    if cache.take().is_some() {
        #[cfg(windows)]
        {
            crate::platform::compact_process_heap();
            crate::platform::trim_process_working_set();
        }
    }
}

fn run_meeting_session(
    cache: &mut Option<CachedModel>,
    config: MeetingStartConfig,
    reply: &async_mpsc::UnboundedSender<MeetingEvent>,
    cmd_rx: &std_mpsc::Receiver<WorkerCmd>,
) {
    let lang = config.lang;
    let Some((asr_path, vad_path)) = resolved_paths_for(lang) else {
        let _ = reply.unbounded_send(MeetingEvent::Error(MeetingError::ModelMissing(lang)));
        return;
    };

    let need_load = cache
        .as_ref()
        .is_none_or(|c| c.model_id != lang.model_id() || c.asr_path != asr_path);
    if need_load {
        let _ = reply.unbounded_send(MeetingEvent::LoadingModel(lang));
        unload_cached(cache);
        match LoadedAsrModels::load_from_files(&asr_path, &vad_path, None, None) {
            Ok(loaded) => {
                *cache = Some(CachedModel {
                    model_id: lang.model_id(),
                    asr_path,
                    loaded,
                    last_used: Instant::now(),
                });
            }
            Err(err) => {
                let _ = reply.unbounded_send(MeetingEvent::Error(MeetingError::Other(
                    err.to_string(),
                )));
                return;
            }
        }
    }

    let Some(cached) = cache.as_ref() else {
        return;
    };

    let mut dual = match DualTrackMeeting::new(
        &cached.loaded,
        lang.tinyasr_code(),
        config.context.as_ref(),
    ) {
        Ok(d) => d,
        Err(err) => {
            let _ = reply.unbounded_send(MeetingEvent::Error(MeetingError::Other(
                err.to_string(),
            )));
            return;
        }
    };

    #[cfg(not(windows))]
    {
        let _ = (config, dual);
        let _ = reply.unbounded_send(MeetingEvent::Error(MeetingError::Other(
            "Dual-track meeting capture is currently implemented on Windows".into(),
        )));
        return;
    }

    #[cfg(windows)]
    {
        use crate::platform::audio::{
            AudioCaptureStream, AudioRole, CaptureSource, detect_meeting_processes,
            supports_process_loopback,
        };

        // 1. 打开本机麦克风（失败时允许仅远端回环继续工作，但若双轨皆失败则报错）
        let local_stream = AudioCaptureStream::start(CaptureSource::Microphone {
            device_id: config.mic_device_id.clone(),
            role: AudioRole::Console,
        })
        .ok();

        // 2. 按策略打开远端会议回环
        let (remote_stream, remote_label) = match &config.remote_target {
            RemoteAudioTarget::MicOnly => (None, String::new()),
            RemoteAudioTarget::Process { pid, label } => {
                match AudioCaptureStream::start(CaptureSource::ProcessLoopback {
                    pid: *pid,
                    include_tree: true,
                }) {
                    Ok(pair) => (Some(pair), label.clone()),
                    Err(_) => {
                        // 进程已退出或权限受限时自动回退系统输出回环
                        match AudioCaptureStream::start(CaptureSource::SystemLoopback {
                            device_id: None,
                            role: AudioRole::Console,
                        }) {
                            Ok(pair) => (Some(pair), "System Audio".into()),
                            Err(_) => (None, String::new()),
                        }
                    }
                }
            }
            RemoteAudioTarget::SystemConsole => {
                match AudioCaptureStream::start(CaptureSource::SystemLoopback {
                    device_id: None,
                    role: AudioRole::Console,
                }) {
                    Ok(pair) => (Some(pair), "System Audio".into()),
                    Err(_) => (None, String::new()),
                }
            }
            RemoteAudioTarget::SystemCommunications => {
                match AudioCaptureStream::start(CaptureSource::SystemLoopback {
                    device_id: None,
                    role: AudioRole::Communications,
                }) {
                    Ok(pair) => (Some(pair), "Communications".into()),
                    Err(_) => {
                        match AudioCaptureStream::start(CaptureSource::SystemLoopback {
                            device_id: None,
                            role: AudioRole::Console,
                        }) {
                            Ok(pair) => (Some(pair), "System Audio".into()),
                            Err(_) => (None, String::new()),
                        }
                    }
                }
            }
            RemoteAudioTarget::Auto => {
                // 优先尝试原生进程回环（先匹配原生会议软件，再匹配浏览器，最后退回系统默认输出）
                let mut picked = None;
                if supports_process_loopback() {
                    let apps = detect_meeting_processes();
                    for app in apps {
                        if let Ok(pair) =
                            AudioCaptureStream::start(CaptureSource::ProcessLoopback {
                                pid: app.pid,
                                include_tree: true,
                            })
                        {
                            picked = Some((pair, app.display_name.to_string()));
                            break;
                        }
                    }
                }
                if let Some((pair, label)) = picked {
                    (Some(pair), label)
                } else {
                    match AudioCaptureStream::start(CaptureSource::SystemLoopback {
                        device_id: None,
                        role: AudioRole::Console,
                    }) {
                        Ok(pair) => (Some(pair), "System Audio".into()),
                        Err(_) => (None, String::new()),
                    }
                }
            }
        };

        if local_stream.is_none() && remote_stream.is_none() {
            let _ = reply.unbounded_send(MeetingEvent::Error(MeetingError::NoAudioSource(
                "Neither microphone nor system loopback audio could be opened".into(),
            )));
            return;
        }

        let mut wav_writer = config
            .save_audio_path
            .as_ref()
            .and_then(|p| StreamingWavWriter::create(p.clone()).ok());

        let _ = reply.unbounded_send(MeetingEvent::Started {
            lang,
            local_ok: local_stream.is_some(),
            remote_active: remote_stream.is_some(),
            remote_label,
        });

        let session_t0 = Instant::now();
        let base_secs = config.base_offset_secs;
        let mut paused = false;
        let mut paused_accum = Duration::ZERO;
        let mut pause_started: Option<Instant> = None;
        let mut last_level_at = Instant::now();
        let mut peak_local = 0.0f32;
        let mut peak_remote = 0.0f32;
        let mut leak_sent = false;
        let mut should_unload_after = false;

        // 混音缓冲（仅开启保存录音时使用）：攒满短帧对齐写出
        let mut mix_local_buf: Vec<f32> = Vec::new();
        let mut mix_remote_buf: Vec<f32> = Vec::new();

        'meeting: loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    WorkerCmd::Stop | WorkerCmd::Shutdown => break 'meeting,
                    WorkerCmd::UnloadIfIdle => should_unload_after = true,
                    WorkerCmd::UpdateContext(ctx) => dual.update_context(&ctx),
                    WorkerCmd::SetPaused(p) => {
                        if p != paused {
                            paused = p;
                            if p {
                                pause_started = Some(Instant::now());
                            } else if let Some(ps) = pause_started.take() {
                                paused_accum += ps.elapsed();
                            }
                            let _ = reply.unbounded_send(MeetingEvent::Paused(p));
                        }
                    }
                    WorkerCmd::Start { .. } => break 'meeting,
                }
            }

            if reply.is_closed() {
                break 'meeting;
            }

            let cur_secs = || -> u64 {
                let extra_pause = pause_started.map_or(Duration::ZERO, |t| t.elapsed());
                let active = session_t0
                    .elapsed()
                    .saturating_sub(paused_accum + extra_pause);
                base_secs.saturating_add(active.as_secs())
            };

            let mut got_any = false;

            // 先读远端回环（让 EchoGate 包络先看到远端能量）
            if let Some((_, ref rx)) = remote_stream {
                while let Ok(chunk) = rx.try_recv() {
                    got_any = true;
                    if paused {
                        continue;
                    }
                    peak_remote = peak_remote.max(chunk.rms);
                    if wav_writer.is_some() {
                        mix_remote_buf.extend_from_slice(&chunk.samples_16k);
                    }
                    let sec = cur_secs();
                    for tev in dual.push_remote(&chunk.samples_16k, chunk.rms) {
                        emit_meeting_event(tev.track, tev.event, sec, reply);
                    }
                }
            }

            // 再读本地麦克风
            if let Some((_, ref rx)) = local_stream {
                while let Ok(chunk) = rx.try_recv() {
                    got_any = true;
                    if paused {
                        continue;
                    }
                    peak_local = peak_local.max(chunk.rms);
                    if wav_writer.is_some() {
                        mix_local_buf.extend_from_slice(&chunk.samples_16k);
                    }
                    let sec = cur_secs();
                    for tev in dual.push_local(chunk.samples_16k, chunk.rms) {
                        emit_meeting_event(tev.track, tev.event, sec, reply);
                    }
                }
            }

            // 若开启了可选录音保存，流式混音落盘（不占内存）
            if let Some(writer) = wav_writer.as_mut() {
                flush_mixed_wav(
                    writer,
                    &mut mix_local_buf,
                    &mut mix_remote_buf,
                    local_stream.is_some(),
                    remote_stream.is_some(),
                    false,
                );
            }

            if !leak_sent && dual.suspect_speaker_leak() {
                leak_sent = true;
                let _ = reply.unbounded_send(MeetingEvent::SpeakerLeakWarning);
            }

            if last_level_at.elapsed() >= Duration::from_millis(65) {
                last_level_at = Instant::now();
                let (l, r) = if paused {
                    (0.0, 0.0)
                } else {
                    (peak_local, peak_remote)
                };
                let _ = reply.unbounded_send(MeetingEvent::Levels {
                    local: l,
                    remote: r,
                });
                peak_local = 0.0;
                peak_remote = 0.0;
            }

            if !got_any {
                std::thread::sleep(Duration::from_millis(12));
            }
        }

        if let Some((s, _)) = local_stream {
            s.stop();
        }
        if let Some((s, _)) = remote_stream {
            s.stop();
        }

        let final_secs = {
            let extra_pause = pause_started.map_or(Duration::ZERO, |t| t.elapsed());
            let active = session_t0
                .elapsed()
                .saturating_sub(paused_accum + extra_pause);
            base_secs.saturating_add(active.as_secs())
        };
        for tev in dual.finish() {
            emit_meeting_event(tev.track, tev.event, final_secs, reply);
        }

        let saved_audio = if let Some(mut writer) = wav_writer.take() {
            flush_mixed_wav(
                &mut writer,
                &mut mix_local_buf,
                &mut mix_remote_buf,
                false,
                false,
                true,
            );
            writer.finish().ok()
        } else {
            None
        };

        let _ = reply.unbounded_send(MeetingEvent::Stopped {
            audio_path: saved_audio,
        });

        if should_unload_after {
            drop(dual);
            unload_cached(cache);
        }
    }
}

/// 将双轨 16 kHz PCM 对齐混音写出到 WAV（或单轨直写），避免无限积压。
fn flush_mixed_wav(
    writer: &mut StreamingWavWriter,
    local: &mut Vec<f32>,
    remote: &mut Vec<f32>,
    has_local: bool,
    has_remote: bool,
    drain_all: bool,
) {
    let n = if drain_all {
        local.len().max(remote.len())
    } else if has_local && has_remote {
        let common = local.len().min(remote.len());
        if common > 0 {
            common
        } else if local.len() > 8_000 || remote.len() > 8_000 {
            // 某轨停摆时兜底写出防止延迟或缓冲膨胀
            local.len().max(remote.len()).min(3_200)
        } else {
            0
        }
    } else {
        local.len().max(remote.len())
    };
    if n == 0 {
        return;
    }
    let mut mixed = Vec::with_capacity(n);
    for i in 0..n {
        let l = local.get(i).copied().unwrap_or(0.0);
        let r = remote.get(i).copied().unwrap_or(0.0);
        mixed.push((l + r).clamp(-1.0, 1.0));
    }
    let dl = n.min(local.len());
    let dr = n.min(remote.len());
    local.drain(..dl);
    remote.drain(..dr);
    let _ = writer.write_f32(&mixed);
}

fn emit_meeting_event(
    track: MeetingTrack,
    ev: Event,
    now_secs: u64,
    reply: &async_mpsc::UnboundedSender<MeetingEvent>,
) {
    match ev {
        Event::Commit(words) => {
            let text = join_words(&words);
            if !text.is_empty() {
                let _ = reply.unbounded_send(MeetingEvent::Commit {
                    track,
                    text,
                    start_secs: now_secs,
                });
            }
        }
        Event::Partial { open, tail } => {
            let _ = reply.unbounded_send(MeetingEvent::Partial {
                track,
                open: join_words(&open),
                tail: join_words(&tail),
                offset_secs: now_secs,
            });
        }
        Event::Replace(_) | Event::Eou { .. } => {}
    }
}
