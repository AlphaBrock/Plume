//! 会议模式独立页面（`ImmersiveKind::Meeting`）：
//! - 不强占系统全屏（`os_fullscreen: false`），方便与腾讯会议 / Teams / Google Meet 并排半屏使用；
//! - 左栏嵌入 Plume 原生 Markdown 纪要编辑区，右栏为双轨实时逐字稿卡片流，支持原地改错字（即时回灌热词）、
//!   说话人单条/批量改名、合并、拆分、星标筛选、双向引用与点击时间戳回放；
//! - 退出会议模式或 `Ctrl+S` 保存时幂等落盘为标准 `.md`（含 YAML frontmatter、`<!-- plume:transcript:start/end -->`
//!   以及仅在用户显式开启保存录音时写入的 `<audio>` 卡片）。

pub(in crate::workspace) mod format;
pub(in crate::workspace) mod state;
mod view;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Focusable, Window};

use crate::asr::engine::MeetingTrack;
use crate::asr::meeting_service::{
    MeetingError, MeetingEvent, MeetingStartConfig, RemoteAudioTarget,
};
use crate::asr::models::{self, AsrLanguage};
use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::storage;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::ops::asr_ops::extract_doc_context;
use crate::workspace::substates::asr::AsrDownloadTarget;
use crate::workspace::types::EditorViewMode;

pub(in crate::workspace) use state::{MeetingNarrowTab, MeetingPhase, MeetingSession};

/// 左侧手写纪要新增术语同步到右侧双轨热词的最短间隔。
const NOTES_HOTWORD_SYNC_INTERVAL: Duration = Duration::from_secs(10);

