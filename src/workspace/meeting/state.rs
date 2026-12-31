//! 会议模式纯数据状态机（不依赖 GPUI 即可单测）：
//! - 管理逐字稿条目、实时双轨未定稿流、滚动锁、过滤与检索、原地改错字/热词学习、
//!   说话人单条/批量改名、合并、拆分与窄屏分段切换。

use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::ScrollHandle;

use crate::asr::engine::{DocContext, MeetingTrack};
use crate::asr::meeting_service::RemoteAudioTarget;
use crate::asr::models::AsrLanguage;
use crate::ui::motion::ViewDirection;
use crate::workspace::chrome::audio_meter::AudioLevelMeter;
use crate::workspace::meeting::format::{extract_correction_terms, split_utterance_text};
use crate::workspace::ops::asr_ops::combine_partial_text;

#[cfg(windows)]
use crate::platform::audio::MeetingAppProcess;

fn byte_index_of_char(s: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(idx, _)| idx)
}

/// 类 LLM 单调逐字流式输出与尾部柔光淡入状态机（纯数据，不依赖 GPUI，可单测）。
/// - **严格单调不回退**：语音识别二遍纠错常会修订句首同音字或逗号，`shown_chars` 绝不按 LCP 倒回 0 从头重打，
///   已展示区域原地静默更新，仅对净新增的尾段按自然阅读节奏（~35–110 字/秒自适应）平滑吐出；
/// - 定稿承接未定稿已吐字数（`from_prior_shown`），消除定稿瞬间的闪退重打；
/// - 最近刚吐出的 2–4 字带渐进墨色过渡（`fresh_ttl`），配合尾部强调色光标呈现现代 AI 流式质感。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) struct StreamReveal {
    pub target: String,
    pub shown_chars: usize,
    pub fresh_from_chars: usize,
    pub fresh_ttl: u8,
}

impl StreamReveal {
    /// 已有历史文本：直接完整定稿展示，不重播逐字动画。
    pub fn settled(text: String) -> Self {
        let total = text.chars().count();
        Self {
            target: text,
            shown_chars: total,
            fresh_from_chars: total,
            fresh_ttl: 0,
        }
    }

    /// 承接上一阶段（如未定稿流）已经展示的字符数，只对净新增尾段平滑吐字，绝不从第 0 字重打。
    pub fn from_prior_shown(prior_shown_chars: usize, text: String, instant: bool) -> Self {
        if instant {
            return Self::settled(text);
        }
        let total = text.chars().count();
        let shown = prior_shown_chars.min(total);
        Self {
            target: text,
            shown_chars: shown,
            fresh_from_chars: shown,
            fresh_ttl: if shown < total { 4 } else { 0 },
        }
    }

    /// 更新目标字符串：已展示长度单调不回退（句首/句中纠错原地静默修正），仅新增后缀逐字吐出。
    pub fn set_target(&mut self, next: String, instant: bool) {
        let total = next.chars().count();
        if instant {
            self.target = next;
            self.shown_chars = total;
            self.fresh_from_chars = total;
            self.fresh_ttl = 0;
            return;
        }
        self.target = next;
        self.shown_chars = self.shown_chars.min(total);
        self.fresh_from_chars = self.fresh_from_chars.min(self.shown_chars);
        if self.shown_chars < total && self.fresh_ttl == 0 {
            self.fresh_ttl = 4;
        }
    }

    /// 是否仍有待吐出字符或尾部柔光淡入需要推进。
    pub fn needs_tick(&self) -> bool {
        self.shown_chars < self.target.chars().count() || self.fresh_ttl > 0
    }

    /// 当前是否仍在逐字吐字阶段（尚未追平目标末尾）。
    pub fn is_streaming(&self) -> bool {
        self.shown_chars < self.target.chars().count()
    }

    /// 推进一帧逐字吐字（建议 28ms 节奏）；返回本次是否改变了可见状态。
    pub fn tick(&mut self) -> bool {
        let total = self.target.chars().count();
        if self.shown_chars < total {
            let backlog = total - self.shown_chars;
            let step = if backlog <= 6 {
                1
            } else if backlog <= 14 {
                2
            } else {
                (backlog / 6).max(3)
            };
            let prev = self.shown_chars;
            self.shown_chars = (self.shown_chars + step).min(total);
            self.fresh_from_chars = prev.saturating_sub(2);
            self.fresh_ttl = 4;
            true
        } else if self.fresh_ttl > 0 {
            self.fresh_ttl -= 1;
            if self.fresh_ttl == 0 {
                self.fresh_from_chars = self.shown_chars;
            }
            true
        } else {
            false
        }
    }

