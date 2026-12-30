//! 编辑器内实时语音听写后台服务：
//! - 懒启动：未发起听写时不启动任何后台线程、不加载任何模型权重；
//! - 独立低优先级推理线程（`THREAD_PRIORITY_BELOW_NORMAL`），不抢占 GPUI 120–180 Hz 主线程；
//! - 停止听写后缓存模型 120 秒以便连续口述，超时或窗口失焦/最小化时立即卸载归还 ~73 MB 内存；
//! - 通过 `futures::channel::mpsc` 向 UI 线程异步推送加载、监听、音量电平、`Partial`/`Commit` 与错误事件。

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures::channel::mpsc as async_mpsc;
use tinyasr::{DEFAULT_BEAM, Event};

use crate::asr::engine::{DocContext, LoadedAsrModels, join_words, should_use_low_cpu};
use crate::asr::models::{AsrLanguage, AsrModelId, resolved_paths_for};

/// 停止听写后模型在内存中热保留的最长时间（超时自动卸载释放 ~73 MB 权重）。
pub const IDLE_UNLOAD_AFTER: Duration = Duration::from_secs(120);

/// 实时听写服务向 UI 推送的事件。
#[derive(Clone, Debug)]
pub enum DictationEvent {
    LoadingModel(AsrLanguage),
    Listening {
        lang: AsrLanguage,
    },
    /// 节流后的实时麦克风 RMS 电平（0.0..=1.0，约 16 Hz）
    Level(f32),
    /// 未定稿识别结果：`open` 为二遍纠错文本，`tail` 为最新流式尾部
    Partial {
        open: String,
        tail: String,
    },
    /// 最终定稿的一段文字（写入文档并记入撤销）
    Commit(String),
    Paused(bool),
    Stopped,
    /// 模型已因闲置或显式卸载释放，便于 UI / 测试观测
    Unloaded,
    Error(DictationError),
}

/// 结构化听写错误（便于 UI 提供针对性动作，如引导下载模型或打开系统麦克风权限页）。
#[derive(Clone, Debug)]
pub enum DictationError {
    ModelMissing(AsrLanguage),
    PermissionDenied,
    NoMicrophone,
    Other(String),
}

enum WorkerCmd {
    Start {
        lang: AsrLanguage,
        device_id: Option<String>,
        context: Option<DocContext>,
        reply: async_mpsc::UnboundedSender<DictationEvent>,
    },
    SetPaused(bool),
    Stop,
    UnloadIfIdle,
    Shutdown,
}

/// 持有后台语音识别工作线程句柄的轻量控制器（挂在 `MarkdownWorkspace` 上）。
#[derive(Default)]
pub struct DictationService {
    cmd_tx: Option<std_mpsc::Sender<WorkerCmd>>,
    worker: Option<JoinHandle<()>>,
}

impl DictationService {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_worker(&mut self) -> &std_mpsc::Sender<WorkerCmd> {
        let alive = self
            .worker
            .as_ref()
            .is_some_and(|h| !h.is_finished());
        if !alive {
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
            let (tx, rx) = std_mpsc::channel();
            let handle = std::thread::Builder::new()
                .name("plume-asr-worker".into())
                .spawn(move || worker_main(rx))
                .expect("failed to spawn plume-asr-worker");
            self.cmd_tx = Some(tx);
            self.worker = Some(handle);
        }
        self.cmd_tx.as_ref().expect("worker tx initialized")
    }

    /// 启动一次实时语音听写，返回供 UI 异步消费的事件流。
    pub fn start(
        &mut self,
        lang: AsrLanguage,
        device_id: Option<String>,
        context: Option<DocContext>,
    ) -> async_mpsc::UnboundedReceiver<DictationEvent> {
        let (ev_tx, ev_rx) = async_mpsc::unbounded();
        let tx = self.ensure_worker();
        let _ = tx.send(WorkerCmd::Start {
            lang,
            device_id,
            context,
            reply: ev_tx,
        });
        ev_rx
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

    /// 若当前未处于听写中，立即释放后台驻留的 `tinyasr` 权重并通知堆回收。
    pub fn unload_if_idle(&self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::UnloadIfIdle);
        }
    }
}

impl Drop for DictationService {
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
        let wait_timeout = if cache.is_some() {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(3600)
        };
        let cmd = match cmd_rx.recv_timeout(wait_timeout) {
            Ok(c) => c,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                if cache
                    .as_ref()
                    .is_some_and(|c| c.last_used.elapsed() >= IDLE_UNLOAD_AFTER)
                {
                    unload_cached_model(&mut cache);
                }
                continue;
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            WorkerCmd::Shutdown => {
                unload_cached_model(&mut cache);
                break;
            }
            WorkerCmd::UnloadIfIdle => {
                unload_cached_model(&mut cache);
            }
            WorkerCmd::Stop | WorkerCmd::SetPaused(_) => {}
            WorkerCmd::Start {
                lang,
                device_id,
                context,
                reply,
            } => {
                run_dictation_session(&mut cache, lang, device_id, context, &reply, &cmd_rx);
                if let Some(c) = cache.as_mut() {
                    c.last_used = Instant::now();
                }
            }
        }
    }
}

fn unload_cached_model(cache: &mut Option<CachedModel>) {
    if cache.take().is_some() {
        #[cfg(windows)]
        {
            crate::platform::compact_process_heap();
            crate::platform::trim_process_working_set();
        }
    }
}

