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
use tinyasr::{Checkpoint, DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Event, Models, Options, Session, Transcription, Word};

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

fn is_cjk_or_cjk_punct(c: char) -> bool {
    matches!(
        c,
        '\u{3000}'..='\u{303F}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

/// 拼接 `tinyasr::Word` 序列为自然可读字符串（正确遵循 `word.join`：中文单字/标点间不插空格，英文单词间补空格）。
pub fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        let prev_cjk = out.chars().next_back().is_some_and(is_cjk_or_cjk_punct);
        let next_cjk = w.text.chars().next().is_some_and(is_cjk_or_cjk_punct);
        if !out.is_empty()
            && !w.join
            && !(prev_cjk && next_cjk)
            && !out.ends_with('\n')
            && !w.text.starts_with('\n')
        {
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

    /// 创建离线全上下文转录器（滑动窗口恒定 ~2–3 MiB 音频内存）；给了 `from` 就从那里接着转。
    pub fn start_transcription(
        &self,
        lang: &str,
        beam: usize,
        from: Option<&Checkpoint>,
    ) -> anyhow::Result<Transcription<'_>> {
        let beam = if beam == 0 { DEFAULT_BEAM } else { beam };
        match from {
            Some(at) => Transcription::resume(&self.models, lang, beam, at),
            None => Transcription::new(&self.models, lang, beam),
        }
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

/// 20 ms 帧长（16 kHz 下 320 样本），用于包络互相关回声估计。
const ECHO_FRAME_SAMPLES: usize = 320;
/// 保留最近 48 帧（~960 ms）双轨包络历史，完整覆盖 Windows 播放管线与声学回响延迟（0–320 ms）。
const ECHO_RING_LEN: usize = 48;
/// 包络互相关滑动窗口（16 帧 = 320 ms）。
const ECHO_CORR_WIN: usize = 16;
/// 最大滞后搜索帧数（15 帧 = 300 ms）。
const ECHO_MAX_LAG: usize = 15;

/// 基于包络延迟互相关 + 自适应耦合增益 + 平滑保持（Hangover）的端侧回声抑制器：
/// - **戴耳机场景**：远端播放时麦克风保持安静（或用户说话与远端包络零相关），自动判定耳机模式，绝不误切用户说话；
/// - **外放场景（如笔记本公放 YouTube / 线上会议）**：在 0–300 ms 延迟窗口内实时计算 `local`/`remote` 包络皮尔逊相关系数与声学耦合比，
///   确认串音后带 500 ms 平滑保持连续静音抑制（杜绝 10 ms 交替切碎造成 `tinyasr` 英文胡言乱语幻觉），同时节省本地轨 50% CPU；
/// - **双讲保护（Double-Talk）**：用户近距离主动开口且显著高于预测回声底噪时立刻放行。
#[derive(Clone, Debug)]
pub struct EchoGate {
    remote_ring: [f32; ECHO_RING_LEN],
    local_ring: [f32; ECHO_RING_LEN],
    remote_pos: usize,
    local_pos: usize,
    remote_filled: usize,
    local_filled: usize,
    remote_acc_sq: f64,
    remote_acc_n: usize,
    local_acc_sq: f64,
    local_acc_n: usize,
    /// 自适应学习到的外放→麦克风声学耦合增益（`local_rms / remote_rms`）
    echo_gain_ema: f32,
    /// 近期估计出的最佳声学延迟（帧，每帧 20 ms）
    best_lag: usize,
    /// 外放串音置信度（0.0..=1.0）
    leak_confidence: f32,
    /// 远端大声播放但麦克风极静帧数（用于快速确认用户正戴耳机，避免误杀）
    quiet_during_remote: u32,
    /// 远端与本地同时活跃的串音观测计数
    echo_hits: u32,
    /// 平滑保持剩余帧数（每帧 20 ms，25 帧 = 500 ms），防止按块交替通断切碎音频
    hangover_frames: u32,
    /// 远端刚刚发声后的尾响保持帧数（覆盖房间混响）
    remote_active_hold: u32,
    /// 上一次本地块是否处于抑制状态
    suppressing: bool,
}

impl Default for EchoGate {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoGate {
    pub fn new() -> Self {
        Self {
            remote_ring: [0.0; ECHO_RING_LEN],
            local_ring: [0.0; ECHO_RING_LEN],
            remote_pos: 0,
            local_pos: 0,
            remote_filled: 0,
            local_filled: 0,
            remote_acc_sq: 0.0,
            remote_acc_n: 0,
            local_acc_sq: 0.0,
            local_acc_n: 0,
            echo_gain_ema: 0.45,
            best_lag: 2,
            leak_confidence: 0.0,
            quiet_during_remote: 0,
            echo_hits: 0,
            hangover_frames: 0,
            remote_active_hold: 0,
            suppressing: false,
        }
    }

    fn ring_get(ring: &[f32; ECHO_RING_LEN], pos: usize, ago: usize) -> f32 {
        let idx = (pos + ECHO_RING_LEN - 1 - (ago % ECHO_RING_LEN)) % ECHO_RING_LEN;
        ring[idx]
    }

    /// 推入远端 16 kHz PCM 样本（自动切分为 20 ms 包络帧写入历史环，短块先攒着）。
    pub fn observe_remote_samples(&mut self, samples: &[f32]) {
        for &s in samples {
            self.remote_acc_sq += f64::from(s) * f64::from(s);
            self.remote_acc_n += 1;
            if self.remote_acc_n >= ECHO_FRAME_SAMPLES {
                let rms = (self.remote_acc_sq / self.remote_acc_n as f64).sqrt().min(1.0) as f32;
                self.remote_acc_sq = 0.0;
                self.remote_acc_n = 0;
                self.push_remote_frame(rms);
            }
        }
    }

    fn push_remote_frame(&mut self, rms: f32) {
        self.remote_ring[self.remote_pos] = rms;
        self.remote_pos = (self.remote_pos + 1) % ECHO_RING_LEN;
        self.remote_filled = (self.remote_filled + 1).min(ECHO_RING_LEN);
        if rms > 0.010 {
            self.remote_active_hold = 20; // 400 ms 混响尾音窗口
        } else {
            self.remote_active_hold = self.remote_active_hold.saturating_sub(1);
        }
    }

    fn recent_remote_peak(&self, frames: usize) -> f32 {
        let n = frames.min(self.remote_filled);
        let mut peak = 0.0f32;
        for ago in 0..n {
            peak = peak.max(Self::ring_get(&self.remote_ring, self.remote_pos, ago));
        }
        peak
    }

    /// 在 0..=ECHO_MAX_LAG 延迟内寻找 `local` 与 `remote` 包络的最大皮尔逊相关系数与声学耦合增益。
    fn best_envelope_correlation(&self) -> (f32, usize, f32) {
        if self.local_filled < ECHO_CORR_WIN || self.remote_filled < ECHO_CORR_WIN + 2 {
            return (0.0, self.best_lag, self.echo_gain_ema);
        }
        let max_lag = ECHO_MAX_LAG.min(self.remote_filled.saturating_sub(ECHO_CORR_WIN));
        let mut l_mean = 0.0f32;
        for i in 0..ECHO_CORR_WIN {
            l_mean += Self::ring_get(&self.local_ring, self.local_pos, i);
        }
        l_mean /= ECHO_CORR_WIN as f32;
        let mut l_var = 0.0f32;
        for i in 0..ECHO_CORR_WIN {
            let dl = Self::ring_get(&self.local_ring, self.local_pos, i) - l_mean;
            l_var += dl * dl;
        }
        if l_var < 1e-7 {
            return (0.0, self.best_lag, self.echo_gain_ema);
        }

        let mut best_corr = 0.0f32;
        let mut best_lag = self.best_lag;
        let mut best_gain = self.echo_gain_ema;
        for lag in 0..=max_lag {
            let mut r_mean = 0.0f32;
            for i in 0..ECHO_CORR_WIN {
                r_mean += Self::ring_get(&self.remote_ring, self.remote_pos, lag + i);
            }
            r_mean /= ECHO_CORR_WIN as f32;
            let mut r_var = 0.0f32;
            let mut cov = 0.0f32;
            for i in 0..ECHO_CORR_WIN {
                let dl = Self::ring_get(&self.local_ring, self.local_pos, i) - l_mean;
                let dr = Self::ring_get(&self.remote_ring, self.remote_pos, lag + i) - r_mean;
                r_var += dr * dr;
                cov += dl * dr;
            }
            if r_var < 1e-7 || cov <= 0.0 {
                continue;
            }
            let corr = cov / (l_var * r_var).sqrt();
            if corr > best_corr {
                best_corr = corr;
                best_lag = lag;
                let ratio = if r_mean > 0.004 {
                    (l_mean / r_mean).clamp(0.10, 2.5)
                } else {
                    self.echo_gain_ema
                };
                best_gain = ratio;
            }
        }
        (best_corr, best_lag, best_gain)
    }

    fn step_local_frame(&mut self, local_rms: f32) -> bool {
        self.local_ring[self.local_pos] = local_rms;
        self.local_pos = (self.local_pos + 1) % ECHO_RING_LEN;
        self.local_filled = (self.local_filled + 1).min(ECHO_RING_LEN);

        let remote_peak = self.recent_remote_peak(18);
        let remote_active = self.remote_active_hold > 0 || remote_peak > 0.010;
        if !remote_active {
            // 远端已完全静音：平稳释放保持计数器，不切本地正常说话
            self.hangover_frames = self.hangover_frames.saturating_sub(1);
            self.suppressing = false;
            return false;
        }

        // 戴耳机自检：远端大声播放时麦克风依然极静，快速确认耳机隔离
        if remote_peak > 0.025 && local_rms < 0.004 {
            self.quiet_during_remote = self.quiet_during_remote.saturating_add(1);
            if self.quiet_during_remote >= 8 {
                self.leak_confidence *= 0.85;
            }
        }

        let headphones_likely = self.quiet_during_remote >= 8 && self.leak_confidence < 0.25;
        let (corr, lag, obs_gain) = self.best_envelope_correlation();

        if corr >= 0.42 && local_rms > 0.005 {
            self.best_lag = lag;
            self.echo_gain_ema = self.echo_gain_ema * 0.75 + obs_gain * 0.25;
            self.leak_confidence = (self.leak_confidence + 0.22).min(1.0);
            self.quiet_during_remote = self.quiet_during_remote.saturating_sub(2);
        } else if !headphones_likely && remote_peak > 0.020 && local_rms > 0.005 && local_rms <= remote_peak * 1.15 {
            // 首 300 ms 互相关窗尚未填满前，观察到麦克风随远端立即起振 → 预热串音置信度，防止首句漏进英文幻觉
            self.leak_confidence = (self.leak_confidence + 0.08).min(0.60);
            let ratio = (local_rms / remote_peak.max(0.008)).clamp(0.15, 1.5);
            self.echo_gain_ema = self.echo_gain_ema * 0.85 + ratio * 0.15;
        }

        // 延迟对齐后的预期回声能量（覆盖最佳滞后前后若干帧房间混响）
        let mut lagged_remote = 0.0f32;
        let lo = self.best_lag.saturating_sub(2);
        let hi = (self.best_lag + 6).min(self.remote_filled.saturating_sub(1));
        for a in lo..=hi {
            lagged_remote = lagged_remote.max(Self::ring_get(&self.remote_ring, self.remote_pos, a));
        }
        let expected_echo = lagged_remote.max(remote_peak * 0.65) * self.echo_gain_ema.clamp(0.15, 2.2);

        // 双讲保护：用户近距离大声说话远高于预测回声且相关性下降，立即放行
        let is_double_talk = local_rms > (expected_echo * 2.15).max(0.055) && corr < 0.65;

        let should_gate = if is_double_talk {
            self.hangover_frames = 0;
            false
        } else if headphones_likely {
            // 已确认戴耳机：只有极强互相关（例如中途拔掉耳机改外放）才重新开启抑制
            if corr >= 0.62 && local_rms <= (expected_echo * 1.65).max(0.025) {
                self.hangover_frames = 25;
                true
            } else {
                false
            }
        } else if self.leak_confidence >= 0.25 && local_rms <= (expected_echo * 1.85).max(0.028) {
            self.hangover_frames = 25; // 500 ms 平滑保持，绝不按 10 ms 切碎声音
            true
        } else if self.hangover_frames > 0 && local_rms <= (expected_echo * 2.0).max(0.040) {
            self.hangover_frames = self.hangover_frames.saturating_sub(1);
            true
        } else {
            self.hangover_frames = self.hangover_frames.saturating_sub(1);
            false
        };

        if should_gate {
            self.echo_hits = self.echo_hits.saturating_add(1);
        }
        self.suppressing = should_gate;
        should_gate
    }

    /// 过滤本地麦克风 16 kHz 块：若判定为外放串音则连续平滑静音抑制，返回是否被抑制。
    pub fn filter_local_chunk(&mut self, local_rms: f32, local_samples: &mut [f32]) -> bool {
        let mut gated_any = false;
        let mut stepped = false;
        for &s in local_samples.iter() {
            self.local_acc_sq += f64::from(s) * f64::from(s);
            self.local_acc_n += 1;
            if self.local_acc_n >= ECHO_FRAME_SAMPLES {
                let rms = (self.local_acc_sq / self.local_acc_n as f64).sqrt().min(1.0) as f32;
                self.local_acc_sq = 0.0;
                self.local_acc_n = 0;
                gated_any |= self.step_local_frame(rms);
                stepped = true;
            }
        }
        if !stepped {
            // 小于 20 ms 的碎块直接沿用当前抑制/保持状态，必要时用块 RMS 步进
            if self.local_filled == 0 || local_rms > 0.005 {
                gated_any = self.suppressing || self.hangover_frames > 0;
            }
        }
        if gated_any || self.suppressing {
            local_samples.fill(0.0);
            true
        } else {
            false
        }
    }

    /// 当前本地轨是否正处于回声抑制状态（用于抑制界面上多余的本地实时卡片闪烁）。
    pub fn is_suppressing(&self) -> bool {
        self.suppressing || self.hangover_frames > 0
    }

    /// 是否多次检测到疑似外放串音（可用于界面温和提示「建议佩戴耳机」）。
    pub fn suspect_speaker_leak(&self) -> bool {
        self.echo_hits >= 15 || self.leak_confidence >= 0.55
    }
}

/// 会议双轨流式引擎：本地麦与远端会议回环各自维护独立 `Session`，共享同一份 `LoadedAsrModels`。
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
        // 双轨并发时句中增量刷新采用 `low_cpu=true`（贪心快速刷新，RTF 0.67 → 0.39，避免双轨抢核触发永久 `skip_stream`）；
        // 句末定稿（`end_sentence` / `finish`）仍自动跑完整 `beam = 4` + 上下文热词，识别准确率不降反升。
        let mut local = loaded.start_session(lang, DEFAULT_BEAM, true)?;
        let mut remote = loaded.start_session(lang, DEFAULT_BEAM, true)?;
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

    pub fn push_remote(&mut self, pcm_16k: &[f32]) -> Vec<TrackTranscriptEvent> {
        // 进程回环每块只有 10 ms，由回声门自己攒满 20 ms 再记一帧，与本地轨同速
        self.echo_gate.observe_remote_samples(pcm_16k);
        self.remote
            .push(pcm_16k)
            .into_iter()
            .map(|event| TrackTranscriptEvent {
                track: MeetingTrack::RemoteLoopback,
                event,
            })
            .collect()
    }

    /// 推送本地麦克风块，返回 `(事件列表, 本块是否被回声门控抑制)`。
    pub fn push_local_checked(
        &mut self,
        mut pcm_16k: Vec<f32>,
        rms: f32,
    ) -> (Vec<TrackTranscriptEvent>, bool) {
        let suppressed = self.echo_gate.filter_local_chunk(rms, &mut pcm_16k);
        let events = self
            .local
            .push(&pcm_16k)
            .into_iter()
            .map(|event| TrackTranscriptEvent {
                track: MeetingTrack::LocalMic,
                event,
            })
            .collect();
        (events, suppressed)
    }

    pub fn push_local(&mut self, pcm_16k: Vec<f32>, rms: f32) -> Vec<TrackTranscriptEvent> {
        self.push_local_checked(pcm_16k, rms).0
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

    pub fn is_local_suppressed(&self) -> bool {
        self.echo_gate.is_suppressing()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_gate_suppresses_delayed_speaker_bleed_and_preserves_headphones() {
        // 1. 外放串音场景：local 是 remote 延迟 3 帧（60ms）× 0.6 倍的回声
        let mut speaker_gate = EchoGate::new();
        let mut gated_frames = 0usize;
        let pattern = [0.02f32, 0.08, 0.14, 0.04, 0.11, 0.16, 0.03, 0.09, 0.13, 0.05];
        let mut hist = [0.0f32; 40];
        for step in 0..40 {
            let r = pattern[step % pattern.len()];
            hist[step] = r;
            let remote_pcm = vec![r; ECHO_FRAME_SAMPLES];
            speaker_gate.observe_remote_samples(&remote_pcm);
            let l = if step >= 3 { hist[step - 3] * 0.60 } else { 0.002 };
            let mut local_pcm = vec![l; ECHO_FRAME_SAMPLES];
            if speaker_gate.filter_local_chunk(l, &mut local_pcm) && step >= 16 {
                gated_frames += 1;
            }
        }
        assert!(speaker_gate.suspect_speaker_leak(), "should detect correlated speaker bleed");
        assert!(gated_frames >= 18, "should continuously suppress speaker bleed, got {gated_frames}/24");

        // 2. 戴耳机场景：远端大声播放时麦克风保持安静，随后用户开口应完整放行
        let mut hp_gate = EchoGate::new();
        for step in 0..16 {
            let r = pattern[step % pattern.len()];
            hp_gate.observe_remote_samples(&vec![r; ECHO_FRAME_SAMPLES]);
            let mut silent_mic = vec![0.001f32; ECHO_FRAME_SAMPLES];
            hp_gate.filter_local_chunk(0.001, &mut silent_mic);
        }
        let mut user_speech = vec![0.035f32; ECHO_FRAME_SAMPLES];
        let suppressed = hp_gate.filter_local_chunk(0.035, &mut user_speech);
        assert!(!suppressed, "headphones user speaking must never be muted");
        assert!(user_speech[0] > 0.03);
    }
}