    /// 当前已吐出的全部可见文本。
    pub fn visible_text(&self) -> &str {
        let end = byte_index_of_char(&self.target, self.shown_chars);
        &self.target[..end]
    }

    /// 返回 `(已稳定前缀, 正在渐显的尾部字符)`，切片严格对齐 UTF-8 字符边界。
    pub fn visible_slices(&self) -> (&str, &str) {
        let end = byte_index_of_char(&self.target, self.shown_chars);
        let split = byte_index_of_char(&self.target, self.fresh_from_chars.min(self.shown_chars))
            .min(end);
        (&self.target[..split], &self.target[split..end])
    }
}

/// 单条已定稿会议发言。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct TranscriptEntry {
    pub id: u64,
    pub track: MeetingTrack,
    pub speaker: String,
    /// 用户手工改名后锁定，后续自动识别不得覆盖
    pub speaker_locked: bool,
    pub start_secs: u64,
    pub text: String,
    pub reveal: StreamReveal,
    pub starred: bool,
    pub edited: bool,
    /// 本次会话新追加的定稿卡片播放一次轻柔入场动画，历史文档加载的不重播
    pub animate_enter: bool,
}

/// 实时流式未定稿发言预览。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) struct LivePartial {
    pub open: String,
    pub tail: String,
    pub offset_secs: u64,
    pub reveal: StreamReveal,
}

impl LivePartial {
    pub fn is_empty(&self) -> bool {
        self.open.trim().is_empty() && self.tail.trim().is_empty()
    }
}

/// 会议模式录音/识别阶段。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum MeetingPhase {
    #[default]
    Idle,
    NeedsModel(AsrLanguage),
    LoadingModel(AsrLanguage),
    Recording {
        lang: AsrLanguage,
        paused: bool,
        local_ok: bool,
        remote_active: bool,
        remote_label: String,
    },
    Error(String),
}

impl MeetingPhase {
    pub fn is_recording(&self) -> bool {
        matches!(self, Self::LoadingModel(_) | Self::Recording { .. })
    }

    pub fn is_paused(&self) -> bool {
        matches!(self, Self::Recording { paused: true, .. })
    }
}

/// 窄屏（< 960 px）时的顶部视图分段。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum MeetingNarrowTab {
    #[default]
    Notes,
    Transcript,
}

/// 一次活跃的会议模式会话状态（挂在 `MarkdownWorkspace::meeting` 上）。
pub(in crate::workspace) struct MeetingSession {
    pub tab_id: u64,
    pub session_gen: u64,
    pub date_str: String,
    pub started_at: Option<Instant>,
    pub elapsed_secs: u64,
    pub phase: MeetingPhase,
    pub remote_target: RemoteAudioTarget,
    #[cfg(windows)]
    pub detected_apps: Vec<MeetingAppProcess>,
    /// 是否同时保存录音（初始化自 `prefs.meeting_save_audio`，默认 false）
    pub save_audio: bool,
    pub recorded_audio_path: Option<PathBuf>,
    pub local_meter: AudioLevelMeter,
    pub remote_meter: AudioLevelMeter,
    /// 支持在底栏一键静音本机麦克风（如仅转录 YouTube / 线上讲座）或静音远端轨
    pub local_muted: bool,
    pub remote_muted: bool,
    pub speaker_leak_warned: bool,
    pub speaker_leak_dismissed: bool,
    pub entries: Vec<TranscriptEntry>,
    pub next_entry_id: u64,
    pub live_local: Option<LivePartial>,
    pub live_remote: Option<LivePartial>,
    pub live_local_epoch: u64,
    pub live_remote_epoch: u64,
    pub stream_ticker_running: bool,
    pub transcript_scroll: ScrollHandle,
    /// 用户上滑或正在编辑某条发言时锁住自动滚动，底部浮现「回到底部 · N 条新发言」
    pub scroll_locked: bool,
    pub unseen_count: usize,
    pub filter_starred_only: bool,
    pub search_query: String,
    /// 正在原地改错字的条目 ID
    pub editing_entry_id: Option<u64>,
    /// 正在改说话人名字的条目 ID
    pub renaming_entry_id: Option<u64>,
    /// 从人工改错字中提取的新术语（实时回灌双轨热词）
    pub learned_terms: Vec<String>,
    /// 宽屏左右分栏比例（左侧纪要占比 0.35..=0.72，默认 0.55）
    pub split_ratio: f32,
    pub resizing_split: bool,
    pub narrow_tab: MeetingNarrowTab,
    pub narrow_tab_epoch: u64,
    pub narrow_tab_dir: ViewDirection,
    /// 左侧文档版本同步热词的防抖记录
    pub last_notes_sync_rev: u64,
    pub last_notes_sync_at: Instant,
    /// 是否有尚未回写到 `.md` 的逐字稿改动
    pub transcript_dirty: bool,
    /// 正在回放时间戳音频的条目 ID
    pub playing_entry_id: Option<u64>,
    /// 记录最后一次打开的默认说话人标签（本地/远端）
    pub default_local_label: String,
    pub default_remote_label: String,
}

