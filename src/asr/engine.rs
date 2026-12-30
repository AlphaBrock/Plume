//! `tinyasr` 推理封装层（阶段 0 原型 + 后续阶段 1/2 复用的核心服务接口）：
//! - 惰性流式加载 `.tzf` + `silero_vad.onnx`（与可选 `tinypar.tpar`），支持随时卸载归还内存；
//! - 自适应线程数与低配 CPU（无 AVX2）降档，避免与 GPUI 120–180 Hz 主线程争抢算力；
//! - 从当前 Markdown 文档提取标题、大纲与邻近段落，喂给 `tinyasr` 的 BPE 上下文热词图；
//! - 双轨会议会话原型：本机麦克风（`LocalMic`）与远端会议回环（`RemoteLoopback`）共享同一个只读 `Arc<tinyasr::Models>`，
//!   零模型权重重复占用，内置轻量外放回声门控。

#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context as _, anyhow};
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Event, Models, Options, Session, Transcription, Word};

/// 建议推理线程数：最多占逻辑核心的一半且封顶 4 线程，把主核心留给 GPUI 高刷渲染。
pub fn recommended_threads() -> usize {
    let cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    (cores / 2).clamp(1, 4)
}

/// 缺少 AVX2 的老旧 x86_64 CPU 自动启用 `low_cpu`（减少二遍重解码频率）。
pub fn should_use_low_cpu() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        !std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// 从当前文档提取的上下文热词源（按优先级加权，直接喂给 `Session::set_context`）。
#[derive(Clone, Debug, Default)]
pub struct DocContext {
    /// 文档名 / 一级标题（权重 2.0）
    pub title: String,
    /// 大纲标题 / frontmatter 标签 / 人工已修正词（权重 1.4）
    pub headings_and_terms: String,
    /// 光标附近段落正文（权重 1.0）
    pub nearby_text: String,
}

impl DocContext {
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty()
            && self.headings_and_terms.trim().is_empty()
            && self.nearby_text.trim().is_empty()
    }

    pub fn apply_to_session(&self, session: &mut Session<'_>) {
        if self.is_empty() {
            session.set_context(&[], 0.0);
            return;
        }
        let sources = [
            (self.title.as_str(), 2.0f32),
            (self.headings_and_terms.as_str(), 1.4f32),
            (self.nearby_text.as_str(), 1.0f32),
        ];
        session.set_context(&sources, DEFAULT_CONTEXT_SCORE);
    }

    pub fn apply_to_transcription(&self, trans: &mut Transcription<'_>) {
        if self.is_empty() {
            trans.set_context(&[], 0.0);
            return;
        }
        let sources = [
            (self.title.as_str(), 2.0f32),
            (self.headings_and_terms.as_str(), 1.4f32),
            (self.nearby_text.as_str(), 1.0f32),
        ];
        trans.set_context(&sources, DEFAULT_CONTEXT_SCORE);
    }
}

/// 拼接 `tinyasr::Word` 序列为自然可读字符串（正确遵循 `word.join`：中文单字/高棉语音节不插空格，英文单词间补空格）。
pub fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.join && !out.ends_with('\n') && !w.text.starts_with('\n') {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

/// 已加载的只读 `tinyasr` 模型集合（可由单个听写会话或双轨会议会话并发共享）。
pub struct LoadedAsrModels {
    models: Arc<Models>,
    threads: usize,
}

impl LoadedAsrModels {
    /// 流式从磁盘加载 `.tzf` + `silero_vad.onnx`（与可选 `tinypar.tpar`），避免整份原始文件常驻内存。
    pub fn load_from_files(
        asr_path: &Path,
        vad_path: &Path,
        para_path: Option<&Path>,
        threads: Option<usize>,
    ) -> anyhow::Result<Self> {
        let mut models = Models::load_file(asr_path, vad_path)
            .map_err(|e| anyhow!("tinyasr load_file failed: {e}"))
            .with_context(|| format!("asr={}, vad={}", asr_path.display(), vad_path.display()))?;
        if let Some(para) = para_path {
            models
                .set_para_file(Some(para))
                .map_err(|e| anyhow!("tinyasr set_para_file failed: {e}"))?;
        }
        let n_threads = threads.unwrap_or_else(recommended_threads);
        models.set_threads(n_threads);
        Ok(Self {
            models: Arc::new(models),
            threads: n_threads,
        })
    }

    pub fn models(&self) -> &Arc<Models> {
        &self.models
    }

    pub fn langs(&self) -> Vec<&str> {
        self.models.langs()
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    /// 创建实时流式听写会话（带单调时钟以自适应二遍重解码间隔）。
    pub fn start_session(&self, lang: &str, beam: usize, low_cpu: bool) -> anyhow::Result<Session<'_>> {
        let t0 = Instant::now();
        let opt = Options {
            clock: Some(Box::new(move || t0.elapsed().as_secs_f64())),
            beam: if beam == 0 { DEFAULT_BEAM } else { beam },
            low_cpu,
            ..Options::default()
        };
        Session::new(&self.models, lang, opt).map_err(|e| anyhow!("Session::new failed: {e}"))
    }

    /// 创建离线全上下文转录器（滑动窗口恒定 ~2–3 MiB 音频内存）。
    pub fn start_transcription(&self, lang: &str, beam: usize) -> anyhow::Result<Transcription<'_>> {
        Transcription::new(&self.models, lang, if beam == 0 { DEFAULT_BEAM } else { beam })
            .map_err(|e| anyhow!("Transcription::new failed: {e}"))
    }
}

