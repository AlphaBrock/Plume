//! 编辑器内实时语音听写与离线模型管理操作：
//! - 提取当前 Markdown 文档上下文（标题、大纲、邻近段落）喂给 `tinyasr` 热词偏置；
//! - 消费后台 `DictationService` 事件流，无冲突写入 WYSIWYG 组合区间或源码编辑器；
//! - 按需下载、导入、移除离线模型，以及在空闲/失焦/最小化时卸载权重归还内存。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Window};

use crate::asr::engine::DocContext;
use crate::asr::models::{self, AsrLanguage, AsrModelId};
use crate::asr::service::{DictationError, DictationEvent};
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, clamp_str_boundary};
use crate::storage;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::meeting::MeetingPhase;
use crate::workspace::substates::asr::{
    AsrDownloadState, AsrDownloadTarget, DictationAnchor, DictationPhase, DictationTarget, skip_chars,
};
use crate::workspace::types::{EditorViewMode, SettingsPage};

/// 从当前文档提取供 `tinyasr` 浅层融合使用的上下文热词源（纯函数，可直接单测）。
pub(in crate::workspace) fn extract_doc_context(
    doc: &RichDoc,
    cursor_leaf: Option<LeafAddr>,
) -> DocContext {
    let mut title = doc
        .file_path
        .as_ref()
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    let mut headings = Vec::new();
    for b in &doc.blocks {
        match b {
            RichBlock::Heading { level, content, .. } => {
                let text = content.plain_text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if *level == 1 && title.is_empty() {
                        title = trimmed.to_string();
                    } else if *level == 1 {
                        title.push(' ');
                        title.push_str(trimmed);
                    }
                    if *level <= 4 && headings.len() < 24 {
                        headings.push(trimmed.to_string());
                    }
                }
            }
            RichBlock::Frontmatter { yaml, .. } => {
                for line in yaml.lines().take(20) {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed
                        .strip_prefix("title:")
                        .or_else(|| trimmed.strip_prefix("tags:"))
                    {
                        let val = rest.trim().trim_matches(['"', '\'', '[', ']']);
                        if !val.is_empty() {
                            headings.push(val.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // 收集光标所在块及前后各 2 块的正文文本作为局部上下文
    let focus_ix = cursor_leaf.map_or_else(
        || doc.blocks.len().saturating_sub(1),
        |addr| match addr {
            LeafAddr::Block(i) | LeafAddr::TableCell { block: i, .. } => i,
        },
    );
    let lo = focus_ix.saturating_sub(2);
    let hi = (focus_ix + 3).min(doc.blocks.len());
    let mut nearby = Vec::new();
    for b in doc.blocks.get(lo..hi).unwrap_or(&[]) {
        match b {
            RichBlock::Paragraph { content, .. }
            | RichBlock::Blockquote { content, .. }
            | RichBlock::BulletListItem { content, .. }
            | RichBlock::OrderedListItem { content, .. }
            | RichBlock::TaskListItem { content, .. } => {
                let t = content.plain_text();
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    nearby.push(trimmed.to_string());
                }
            }
            _ => {}
        }
    }

    DocContext {
        title,
        headings_and_terms: headings.join(" "),
        nearby_text: nearby.join(" "),
    }
}

/// 拼接 `Partial { open, tail }` 为单段临时预览文字，兼顾中英文间隔规则。
pub(in crate::workspace) fn combine_partial_text(open: &str, tail: &str) -> String {
    if open.is_empty() {
        return tail.to_string();
    }
    if tail.is_empty() {
        return open.to_string();
    }
    let last_open = open.chars().next_back().unwrap_or(' ');
    let first_tail = tail.chars().next().unwrap_or(' ');
    let need_space = last_open.is_ascii_alphanumeric() && first_tail.is_ascii_alphanumeric();
    if need_space {
        format!("{open} {tail}")
    } else {
        format!("{open}{tail}")
    }
}

/// 计算两个 UTF-8 字符串按字符边界对齐的最长公共字节前缀长度。
fn common_prefix_bytes(a: &str, b: &str) -> usize {
    let mut bytes = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        bytes += ca.len_utf8();
    }
    bytes
}

impl MarkdownWorkspace {
    /// 眼前这个界面上的听写去哪里；主页、会议和看图时没有听写。
    pub(in crate::workspace) fn dictation_screen(&self) -> Option<DictationTarget> {
        if self.show_home || self.in_meeting_mode() || self.image_viewer.is_some() {
            None
        } else if self.presenting() {
            Some(DictationTarget::Captions)
        } else if self.whiteboard_editor.is_some() {
            Some(DictationTarget::Whiteboard)
        } else {
            Some(DictationTarget::Document)
        }
    }

    /// 切换实时语音听写：正在听写时停止，未听写时在眼前的界面上启动。
    pub(in crate::workspace) fn toggle_dictation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dictation_screen() == Some(DictationTarget::Captions) {
            self.toggle_captions(window, cx);
        } else if self.asr.is_dictating() {
            self.stop_dictation(window, cx);
        } else {
            self.start_dictation(window, cx);
        }
    }

    /// 启动实时语音听写，去处由眼前的界面决定：白板打开时写进白板，放映时显示成字幕。
    pub(in crate::workspace) fn start_dictation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 从设置页回来时还在主页上，`show_editor_area` 会切回编辑区
        let target = match self.dictation_screen() {
            Some(target) => target,
            None if self.show_home && !self.in_meeting_mode() && self.image_viewer.is_none() => {
                DictationTarget::Document
            }
            None => return,
        };
        // 上一次听写可能还在等末句，先收尾
        self.finish_dictation_in_place(window, cx);
        if target == DictationTarget::Document {
            self.show_editor_area(window, cx);
            self.close_transient_overlays();
        }
        self.asr.target = target;

        let lang = self.prefs.asr_language;
        models::refresh_status_cache();
        if !models::is_language_ready(lang) {
            self.asr.phase = DictationPhase::NeedsModel(lang);
            cx.notify();
            return;
        }

        let mut ctx = self.prefs.asr_context_biasing.then(DocContext::default);
        let mut anchor = None;
        match target {
            DictationTarget::Document => {
                // 确保 WYSIWYG 下存在有效文本光标落点
                if self.mode == EditorViewMode::Wysiwyg && self.cursor_leaf.is_none() {
                    self.ensure_dictation_caret();
                }
                anchor = self.make_dictation_anchor();
                if let Some(ctx) = &mut ctx {
                    *ctx = extract_doc_context(&self.doc, self.cursor_leaf);
                }
            }
            DictationTarget::Captions => {
                if let Some(ctx) = &mut ctx {
                    *ctx = extract_doc_context(&self.doc, self.presented_block().map(LeafAddr::Block));
                }
            }
            DictationTarget::Whiteboard => {
                let Some(active) = &self.whiteboard_editor else {
                    return;
                };
                let session = active.session.clone();
                if let Some(ctx) = &mut ctx {
                    *ctx = extract_doc_context(&self.doc, self.cursor_leaf);
                    ctx.nearby_text = session.read(cx).voice_context();
                }
                if !session.update(cx, |s, cx| s.voice_begin(window, cx)) {
                    self.asr.phase = DictationPhase::Idle;
                    return;
                }
            }
        }
        let device_id = self.prefs.asr_device_id.clone();

        let session_gen = self.asr.next_session_gen();
        self.asr.reset_writing();
        self.asr.anchor = anchor;
        self.asr.phase = DictationPhase::LoadingModel(lang);
        let mut rx = self.asr_service.start(lang, device_id, ctx);
        cx.notify();

        cx.spawn_in(window, async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some(ev) = rx.next().await {
                let keep = weak
                    .update_in(cx, |this, window, cx| {
                        if this.asr.session_gen != session_gen {
                            return false;
                        }
                        this.handle_dictation_event(ev, window, cx);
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

    fn ensure_dictation_caret(&mut self) {
        // 找文档最后一个可编辑文本叶子；若文档为空或末尾为非文本块则退回第 0 块
        for ix in (0..self.doc.blocks.len()).rev() {
            let addr = LeafAddr::Block(ix);
            if self.doc.leaf_rich_text(addr).is_some() {
                let end = self.doc.leaf_rendered_text(addr).len();
                self.place_caret(addr, Caret::new(end), false);
                return;
            }
        }
        if !self.doc.blocks.is_empty() {
            self.place_caret(LeafAddr::Block(0), Caret::new(0), false);
        }
    }

    fn make_dictation_anchor(&self) -> Option<DictationAnchor> {
        let tab_id = self.tabs.get(self.active_tab).map(|t| t.id)?;
        let leaf = self.cursor_leaf?;
        Some(DictationAnchor {
            tab_id,
            leaf,
            marked_range: None,
            marked_chars: 0,
            doc_revision: self.doc.revision,
        })
    }

    fn handle_dictation_event(
        &mut self,
        ev: DictationEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 手动停止后只等末句定稿，迟到的其他事件不能再打开浮条或改写正文
        if self.asr.stopping
            && !matches!(
                ev,
                DictationEvent::Commit(_) | DictationEvent::Stopped | DictationEvent::Error(_)
            )
        {
            return;
        }
        match ev {
            DictationEvent::LoadingModel(lang) => {
                self.asr.phase = DictationPhase::LoadingModel(lang);
                cx.notify();
            }
            DictationEvent::Listening { lang } => {
                self.asr.phase = DictationPhase::Listening {
                    lang,
                    paused: false,
                    meter: crate::workspace::chrome::audio_meter::AudioLevelMeter::default(),
                    preview_open: String::new(),
                    preview_tail: String::new(),
                };
                cx.notify();
            }
            DictationEvent::Level(level) => {
                if let DictationPhase::Listening { meter, paused, .. } = &mut self.asr.phase {
                    let changed = if *paused {
                        if meter.envelope > 0.0 {
                            meter.reset();
                            true
                        } else {
                            false
                        }
                    } else {
                        meter.push_rms(level)
                    };
                    if changed {
                        cx.notify();
                    }
                }
            }
            DictationEvent::Paused(p) => {
                if let DictationPhase::Listening { paused, meter, .. } = &mut self.asr.phase {
                    *paused = p;
                    if p {
                        meter.reset();
                    }
                    cx.notify();
                }
            }
            DictationEvent::Partial { open, tail } => {
                if let DictationPhase::Listening {
                    preview_open,
                    preview_tail,
                    ..
                } = &mut self.asr.phase
                {
                    *preview_open = open.clone();
                    *preview_tail = tail.clone();
                }
                let combined = combine_partial_text(&open, &tail);
                if !combined.trim().is_empty() {
                    let reduce = cx.reduce_motion();
                    self.asr.reveal.set_target(combined, reduce);
                    if !reduce && self.asr.reveal.shown_chars == 0 {
                        // 首字到达时立即吐出第一拍，消除启动等待空窗
                        self.asr.reveal.tick();
                    }
                    let visible = self.asr.reveal.visible_text().to_string();
                    self.apply_dictation_partial(&visible, window, cx);
                    if self.asr.reveal.needs_tick() {
                        self.ensure_dictation_stream_ticker(window, cx);
                    }
                }
                cx.notify();
            }
            DictationEvent::Commit(text) => {
                if let DictationPhase::Listening {
                    preview_open,
                    preview_tail,
                    ..
                } = &mut self.asr.phase
                {
                    preview_open.clear();
                    preview_tail.clear();
                }
                let shown = std::mem::take(&mut self.asr.reveal).shown_chars;
                if self.asr.target == DictationTarget::Captions {
                    // 定稿可能只到这句话的前半段：后半段已经露出来的字不重新逐个吐
                    self.asr.reveal.shown_chars = shown.saturating_sub(text.chars().count());
                }
                self.apply_dictation_commit(&text, window, cx);
                cx.notify();
            }
            DictationEvent::Stopped => {
                self.asr.reset_writing();
                if matches!(
                    self.asr.phase,
                    DictationPhase::LoadingModel(_) | DictationPhase::Listening { .. }
                ) {
                    self.asr.phase = DictationPhase::Idle;
                }
                cx.notify();
            }
            DictationEvent::Unloaded => {}
            DictationEvent::Error(err) => {
                let stopping = self.asr.stopping;
                self.asr.reset_writing();
                if stopping {
                    return;
                }
                self.asr.phase = match err {
                    DictationError::ModelMissing(lang) => DictationPhase::NeedsModel(lang),
                    other => DictationPhase::Error(other),
                };
                cx.notify();
            }
        }
    }

    /// 行内听写 28 ms 轻量逐字吐字循环：仅在存在未吐完增量字符时运行，追平即自动退出。
    fn ensure_dictation_stream_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asr.stream_ticker_running || !self.asr.reveal.needs_tick() {
            return;
        }
        self.asr.stream_ticker_running = true;
        let session_gen = self.asr.session_gen;
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(28))
                    .await;
                let keep = weak
                    .update_in(cx, |this, window, cx| {
                        if this.asr.session_gen != session_gen || !this.asr.is_dictating() {
                            this.asr.stream_ticker_running = false;
                            return false;
                        }
                        if this.asr.reveal.tick() {
                            let visible = this.asr.reveal.visible_text().to_string();
                            if !visible.is_empty() {
                                this.apply_dictation_partial(&visible, window, cx);
                            }
                            cx.notify();
                        }
                        let still = this.asr.reveal.needs_tick();
                        if !still {
                            this.asr.stream_ticker_running = false;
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

    fn apply_dictation_partial(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.asr.target {
            DictationTarget::Document => {}
            // 字幕直接从 `reveal` 里画
            DictationTarget::Captions => return,
            DictationTarget::Whiteboard => {
                if let Some(active) = &self.whiteboard_editor {
                    active.session.update(cx, |s, cx| s.voice_partial(text, cx));
                }
                return;
            }
        }
        // 源码模式只在底部胶囊预览未定稿文本，定稿时写入，保持 Rope 撤销历史整洁
        if self.mode != EditorViewMode::Wysiwyg {
            return;
        }
        let Some(tab_id) = self.tabs.get(self.active_tab).map(|t| t.id) else {
            return;
        };
        let Some(addr) = self.cursor_leaf else {
            return;
        };

        self.realign_dictation_anchor(tab_id, addr);
        let text = skip_chars(text, self.asr.solidified_chars);

        let first_mark = self
            .asr
            .anchor
            .as_ref()
            .is_none_or(|a| a.marked_range.is_none());
        let replace_range = self
            .asr
            .anchor
            .as_ref()
            .and_then(|a| a.marked_range.clone())
            .unwrap_or_else(|| self.selected_byte_range());
        let pre_start = replace_range.start.min(replace_range.end);

        if first_mark && text.is_empty() {
            return;
        }

        // 最小公共前缀字节差分：未变动前缀完全不动，只局部替换变化的尾段，消除整段重排闪烁
        let raw_end = if first_mark {
            self.doc
                .type_in_leaf(addr, replace_range, text, false, false)
                .0
        } else {
            let rendered_before = self.doc.leaf_rendered_text(addr);
            let s = clamp_str_boundary(&rendered_before, replace_range.start.min(replace_range.end));
            let e = clamp_str_boundary(&rendered_before, replace_range.start.max(replace_range.end));
            let existing = rendered_before.get(s..e).unwrap_or("");
            if existing == text {
                e
            } else {
                let common = common_prefix_bytes(existing, text);
                self.doc
                    .replace_in_leaf_silent(addr, (s + common)..e, &text[common..])
            }
        };
        let rendered_after = self.doc.leaf_rendered_text(addr);
        let end = clamp_str_boundary(&rendered_after, raw_end);
        let start = if text.is_empty() {
            end
        } else {
            let cand = end.saturating_sub(text.len());
            if rendered_after.get(cand..end) == Some(text) {
                cand
            } else {
                clamp_str_boundary(&rendered_after, pre_start.min(end))
            }
        };

        let marked = (!text.is_empty() && start < end).then_some(start..end);
        self.asr.anchor = Some(DictationAnchor {
            tab_id,
            leaf: addr,
            marked_chars: if marked.is_some() { text.chars().count() } else { 0 },
            marked_range: marked,
            doc_revision: self.doc.revision,
        });
        // 保持 Plume 原生 `SPRING_CARET` 亚像素光标滑行，不强行 snap，逐字打字丝滑跟手
        self.place_caret(addr, Caret::upstream(end), false);
        self.schedule_caret_reveal(window, cx);
    }

    /// 核验锚点是否因用户点走光标、选中文字或修改文档而失配。失配时已写入的未定稿文字留在原处
    /// 并记下字数，在新光标处重新锚定，之后只写这句话新增的部分。返回是否仍然对齐。
    fn realign_dictation_anchor(&mut self, tab_id: u64, addr: LeafAddr) -> bool {
        let caret = self.cursor_head.index;
        let selecting = self.anchor_leaf.is_some() || self.cursor_anchor != caret;
        let aligned = self.asr.anchor.as_ref().is_some_and(|a| {
            a.matches(tab_id, Some(addr), self.doc.revision)
                && a.marked_range.as_ref().is_none_or(|r| !selecting && r.end == caret)
        });
        if !aligned {
            // 说话途中选中文字多半是要复制，收起选区再写，不能把选中的内容替换掉
            if selecting && self.asr.anchor.is_some() {
                self.place_caret(addr, self.cursor_head, false);
            }
            self.asr.solidified_chars += self.asr.anchor.as_ref().map_or(0, |a| a.marked_chars);
            self.asr.anchor = Some(DictationAnchor {
                tab_id,
                leaf: addr,
                marked_range: None,
                marked_chars: 0,
                doc_revision: self.doc.revision,
            });
        }
        aligned
    }

    fn apply_dictation_commit(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return;
        }
        match self.asr.target {
            DictationTarget::Document => {}
            DictationTarget::Captions => {
                self.commit_caption(text);
                return;
            }
            DictationTarget::Whiteboard => {
                let stopping = self.asr.stopping;
                if let Some(active) = &self.whiteboard_editor {
                    active
                        .session
                        .update(cx, |s, cx| s.voice_commit(text, stopping, window, cx));
                }
                return;
            }
        }
        if self.mode == EditorViewMode::SourceCode {
            self.ensure_source_loaded(window, cx);
            let s = text.to_string();
            self.source_editor
                .update(cx, |ed, cx| ed.replace(s, window, cx));
            return;
        }

        let Some(tab_id) = self.tabs.get(self.active_tab).map(|t| t.id) else {
            return;
        };
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let aligned = self.realign_dictation_anchor(tab_id, addr);
        let skip = self.asr.solidified_chars;
        // 定稿可能只覆盖这句话的前半段，剩下的字数留给后面的定稿去扣
        self.asr.solidified_chars = skip.saturating_sub(text.chars().count());
        // 停止时整句已写在原处，之后光标又动过：不再往新位置补标点
        if self.asr.stopping && !aligned && skip > 0 {
            return;
        }
        let text = skip_chars(text, skip);
        let marked = self.asr.anchor.as_mut().and_then(|a| {
            a.marked_chars = 0;
            a.marked_range.take()
        });
        if text.is_empty() && marked.is_none() {
            return;
        }
        let composing = marked.is_some();
        let replace_range = marked.unwrap_or_else(|| self.selected_byte_range());

        let (caret, _) = self
            .doc
            .type_in_leaf(addr, replace_range, text, false, composing);
        self.place_caret(addr, Caret::upstream(caret), false);
        self.asr.anchor = Some(DictationAnchor {
            tab_id,
            leaf: addr,
            marked_range: None,
            marked_chars: 0,
            doc_revision: self.doc.revision,
        });
        self.refresh_search(cx);
        self.schedule_caret_reveal(window, cx);
    }

    pub(in crate::workspace) fn toggle_dictation_pause(&mut self, cx: &mut Context<Self>) {
        if let DictationPhase::Listening { paused, .. } = &self.asr.phase {
            self.asr_service.set_paused(!*paused);
            cx.notify();
        }
    }

    /// 停止听写。已识别的文字先整句写进正文，锚点留到末句定稿到达后再清，定稿会原地替换它。
    pub(in crate::workspace) fn stop_dictation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.asr_service.stop();
        if self.asr.is_dictating() {
            let pending = self.asr.reveal.target.clone();
            if !pending.is_empty() {
                self.apply_dictation_partial(&pending, window, cx);
            }
            self.asr.stopping = true;
            self.asr.stream_ticker_running = false;
            self.asr.phase = DictationPhase::Idle;
            self.refocus_whiteboard(window, cx);
        }
        cx.notify();
    }

    /// 浮条上的按钮带走过焦点：白板听写结束后还回去，接着能打字。
    fn refocus_whiteboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asr.target == DictationTarget::Whiteboard
            && let Some(active) = &self.whiteboard_editor
        {
            active.session.update(cx, |s, cx| s.voice_focus(window, cx));
        }
    }

    /// 未定稿的文字不进正文，只在浮条里预览，定稿时才写入（源码模式、白板的评论框）。
    pub(in crate::workspace) fn dictation_previews_in_bar(&self, cx: &gpui_kit::App) -> bool {
        match self.asr.target {
            DictationTarget::Document => self.mode == EditorViewMode::SourceCode,
            DictationTarget::Whiteboard => self
                .whiteboard_editor
                .as_ref()
                .is_some_and(|active| active.session.read(cx).voice_in_comment()),
            DictationTarget::Captions => false,
        }
    }

    /// 马上要离开当前文档：把已识别的文字就地写完并结束听写，不再等末句定稿。
    pub(in crate::workspace) fn finish_dictation_in_place(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.asr.is_dictating() && !self.asr.stopping {
            return;
        }
        self.asr_service.stop();
        let pending = self.asr.reveal.target.clone();
        if !pending.is_empty() {
            if self.dictation_previews_in_bar(cx) {
                self.apply_dictation_commit(&pending, window, cx);
            } else {
                self.apply_dictation_partial(&pending, window, cx);
            }
        }
        self.asr.next_session_gen();
        self.asr.reset_writing();
        if self.asr.phase.is_active() {
            self.asr.phase = DictationPhase::Idle;
        }
        cx.notify();
    }

    /// 每帧渲染前核对：离开了听写所在的界面，或者字幕关了、白板里没有在输入文字了，麦克风就不能继续开着。
    pub(in crate::workspace) fn sync_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.asr.target;
        let here = self.dictation_screen() == Some(target);
        let writable = match target {
            DictationTarget::Document => true,
            DictationTarget::Captions => self.captions_on(),
            DictationTarget::Whiteboard => self
                .whiteboard_editor
                .as_ref()
                .is_some_and(|active| active.session.read(cx).voice_ready()),
        };
        if !here || !writable {
            self.finish_dictation_in_place(window, cx);
        }
        // 缺模型、出错的提示留在白板和字幕里，不带回文档
        if !here && target != DictationTarget::Document {
            self.asr.target = DictationTarget::Document;
            self.asr.phase = DictationPhase::Idle;
        }
        let bar = self.asr.bar_should_show(DictationTarget::Whiteboard);
        let listening = self.asr.target == DictationTarget::Whiteboard && self.asr.is_dictating();
        if let Some(active) = &self.whiteboard_editor {
            active.session.update(cx, |s, _| s.set_voice_state(bar, listening));
        }
    }

    pub(in crate::workspace) fn dismiss_dictation_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asr.is_dictating() {
            self.stop_dictation(window, cx);
        }
        self.asr.phase = DictationPhase::Idle;
        self.refocus_whiteboard(window, cx);
        cx.notify();
    }

    /// 切换默认识别语种；若正在听写则平滑切换到新语种。
    pub(in crate::workspace) fn set_asr_language(
        &mut self,
        lang: AsrLanguage,
        restart_if_listening: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_active = self.asr.is_dictating();
        let was_needs = matches!(self.asr.phase, DictationPhase::NeedsModel(_));
        if self.prefs.asr_language != lang {
            self.prefs.asr_language = lang;
            storage::save_prefs(&self.prefs);
        }
        if restart_if_listening && (was_active || was_needs) {
            self.start_dictation(window, cx);
        } else {
            cx.notify();
        }
    }

    /// 从编辑区听写浮条跳转到「设置 → 语音输入」，记下来路供装完模型后一键返回。
    pub(in crate::workspace) fn open_voice_settings_from_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.asr.return_to_editor = !self.show_home;
        self.dismiss_dictation_bar(window, cx);
        self.open_settings_page(Some(SettingsPage::Voice), window, cx);
    }

    /// 后台刷新本机可用麦克风列表（避免在渲染帧里做 COM 枚举）。
    #[cfg(windows)]
    pub(in crate::workspace) fn refresh_mic_devices(&mut self, cx: &mut Context<Self>) {
        if self.asr.mic_refreshing {
            return;
        }
        self.asr.mic_refreshing = true;
        cx.spawn(async move |weak, cx| {
            let list = cx
                .background_executor()
                .spawn(async move {
                    crate::platform::audio::enumerate_audio_devices(
                        crate::platform::audio::AudioEndpointKind::Capture,
                    )
                    .unwrap_or_default()
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.asr.mic_refreshing = false;
                this.asr.mic_devices = Some(list);
                cx.notify();
            });
        })
        .detach();
    }

    /// 在后台下载缺失的模型（支持单模型或语种完整包），支持进度条与取消。
    #[cfg(windows)]
    pub(in crate::workspace) fn start_download_asr_models(
        &mut self,
        target: AsrDownloadTarget,
        auto_start_lang: Option<AsrLanguage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asr.download.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.asr.download = Some(AsrDownloadState {
            target,
            pct: 0,
            cancel: Arc::clone(&cancel),
            auto_start_lang,
            auto_target: self.asr.target,
        });
        self.asr.download_error = None;
        cx.notify();

        let (pct_tx, mut pct_rx) = futures::channel::mpsc::unbounded::<u8>();
        cx.spawn_in(window, async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some(pct) = pct_rx.next().await {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(dl) = &mut this.asr.download
                        && dl.pct != pct
                    {
                        dl.pct = pct;
                        cx.notify();
                    }
                });
            }
        })
        .detach();

        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut last_pct = 0u8;
                    match target {
                        AsrDownloadTarget::Single(id) => {
                            models::download_model_with_progress(id, cancel, move |done, total| {
                                let pct = total
                                    .filter(|&t| t > 0)
                                    .map_or(0, |t| ((done.saturating_mul(100)) / t).min(99) as u8);
                                if pct != last_pct {
                                    last_pct = pct;
                                    let _ = pct_tx.unbounded_send(pct);
                                }
                            })
                            .map(|_| ())
                        }
                        AsrDownloadTarget::Language(lang) => {
                            models::ensure_language_models_with_progress(lang, cancel, move |p| {
                                if p.overall_pct != last_pct {
                                    last_pct = p.overall_pct;
                                    let _ = pct_tx.unbounded_send(p.overall_pct);
                                }
                            })
                        }
                    }
                })
                .await;

            let _ = weak.update_in(cx, |this, window, cx| {
                // 只在发起下载的那一处接着听写，人已经去了别处就算了
                let screen = this.dictation_screen();
                let auto_lang = this
                    .asr
                    .download
                    .take()
                    .filter(|d| Some(d.auto_target) == screen)
                    .filter(|_| screen != Some(DictationTarget::Captions) || this.captions_on())
                    .and_then(|d| d.auto_start_lang);
                let locale = Self::locale(cx);
                match res {
                    Ok(()) => {
                        this.asr.download_error = None;
                        window.push_notification(
                            Notification::success(locale.text("asr_model_installed_notice")),
                            cx,
                        );
                        // 从会议页发起的下载：模型齐了就接着开始录音
                        if this
                            .meeting
                            .as_ref()
                            .is_some_and(|m| matches!(m.phase, MeetingPhase::NeedsModel(_)))
                            && models::is_language_ready(this.prefs.asr_language)
                        {
                            this.meeting_start_recording(window, cx);
                        }
                        this.run_transcribe(window, cx);
                        if let Some(lang) = auto_lang {
                            this.prefs.asr_language = lang;
                            this.start_dictation(window, cx);
                        }
                    }
                    Err(err) if models::is_download_cancelled(&err) => {
                        this.asr.download_error = None;
                    }
                    Err(err) => {
                        // 听写浮条和会议页没有地方显示错误，统一弹通知并指出可以本地导入
                        let msg = locale.format("asr_download_failed_notice", "reason", &err.to_string());
                        window.push_notification(Notification::error(msg), cx);
                        this.asr.download_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn cancel_asr_download(&mut self, cx: &mut Context<Self>) {
        if let Some(dl) = &self.asr.download {
            dl.cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// 手动选择本地 `.tzf`/`.tzf.gz`/`.onnx`/`.onnx.gz` 导入安装。
    pub(in crate::workspace) fn import_local_asr_model(
        &mut self,
        id: AsrModelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = Self::locale(cx).text("settings_asr_import");
        let dialog = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move { models::import_model_from_path(id, &path) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match res {
                    Ok(_) => {
                        this.asr.download_error = None;
                        window.push_notification(
                            Notification::success(locale.text("asr_model_installed_notice")),
                            cx,
                        );
                    }
                    Err(err) => {
                        this.asr.download_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 删除指定离线模型（先尝试卸载内存中缓存的权重，避免 Windows 文件占用锁）。
    pub(in crate::workspace) fn remove_asr_model(
        &mut self,
        id: AsrModelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asr.is_dictating() {
            self.stop_dictation(window, cx);
        }
        self.asr_service.unload_if_idle();
        match models::remove_model(id) {
            Ok(()) => {
                self.asr.download_error = None;
                window.push_notification(
                    Notification::success(Self::locale(cx).text("asr_model_removed_notice")),
                    cx,
                );
            }
            Err(err) => {
                self.asr.download_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    /// 供 `MemoryLifecycleState`（空闲主页、窗口失焦、窗口最小化）调用：非录音时卸载后台模型权重归还内存。
    pub(in crate::workspace) fn unload_asr_if_idle(&self) {
        if !self.asr.is_dictating() {
            self.asr_service.unload_if_idle();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_doc_context_gathers_title_headings_and_nearby_paragraphs() {
        let md = "---\ntitle: Plume 架构\ntags: [GPUI, tinyasr]\n---\n\n# 会议纪要\n\n## WASAPI 采集\n\n第一段测试正文。\n\n第二段讨论 Mermaid 与 Rust。\n";
        let doc = RichDoc::from_markdown(md, None);
        let ctx = extract_doc_context(&doc, Some(LeafAddr::Block(doc.blocks.len() - 1)));
        assert!(ctx.title.contains("会议纪要"));
        assert!(ctx.headings_and_terms.contains("WASAPI 采集"));
        assert!(ctx.headings_and_terms.contains("tinyasr"));
        assert!(ctx.nearby_text.contains("Mermaid"));
    }

    #[test]
    fn combine_partial_text_handles_cjk_and_latin() {
        assert_eq!(combine_partial_text("今天", "开会"), "今天开会");
        assert_eq!(combine_partial_text("Hello", "world"), "Hello world");
        assert_eq!(combine_partial_text("", "测试"), "测试");
        assert_eq!(combine_partial_text("测试", ""), "测试");
    }
}