impl MeetingSession {
    pub fn new(
        tab_id: u64,
        date_str: String,
        save_audio: bool,
        split_ratio: f32,
        entries: Vec<TranscriptEntry>,
        existing_audio: Option<PathBuf>,
        default_speakers: (String, String),
    ) -> Self {
        let (default_local_label, default_remote_label) = default_speakers;
        let next_entry_id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
        let elapsed_secs = entries.iter().map(|e| e.start_secs).max().unwrap_or(0);
        Self {
            tab_id,
            session_gen: 0,
            date_str,
            started_at: None,
            elapsed_secs,
            phase: MeetingPhase::Idle,
            remote_target: RemoteAudioTarget::Auto,
            #[cfg(windows)]
            detected_apps: Vec::new(),
            save_audio,
            recorded_audio_path: existing_audio,
            local_meter: AudioLevelMeter::default(),
            remote_meter: AudioLevelMeter::default(),
            local_muted: false,
            remote_muted: false,
            speaker_leak_warned: false,
            speaker_leak_dismissed: false,
            entries,
            next_entry_id,
            live_local: None,
            live_remote: None,
            live_local_epoch: 0,
            live_remote_epoch: 0,
            stream_ticker_running: false,
            transcript_scroll: ScrollHandle::new(),
            scroll_locked: false,
            unseen_count: 0,
            filter_starred_only: false,
            search_query: String::new(),
            editing_entry_id: None,
            renaming_entry_id: None,
            learned_terms: Vec::new(),
            split_ratio: split_ratio.clamp(0.35, 0.72),
            resizing_split: false,
            narrow_tab: MeetingNarrowTab::Notes,
            narrow_tab_epoch: 0,
            narrow_tab_dir: ViewDirection::Left,
            last_notes_sync_rev: 0,
            last_notes_sync_at: Instant::now(),
            transcript_dirty: false,
            playing_entry_id: None,
            default_local_label,
            default_remote_label,
        }
    }

    pub fn next_gen(&mut self) -> u64 {
        self.session_gen = self.session_gen.wrapping_add(1);
        self.session_gen
    }

    /// 切换窄屏 `[ 笔记 | 逐字稿 ]` 标签，仅在实际切换时更新方向与视图动效版本号。
    pub fn select_narrow_tab(&mut self, target: MeetingNarrowTab) {
        if self.narrow_tab == target {
            return;
        }
        self.narrow_tab_dir = match target {
            MeetingNarrowTab::Transcript => ViewDirection::Left,
            MeetingNarrowTab::Notes => ViewDirection::Right,
        };
        self.narrow_tab = target;
        self.narrow_tab_epoch = self.narrow_tab_epoch.wrapping_add(1);
    }

    /// 更新单轨实时未定稿文本：同句增量单调吐字（绝不因纠错从头重打），新起一句递增入场版本号。
    pub fn update_live_partial(
        &mut self,
        track: MeetingTrack,
        open: String,
        tail: String,
        offset_secs: u64,
        instant: bool,
    ) {
        let combined = combine_partial_text(&open, &tail);
        let (slot, epoch) = match track {
            MeetingTrack::LocalMic => (&mut self.live_local, &mut self.live_local_epoch),
            MeetingTrack::RemoteLoopback => (&mut self.live_remote, &mut self.live_remote_epoch),
        };
        if combined.trim().is_empty() {
            *slot = None;
            return;
        }
        if let Some(existing) = slot.as_mut() {
            existing.open = open;
            existing.tail = tail;
            // 保持该句起始时间戳稳定，不随每次刷新跳动
            if existing.offset_secs == 0 {
                existing.offset_secs = offset_secs;
            }
            existing.reveal.set_target(combined, instant);
        } else {
            *epoch = epoch.wrapping_add(1);
            let mut reveal = StreamReveal::from_prior_shown(0, combined, instant);
            if !instant && reveal.shown_chars == 0 {
                reveal.tick();
            }
            *slot = Some(LivePartial {
                open,
                tail,
                offset_secs,
                reveal,
            });
        }
    }