#[cfg(windows)]
fn classify_capture_error(err: &anyhow::Error) -> DictationError {
    let msg = format!("{err:#}");
    let lower = msg.to_ascii_lowercase();
    if lower.contains("0x80070005") || lower.contains("access is denied") || lower.contains("e_accessdenied") {
        DictationError::PermissionDenied
    } else if lower.contains("0x80070490") || lower.contains("element not found") || lower.contains("no device") {
        DictationError::NoMicrophone
    } else {
        DictationError::Other(msg)
    }
}

fn run_dictation_session(
    cache: &mut Option<CachedModel>,
    lang: AsrLanguage,
    device_id: Option<String>,
    context: Option<DocContext>,
    reply: &async_mpsc::UnboundedSender<DictationEvent>,
    cmd_rx: &std_mpsc::Receiver<WorkerCmd>,
) {
    let Some((asr_path, vad_path)) = resolved_paths_for(lang) else {
        let _ = reply.unbounded_send(DictationEvent::Error(DictationError::ModelMissing(lang)));
        return;
    };

    let need_load = cache
        .as_ref()
        .is_none_or(|c| c.model_id != lang.model_id() || c.asr_path != asr_path);
    if need_load {
        let _ = reply.unbounded_send(DictationEvent::LoadingModel(lang));
        // 先释放旧语种模型避免同时占两份内存
        unload_cached_model(cache);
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
                let _ = reply.unbounded_send(DictationEvent::Error(DictationError::Other(
                    err.to_string(),
                )));
                return;
            }
        }
    }

    let Some(cached) = cache.as_ref() else {
        return;
    };

    // 阶段 0 实测结论：AVX2+ 设备保持 `low_cpu=false` 可维持完整 beam=4 质量与 1.8x+ 实时吞吐
    let mut session = match cached
        .loaded
        .start_session(lang.tinyasr_code(), DEFAULT_BEAM, should_use_low_cpu())
    {
        Ok(s) => s,
        Err(err) => {
            let _ = reply.unbounded_send(DictationEvent::Error(DictationError::Other(
                err.to_string(),
            )));
            return;
        }
    };
    if let Some(ctx) = context.as_ref() {
        ctx.apply_to_session(&mut session);
    }

    #[cfg(windows)]
    let (stream, audio_rx) = {
        use crate::platform::audio::{AudioCaptureStream, AudioRole, CaptureSource};
        match AudioCaptureStream::start(CaptureSource::Microphone {
            device_id,
            role: AudioRole::Console,
        }) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = reply.unbounded_send(DictationEvent::Error(classify_capture_error(&err)));
                return;
            }
        }
    };

    #[cfg(not(windows))]
    {
        let _ = (device_id, session);
        let _ = reply.unbounded_send(DictationEvent::Error(DictationError::Other(
            "Audio capture is not yet implemented on this OS".into(),
        )));
        return;
    }

    #[cfg(windows)]
    {
        let _ = reply.unbounded_send(DictationEvent::Listening { lang });

        let mut paused = false;
        let mut last_level_at = Instant::now();
        let mut peak_rms = 0.0f32;
        let mut should_unload_after = false;

        'capture: loop {
            // 先非阻塞排空控制指令
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    WorkerCmd::Stop | WorkerCmd::Shutdown => break 'capture,
                    WorkerCmd::UnloadIfIdle => {
                        // 正在录音中不中断会话；等本次听写结束后再卸载
                        should_unload_after = true;
                    }
                    WorkerCmd::SetPaused(p) => {
                        paused = p;
                        let _ = reply.unbounded_send(DictationEvent::Paused(p));
                    }
                    WorkerCmd::Start { .. } => {
                        // 收到新会话启动时先结束本次
                        break 'capture;
                    }
                }
            }

            if reply.is_closed() {
                break 'capture;
            }

            match audio_rx.recv_timeout(Duration::from_millis(25)) {
                Ok(chunk) => {
                    if paused {
                        peak_rms = 0.0;
                        if last_level_at.elapsed() >= Duration::from_millis(80) {
                            last_level_at = Instant::now();
                            let _ = reply.unbounded_send(DictationEvent::Level(0.0));
                        }
                        continue;
                    }

                    peak_rms = peak_rms.max(chunk.rms);
                    if last_level_at.elapsed() >= Duration::from_millis(60) {
                        last_level_at = Instant::now();
                        let _ = reply.unbounded_send(DictationEvent::Level(peak_rms));
                        peak_rms = 0.0;
                    }

                    for ev in session.push(&chunk.samples_16k) {
                        emit_tinyasr_event(ev, reply);
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => break 'capture,
            }
        }

        stream.stop();

        // 结束前把未定稿尾句刷新固化
        for ev in session.finish() {
            emit_tinyasr_event(ev, reply);
        }
        let _ = reply.unbounded_send(DictationEvent::Stopped);

        if should_unload_after {
            drop(session);
            unload_cached_model(cache);
            let _ = reply.unbounded_send(DictationEvent::Unloaded);
        }
    }
}

fn emit_tinyasr_event(ev: Event, reply: &async_mpsc::UnboundedSender<DictationEvent>) {
    match ev {
        Event::Commit(words) => {
            let text = join_words(&words);
            if !text.is_empty() {
                let _ = reply.unbounded_send(DictationEvent::Commit(text));
            }
        }
        Event::Partial { open, tail } => {
            let open_text = join_words(&open);
            let tail_text = join_words(&tail);
            let _ = reply.unbounded_send(DictationEvent::Partial {
                open: open_text,
                tail: tail_text,
            });
        }
        Event::Replace(_) | Event::Eou { .. } => {}
    }
}
