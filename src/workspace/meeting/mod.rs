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
use crate::markdown::richtext::LeafAddr;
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
        self.finish_dictation_in_place(window, cx);
        self.dismiss_dictation_bar(window, cx);

        // 主页上看不到当前标签是哪篇文档，一律新建，免得把逐字稿写进上次编辑的文件
        if self.show_home || self.tabs.is_empty() {
            self.new_file_immediate(window, cx);
            self.show_editor_area(window, cx);
        }
        if self.mode != EditorViewMode::Wysiwyg {
            self.set_mode(EditorViewMode::Wysiwyg, window, cx);
        }

        let locale = Self::locale(cx);
        let default_local = locale.text("meeting_speaker_me").to_string();
        let default_remote = locale.text("meeting_speaker_remote").to_string();
        let room_label = locale.text("meeting_speaker_room").to_string();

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
            self.doc.replace_from_markdown(&tpl);
            self.reset_doc_view_state();
            let last_idx = self.doc.blocks.len().saturating_sub(1);
            let end = self.doc.leaf_rendered_text(LeafAddr::Block(last_idx)).len();
            self.place_caret(LeafAddr::Block(last_idx), Caret::new(end), false);
        }

        // 回读文档中已有的逐字稿与录音卡片（支持二次打开旧会议继续整理或续录）
        let current_md = self.doc.to_markdown();
        let format::ParsedMeeting {
            entries: existing_entries,
            audio_src: existing_audio,
            local_label,
        } = format::parse_meeting_document(&current_md, &default_local);
        let existing_audio_path = existing_audio.map(PathBuf::from).filter(|p| p.is_file());

        // 若文档里已有逐字稿分区，编辑区只留手写纪要（退出或保存时再合回完整 .md，避免左右重复展示）
        if !existing_entries.is_empty() {
            let stripped = format::strip_transcript_section(&current_md);
            if stripped.trim() != current_md.trim() {
                let dirty = self.doc.dirty;
                self.doc.replace_from_markdown(&stripped);
                self.doc.dirty = dirty;
                self.reset_doc_view_state();
                self.clamp_cursor_after_doc_change();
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
            [default_local, default_remote, room_label],
        );
        session.last_notes_sync_rev = self.doc.revision;
        match local_label {
            // 上次是现场会议，接着录也按现场会议
            Some(label) if label == session.builtin_labels[2] => {
                session.remote_target = RemoteAudioTarget::MicOnly;
            }
            Some(label) => session.default_local_label = label,
            None => {}
        }
        // 远端发言都署同一个名字时，续录沿用它；有多个名字就无法判断是谁，用默认名
        let mut remote_names = session
            .entries
            .iter()
            .filter(|e| e.track == MeetingTrack::RemoteLoopback)
            .map(|e| &e.speaker);
        if let Some(first) = remote_names.next().cloned()
            && remote_names.all(|name| *name == first)
        {
            session.default_remote_label = first;
        }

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
        if let Some(mut m) = self.meeting.take() {
            if (self.prefs.meeting_split_ratio - m.split_ratio).abs() > 0.01 {
                self.prefs.meeting_split_ratio = m.split_ratio;
                storage::save_prefs(&self.prefs);
            }
            // 末句定稿和录音路径由工作线程稍后发来：留住会话，到齐后补写进同一篇文档
            if !m.open_gens.is_empty() {
                if m.has_live_partial()
                    && let Some((_, doc)) = self.tab_doc_mut_by_id(m.tab_id)
                {
                    doc.dirty = true;
                }
                m.flushed_entries = m.entries.len();
                m.flushed_audio = m.recorded_audio_path.clone();
                self.meeting_tails.push(m);
            }
        }
        cx.notify();
    }

    /// 切换、打开、关闭标签或关窗之前调用：趁会议文档还是当前文档，先结束会议并写入逐字稿。
    pub(in crate::workspace) fn end_meeting_if_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_meeting_mode() {
            self.exit_immersive(window, cx);
        }
    }

    /// 逐字稿有改动时把会议文档标为未保存，关窗会询问，下次自动保存也会写进恢复数据。
    pub(in crate::workspace) fn settle_meeting_dirty(&mut self) {
        let Some(m) = self.meeting.as_mut().filter(|m| m.transcript_dirty) else {
            return;
        };
        m.transcript_dirty = false;
        m.doc_duration_secs = m.elapsed_secs;
        let tab_id = m.tab_id;
        if let Some((active, doc)) = self.tab_doc_mut_by_id(tab_id) {
            doc.dirty = true;
            if active {
                self.last_recovery_rev = None;
            }
        }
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
        self.settle_meeting_dirty();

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

    /// 将当前会议右侧逐字稿、frontmatter 与可选 `<audio>` 卡片幂等合并回会议所在的文档。
    pub(in crate::workspace) fn flush_meeting_to_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut m) = self.meeting.take() else {
            return;
        };
        self.write_meeting_into_tab(&m, window, cx);
        m.transcript_dirty = false;
        m.doc_duration_secs = m.elapsed_secs;
        self.meeting = Some(m);
    }

    /// 会议所在标签此刻的正文；标签已关闭时为 `None`。
    fn meeting_tab_markdown(&mut self, tab_id: u64, cx: &mut Context<Self>) -> Option<String> {
        if self.active_tab_id() == tab_id {
            return Some(self.current_markdown(cx));
        }
        self.tab_doc_mut_by_id(tab_id).map(|(_, doc)| doc.to_markdown())
    }

    /// 按标签 ID 写入，会议期间切到了别的标签也不会写错文档；记一步撤销。
    fn write_meeting_into_tab(&mut self, m: &MeetingSession, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.meeting_tab_markdown(m.tab_id, cx) else {
            return;
        };
        let heading = Self::locale(cx).text("meeting_transcript_heading");
        let merged = m.merged_markdown(&current, heading, m.elapsed_secs);
        if merged.trim() == current.trim() {
            return;
        }
        if self.active_tab_id() == m.tab_id {
            self.apply_active_edits(&current, vec![changed_part(&current, &merged)], window, cx);
            self.last_recovery_rev = None;
        } else if let Some((_, doc)) = self.tab_doc_mut_by_id(m.tab_id) {
            doc.replace_from_markdown(&merged);
        }
    }

    /// 在不改动当前左侧编辑区的前提下，生成用于磁盘保存（`Ctrl+S`）的完整会议 Markdown。
    pub(in crate::workspace) fn meeting_merged_markdown(
        &self,
        base_md: &str,
        cx: &gpui_kit::App,
    ) -> String {
        let Some(m) = self.meeting.as_ref().filter(|m| m.tab_id == self.active_tab_id()) else {
            return base_md.to_string();
        };
        let heading = Self::locale(cx).text("meeting_transcript_heading");
        m.merged_markdown(base_md, heading, m.doc_duration_secs)
    }

    /// 当前文档要写到磁盘、恢复数据里的正文：开会时编辑区只有纪要，要合上逐字稿。
    pub(in crate::workspace) fn current_markdown_for_save(&self, cx: &gpui_kit::App) -> String {
        let md = self.current_markdown(cx);
        if self.in_meeting_mode() { self.meeting_merged_markdown(&md, cx) } else { md }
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
                let existing = m.recorded_audio_path.clone().or_else(|| m.planned_audio_path.clone());
                existing.or_else(|| {
                    let (_, stamp) = local_datetime_strings();
                    storage::media_library_dated_dir(storage::MediaKind::Video)
                        .map(|d| d.join(format!("meeting-{stamp}.wav")))
                })
            } else {
                None
            };
            m.planned_audio_path = audio_path.clone();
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
            save_audio_path,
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
                        this.route_meeting_event(session_gen, ev, window, cx)
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
            let _ = weak.update_in(cx, |this, window, cx| {
                this.finish_meeting_recording(session_gen, window, cx);
            });
        })
        .detach();
    }

    /// 把录音段 `session_gen` 的事件交给所属会议：当前这段正常处理，已停止的只收末句与录音路径。
    fn route_meeting_event(
        &mut self,
        session_gen: u64,
        ev: MeetingEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.meeting.as_ref().is_some_and(|m| m.session_gen == session_gen) {
            self.handle_meeting_event(ev, window, cx);
            self.settle_meeting_dirty();
            return true;
        }
        let owner = self
            .meeting
            .iter_mut()
            .chain(self.meeting_tails.iter_mut())
            .find(|m| m.open_gens.contains(&session_gen));
        let Some(owner) = owner else {
            return false;
        };
        owner.apply_late_event(ev);
        self.settle_meeting_dirty();
        cx.notify();
        true
    }

    /// 录音段的事件全部收完（工作线程已停止并放开通道）。会议早已退出时，把补到的内容写进文档。
    fn finish_meeting_recording(&mut self, session_gen: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(m) = self.meeting.as_mut().filter(|m| m.open_gens.contains(&session_gen)) {
            m.open_gens.retain(|g| *g != session_gen);
            if m.session_gen == session_gen && m.phase.is_recording() {
                m.phase = MeetingPhase::Idle;
                cx.notify();
            }
            return;
        }
        let Some(ix) = self.meeting_tails.iter().position(|m| m.open_gens.contains(&session_gen)) else {
            return;
        };
        self.meeting_tails[ix].open_gens.retain(|g| *g != session_gen);
        if !self.meeting_tails[ix].open_gens.is_empty() {
            return;
        }
        let mut tail = self.meeting_tails.remove(ix);
        let added = tail.entries.split_off(tail.flushed_entries.min(tail.entries.len()));
        if added.is_empty() && tail.recorded_audio_path == tail.flushed_audio {
            return;
        }
        // 同一篇文档又开了会：交给正在进行的会议，由它写入
        if let Some(m) = self.meeting.as_mut().filter(|m| m.tab_id == tail.tab_id) {
            for mut entry in added {
                entry.id = m.next_entry_id;
                m.next_entry_id += 1;
                m.entries.push(entry);
            }
            m.recorded_audio_path = m.recorded_audio_path.take().or(tail.recorded_audio_path);
            m.transcript_dirty = true;
            self.settle_meeting_dirty();
            cx.notify();
            return;
        }
        // 退出后用户可能又改过逐字稿，以文档现在的内容为准，只追加新到的
        let Some(current) = self.meeting_tab_markdown(tail.tab_id, cx) else {
            return;
        };
        tail.entries = format::parse_meeting_document(&current, &tail.builtin_labels[0]).entries;
        tail.entries.extend(added);
        self.write_meeting_into_tab(&tail, window, cx);
        cx.notify();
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
                    base_secs,
                    audio_path,
                } => {
                    // 计时从这段录音的起点接着走，和时间戳、录音位置一致
                    m.elapsed_secs = base_secs;
                    if audio_path.is_some() && audio_path != m.recorded_audio_path {
                        m.recorded_audio_path = audio_path;
                        m.transcript_dirty = true;
                    }
                    m.phase = MeetingPhase::Recording {
                        lang,
                        paused: false,
                        local_ok,
                        remote_active,
                        remote_label,
                    };
                    cx.notify();
                }
                MeetingEvent::SourceStatus {
                    local_ok: ok,
                    remote_active: active,
                    remote_label: label,
                } => {
                    if let MeetingPhase::Recording { local_ok, remote_active, remote_label, .. } =
                        &mut m.phase
                    {
                        (*local_ok, *remote_active, *remote_label) = (ok, active, label);
                        cx.notify();
                    }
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
                MeetingEvent::MicTooQuiet => {
                    m.mic_too_quiet = true;
                    cx.notify();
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
                    if audio_path.is_some() && audio_path != m.recorded_audio_path {
                        m.recorded_audio_path = audio_path;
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
            m.mic_too_quiet = false;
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

/// `old` 改成 `new` 时真正变了的那一段：在 `old` 里的位置和换上的文字。源码模式下光标和滚动就不会跳。
fn changed_part(old: &str, new: &str) -> (std::ops::Range<usize>, String) {
    let same = |a: &mut dyn Iterator<Item = char>, b: &mut dyn Iterator<Item = char>| -> usize {
        a.zip(b).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum()
    };
    let start = same(&mut old.chars(), &mut new.chars());
    let tail = same(&mut old[start..].chars().rev(), &mut new[start..].chars().rev());
    (start..old.len() - tail, new[start..new.len() - tail].to_string())
}

#[cfg(test)]
mod tests {
    use super::changed_part;

    #[test]
    fn only_the_changed_part_is_written_back() {
        for (old, new, range) in [
            ("纪要\n\n第一句\n", "纪要\n\n第一句\n第二句\n", 18..18),
            ("甲乙丙", "甲丁丙", 3..6),
            ("aaa", "aa", 2..3),
            ("", "新", 0..0),
            ("一样", "一样", 6..6),
        ] {
            let (at, text) = changed_part(old, new);
            assert_eq!(at, range);
            assert_eq!(format!("{}{text}{}", &old[..at.start], &old[at.end..]), new);
        }
    }
}