    /// 推入一条定稿发言（无闪烁承接未定稿流已展示字数，仅平滑吐完净新增尾字）。
    pub fn push_commit_with_stream(
        &mut self,
        track: MeetingTrack,
        text: String,
        start_secs: u64,
        prior_shown_chars: usize,
        instant: bool,
    ) -> u64 {
        let id = self.next_entry_id;
        self.next_entry_id += 1;
        let speaker = self.default_speaker_for(track);
        let reveal = StreamReveal::from_prior_shown(prior_shown_chars, text.clone(), instant);
        self.entries.push(TranscriptEntry {
            id,
            track,
            speaker,
            speaker_locked: false,
            start_secs,
            text,
            reveal,
            starred: false,
            edited: false,
            // 若该句此前已有实时卡片平滑铺垫，转为定稿卡片时静默落位不突兀重弹
            animate_enter: !instant && prior_shown_chars == 0,
        });
        if start_secs > self.elapsed_secs {
            self.elapsed_secs = start_secs;
        }
        self.transcript_dirty = true;
        if self.scroll_locked || self.editing_entry_id.is_some() || self.renaming_entry_id.is_some()
        {
            self.unseen_count = self.unseen_count.saturating_add(1);
        }
        id
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn push_commit(&mut self, track: MeetingTrack, text: String, start_secs: u64) -> u64 {
        self.push_commit_with_stream(track, text, start_secs, 0, true)
    }

    /// 是否有实时流或新定稿卡片仍在逐字吐字 / 尾部淡入中。
    pub fn needs_stream_tick(&self) -> bool {
        self.live_local
            .as_ref()
            .is_some_and(|p| p.reveal.needs_tick())
            || self
                .live_remote
                .as_ref()
                .is_some_and(|p| p.reveal.needs_tick())
            || self.entries.iter().rev().take(6).any(|e| e.reveal.needs_tick())
    }

    /// 推进所有活跃流的逐字吐字一帧；返回是否有内容变动。
    pub fn tick_streams(&mut self) -> bool {
        let mut changed = false;
        if let Some(p) = self.live_local.as_mut() {
            changed |= p.reveal.tick();
        }
        if let Some(p) = self.live_remote.as_mut() {
            changed |= p.reveal.tick();
        }
        for e in self.entries.iter_mut().rev().take(6) {
            changed |= e.reveal.tick();
        }
        changed
    }

    fn default_speaker_for(&self, track: MeetingTrack) -> String {
        match track {
            MeetingTrack::LocalMic => self.default_local_label.clone(),
            MeetingTrack::RemoteLoopback => {
                // 如果用户已经把最近一条远端发言批量改成某个名字，沿用该名字更顺手；否则用默认「参会者」
                self.entries
                    .iter()
                    .rev()
                    .find(|e| e.track == MeetingTrack::RemoteLoopback)
                    .map(|e| e.speaker.clone())
                    .unwrap_or_else(|| self.default_remote_label.clone())
            }
        }
    }

    /// 原地修改某条发言正文，自动提取新修正词供热词学习，返回是否产生了新热词。
    pub fn update_entry_text(&mut self, id: u64, new_text: String) -> bool {
        let trimmed = new_text.trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        if entry.text == trimmed {
            return false;
        }
        let learned = extract_correction_terms(&entry.text, &trimmed);
        entry.text = trimmed.clone();
        entry.reveal = StreamReveal::settled(trimmed);
        entry.edited = true;
        self.transcript_dirty = true;

        let mut added_term = false;
        for term in learned {
            if !self.learned_terms.iter().any(|t| t == &term) {
                self.learned_terms.push(term);
                if self.learned_terms.len() > 64 {
                    self.learned_terms.remove(0);
                }
                added_term = true;
            }
        }
        added_term
    }

    /// 改名说话人：`apply_all = true` 时将所有同名说话人（同轨或相同旧名）批量改名（飞书妙记式）。
    pub fn rename_speaker(&mut self, entry_id: u64, new_name: &str, apply_all: bool) -> bool {
        let clean = new_name.trim();
        if clean.is_empty() {
            return false;
        }
        let Some(target) = self.entries.iter().find(|e| e.id == entry_id).cloned() else {
            return false;
        };
        if apply_all {
            for e in &mut self.entries {
                if e.speaker == target.speaker {
                    e.speaker = clean.to_string();
                    e.speaker_locked = true;
                }
            }
        } else if let Some(e) = self.entries.iter_mut().find(|e| e.id == entry_id) {
            e.speaker = clean.to_string();
            e.speaker_locked = true;
        }
        self.transcript_dirty = true;
        true
    }

    /// 将当前条发言合并到上一条发言（用于把被打断的同一人连续两句合并）。
    pub fn merge_with_previous(&mut self, entry_id: u64) -> bool {
        let Some(idx) = self.entries.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        if idx == 0 {
            return false;
        }
        let removed = self.entries.remove(idx);
        let prev = &mut self.entries[idx - 1];
        let need_space = prev
            .text
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && removed
                .text
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if need_space {
            prev.text.push(' ');
        }
        prev.text.push_str(&removed.text);
        prev.reveal = StreamReveal::settled(prev.text.clone());
        prev.starred |= removed.starred;
        prev.edited = true;
        self.transcript_dirty = true;
        true
    }

    /// 将一条较长发言按句边界拆分为两条（便于拆出抢话/不同说话人后分别改名）。
    pub fn split_entry(&mut self, entry_id: u64) -> bool {
        let Some(idx) = self.entries.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        let Some((first, second)) = split_utterance_text(&self.entries[idx].text) else {
            return false;
        };
        let base = self.entries[idx].clone();
        self.entries[idx].text = first.clone();
        self.entries[idx].reveal = StreamReveal::settled(first);
        self.entries[idx].edited = true;

        let new_id = self.next_entry_id;
        self.next_entry_id += 1;
        let second_entry = TranscriptEntry {
            id: new_id,
            track: base.track,
            speaker: base.speaker,
            speaker_locked: base.speaker_locked,
            start_secs: base.start_secs,
            reveal: StreamReveal::settled(second.clone()),
            text: second,
            starred: false,
            edited: true,
            animate_enter: false,
        };
        self.entries.insert(idx + 1, second_entry);
        self.transcript_dirty = true;
        true
    }

    pub fn toggle_star(&mut self, entry_id: u64) -> bool {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == entry_id) {
            e.starred = !e.starred;
            self.transcript_dirty = true;
            true
        } else {
            false
        }
    }

