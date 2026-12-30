//! 块级插入命令、斜杠 `/` 菜单过滤与执行、自定义 Emoji 选择器联动。

use std::ops::Range;

use gpui_kit::{App, Context, Focusable, Pixels, Point, Window, point, px};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;

use crate::markdown::emoji;
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, RichText, clamp_str_boundary};
use crate::markdown::style::AlertKind;
use crate::storage;
use crate::ui::i18n::Locale;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{
    EditorViewMode, EmojiPickerState, EmojiTarget, InsertEdge, OverlayKind, SLASH_COMMON_INDICES,
    SLASH_GRID_INDICES, SLASH_SPECS, SlashKind, mermaid_template_source,
};

impl MarkdownWorkspace {
    /// 清理旧版本删换行时留在块末尾的 `\` 和 `<br`，说明清理了几处；一步撤销
    pub(in crate::workspace) fn remove_stray_breaks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = if self.source_editor_live() {
            // 源码模式以编辑器里的文字为准，文档随后跟着解析。只替换变了的那一段，是一步撤销
            let old = self.source_editor.read(cx).text().to_string();
            let mut doc = RichDoc::from_markdown(&old, None);
            let count = doc.remove_stray_breaks();
            if let Some((range, text)) = changed_span(&old, &doc.to_markdown()).filter(|_| count > 0) {
                self.replace_in_source(vec![(range, text.to_string())], window, cx);
            }
            count
        } else {
            self.sync_doc_cursor();
            let count = self.doc.remove_stray_breaks();
            self.clamp_cursor_after_doc_change();
            self.refresh_search(cx);
            count
        };
        if count == 0 {
            return;
        }
        window.push_notification(
            Notification::success(Self::locale(cx).format("stray_breaks_removed", "count", &count)),
            cx,
        );
        cx.notify();
    }

    /// 插入新块后将光标定位到 `addr` 开头并恢复编辑器焦点；
    /// 仅在光标超出当前视口时微调滚动，绝不强制把新块顶到视口顶部。
    pub(in crate::workspace) fn focus_inserted_leaf(
        &mut self,
        addr: LeafAddr,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.place_caret(addr, Caret::new(0), false);
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
    }

    /// 源码模式下直接把 Markdown 片段插进源码编辑器；返回 `true` 表示已在源码模式处理完毕。
    pub(in crate::workspace) fn insert_source_snippet(&mut self, snippet: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mode == EditorViewMode::Wysiwyg {
            return false;
        }
        let text = snippet.to_string();
        self.ensure_source_loaded(window, cx);
        self.source_editor.update(cx, |s, cx| {
            s.insert(text, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
        true
    }

    pub(in crate::workspace) fn insert_alert(&mut self, kind: AlertKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            let sample = Self::locale(cx).text("alert_sample");
            let tag = kind.label();
            self.insert_source_snippet(&format!("\n> [!{tag}]\n> {sample}\n"), window, cx);
            return;
        }
        let idx = self.current_block_index();
        let sample = Self::locale(cx).text("alert_sample").to_string();
        let next = self.doc.insert_alert_block(idx, kind, &sample);
        self.trigger_flow_expand(next, Some(48.0), cx);
        self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_source_snippet("\n```rust\n\n```\n", window, cx) {
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_code_block(idx, "rust");
        self.trigger_flow_expand(next, Some(56.0), cx);
        self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_mermaid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            let tpl = mermaid_template_source("flow");
            self.insert_source_snippet(&format!("\n```mermaid\n{tpl}\n```\n"), window, cx);
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_mermaid_block(idx);
        self.trigger_flow_expand(next, Some(64.0), cx);
        self.place_caret(LeafAddr::Block(next), Caret::new(0), false);
        if let Some(RichBlock::CodeBlock { id, code, .. }) = self.doc.blocks.get(next) {
            let id = *id;
            let code = code.clone();
            self.editing_mermaid_id = Some(id);
            self.with_sync_suppressed(|this| {
                this.mermaid_input.update(cx, |s, cx| {
                    s.set_value(code, window, cx);
                    s.focus(window, cx);
                });
            });
        }
        cx.notify();
    }

    pub(in crate::workspace) fn insert_math_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_source_snippet("\n$$\n\n$$\n", window, cx) {
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_math_block(idx);
        self.trigger_flow_expand(next, Some(48.0), cx);
        self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_table_sized(
        &mut self,
        cols: usize,
        total_rows: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorViewMode::Wysiwyg {
            let cols = cols.clamp(1, 20);
            let body_rows = total_rows.clamp(2, 50) - 1;
            let md = empty_table_source(cols, body_rows);
            self.ensure_source_loaded(window, cx);
            self.source_editor.update(cx, |s, cx| {
                s.insert(md, window, cx);
                s.focus(window, cx);
            });
            cx.notify();
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_table_sized(idx, cols, total_rows);
        self.trigger_flow_expand(next, Some(64.0), cx);
        let addr = LeafAddr::TableCell {
            block: next,
            row: None,
            col: 0,
        };
        self.focus_inserted_leaf(addr, window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_divider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_source_snippet("\n---\n\n", window, cx) {
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_thematic_break(idx);
        self.trigger_flow_expand(next, None, cx);
        self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn apply_block_move(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.current_block_index();
        let neighbor_idx = if up {
            idx.checked_sub(1)
        } else if idx + 1 < self.doc.blocks.len() {
            Some(idx + 1)
        } else {
            None
        };
        let swap_meta = neighbor_idx.and_then(|n_idx| {
            let moved_id = self.doc.blocks.get(idx)?.id();
            let neighbor_id = self.doc.blocks.get(n_idx)?.id();
            let default_h = self.font_size() * 1.85;
            let tops = self.view_cache.block_tops.borrow();
            let span_h = |i: usize| -> f32 {
                match (tops.get(i), tops.get(i + 1)) {
                    (Some(&a), Some(&b)) if (b - a) > 4.0 => b - a,
                    _ => default_h,
                }
            };
            Some((moved_id, span_h(idx), neighbor_id, span_h(n_idx)))
        });
        let moved = if up {
            self.doc.move_block_up(idx)
        } else {
            self.doc.move_block_down(idx)
        };
        if let Some(new_idx) = moved {
            if let Some((moved_id, moved_h, neighbor_id, neighbor_h)) = swap_meta {
                if up {
                    self.animate_block_swap(moved_id, neighbor_h, neighbor_id, -moved_h, cx);
                } else {
                    self.animate_block_swap(moved_id, -neighbor_h, neighbor_id, moved_h, cx);
                }
            }
            // 移动表格/不可编辑块时定位到目标块内首个合法叶子，避免光标落到无效 Block 地址
            let addr = self
                .doc
                .ordered_leaves()
                .into_iter()
                .map(|(_, a)| a)
                .find(|a| a.block_index() == new_idx)
                .unwrap_or(LeafAddr::Block(new_idx));
            self.place_caret(addr, Caret::new(0), false);
            self.clamp_cursor_after_doc_change();
            window.focus(&self.focus_handle, cx);
            self.schedule_caret_reveal(window, cx);
            cx.notify();
        }
    }

    // ---- `/` 斜杠快速插入菜单（6 列基础网格与彩色常用列表） ----

    pub(in crate::workspace) fn filter_slash_indices_for(query: &str, locale: Locale) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            let mut out = Vec::with_capacity(SLASH_GRID_INDICES.len() + SLASH_COMMON_INDICES.len());
            out.extend_from_slice(SLASH_GRID_INDICES);
            out.extend_from_slice(SLASH_COMMON_INDICES);
            return out;
        }
        let mut ranked: Vec<(u8, usize)> = Vec::new();
        for (i, spec) in SLASH_SPECS.iter().enumerate() {
            let label = Self::slash_label(locale, spec.kind).to_lowercase();
            let score = if label.starts_with(&q) {
                0
            } else if spec.keywords.iter().any(|k| k.eq_ignore_ascii_case(&q)) {
                1
            } else if spec
                .keywords
                .iter()
                .any(|k| k.to_lowercase().starts_with(&q))
            {
                2
            } else if label.contains(&q)
                || spec.keywords.iter().any(|k| k.to_lowercase().contains(&q))
            {
                3
            } else {
                continue;
            };
            ranked.push((score, i));
        }
        ranked.sort_by_key(|&(score, idx)| (score, idx));
        ranked.into_iter().map(|(_, idx)| idx).collect()
    }

    pub(in crate::workspace) fn filtered_slash_indices(&self, locale: Locale) -> Vec<usize> {
        let Some(slash) = &self.overlay.slash_menu else {
            return Vec::new();
        };
        Self::filter_slash_indices_for(&slash.query, locale)
    }

    pub(in crate::workspace) fn sync_slash_query_after_edit(&mut self, addr: LeafAddr, caret: usize, cx: &App) {
        let Some((slash_addr, trigger)) = self
            .overlay.slash_menu
            .as_ref()
            .map(|s| (s.addr, s.trigger_offset))
        else {
            return;
        };
        if slash_addr != addr {
            self.overlay.slash_menu = None;
            return;
        }
        let Some(trigger) = trigger else {
            return;
        };
        let text = self.doc.leaf_rendered_text(addr);
        let slash_len = if text.get(trigger..).is_some_and(|s| s.starts_with('/')) {
            1
        } else if text.get(trigger..).is_some_and(|s| s.starts_with('／')) {
            '／'.len_utf8()
        } else {
            self.overlay.slash_menu = None;
            return;
        };
        if caret < trigger + slash_len {
            self.overlay.slash_menu = None;
            return;
        }
        let end = clamp_str_boundary(&text, caret);
        let q = &text[trigger + slash_len..end];
        if q.contains('\n') || q.len() > 24 || (q.contains(' ') && q.len() > 1) {
            self.overlay.slash_menu = None;
            return;
        }
        if let Some(slash) = self.overlay.slash_menu.as_mut() {
            slash.query = q.to_string();
            slash.sub = None;
        }
        let count = self.filtered_slash_indices(Self::locale(cx)).len();
        if let Some(slash) = self.overlay.slash_menu.as_mut() {
            if count == 0 {
                slash.selected = 0;
            } else {
                slash.selected = slash.selected.min(count - 1);
            }
        }
    }

    pub(in crate::workspace) fn insert_alert_with_emoji(
        &mut self,
        kind: AlertKind,
        emoji: Option<String>,
        open_emoji_picker_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorViewMode::Wysiwyg {
            let sample = Self::locale(cx).text("alert_sample");
            let tag = kind.label();
            let header = match emoji.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
                Some(em) => format!("> [!{tag}] {em}"),
                None => format!("> [!{tag}]"),
            };
            self.insert_source_snippet(&format!("\n{header}\n> {sample}\n"), window, cx);
            return;
        }
        let prev_origin = self
            .cursor_leaf
            .and_then(|a| self.doc.leaf_key_for(a))
            .and_then(|k| self.view_cache.geometries.borrow().get(&k).map(|g| g.bounds().origin));
        let idx = self.current_block_index();
        let sample = Self::locale(cx).text("alert_sample").to_string();
        let next = self.doc.insert_alert_with_emoji(idx, kind, emoji, &sample);
        let new_id = self.doc.blocks.get(next).map(RichBlock::id);
        self.trigger_flow_expand(next, Some(48.0), cx);
        self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
        if open_emoji_picker_after
            && let Some(bid) = new_id
        {
            let anchor = prev_origin.unwrap_or_else(|| point(px(320.), px(200.)));
            self.open_emoji_picker(EmojiTarget::AlertBlock(bid), anchor, window, cx);
            return;
        }
        cx.notify();
    }

    pub(in crate::workspace) fn insert_toc(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_source_snippet("\n[TOC]\n\n", window, cx) {
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_toc_block(idx);
        self.trigger_flow_expand(next, Some(56.0), cx);
        // 仅当 TOC 位于文档末尾（下方没有任何块可落标）时才补一个空段落；
        // 若下方已有内容块则直接落标到下一块，不再多插入空白行。
        let focus_addr = if next + 1 < self.doc.blocks.len() {
            let leaves = self.doc.ordered_leaves();
            leaves
                .iter()
                .find(|(_, a)| a.block_index() > next)
                .or_else(|| leaves.iter().rev().find(|(_, a)| a.block_index() < next))
                .map(|(_, a)| *a)
                .unwrap_or(LeafAddr::Block(next + 1))
        } else {
            let pid = self.doc.alloc_id();
            let after = self.doc.insert_block_after(
                next,
                RichBlock::Paragraph {
                    id: pid,
                    content: RichText::default(),
                },
            );
            LeafAddr::Block(after)
        };
        self.focus_inserted_leaf(focus_addr, window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn delete_toc_block_by_id(
        &mut self,
        block_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.doc.blocks.iter().position(|b| b.id() == block_id) else {
            return;
        };
        self.overlay.block_menu = None;
        let del_h = self.measured_block_height(idx);
        let next = self.doc.delete_block(idx);
        self.trigger_flow_collapse(idx, del_h, cx);
        self.place_caret(LeafAddr::Block(next), Caret::new(0), false);
        self.clamp_cursor_after_doc_change();
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_footnote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            let sample = Self::locale(cx).text("footnote_sample");
            let next_num = self.doc.next_footnote_number();
            self.insert_source_snippet(&format!("[^{next_num}]\n\n[^{next_num}]: {sample}\n"), window, cx);
            return;
        }
        let idx = self.current_block_index();
        let sample = Self::locale(cx).text("footnote_sample").to_string();
        let is_empty_para = matches!(
            self.doc.blocks.get(idx),
            Some(RichBlock::Paragraph { content, .. }) if content.is_empty()
        );
        if is_empty_para {
            let next = self.doc.insert_footnote_block(idx, &sample);
            self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
            cx.notify();
            return;
        }
        // 正文非空块中插入脚注：在光标处插入 `[^N]` 引用并在文档底部成对创建对应脚注定义
        let addr = self.cursor_leaf.unwrap_or(LeafAddr::Block(idx));
        let next_num = self.doc.next_footnote_number();
        let label = next_num.to_string();
        let range = self.selected_byte_range();
        let (pos, _) = self.doc.replace_in_leaf(addr, range, &format!("[^{label}]"));
        let _ = self.doc.ensure_footnote_def(&label, &sample);
        self.place_caret(addr, Caret::new(pos), false);
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_html_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_source_snippet("\n<div>\n  \n</div>\n", window, cx) {
            return;
        }
        let idx = self.current_block_index();
        let next = self.doc.insert_html_block(idx);
        self.editing_html_id = self.doc.blocks.get(next).map(RichBlock::id);
        self.trigger_flow_expand(next, Some(56.0), cx);
        self.focus_inserted_leaf(LeafAddr::Block(next), window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn insert_inline_math(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_source_snippet("$E = mc^2$", window, cx) {
            return;
        }
        let addr = self.cursor_leaf.unwrap_or(LeafAddr::Block(0));
        let range = self.selected_byte_range();
        let (pos, _) = self.doc.replace_in_leaf(addr, range, "$E = mc^2$");
        self.place_caret(addr, Caret::new(pos), false);
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn open_emoji_picker(
        &mut self,
        target: EmojiTarget,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 点表情按钮时表情面板刚因为“点了外部”收起：这次点击是想关掉它
        if self.just_dismissed(OverlayKind::Emoji(target)) {
            return;
        }
        self.close_anchored_overlays();
        self.overlay.bump_emoji_anim();
        self.with_sync_suppressed(|this| {
            this.emoji_search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        });
        self.overlay.emoji_picker = Some(EmojiPickerState {
            target,
            category_idx: 0,
            anchor,
        });
        let fh = self.emoji_search_input.focus_handle(cx);
        window.defer(cx, move |window, cx| fh.focus(window, cx));
        cx.notify();
    }

    pub(in crate::workspace) fn apply_picked_emoji(
        &mut self,
        glyph: &str,
        record: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.overlay.emoji_picker.take() else {
            return;
        };
        if record {
            self.prefs.record_emoji(glyph);
            storage::save_prefs(&self.prefs);
        }
        match picker.target {
            EmojiTarget::Inline(addr, offset) => {
                let text = self.doc.leaf_rendered_text(addr);
                let pos = clamp_str_boundary(&text, offset);
                let (new_pos, _) = self.doc.replace_in_leaf(addr, pos..pos, glyph);
                self.place_caret(addr, Caret::new(new_pos), false);
                window.focus(&self.focus_handle, cx);
                self.schedule_caret_reveal(window, cx);
            }
            EmojiTarget::AlertBlock(block_id) => {
                if let Some(idx) = self.doc.blocks.iter().position(|b| b.id() == block_id) {
                    let next_emoji = if glyph.is_empty() {
                        None
                    } else {
                        Some(glyph.to_string())
                    };
                    self.doc.set_alert_emoji(idx, next_emoji);
                }
                window.focus(&self.focus_handle, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::workspace) fn insert_custom_emoji_callout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let em = emoji::random_emoji(self.overlay.next_emoji_seed(1)).to_string();
        self.insert_alert_with_emoji(AlertKind::Tip, Some(em), true, window, cx);
    }

    pub(in crate::workspace) fn execute_slash_kind(&mut self, kind: SlashKind, window: &mut Window, cx: &mut Context<Self>) {
        self.execute_slash_kind_sized(kind, None, window, cx);
    }

    pub(in crate::workspace) fn execute_slash_kind_sized(
        &mut self,
        kind: SlashKind,
        table_size: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slash = self.overlay.slash_menu.take();
        let caret_anchor = self
            .cursor_leaf
            .and_then(|a| self.doc.leaf_key_for(a))
            .and_then(|k| {
                let geoms = self.view_cache.geometries.borrow();
                let g = geoms.get(&k)?;
                let p = g.position_for_index(self.cursor_head.index);
                Some(point(p.x, p.y + g.line_height().max(px(20.)) + px(4.)))
            })
            .unwrap_or_else(|| point(px(300.), px(200.)));

        if let Some(s) = slash {
            if let Some(trigger) = s.trigger_offset {
                let text = self.doc.leaf_rendered_text(s.addr);
                let end = clamp_str_boundary(&text, self.cursor_head.index).max(trigger);
                if trigger < end {
                    let (pos, _) = self.doc.replace_in_leaf(s.addr, trigger..end, "");
                    self.place_caret(s.addr, Caret::new(pos), false);
                }
            } else {
                self.place_caret(s.addr, Caret::new(0), false);
            }
        }

        let idx = self.current_block_index();
        match kind {
            SlashKind::Paragraph => self.doc.set_heading_level(idx, 0),
            SlashKind::Heading(level) => self.doc.set_heading_level(idx, level),
            SlashKind::Bullet => self.doc.toggle_bullet_list(idx),
            SlashKind::Ordered => self.doc.toggle_ordered_list(idx),
            SlashKind::Task => self.doc.toggle_task_list(idx),
            SlashKind::Quote => self.doc.toggle_blockquote(idx),
            SlashKind::CalloutMenu => {
                self.insert_alert(AlertKind::Tip, window, cx);
                return;
            }
            SlashKind::Alert(ak) => {
                self.insert_alert(ak, window, cx);
                return;
            }
            SlashKind::AlertEmoji => {
                let em = emoji::random_emoji(self.overlay.next_emoji_seed(1)).to_string();
                self.insert_alert_with_emoji(AlertKind::Tip, Some(em), true, window, cx);
                return;
            }
            SlashKind::Emoji => {
                let addr = self.cursor_leaf.unwrap_or(LeafAddr::Block(idx));
                self.open_emoji_picker(
                    EmojiTarget::Inline(addr, self.cursor_head.index),
                    caret_anchor,
                    window,
                    cx,
                );
                return;
            }
            SlashKind::CodeBlock => {
                self.insert_code_block(window, cx);
                return;
            }
            SlashKind::Mermaid => {
                self.insert_mermaid(window, cx);
                return;
            }
            SlashKind::Whiteboard => {
                self.insert_whiteboard(window, cx);
                return;
            }
            SlashKind::MathBlock => {
                self.insert_math_block(window, cx);
                return;
            }
            SlashKind::InlineMath => {
                self.insert_inline_math(window, cx);
                return;
            }
            SlashKind::Table => {
                if let Some((cols, rows)) = table_size {
                    self.insert_table_sized(cols, rows, window, cx);
                } else {
                    self.open_table_dialog(window, cx);
                }
                return;
            }
            SlashKind::ImageLocal => {
                self.insert_image_dialog(window, cx);
                return;
            }
            SlashKind::ImageUrl => {
                self.open_image_url_dialog(window, cx);
                return;
            }
            SlashKind::VideoLocal => {
                self.insert_video_dialog(window, cx);
                return;
            }
            SlashKind::Divider => {
                self.insert_divider(window, cx);
                return;
            }
            SlashKind::Link => {
                self.open_link_dialog(window, cx);
                return;
            }
            SlashKind::Toc => {
                self.insert_toc(window, cx);
                return;
            }
            SlashKind::Footnote => {
                self.insert_footnote(window, cx);
                return;
            }
            SlashKind::HtmlBlock => {
                self.insert_html_block(window, cx);
                return;
            }
            SlashKind::VoiceDictation => {
                self.toggle_dictation(window, cx);
                return;
            }
        }
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    /// 在指定块上方或下方插入任意块（供左侧块菜单「在上方添加 >」与「在下方添加 >」共用）。
    pub(in crate::workspace) fn insert_kind_adjacent_to_block(
        &mut self,
        anchor_idx: usize,
        edge: InsertEdge,
        kind: SlashKind,
        table_size: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay.block_menu = None;
        let clamped = anchor_idx.min(self.doc.blocks.len().saturating_sub(1));
        match edge {
            InsertEdge::Above => {
                // 先在目标块上方插入一个空段落作为落点，所有块类型均会原地替换该空段落（避免残余空行，且支持锚点为第 0 块）。
                let pid = self.doc.alloc_id();
                let p_idx = self.doc.insert_block_before(
                    clamped,
                    RichBlock::Paragraph {
                        id: pid,
                        content: RichText::default(),
                    },
                );
                self.trigger_flow_expand(p_idx, None, cx);
                self.place_caret(LeafAddr::Block(p_idx), Caret::new(0), false);
                self.execute_slash_kind_sized(kind, table_size, window, cx);
            }
            InsertEdge::Below => match kind {
                SlashKind::Paragraph
                | SlashKind::Heading(_)
                | SlashKind::Bullet
                | SlashKind::Ordered
                | SlashKind::Task
                | SlashKind::Quote
                | SlashKind::InlineMath
                | SlashKind::Emoji => {
                    let pid = self.doc.alloc_id();
                    let p_idx = self.doc.insert_block_after(
                        clamped,
                        RichBlock::Paragraph {
                            id: pid,
                            content: RichText::default(),
                        },
                    );
                    self.trigger_flow_expand(p_idx, None, cx);
                    let addr = LeafAddr::Block(p_idx);
                    self.place_caret(addr, Caret::new(0), false);
                    self.execute_slash_kind_sized(kind, table_size, window, cx);
                }
                _ => {
                    self.place_caret(LeafAddr::Block(clamped), Caret::new(0), false);
                    self.execute_slash_kind_sized(kind, table_size, window, cx);
                }
            },
        }
    }

    // ---- WYSIWYG 鼠标命中与拖拽选区 ----

}

/// `old` 改成 `new` 要换掉的那一段和换上的文字；两者相同返回 `None`
fn changed_span<'a>(old: &str, new: &'a str) -> Option<(Range<usize>, &'a str)> {
    if old == new {
        return None;
    }
    let same = |a: &mut dyn Iterator<Item = char>, b: &mut dyn Iterator<Item = char>| -> usize {
        a.zip(b).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum()
    };
    let head = same(&mut old.chars(), &mut new.chars());
    let tail = same(&mut old[head..].chars().rev(), &mut new[head..].chars().rev());
    Some((head..old.len() - tail, &new[head..new.len() - tail]))
}

/// 源码模式插入的空表格
fn empty_table_source(cols: usize, body_rows: usize) -> String {
    let row = format!("|{}\n", "  |".repeat(cols));
    let sep = format!("|{}\n", " --- |".repeat(cols));
    format!("\n{row}{sep}{}", row.repeat(body_rows))
}

#[cfg(test)]
mod tests {
    use super::{changed_span, empty_table_source};
    use crate::markdown::richtext::{RichBlock, RichDoc};
    use crate::ui::i18n::Locale;
    use crate::workspace::MarkdownWorkspace;
    use crate::workspace::types::{SLASH_SPECS, SlashKind};

    #[test]
    fn callouts_are_found_by_their_old_name_too() {
        for locale in [Locale::Chinese, Locale::English] {
            for query in ["提示块", "高亮块", "tishikuai", "gaoliangkuai", "callout"] {
                let found = MarkdownWorkspace::filter_slash_indices_for(query, locale);
                assert!(found.first().is_some_and(|&i| SLASH_SPECS[i].kind == SlashKind::CalloutMenu), "{query} {locale:?}");
            }
        }
    }

    #[test]
    fn changed_span_covers_only_the_difference() {
        assert_eq!(changed_span("甲\\\n乙\\\n", "甲\n乙\n"), Some((3..9, "\n乙")));
        assert_eq!(changed_span("aa\\", "aa"), Some((2..3, "")));
        assert_eq!(changed_span("aaa", "aa"), Some((2..3, "")));
        assert_eq!(changed_span("a", "a"), None);
    }

    #[test]
    fn table_inserted_in_source_mode_is_a_table() {
        for (cols, body) in [(1, 1), (3, 2)] {
            let doc = RichDoc::from_markdown(&empty_table_source(cols, body), None);
            let [RichBlock::Table { headers, rows, .. }] = doc.blocks.as_slice() else {
                panic!("expected one table, got {:?}", doc.blocks);
            };
            assert_eq!((headers.len(), rows.len()), (cols, body));
        }
    }
}
