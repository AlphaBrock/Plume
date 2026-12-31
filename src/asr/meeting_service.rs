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
    /// 初始本地麦克风静音（如只转录视频/线上讲座）
    pub local_muted: bool,
    /// 初始远端音频静音
    pub remote_muted: bool,
}

enum WorkerCmd {
    Start {
        config: MeetingStartConfig,
        reply: async_mpsc::UnboundedSender<MeetingEvent>,
    },
    UpdateContext(DocContext),
    SetPaused(bool),
    SetTrackMuted {
        local: bool,
        remote: bool,
    },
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

    pub fn set_track_muted(&self, local: bool, remote: bool) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::SetTrackMuted { local, remote });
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
    // 线程池已按 `cores/2` 上限 4 核限流，保留常规线程优先级，避免被浏览器视频解码或高刷 UI 饿死导致 `skip_stream`。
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
            WorkerCmd::Stop
            | WorkerCmd::SetPaused(_)
            | WorkerCmd::SetTrackMuted { .. }
            | WorkerCmd::UpdateContext(_) => {}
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
        let mut local_muted = config.local_muted;
        let mut remote_muted = config.remote_muted;
        let mut paused_accum = Duration::ZERO;
        let mut pause_started: Option<Instant> = None;
        let mut last_level_at = Instant::now();
        let mut peak_local = 0.0f32;
        let mut peak_remote = 0.0f32;
        let mut leak_sent = false;
        let mut should_unload_after = false;

        // 轨级发言起止时间、近期远端文本与本地峰值 RMS（供文本级残余回声/外放英文幻觉兜底过滤）
        let mut local_utt_start: Option<u64> = None;
        let mut remote_utt_start: Option<u64> = None;
        let mut local_utt_peak_rms: f32 = 0.0;
        let mut recent_remote_text = String::new();
        let mut last_remote_speech_at: Option<Instant> = None;

        // 混音缓冲（仅开启保存录音时使用）：攒满短帧对齐写出
        let mut mix_local_buf: Vec<f32> = Vec::new();
        let mut mix_remote_buf: Vec<f32> = Vec::new();

        'meeting: loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    WorkerCmd::Stop | WorkerCmd::Shutdown => break 'meeting,
                    WorkerCmd::UnloadIfIdle => should_unload_after = true,
                    WorkerCmd::UpdateContext(ctx) => dual.update_context(&ctx),
                    WorkerCmd::SetTrackMuted { local, remote } => {
                        if local && !local_muted {
                            local_utt_start = None;
                            local_utt_peak_rms = 0.0;
                            let _ = reply.unbounded_send(MeetingEvent::Partial {
                                track: MeetingTrack::LocalMic,
                                open: String::new(),
                                tail: String::new(),
                                offset_secs: base_secs,
                            });
                        }
                        if remote && !remote_muted {
                            remote_utt_start = None;
                            let _ = reply.unbounded_send(MeetingEvent::Partial {
                                track: MeetingTrack::RemoteLoopback,
                                open: String::new(),
                                tail: String::new(),
                                offset_secs: base_secs,
                            });
                        }
                        local_muted = local;
                        remote_muted = remote;
                    }
                    WorkerCmd::SetPaused(p) => {
                        if p != paused {
                            paused = p;
                            if p {
                                pause_started = Some(Instant::now());
                            } else if let Some(ps) = pause_started.take() {
                                paused_accum += ps.elapsed();
                                // 恢复后注入 0.48 s 静音帧自然分隔暂停前后的两句话
                                let gap = vec![0.0f32; 7_680];
                                let sec = base_secs.saturating_add(
                                    session_t0.elapsed().saturating_sub(paused_accum).as_secs(),
                                );
                                for tev in dual.push_remote(&gap, 0.0) {
                                    emit_meeting_event(
                                        tev.track,
                                        tev.event,
                                        sec,
                                        &mut remote_utt_start,
                                        &mut recent_remote_text,
                                        reply,
                                    );
                                }
                                for tev in dual.push_local(gap, 0.0) {
                                    emit_meeting_event(
                                        tev.track,
                                        tev.event,
                                        sec,
                                        &mut local_utt_start,
                                        &mut String::new(),
                                        reply,
                                    );
                                }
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
                    if paused || remote_muted {
                        continue;
                    }
                    peak_remote = peak_remote.max(chunk.rms);
                    if chunk.rms > 0.012 {
                        last_remote_speech_at = Some(Instant::now());
                    }
                    if wav_writer.is_some() {
                        mix_remote_buf.extend_from_slice(&chunk.samples_16k);
                    }
                    let sec = cur_secs();
                    for tev in dual.push_remote(&chunk.samples_16k, chunk.rms) {
                        emit_meeting_event(
                            tev.track,
                            tev.event,
                            sec,
                            &mut remote_utt_start,
                            &mut recent_remote_text,
                            reply,
                        );
                    }
                }
            }

            // 再读本地麦克风
            if let Some((_, ref rx)) = local_stream {
                while let Ok(chunk) = rx.try_recv() {
                    got_any = true;
                    if paused || local_muted {
                        continue;
                    }
                    let sec = cur_secs();
                    let (tevs, suppressed) =
                        dual.push_local_checked(chunk.samples_16k.clone(), chunk.rms);
                    if !suppressed {
                        peak_local = peak_local.max(chunk.rms);
                        local_utt_peak_rms = local_utt_peak_rms.max(chunk.rms);
                    }
                    if wav_writer.is_some() {
                        if suppressed {
                            mix_local_buf
                                .resize(mix_local_buf.len() + chunk.samples_16k.len(), 0.0);
                        } else {
                            mix_local_buf.extend_from_slice(&chunk.samples_16k);
                        }
                    }
                    let remote_just_active = last_remote_speech_at
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(3_500));
                    let leak = dual.suspect_speaker_leak();
                    for tev in tevs {
                        match &tev.event {
                            Event::Partial { .. } if suppressed || dual.is_local_suppressed() => {
                                // 外放回声抑制期间不向 UI 刷本地未定稿卡片，彻底消除两边同时乱闪
                                continue;
                            }
                            Event::Commit(ws) => {
                                let text = join_words(ws);
                                let peak = local_utt_peak_rms;
                                local_utt_peak_rms = 0.0;
                                if should_drop_local_echo_commit(
                                    &text,
                                    lang,
                                    &recent_remote_text,
                                    remote_just_active,
                                    leak,
                                    peak,
                                ) {
                                    local_utt_start = None;
                                    continue;
                                }
                            }
                            _ => {}
                        }
                        emit_meeting_event(
                            tev.track,
                            tev.event,
                            sec,
                            &mut local_utt_start,
                            &mut String::new(),
                            reply,
                        );
                    }
                }
            }

            // 若开启了可选录音保存，流式混音落盘（不占内存）
            if let Some(writer) = wav_writer.as_mut() {
                flush_mixed_wav(
                    writer,
                    &mut mix_local_buf,
                    &mut mix_remote_buf,
                    local_stream.is_some() && !local_muted,
                    remote_stream.is_some() && !remote_muted,
                    false,
                );
            }

            if !leak_sent && dual.suspect_speaker_leak() {
                leak_sent = true;
                let _ = reply.unbounded_send(MeetingEvent::SpeakerLeakWarning);
            }

            if last_level_at.elapsed() >= Duration::from_millis(45) {
                last_level_at = Instant::now();
                let l = if paused || local_muted { 0.0 } else { peak_local };
                let r = if paused || remote_muted { 0.0 } else { peak_remote };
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
        let remote_just_active =
            last_remote_speech_at.is_some_and(|t| t.elapsed() < Duration::from_millis(3_500));
        let leak = dual.suspect_speaker_leak();
        for tev in dual.finish() {
            match tev.track {
                MeetingTrack::RemoteLoopback => emit_meeting_event(
                    tev.track,
                    tev.event,
                    final_secs,
                    &mut remote_utt_start,
                    &mut recent_remote_text,
                    reply,
                ),
                MeetingTrack::LocalMic => {
                    if let Event::Commit(ref ws) = tev.event {
                        let text = join_words(ws);
                        if should_drop_local_echo_commit(
                            &text,
                            lang,
                            &recent_remote_text,
                            remote_just_active,
                            leak,
                            local_utt_peak_rms,
                        ) {
                            continue;
                        }
                    }
                    emit_meeting_event(
                        tev.track,
                        tev.event,
                        final_secs,
                        &mut local_utt_start,
                        &mut String::new(),
                        reply,
                    );
                }
            }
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

/// 文本级残余外放串音与低信噪比英文幻觉兜底过滤（纯函数，可直接单测）。
fn should_drop_local_echo_commit(
    local_text: &str,
    lang: AsrLanguage,
    recent_remote: &str,
    remote_recently_active: bool,
    leak_suspected: bool,
    local_peak_rms: f32,
) -> bool {
    let trimmed = local_text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if !remote_recently_active {
        return false;
    }
    // 1. 若本地文本与近期远端文本二元组高度重合，直接判定为漏网回声去重
    if !recent_remote.is_empty() && bigram_containment(trimmed, recent_remote) >= 0.42 {
        return true;
    }
    // 2. 确认存在外放串音且本地峰值能量未达近场双讲水平时，过滤中文模型在混响噪声上产生的纯英文胡言乱语
    if leak_suspected && local_peak_rms < 0.050 {
        let is_zh = matches!(lang, AsrLanguage::ZhHans | AsrLanguage::ZhHant);
        let has_cjk = trimmed
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
        let remote_has_cjk = recent_remote
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
        if is_zh && !has_cjk && remote_has_cjk {
            return true;
        }
        // 极短残响碎词（如「嗯。」「啊。」）在外放串音期一并丢弃
        let clean_chars = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
        if clean_chars <= 3 && local_peak_rms < 0.032 {
            return true;
        }
    }
    false
}

fn bigram_containment(needle: &str, haystack: &str) -> f32 {
    let nc: Vec<char> = needle
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if nc.len() < 2 {
        return 0.0;
    }
    let hc: Vec<char> = haystack
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if hc.len() < 2 {
        return 0.0;
    }
    let mut hits = 0usize;
    let total = nc.len() - 1;
    for pair in nc.windows(2) {
        if hc.windows(2).any(|w| w == pair) {
            hits += 1;
        }
    }
    hits as f32 / total as f32
}

fn push_recent_remote(buf: &mut String, piece: &str) {
    if piece.trim().is_empty() {
        return;
    }
    if !buf.is_empty() {
        buf.push(' ');
    }
    buf.push_str(piece.trim());
    // 只保留最近 ~240 个字符用于回声比对
    let chars = buf.chars().count();
    if chars > 240 {
        let drop_n = chars - 240;
        if let Some((byte_idx, _)) = buf.char_indices().nth(drop_n) {
            buf.drain(..byte_idx);
        }
    }
}

fn emit_meeting_event(
    track: MeetingTrack,
    ev: Event,
    now_secs: u64,
    utt_start: &mut Option<u64>,
    recent_remote: &mut String,
    reply: &async_mpsc::UnboundedSender<MeetingEvent>,
) {
    match ev {
        Event::Commit(words) => {
            let text = join_words(&words);
            let start = utt_start.take().unwrap_or(now_secs);
            if !text.is_empty() {
                if track == MeetingTrack::RemoteLoopback {
                    push_recent_remote(recent_remote, &text);
                }
                let _ = reply.unbounded_send(MeetingEvent::Commit {
                    track,
                    text,
                    start_secs: start,
                });
            }
        }
        Event::Partial { open, tail } => {
            let open_s = join_words(&open);
            let tail_s = join_words(&tail);
            if open_s.trim().is_empty() && tail_s.trim().is_empty() {
                *utt_start = None;
                return;
            }
            let start = *utt_start.get_or_insert(now_secs);
            if track == MeetingTrack::RemoteLoopback {
                push_recent_remote(recent_remote, &open_s);
            }
            let _ = reply.unbounded_send(MeetingEvent::Partial {
                track,
                open: open_s,
                tail: tail_s,
                offset_secs: start,
            });
        }
        Event::Replace(_) | Event::Eou { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_commit_guard_drops_speaker_hallucinations_and_duplicates() {
        let remote = "然后就是平台开分直接给我看沉默了豆瓣61成为复联系列评分最低";
        // 漏网重复回声被丢弃
        assert!(should_drop_local_echo_commit(
            "平台开分直接给我看沉默了",
            AsrLanguage::ZhHans,
            remote,
            true,
            true,
            0.03
        ));
        // 外放中文混响导致的纯英文胡言乱语幻觉被丢弃
        assert!(should_drop_local_echo_commit(
            "Paul Crunch, Deborg's Captain Creators.",
            AsrLanguage::ZhHans,
            remote,
            true,
            true,
            0.025
        ));
        // 用户真正近距离说中文双讲不会被误丢
        assert!(!should_drop_local_echo_commit(
            "这个评分确实比预期低很多",
            AsrLanguage::ZhHans,
            remote,
            true,
            true,
            0.08
        ));
    }
}