    /// 当前过滤条件（星标 + 关键字检索）命中的逐字稿索引列表。
    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.search_query.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if self.filter_starred_only && !e.starred {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                e.text.to_lowercase().contains(&q) || e.speaker.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// 按出现顺序返回所有去重后的说话人名字（用于 frontmatter `speakers: [...]`）。
    pub fn distinct_speakers(&self) -> Vec<String> {
        let mut out = Vec::new();
        for e in &self.entries {
            if !e.speaker.is_empty() && !out.iter().any(|s| s == &e.speaker) {
                out.push(e.speaker.clone());
            }
        }
        out
    }

    /// 将当前文档上下文与会议中学到的新术语、说话人名字合并成 `DocContext`。
    pub fn enrich_context(&self, mut base: DocContext) -> DocContext {
        let mut extras = self.learned_terms.clone();
        for spk in self.distinct_speakers() {
            if spk != self.default_local_label
                && spk != self.default_remote_label
                && !extras.iter().any(|t| t == &spk)
            {
                extras.push(spk);
            }
        }
        if !extras.is_empty() {
            if !base.headings_and_terms.is_empty() {
                base.headings_and_terms.push(' ');
            }
            base.headings_and_terms.push_str(&extras.join(" "));
        }
        base
    }

    /// 当前最新未定稿文字摘要（供窄屏看笔记时的底部 1 行紧凑字幕条使用）。
    pub fn latest_live_caption(&self) -> Option<(String, String)> {
        let pick = match (&self.live_remote, &self.live_local) {
            (Some(r), Some(l)) if !r.is_empty() && !l.is_empty() => {
                if r.offset_secs >= l.offset_secs {
                    (self.default_speaker_for(MeetingTrack::RemoteLoopback), r)
                } else {
                    (self.default_speaker_for(MeetingTrack::LocalMic), l)
                }
            }
            (Some(r), _) if !r.is_empty() => {
                (self.default_speaker_for(MeetingTrack::RemoteLoopback), r)
            }
            (_, Some(l)) if !l.is_empty() => {
                (self.default_speaker_for(MeetingTrack::LocalMic), l)
            }
            _ => return None,
        };
        let visible = pick.1.reveal.visible_text();
        let fallback = if visible.trim().is_empty() {
            combine_partial_text(&pick.1.open, &pick.1.tail)
        } else {
            visible.to_string()
        };
        (!fallback.trim().is_empty()).then_some((pick.0, fallback))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session() -> MeetingSession {
        MeetingSession::new(
            1,
            "2026-12-31 14:00".into(),
            false,
            0.55,
            Vec::new(),
            None,
            ("我".into(), "参会者".into()),
        )
    }

    #[test]
    fn rename_merge_split_star_and_hotword_learning_work() {
        let mut s = test_session();
        let id1 = s.push_commit(MeetingTrack::RemoteLoopback, "今天评审 Plum 会议模式。".into(), 12);
        let id2 = s.push_commit(MeetingTrack::RemoteLoopback, "还需要支持双轨回环。".into(), 20);
        let id3 = s.push_commit(MeetingTrack::LocalMic, "收到，我马上安排。".into(), 25);

        // 批量改名「参会者 → 张工」
        assert!(s.rename_speaker(id1, "张工", true));
        assert_eq!(s.entries[0].speaker, "张工");
        assert_eq!(s.entries[1].speaker, "张工");
        assert_eq!(s.entries[2].speaker, "我");

        // 原地改错字并提取新热词 Plume
        assert!(s.update_entry_text(id1, "今天评审 Plume 会议模式。".into()));
        assert!(s.learned_terms.iter().any(|t| t == "Plume"));

        // 标星并筛选
        assert!(s.toggle_star(id2));
        s.filter_starred_only = true;
        assert_eq!(s.filtered_indices(), vec![1]);
        s.filter_starred_only = false;

        // 合并第 2 条到第 1 条
        assert!(s.merge_with_previous(id2));
        assert_eq!(s.entries.len(), 2);
        assert!(s.entries[0].starred);
        assert!(s.entries[0].text.contains("双轨回环"));

        // 再按句边界拆分回 2 条
        assert!(s.split_entry(id1));
        assert_eq!(s.entries.len(), 3);
        assert_eq!(s.entries[0].text, "今天评审 Plume 会议模式。");
        assert_eq!(s.entries[1].text, "还需要支持双轨回环。");

        // 单条改名不影响另外一条
        let split_second_id = s.entries[1].id;
        assert!(s.rename_speaker(split_second_id, "李经理", false));
        assert_eq!(s.entries[0].speaker, "张工");
        assert_eq!(s.entries[1].speaker, "李经理");
        assert_eq!(s.distinct_speakers(), vec!["张工", "李经理", "我"]);
        let _ = id3;
    }

    #[test]
    fn stream_reveal_is_strictly_monotonic_and_never_retypes_from_zero_on_revision() {
        let mut r = StreamReveal::from_prior_shown(0, "我们在测试".into(), false);
        assert_eq!(r.visible_text(), "");
        assert!(r.is_streaming());
        assert!(r.tick());
        assert_eq!(r.visible_text(), "我");
        assert!(r.tick());
        assert_eq!(r.visible_text(), "我们");

        // 新假设延续了前缀：已展示的「我们」不被重置，继续平滑推进
        r.set_target("我们在测试 CAM++".into(), false);
        assert_eq!(r.visible_text(), "我们");

        // 二遍纠错修改了第 1 个字（如「浪番茄」→「烂番茄」）：原地修正，绝不倒退回 0 从头重打！
        r.set_target("他刚在测试 CAM++".into(), false);
        assert_eq!(r.shown_chars, 2);
        assert_eq!(r.visible_text(), "他刚");

        // 追平后自动停止，不再消耗 tick
        for _ in 0..40 {
            r.tick();
        }
        assert_eq!(r.visible_text(), "他刚在测试 CAM++");
        assert!(!r.is_streaming());
        assert!(!r.needs_tick());

        // 定稿即使修订了句首标点或同音字，也承接已展示字数绝不从 0 重打
        let committed =
            StreamReveal::from_prior_shown(r.shown_chars, "他，刚在测试 CAM++。".into(), false);
        assert_eq!(committed.shown_chars, r.shown_chars);
    }
}