fn local_datetime_strings() -> (String, String) {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let st = unsafe { GetLocalTime() };
        let display = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
        );
        let stamp = format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        );
        (display, stamp)
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        (format!("unix-{secs}"), format!("{secs}"))
    }
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn in_meeting_mode(&self) -> bool {
        self.meeting.is_some()
    }

    pub(in crate::workspace) fn toggle_meeting_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_meeting_mode() {
            self.exit_immersive(window, cx);
        } else {
            self.start_meeting_mode(window, cx);
        }
    }

    /// 进入会议模式独立页面；若当前在主页或空白文档，则自动就绪一份会议纪要文档。
    pub(in crate::workspace) fn start_meeting_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_meeting_mode()
            || self.presenting()
            || self.pending_doc_open.is_some()
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
        {
            return;
        }
        // 先停掉可能运行中的阶段 1 编辑器单轨听写，避免争抢麦克风
        if self.asr.is_dictating() {
            self.stop_dictation(window, cx);
        }
        self.dismiss_dictation_bar(window, cx);

        if self.show_home || self.tabs.is_empty() {
            if self.tabs.is_empty() {
                self.new_file_immediate(window, cx);
            } else {
                self.show_editor_area(window, cx);
            }
        }
        if self.mode != EditorViewMode::Wysiwyg {
            self.set_mode(EditorViewMode::Wysiwyg, window, cx);
        }

        let locale = Self::locale(cx);
        let default_local = locale.text("meeting_speaker_me").to_string();
        let default_remote = locale.text("meeting_speaker_remote").to_string();

        // 若文档完全空白，预填简洁的会议纪要骨架（左栏可直接写要点和待办）
        let is_blank = self.doc.blocks.len() <= 1
            && self
                .doc
                .blocks
                .first()
                .is_none_or(|b| b.rich_text().is_some_and(|rt| rt.src().trim().is_empty()));
        if is_blank {
            let tpl = format!(
                "# {}\n\n## {}\n\n- [ ] \n",
                locale.text("meeting_default_title"),
                locale.text("meeting_notes_heading")
            );
            let path = self.doc.file_path.clone();
            let fmt = self.doc.file_format;
            let mut next_doc = RichDoc::from_markdown(&tpl, path);
            next_doc.file_format = fmt;
            next_doc.set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
            next_doc.dirty = true;
            self.doc = next_doc;
            self.reset_doc_view_state();
            let last_idx = self.doc.blocks.len().saturating_sub(1);
            let end = self.doc.leaf_rendered_text(LeafAddr::Block(last_idx)).len();
            self.place_caret(LeafAddr::Block(last_idx), Caret::new(end), false);
        }

        // 回读文档中已有的逐字稿与录音卡片（支持二次打开旧会议继续整理或续录）
        let current_md = self.doc.to_markdown();
        let (existing_entries, existing_audio) =
            format::parse_meeting_document(&current_md, &default_local);
        let existing_audio_path = existing_audio.map(PathBuf::from).filter(|p| p.is_file());

        // 若文档里已有逐字稿分区，编辑区只留手写纪要（退出或保存时再合回完整 .md，避免左右重复展示）
        if !existing_entries.is_empty() {
            let stripped = format::strip_transcript_section(&current_md);
            if stripped.trim() != current_md.trim() {
                let path = self.doc.file_path.clone();
                let fmt = self.doc.file_format;
                let dirty = self.doc.dirty;
                let mut clean_doc = RichDoc::from_markdown(&stripped, path);
                clean_doc.file_format = fmt;
                clean_doc.set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
                clean_doc.dirty = dirty;
                self.doc = clean_doc;
                self.reset_doc_view_state();
            }
        }

        self.enter_immersive(ImmersiveKind::Meeting, window, cx);
        if self.immersive_kind() != Some(ImmersiveKind::Meeting) {
            return;
        }

        let (date_str, _) = local_datetime_strings();
        let tab_id = self.active_tab_id();
        let mut session = MeetingSession::new(
            tab_id,
            date_str,
            self.prefs.meeting_save_audio,
            self.prefs.meeting_split_ratio,
            existing_entries,
            existing_audio_path,
            (default_local, default_remote),
        );
        session.last_notes_sync_rev = self.doc.revision;

        // 重置会议页三个输入框
        self.with_sync_suppressed(|this| {
            this.meeting_search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            this.meeting_edit_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            this.meeting_rename_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        });

        self.meeting = Some(session);
        #[cfg(windows)]
        self.meeting_refresh_detected_apps(cx);

        // 检查模型状态：就绪则直接启动双轨监听；未就绪则停留在 NeedsModel 态引导一键下载
        let lang = self.prefs.asr_language;
        models::refresh_status_cache();
        if models::is_language_ready(lang) {
            self.meeting_start_recording(window, cx);
        } else if let Some(m) = &mut self.meeting {
            m.phase = MeetingPhase::NeedsModel(lang);
        }
        cx.notify();
    }

    /// 供 `exit_immersive` 回调：停止双轨录音、停止音频回放、将逐字稿幂等落盘到当前 `.md` 文档。
    pub(in crate::workspace) fn finish_meeting_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.meeting_stop_playback();
        self.meeting_service.stop();
        self.flush_meeting_to_document(window, cx);
        if let Some(m) = self.meeting.take()
            && (self.prefs.meeting_split_ratio - m.split_ratio).abs() > 0.01
        {
            self.prefs.meeting_split_ratio = m.split_ratio;
            storage::save_prefs(&self.prefs);
        }
        cx.notify();
    }

    /// 每帧渲染前核对会议会话一致性：若活动标签变化、定时心跳或左侧纪要更新了术语，自动同步。
    pub(in crate::workspace) fn sync_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 清理已播完的音频句柄
        #[cfg(windows)]
        if self
            .meeting_audio_player
            .as_ref()
            .is_some_and(|p| p.is_finished())
        {
            self.meeting_audio_player = None;
            if let Some(m) = &mut self.meeting {
                m.playing_entry_id = None;
            }
        }

        let Some(tab_id) = self.meeting.as_ref().map(|m| m.tab_id) else {
            return;
        };
        if self.show_home || self.active_tab_id() != tab_id {
            self.exit_immersive(window, cx);
            return;
        }

        // 左侧用户新写的纪要术语每 10 秒自动增量同步给右侧双轨 `Session::set_context`
        let need_hotword_sync = self.meeting.as_ref().is_some_and(|m| {
            m.phase.is_recording()
                && self.prefs.asr_context_biasing
                && self.doc.revision != m.last_notes_sync_rev
                && m.last_notes_sync_at.elapsed() >= NOTES_HOTWORD_SYNC_INTERVAL
        });
        if need_hotword_sync {
            let base = extract_doc_context(&self.doc, self.cursor_leaf);
            if let Some(m) = &mut self.meeting {
                m.last_notes_sync_rev = self.doc.revision;
                m.last_notes_sync_at = Instant::now();
                let ctx = m.enrich_context(base);
                self.meeting_service.update_context(ctx);
            }
        }
    }

    /// 将当前会议右侧逐字稿、frontmatter 与可选 `<audio>` 卡片幂等合并回当前文档。
    pub(in crate::workspace) fn flush_meeting_to_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = self.meeting.as_ref() else {
            return;
        };
        if m.entries.is_empty() && m.recorded_audio_path.is_none() {
            return;
        }
        let heading = Self::locale(cx).text("meeting_transcript_heading").to_string();
        let entries = m.entries.clone();
        let speakers = m.distinct_speakers();
        let duration_secs = m.elapsed_secs;
        let date_str = m.date_str.clone();
        let audio_src = m
            .recorded_audio_path
            .as_deref()
            .map(storage::markdown_abs_path);

        let current_md = if self.mode == EditorViewMode::SourceCode && self.source_editor_live() {
            self.source_editor.read(cx).text().to_string()
        } else {
            self.doc.to_markdown()
        };
        let merged = format::merge_meeting_into_markdown(
            &current_md,
            &heading,
            &entries,
            audio_src.as_deref(),
            duration_secs,
            &date_str,
            &speakers,
        );
        if merged.trim() == current_md.trim() {
            if let Some(m) = &mut self.meeting {
                m.transcript_dirty = false;
            }
            return;
        }

        let path = self.doc.file_path.clone();
        let fmt = self.doc.file_format;
        let mut updated = RichDoc::from_markdown(&merged, path);
        updated.file_format = fmt;
        updated.set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
        updated.dirty = true;
        self.doc = updated;
        self.reset_doc_view_state();
        if self.mode == EditorViewMode::SourceCode {
            self.with_sync_suppressed(|this| {
                this.source_editor
                    .update(cx, |ed, cx| ed.set_value(merged, window, cx));
            });
        }
        if let Some(m) = &mut self.meeting {
            m.transcript_dirty = false;
            m.last_notes_sync_rev = self.doc.revision;
        }
    }

    /// 在不改动当前左侧编辑区的前提下，生成用于磁盘保存（`Ctrl+S`）的完整会议 Markdown。
    pub(in crate::workspace) fn meeting_merged_markdown(
        &self,
        base_md: &str,
        cx: &gpui_kit::App,
    ) -> String {
        let Some(m) = self.meeting.as_ref() else {
            return base_md.to_string();
        };
        if m.entries.is_empty() && m.recorded_audio_path.is_none() {
            return base_md.to_string();
        }
        let heading = Self::locale(cx).text("meeting_transcript_heading");
        let speakers = m.distinct_speakers();
        let audio_src = m
            .recorded_audio_path
            .as_deref()
            .map(storage::markdown_abs_path);
        format::merge_meeting_into_markdown(
            base_md,
            heading,
            &m.entries,
            audio_src.as_deref(),
            m.elapsed_secs,
            &m.date_str,
            &speakers,
        )
    }

    /// 供空闲内存回收调用：未处于会议录音时卸载会议后台服务权重。
    pub(in crate::workspace) fn unload_meeting_asr_if_idle(&self) {
        if self
            .meeting
            .as_ref()
            .is_none_or(|m| !m.phase.is_recording())
        {
            self.meeting_service.unload_if_idle();
        }
    }

    // ---- 会议录音启停、语种与音频源控制 ----

    pub(in crate::workspace) fn meeting_start_recording(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.prefs.asr_language;
        models::refresh_status_cache();
        if !models::is_language_ready(lang) {
            if let Some(m) = &mut self.meeting {
                m.phase = MeetingPhase::NeedsModel(lang);
            }
            cx.notify();
            return;
        }

        let base_ctx = self
            .prefs
            .asr_context_biasing
            .then(|| extract_doc_context(&self.doc, self.cursor_leaf));

        let (session_gen, remote_target, ctx, save_audio_path, base_offset_secs, local_muted, remote_muted) = {
            let Some(m) = &mut self.meeting else {
                return;
            };
            let session_gen = m.next_gen();
            m.phase = MeetingPhase::LoadingModel(lang);
            m.started_at = Some(Instant::now());
            m.live_local = None;
            m.live_remote = None;
            m.local_meter.reset();
            m.remote_meter.reset();
            let ctx = base_ctx.map(|b| m.enrich_context(b));
            let audio_path = if m.save_audio {
                m.recorded_audio_path.clone().or_else(|| {
                    let (_, stamp) = local_datetime_strings();
                    storage::media_library_dated_dir(storage::MediaKind::Video)
                        .map(|d| d.join(format!("meeting-{stamp}.wav")))
                })
            } else {
                None
            };
            (
                session_gen,
                m.remote_target.clone(),
                ctx,
                audio_path,
                m.elapsed_secs,
                m.local_muted,
                m.remote_muted,
            )
        };

        let config = MeetingStartConfig {
            lang,
            mic_device_id: self.prefs.asr_device_id.clone(),
            remote_target,
            context: ctx,
            save_audio_path: save_audio_path.clone(),
            base_offset_secs,
            local_muted,
            remote_muted,
        };
        let mut rx = self.meeting_service.start(config);
        cx.notify();

        // 驱动每秒更新一次顶部计时器显示（仅在录音未暂停时触发）
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = weak
                    .update(cx, |this, cx| {
                        let Some(m) = &mut this.meeting else {
                            return false;
                        };
                        if m.session_gen != session_gen || !m.phase.is_recording() {
                            return false;
                        }
                        if !m.phase.is_paused() {
                            m.elapsed_secs = m.elapsed_secs.saturating_add(1);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(window, async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some(ev) = rx.next().await {
                let keep = weak
                    .update_in(cx, |this, window, cx| {
                        let matches = this
                            .meeting
                            .as_ref()
                            .is_some_and(|m| m.session_gen == session_gen);
                        if !matches {
                            return false;
                        }
                        this.handle_meeting_event(ev, window, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_meeting_event(
        &mut self,
        ev: MeetingEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reduce = cx.reduce_motion();
        let mut kick_stream = false;
        {
            let Some(m) = &mut self.meeting else {
                return;
            };
            match ev {
                MeetingEvent::LoadingModel(lang) => {
                    m.phase = MeetingPhase::LoadingModel(lang);
                    cx.notify();
                }
                MeetingEvent::Started {
                    lang,
                    local_ok,
                    remote_active,
                    remote_label,
                } => {
                    m.phase = MeetingPhase::Recording {
                        lang,
                        paused: false,
                        local_ok,
                        remote_active,
                        remote_label,
                    };
                    cx.notify();
                }
                MeetingEvent::Levels { local, remote } => {
                    let paused = m.phase.is_paused();
                    let changed = if paused {
                        let c = m.local_meter.envelope > 0.0 || m.remote_meter.envelope > 0.0;
                        m.local_meter.reset();
                        m.remote_meter.reset();
                        c
                    } else {
                        let cl = m.local_meter.push_rms(local);
                        let cr = m.remote_meter.push_rms(remote);
                        cl || cr
                    };
                    if changed {
                        cx.notify();
                    }
                }
                MeetingEvent::Partial {
                    track,
                    open,
                    tail,
                    offset_secs,
                } => {
                    m.update_live_partial(track, open, tail, offset_secs, reduce);
                    kick_stream = m.needs_stream_tick();
                    if !m.scroll_locked
                        && m.editing_entry_id.is_none()
                        && m.renaming_entry_id.is_none()
                    {
                        m.transcript_scroll.scroll_to_bottom();
                    }
                    cx.notify();
                }
                MeetingEvent::Commit {
                    track,
                    text,
                    start_secs,
                } => {
                    let prior_shown = match track {
                        MeetingTrack::LocalMic => m
                            .live_local
                            .take()
                            .map_or(0, |p| p.reveal.shown_chars),
                        MeetingTrack::RemoteLoopback => m
                            .live_remote
                            .take()
                            .map_or(0, |p| p.reveal.shown_chars),
                    };
                    m.push_commit_with_stream(track, text, start_secs, prior_shown, reduce);
                    kick_stream = m.needs_stream_tick();
                    if !m.scroll_locked
                        && m.editing_entry_id.is_none()
                        && m.renaming_entry_id.is_none()
                    {
                        m.transcript_scroll.scroll_to_bottom();
                    }
                    cx.notify();
                }
                MeetingEvent::SpeakerLeakWarning => {
                    if !m.speaker_leak_warned {
                        m.speaker_leak_warned = true;
                        cx.notify();
                    }
                }
                MeetingEvent::Paused(p) => {
                    if let MeetingPhase::Recording { paused, .. } = &mut m.phase {
                        *paused = p;
                        if p {
                            m.local_meter.reset();
                            m.remote_meter.reset();
                        }
                        cx.notify();
                    }
                }
                MeetingEvent::Stopped { audio_path } => {
                    m.live_local = None;
                    m.live_remote = None;
                    m.local_meter.reset();
                    m.remote_meter.reset();
                    if let Some(p) = audio_path {
                        m.recorded_audio_path = Some(p);
                        m.transcript_dirty = true;
                    }
                    if m.phase.is_recording() {
                        m.phase = MeetingPhase::Idle;
                    }
                    cx.notify();
                }
                MeetingEvent::Error(err) => {
                    m.live_local = None;
                    m.live_remote = None;
                    m.local_meter.reset();
                    m.remote_meter.reset();
                    m.phase = match err {
                        MeetingError::ModelMissing(lang) => MeetingPhase::NeedsModel(lang),
                        MeetingError::NoAudioSource(msg) | MeetingError::Other(msg) => {
                            MeetingPhase::Error(msg)
                        }
                    };
                    cx.notify();
                }
            }
        }
        if kick_stream {
            self.ensure_meeting_stream_ticker(window, cx);
        }
    }

    /// 按需启动 28ms 轻量逐字吐字循环；所有活跃流追平目标末尾后自动退出，静止时零 CPU 开销。
    fn ensure_meeting_stream_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = &mut self.meeting else {
            return;
        };
        if m.stream_ticker_running || !m.needs_stream_tick() {
            return;
        }
        m.stream_ticker_running = true;
        let tab_id = m.tab_id;
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(28))
                    .await;
                let keep = weak
                    .update(cx, |this, cx| {
                        let Some(m) = &mut this.meeting else {
                            return false;
                        };
                        if m.tab_id != tab_id {
                            m.stream_ticker_running = false;
                            return false;
                        }
                        if m.tick_streams() {
                            if !m.scroll_locked
                                && m.editing_entry_id.is_none()
                                && m.renaming_entry_id.is_none()
                            {
                                m.transcript_scroll.scroll_to_bottom();
                            }
                            cx.notify();
                        }
                        let still = m.needs_stream_tick();
                        if !still {
                            m.stream_ticker_running = false;
                        }
                        still
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    pub(in crate::workspace) fn meeting_toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = &self.meeting
            && let MeetingPhase::Recording { paused, .. } = m.phase
        {
            self.meeting_service.set_paused(!paused);
            cx.notify();
        }
    }

    /// 一键静音/取消静音本地麦克风或远端会议轨（如观看 YouTube / 线上讲座时单独静麦）。
    pub(in crate::workspace) fn meeting_toggle_track_mute(
        &mut self,
        track: MeetingTrack,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = &mut self.meeting else {
            return;
        };
        match track {
            MeetingTrack::LocalMic => {
                m.local_muted = !m.local_muted;
                if m.local_muted {
                    m.local_meter.reset();
                    m.live_local = None;
                }
            }
            MeetingTrack::RemoteLoopback => {
                m.remote_muted = !m.remote_muted;
                if m.remote_muted {
                    m.remote_meter.reset();
                    m.live_remote = None;
                }
            }
        }
        self.meeting_service
            .set_track_muted(m.local_muted, m.remote_muted);
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_stop_recording(&mut self, cx: &mut Context<Self>) {
        self.meeting_service.stop();
        if let Some(m) = &mut self.meeting
            && m.phase.is_recording()
        {
            m.phase = MeetingPhase::Idle;
            m.local_meter.reset();
            m.remote_meter.reset();
            m.live_local = None;
            m.live_remote = None;
        }
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_set_remote_target(
        &mut self,
        target: RemoteAudioTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_recording = self
            .meeting
            .as_ref()
            .is_some_and(|m| m.phase.is_recording());
        if let Some(m) = &mut self.meeting {
            if m.remote_target == target {
                return;
            }
            m.remote_target = target;
        }
        if was_recording {
            self.meeting_service.stop();
            self.meeting_start_recording(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::workspace) fn meeting_set_language(
        &mut self,
        lang: AsrLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_active = self
            .meeting
            .as_ref()
            .is_some_and(|m| m.phase.is_recording() || matches!(m.phase, MeetingPhase::NeedsModel(_)));
        if self.prefs.asr_language != lang {
            self.prefs.asr_language = lang;
            storage::save_prefs(&self.prefs);
        }
        if was_active {
            self.meeting_service.stop();
            self.meeting_start_recording(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::workspace) fn meeting_toggle_save_audio(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.meeting {
            if m.phase.is_recording() {
                return;
            }
            m.save_audio = !m.save_audio;
            self.prefs.meeting_save_audio = m.save_audio;
            storage::save_prefs(&self.prefs);
            cx.notify();
        }
    }

    #[cfg(windows)]
    pub(in crate::workspace) fn meeting_refresh_detected_apps(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move { crate::platform::audio::detect_meeting_processes() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(m) = &mut this.meeting {
                    m.detected_apps = apps;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ---- 逐字稿原地手工修正、说话人管理、双向引用与时间戳回放 ----

    pub(in crate::workspace) fn meeting_begin_edit_entry(
        &mut self,
        entry_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self
            .meeting
            .as_ref()
            .and_then(|m| m.entries.iter().find(|e| e.id == entry_id))
            .map(|e| e.text.clone())
        else {
            return;
        };
        if let Some(m) = &mut self.meeting {
            m.renaming_entry_id = None;
            m.editing_entry_id = Some(entry_id);
            m.scroll_locked = true;
        }
        self.with_sync_suppressed(|this| {
            this.meeting_edit_input
                .update(cx, |s, cx| s.set_value(text, window, cx));
        });
        let fh = self.meeting_edit_input.focus_handle(cx);
        window.defer(cx, move |window, cx| fh.focus(window, cx));
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_commit_edit_entry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry_id) = self.meeting.as_ref().and_then(|m| m.editing_entry_id) else {
            return;
        };
        let new_text = self.meeting_edit_input.read(cx).value().to_string();
        let learned = self
            .meeting
            .as_mut()
            .is_some_and(|m| m.update_entry_text(entry_id, new_text));
        if let Some(m) = &mut self.meeting {
            m.editing_entry_id = None;
        }
        if learned && self.prefs.asr_context_biasing {
            let base = extract_doc_context(&self.doc, self.cursor_leaf);
            if let Some(m) = &self.meeting {
                self.meeting_service.update_context(m.enrich_context(base));
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_cancel_edit_entry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = &mut self.meeting {
            m.editing_entry_id = None;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_begin_rename_speaker(
        &mut self,
        entry_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(speaker) = self
            .meeting
            .as_ref()
            .and_then(|m| m.entries.iter().find(|e| e.id == entry_id))
            .map(|e| e.speaker.clone())
        else {
            return;
        };
        if let Some(m) = &mut self.meeting {
            m.editing_entry_id = None;
            m.renaming_entry_id = Some(entry_id);
            m.scroll_locked = true;
        }
        self.with_sync_suppressed(|this| {
            this.meeting_rename_input
                .update(cx, |s, cx| s.set_value(speaker, window, cx));
        });
        let fh = self.meeting_rename_input.focus_handle(cx);
        window.defer(cx, move |window, cx| fh.focus(window, cx));
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_commit_rename_speaker(
        &mut self,
        apply_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry_id) = self.meeting.as_ref().and_then(|m| m.renaming_entry_id) else {
            return;
        };
        let new_name = self.meeting_rename_input.read(cx).value().to_string();
        let renamed = self
            .meeting
            .as_mut()
            .is_some_and(|m| m.rename_speaker(entry_id, &new_name, apply_all));
        if let Some(m) = &mut self.meeting {
            m.renaming_entry_id = None;
        }
        if renamed && self.prefs.asr_context_biasing {
            let base = extract_doc_context(&self.doc, self.cursor_leaf);
            if let Some(m) = &self.meeting {
                self.meeting_service.update_context(m.enrich_context(base));
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_cancel_rename_speaker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = &mut self.meeting {
            m.renaming_entry_id = None;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn meeting_merge_entry_up(
        &mut self,
        entry_id: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = &mut self.meeting
            && m.merge_with_previous(entry_id)
        {
            cx.notify();
        }
    }

    pub(in crate::workspace) fn meeting_split_entry(
        &mut self,
        entry_id: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = &mut self.meeting
            && m.split_entry(entry_id)
        {
            cx.notify();
        }
    }

    pub(in crate::workspace) fn meeting_toggle_star(
        &mut self,
        entry_id: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(m) = &mut self.meeting
            && m.toggle_star(entry_id)
        {
            cx.notify();
        }
    }

    /// 将右侧逐字稿卡片一键引用插入到左侧纪要光标处。
    pub(in crate::workspace) fn meeting_quote_to_notes(
        &mut self,
        entry_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .meeting
            .as_ref()
            .and_then(|m| m.entries.iter().find(|e| e.id == entry_id))
            .cloned()
        else {
            return;
        };
        let ts = format::format_timestamp(entry.start_secs);
        let quote_text = format!("[{ts}] {}：{}", entry.speaker.trim(), entry.text.trim());
        let idx = self.current_block_index().min(self.doc.blocks.len().saturating_sub(1));
        let pid = self.doc.alloc_id();
        let next_idx = self.doc.insert_block_after(
            idx,
            crate::markdown::richtext::RichBlock::Blockquote {
                id: pid,
                content: crate::markdown::richtext::RichText::from_markdown(&quote_text),
            },
        );
        self.doc.dirty = true;
        let end = self.doc.leaf_rendered_text(LeafAddr::Block(next_idx)).len();
        self.place_caret(LeafAddr::Block(next_idx), Caret::new(end), false);
        if let Some(m) = &mut self.meeting {
            m.select_narrow_tab(MeetingNarrowTab::Notes);
        }
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    /// 点击 `[mm:ss]` 时间戳即时回放已保存的会议录音（再次点击同一条停止播放）。
    pub(in crate::workspace) fn meeting_play_timestamp(
        &mut self,
        entry_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_playing = self
            .meeting
            .as_ref()
            .is_some_and(|m| m.playing_entry_id == Some(entry_id));
        self.meeting_stop_playback();
        if already_playing {
            cx.notify();
            return;
        }

        let Some((path, start_secs)) = self.meeting.as_ref().and_then(|m| {
            let p = m.recorded_audio_path.clone()?;
            let e = m.entries.iter().find(|e| e.id == entry_id)?;
            Some((p, e.start_secs))
        }) else {
            return;
        };

        #[cfg(windows)]
        {
            if let Some(m) = &mut self.meeting {
                m.playing_entry_id = Some(entry_id);
            }
            cx.notify();
            cx.spawn_in(window, async move |weak, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let (sr, samples) =
                            crate::asr::wav::read_wav_from_offset(&path, start_secs as f64, None)?;
                        crate::platform::audio::AudioPlaybackHandle::play_mono_f32(sr, samples)
                    })
                    .await;
                let _ = weak.update_in(cx, |this, window, cx| match res {
                    Ok(handle) => {
                        this.meeting_audio_player = Some(handle);
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(m) = &mut this.meeting {
                            m.playing_entry_id = None;
                        }
                        let msg = Self::locale(cx).format("meeting_playback_failed", "detail", &err.to_string());
                        window.push_notification(Notification::error(msg), cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        #[cfg(not(windows))]
        {
            let _ = (path, start_secs, window);
        }
    }

    pub(in crate::workspace) fn meeting_stop_playback(&mut self) {
        #[cfg(windows)]
        if let Some(handle) = self.meeting_audio_player.take() {
            handle.stop();
        }
        if let Some(m) = &mut self.meeting {
            m.playing_entry_id = None;
        }
    }

    pub(in crate::workspace) fn meeting_scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.meeting {
            m.scroll_locked = false;
            m.unseen_count = 0;
            m.transcript_scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    #[cfg(windows)]
    pub(in crate::workspace) fn meeting_download_models(
        &mut self,
        lang: AsrLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_download_asr_models(AsrDownloadTarget::Language(lang), None, window, cx);
    }

    pub(in crate::workspace) fn meeting_open_voice_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exit_immersive(window, cx);
        self.open_voice_settings_from_editor(window, cx);
    }

    /// 供鼠标拖拽更新左右分栏比例（`workspace/mod.rs` 的 `on_mouse_move` / `on_mouse_up` 调用）。
    pub(in crate::workspace) fn handle_meeting_split_mouse_move(
        &mut self,
        mouse_x: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(m) = &mut self.meeting else {
            return false;
        };
        if !m.resizing_split {
            return false;
        }
        let body = self.body_area_bounds.get();
        let w = f32::from(body.size.width).max(320.0);
        let rel = (mouse_x - f32::from(body.origin.x)) / w;
        let clamped = rel.clamp(0.35, 0.72);
        if (m.split_ratio - clamped).abs() > 0.003 {
            m.split_ratio = clamped;
            cx.notify();
        }
        true
    }

    pub(in crate::workspace) fn end_meeting_split_resize(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.meeting
            && m.resizing_split
        {
            m.resizing_split = false;
            self.prefs.meeting_split_ratio = m.split_ratio;
            storage::save_prefs(&self.prefs);
            cx.notify();
        }
    }
}