/// 会议双轨来源标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeetingTrack {
    /// 本机麦克风（默认显示为「我」）
    LocalMic,
    /// 远端会议回环音频（默认显示为「参会者」）
    RemoteLoopback,
}

/// 会议双轨统一输出事件（带轨道角色与时间戳）。
#[derive(Clone, Debug)]
pub struct TrackTranscriptEvent {
    pub track: MeetingTrack,
    pub event: Event,
}

/// 轻量级外放回声门控：当远端回环轨持续活跃（能量明显）且近端麦克风能量显著低于远端时，
/// 判定为扬声器串音并衰减近端输入，降低不戴耳机开会时的双轨重复转写概率。
#[derive(Clone, Debug)]
pub struct EchoGate {
    remote_rms_ema: f32,
    echo_hits: u32,
}

impl Default for EchoGate {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoGate {
    pub fn new() -> Self {
        Self {
            remote_rms_ema: 0.0,
            echo_hits: 0,
        }
    }

    /// 更新远端回环轨当前块的 RMS 电平。
    pub fn observe_remote_rms(&mut self, rms: f32) {
        // 快攻慢放包络，覆盖 20–250 ms 声学传播与蓝牙缓冲延迟
        let alpha = if rms > self.remote_rms_ema { 0.65 } else { 0.15 };
        self.remote_rms_ema = self.remote_rms_ema * (1.0 - alpha) + rms * alpha;
    }

    /// 判断当前近端麦克风块是否大概率为远端扬声器串音；若是则静默抑制并计数。
    pub fn filter_local_chunk(&mut self, local_rms: f32, local_samples: &mut [f32]) -> bool {
        // 仅当远端正在大声说话且近端能量远弱于远端（典型外放串音特征）时门控
        if self.remote_rms_ema > 0.035 && local_rms > 0.005 && local_rms < self.remote_rms_ema * 0.45 {
            local_samples.fill(0.0);
            self.echo_hits = self.echo_hits.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// 是否多次检测到疑似外放串音（可用于界面温和提示「建议佩戴耳机」）。
    pub fn suspect_speaker_leak(&self) -> bool {
        self.echo_hits >= 15
    }
}

/// 会议双轨流式引擎原型：本地麦与远端会议回环各自维护独立 `Session`，共享同一份 `LoadedAsrModels`。
pub struct DualTrackMeeting<'m> {
    local: Session<'m>,
    remote: Session<'m>,
    echo_gate: EchoGate,
}

impl<'m> DualTrackMeeting<'m> {
    pub fn new(
        loaded: &'m LoadedAsrModels,
        lang: &str,
        context: Option<&DocContext>,
    ) -> anyhow::Result<Self> {
        let low_cpu = should_use_low_cpu();
        let mut local = loaded.start_session(lang, DEFAULT_BEAM, low_cpu)?;
        let mut remote = loaded.start_session(lang, DEFAULT_BEAM, low_cpu)?;
        if let Some(ctx) = context {
            ctx.apply_to_session(&mut local);
            ctx.apply_to_session(&mut remote);
        }
        Ok(Self {
            local,
            remote,
            echo_gate: EchoGate::new(),
        })
    }

    /// 动态热更新双轨上下文热词（例如用户在左侧纪要写下新专有名词，或在右侧手工修正错别字后回灌）。
    pub fn update_context(&mut self, ctx: &DocContext) {
        ctx.apply_to_session(&mut self.local);
        ctx.apply_to_session(&mut self.remote);
    }

    pub fn push_remote(&mut self, pcm_16k: &[f32], rms: f32) -> Vec<TrackTranscriptEvent> {
        self.echo_gate.observe_remote_rms(rms);
        self.remote
            .push(pcm_16k)
            .into_iter()
            .map(|event| TrackTranscriptEvent {
                track: MeetingTrack::RemoteLoopback,
                event,
            })
            .collect()
    }

    pub fn push_local(&mut self, mut pcm_16k: Vec<f32>, rms: f32) -> Vec<TrackTranscriptEvent> {
        self.echo_gate.filter_local_chunk(rms, &mut pcm_16k);
        self.local
            .push(&pcm_16k)
            .into_iter()
            .map(|event| TrackTranscriptEvent {
                track: MeetingTrack::LocalMic,
                event,
            })
            .collect()
    }

    pub fn finish(&mut self) -> Vec<TrackTranscriptEvent> {
        let mut out: Vec<TrackTranscriptEvent> = self
            .local
            .finish()
            .into_iter()
            .map(|event| TrackTranscriptEvent {
                track: MeetingTrack::LocalMic,
                event,
            })
            .collect();
        out.extend(self.remote.finish().into_iter().map(|event| TrackTranscriptEvent {
            track: MeetingTrack::RemoteLoopback,
            event,
        }));
        out
    }

    pub fn suspect_speaker_leak(&self) -> bool {
        self.echo_gate.suspect_speaker_leak()
    }
}
