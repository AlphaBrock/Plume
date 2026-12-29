//! 鼠标点选/拖拽选区、行内格式切换、图片与文本复制/剪切/智能粘贴。

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::{
    App, ClipboardEntry, ClipboardItem, Context, Focusable, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Window, px,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{
    HARD_BREAK, IMAGE_ATOM_CHAR, IMAGE_ATOM_LEN, InlineFormat, LeafAddr, RichBlock, RichText,
    clamp_str_boundary, grid_from_markdown, grid_from_sheet_text, grid_from_tsv, is_image_extension,
    is_video_extension, single_cell_text, word_range_in,
};
use crate::markdown::html_to_md::{escape_inline_text, escape_plain_text, format_link_url};
use crate::markdown::TableAlign;
use crate::media::{image_cache, mermaid_engine};
use crate::media::vector_view::VectorView;
use crate::platform::clipboard_html::ClipboardHtml;
use crate::{platform, storage};
use crate::ui::wysiwyg::hit_test_leaves;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editing::paste_kind::{ClipboardParts, PasteKind};
use crate::workspace::ops::media_ops::PastedImage;
use crate::workspace::types::EditorViewMode;

fn clipboard_html() -> Option<ClipboardHtml> {
    #[cfg(windows)]
    return platform::clipboard_html::read_clipboard_html();
    #[cfg(not(windows))]
    None
}

/// 剪贴板里真正的文字；[`ClipboardItem::text`] 在只有文件时会给出路径
fn clipboard_text(item: &ClipboardItem) -> Option<&str> {
    item.entries().iter().find_map(|entry| match entry {
        ClipboardEntry::String(text) => Some(text.text().as_str()),
        _ => None,
    })
}

fn clipboard_kind(item: &ClipboardItem, html: Option<&ClipboardHtml>, raw_block: bool) -> PasteKind {
    let is_media = |path: &std::path::PathBuf| {
        path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| is_image_extension(ext) || is_video_extension(ext))
    };
    let mut parts = ClipboardParts {
        text: clipboard_text(item),
        html: html.map(|html| html.fragment.as_str()),
        ..Default::default()
    };
    for entry in item.entries() {
        match entry {
            ClipboardEntry::Image(_) => parts.image = true,
            ClipboardEntry::ExternalPaths(paths) => parts.media_files |= paths.paths().iter().any(is_media),
            _ => {}
        }
    }
    parts.kind(raw_block)
}

/// 地址写进 Markdown 再读回来是什么样：空格、括号可能转义过，上传完要靠它找到图
fn url_in_document(url: &str) -> String {
    let parsed = RichText::from_markdown(&format!("![]({})", format_link_url(url)));
    parsed.image_urls().pop().unwrap_or_else(|| url.to_string())
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn on_wysiwyg_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.cancel_smooth_scroll();
        self.overlay.slash_menu = None;
        self.overlay.fence_menu = None;
        self.overlay.block_menu = None;
        self.overlay.emoji_picker = None;
        self.overlay.emoji_autocomplete = None;
        self.table_resize_block_id = None;
        self.table_resize_hover = None;
        self.editing_code_lang_id = None;
        // 表格行列把手、插入点优先
        if self.table_ui_mouse_down(event, window, cx) {
            self.dismiss_footnote_popover();
            return;
        }
        let prev_table_sel = self.table_ui.sel.take();
        self.table_ui.press_cell = None;
        if prev_table_sel.is_some() {
            cx.notify();
        }
        let ordered = self.doc.ordered_leaves();
        let geoms = self.view_cache.geometries.borrow();

        // 点击文档最底部空白区且末块非空段落时，自动在末尾追加可编辑空段落
        // （虚拟化后视口里不一定画到了文档末尾：最后一个叶子有排版才算）
        let last_leaf_drawn = ordered.last().is_some_and(|(k, _)| geoms.contains_key(k));
        let max_bottom = geoms
            .values()
            .map(|g| g.bounds().bottom())
            .fold(px(0.0), |a, b| a.max(b));
        if last_leaf_drawn && event.position.y > max_bottom + px(28.0)
            && !matches!(self.doc.blocks.last(), Some(RichBlock::Paragraph { content, .. }) if content.is_empty())
        {
            drop(geoms);
            self.dismiss_footnote_popover();
            let new_idx = self.doc.append_trailing_paragraph();
            self.selected_image = None;
            self.place_caret(LeafAddr::Block(new_idx), Caret::new(0), false);
            cx.notify();
            return;
        }

        let table_align = |block_idx: usize, col: usize| match self.doc.blocks.get(block_idx) {
            Some(RichBlock::Table { alignments, .. }) => {
                alignments.get(col).copied().unwrap_or(TableAlign::None)
            }
            _ => TableAlign::None,
        };
        let hit = hit_test_leaves(&geoms, &ordered, table_align, event.position);
        let Some((leaf_key, caret)) = hit else {
            return;
        };
        let Some(addr) = self.doc.locate_leaf(leaf_key) else {
            return;
        };

        // 检测任务列表复选框点击
        if let LeafAddr::Block(idx) = addr
            && matches!(self.doc.blocks.get(idx), Some(RichBlock::TaskListItem { .. }))
            && let Some(geom) = geoms.get(&leaf_key)
            && event.position.x < geom.bounds().left()
        {
            drop(geoms);
            self.toggle_task_checked(idx, cx);
            return;
        }

        // 检测内联原子（脚注胶囊 / 图片）点击；与悬停命中保持像素级一致
        let atom_range = geoms.get(&leaf_key).and_then(|g| g.atom_at(event.position));
        drop(geoms);

        if let Some((fn_leaf_key, fn_addr, fn_range, fn_label)) =
            self.footnote_atom_hit_at(event.position)
            && !fn_label.is_empty()
        {
            if (event.modifiers.control || event.modifiers.platform)
                && let Some((def_idx, ..)) = self.doc.find_footnote_def(&fn_label)
            {
                self.dismiss_footnote_popover();
                let target = LeafAddr::Block(def_idx);
                self.selected_image = None;
                self.place_caret(target, Caret::new(0), false);
                self.smooth_scroll_to_leaf(target, window, cx);
                cx.notify();
                return;
            }
            if event.click_count >= 2 {
                self.dismiss_footnote_popover();
                let def_id = self.doc.find_footnote_def(&fn_label).map(|(_, id, ..)| id);
                self.open_footnote_dialog(def_id, fn_label, window, cx);
                cx.notify();
                return;
            }
            // 单击脚注胶囊：保持胶囊渲染态并固定/切换带箭头批注浮层，
            // 仅在移至脚注右侧（输入光标区）点击或方向键进入时展开 `[^label]` 输入态。
            self.selected_image = None;
            self.dragging = false;
            // 同一胶囊已固定就收起，否则固定显示它的浮层
            self.footnote
                .click_pill(fn_leaf_key, fn_addr, fn_range, fn_label);
            cx.notify();
            return;
        }

        self.dismiss_footnote_popover();

        if let Some(range) = atom_range {
            if let Some(rt) = self.doc.leaf_rich_text(addr)
                && let Some((piece_idx, alt, url)) = rt.image_at(range.start)
            {
                let alt_s = alt.to_string();
                let url_s = url.to_string();
                let zoom_alt = alt_s.clone();
                let zoom_url = url_s.clone();
                self.select_image_atom(addr, piece_idx, range, alt_s, url_s, window, cx);
                if event.click_count >= 2 {
                    self.open_image_lightbox(zoom_url, zoom_alt, window, cx);
                }
                cx.notify();
                return;
            }
        } else {
            self.selected_image = None;
        }

        if event.click_count >= 3 {
            // 三击选中整段
            self.collapse_expanded_block_keeping_viewport(Some(addr.block_index()));
            let len = self.doc.leaf_rendered_text(addr).len();
            self.cursor_leaf = Some(addr);
            self.anchor_leaf = None;
            self.cursor_anchor = 0;
            self.cursor_head = Caret::new(len);
            self.dragging = false;
            self.sync_doc_cursor();
            self.reset_caret_blink();
        } else if event.click_count == 2 {
            // 双击选中单词
            self.collapse_expanded_block_keeping_viewport(Some(addr.block_index()));
            let range = if let Some(rt) = self.doc.leaf_rich_text(addr) {
                rt.word_range_at(caret.index)
            } else {
                let text = self.doc.leaf_rendered_text(addr);
                word_range_in(&text, caret.index)
            };
            self.cursor_leaf = Some(addr);
            self.anchor_leaf = None;
            self.cursor_anchor = range.start;
            self.cursor_head = Caret::new(range.end);
            self.dragging = false;
            self.sync_doc_cursor();
            self.reset_caret_blink();
        } else {
            // Shift 点同一张表的另一个格子：选成单元格区域
            if event.modifiers.shift && self.table_shift_click(prev_table_sel, addr) {
                cx.notify();
                return;
            }
            self.place_caret(addr, caret, event.modifiers.shift);
            self.dragging = true;
            if matches!(addr, LeafAddr::TableCell { .. }) && !event.modifiers.shift {
                self.table_ui.press_cell = Some((addr, caret));
            }
        }
        cx.notify();
    }

    /// 选中一张图片：属性条填上它的 alt 和地址，选区正好盖住这张图
    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace) fn select_image_atom(
        &mut self,
        addr: LeafAddr,
        piece_idx: usize,
        range: Range<usize>,
        alt: String,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_image = Some((addr, piece_idx));
        self.with_sync_suppressed(|this| {
            this.image_alt_input
                .update(cx, |s, cx| s.set_value(alt, window, cx));
            this.image_url_input
                .update(cx, |s, cx| s.set_value(url, window, cx));
        });
        self.collapse_expanded_block_keeping_viewport(Some(addr.block_index()));
        self.cursor_leaf = Some(addr);
        self.anchor_leaf = None;
        self.cursor_anchor = range.start;
        self.cursor_head = Caret::new(range.end);
        self.sync_doc_cursor();
        self.reset_caret_blink();
    }

    pub(in crate::workspace) fn on_wysiwyg_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_drag_move(event, cx) || self.table_ui_mouse_move(event, cx) {
            return;
        }
        if !self.dragging || event.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            if event.pressed_button.is_none() {
                self.update_footnote_hover(event.position, window, cx);
            }
            return;
        }
        // 拖到哪个叶子都行：锚点留在按下的位置，选区可以跨块
        let ordered = self.doc.ordered_leaves();
        let table_align = |block_idx: usize, col: usize| match self.doc.blocks.get(block_idx) {
            Some(RichBlock::Table { alignments, .. }) => {
                alignments.get(col).copied().unwrap_or(TableAlign::None)
            }
            _ => TableAlign::None,
        };
        let hit = hit_test_leaves(
            &self.view_cache.geometries.borrow(),
            &ordered,
            table_align,
            event.position,
        );
        let Some((key, caret)) = hit else {
            return;
        };
        let Some(addr) = self.doc.locate_leaf(key) else {
            return;
        };
        // 从一个格子拖到同一张表的另一个格子：改成单元格区域选择
        if self.table_drag_into_cell(addr, cx) {
            return;
        }
        if self.cursor_leaf == Some(addr) && self.cursor_head == caret {
            return;
        }
        self.place_caret(addr, caret, true);
        cx.notify();
    }

    pub(in crate::workspace) fn on_wysiwyg_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_drag_up(window, cx) || self.table_ui_mouse_up(cx) {
            self.dragging = false;
            return;
        }
        if self.dragging {
            self.dragging = false;
            cx.notify();
        }
    }

    // ---- WYSIWYG 富文本格式化与编辑操作 ----

    pub(in crate::workspace) fn apply_inline_format(
        &mut self,
        fmt: InlineFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorViewMode::Wysiwyg {
            let (p, s) = match fmt {
                InlineFormat::Bold => ("**", "**"),
                InlineFormat::Italic => ("*", "*"),
                InlineFormat::Strikethrough => ("~~", "~~"),
                InlineFormat::Code => ("`", "`"),
            };
            self.source_editor.update(cx, |ed, cx| {
                let sel = ed.selected_value().to_string();
                let repl = if sel.is_empty() {
                    format!("{p}text{s}")
                } else {
                    format!("{p}{sel}{s}")
                };
                ed.replace(repl, window, cx);
            });
            return;
        }
        if let Some((start, end)) = self.cross_selection() {
            self.sync_doc_cursor();
            self.doc.toggle_format_across(start, end, fmt);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let mut range = self.selected_byte_range();
        if range.is_empty()
            && let Some(rt) = self.doc.leaf_rich_text(addr)
        {
            range = rt.word_range_at(self.cursor_head.index);
        }
        if range.is_empty() {
            return;
        }
        let had_selection = !self.selected_byte_range().is_empty();
        self.doc.push_undo();
        if let Some(rt) = self.doc.leaf_rich_text_mut(addr) {
            let new_range = rt.toggle_format(range, fmt);
            let rendered = rt.rendered_text();
            if had_selection {
                self.cursor_anchor = clamp_str_boundary(&rendered, new_range.start);
                self.cursor_head = Caret::new(clamp_str_boundary(&rendered, new_range.end));
            } else {
                let caret = clamp_str_boundary(&rendered, new_range.end);
                self.cursor_anchor = caret;
                self.cursor_head = Caret::new(caret);
            }
            self.doc.dirty = true;
            self.doc.bump_revision();
            self.sync_doc_cursor();
            self.refresh_search(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// 切换待办项的完成状态，带勾选动画
    pub(in crate::workspace) fn toggle_task_checked(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(RichBlock::TaskListItem { id, checked, .. }) = self.doc.blocks.get(idx) else {
            return;
        };
        let (id, next) = (*id, !*checked);
        self.doc.set_task_checked(idx, next);
        if !cx.reduce_motion() {
            let epoch = self.task_check_anim.map_or(1, |(_, ep, _)| ep.wrapping_add(1));
            self.task_check_anim = Some((id, epoch, std::time::Instant::now()));
        }
        cx.notify();
    }

    /// 获取当前选中的图片信息（点击图片原子或选区恰好覆盖单张图片时均有效）。
    pub(in crate::workspace) fn selected_image_info(&self) -> Option<(LeafAddr, usize, String, String)> {
        if let Some((addr, piece_idx)) = self.selected_image
            && let Some(rt) = self.doc.leaf_rich_text(addr)
            && let Some((alt, url)) = rt.image_by_piece(piece_idx)
        {
            return Some((addr, piece_idx, alt.to_string(), url.to_string()));
        }
        let addr = self.cursor_leaf?;
        let range = self.selected_byte_range();
        if range.len() == IMAGE_ATOM_LEN
            && let Some(rt) = self.doc.leaf_rich_text(addr)
            && let Some((piece_idx, alt, url)) = rt.image_at(range.start)
        {
            return Some((addr, piece_idx, alt.to_string(), url.to_string()));
        }
        None
    }

    fn spawn_copy_rgba_to_clipboard<F>(
        &self,
        render: F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce() -> Result<(Vec<u8>, u32, u32), String> + Send + 'static,
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        // 防止快速连点“复制图片”并行起多个大图光栅化任务，造成峰值内存叠加与剪贴板锁竞争
        static COPY_IMAGE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        struct CopyInFlightGuard;
        impl Drop for CopyInFlightGuard {
            fn drop(&mut self) {
                COPY_IMAGE_IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        if COPY_IMAGE_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard = CopyInFlightGuard;
        cx.spawn_in(window, async move |_, cx| {
            let _guard = guard;
            let res: anyhow::Result<()> = cx
                .background_spawn(async move {
                    let (rgba, width, height) = render().map_err(anyhow::Error::msg)?;
                    #[cfg(windows)]
                    {
                        let png = image_cache::encode_rgba_to_png(&rgba, width, height)
                            .map_err(anyhow::Error::msg)?;
                        platform::write_image_to_clipboard(&png, &rgba, width, height)
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (rgba, width, height);
                        Err(anyhow::anyhow!("image clipboard unsupported"))
                    }
                })
                .await;
            drop(_guard);
            let _ = cx.update(|window, cx| {
                let locale = Self::locale(cx);
                match res {
                    Ok(()) => {
                        window.push_notification(
                            Notification::success(locale.text("image_copied_notice")),
                            cx,
                        );
                    }
                    Err(err) => {
                        window.push_notification(
                            Notification::error(locale.format("error_notice", "error", &err)),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn copy_cached_image_to_clipboard(
        &self,
        cached: Arc<image_cache::CachedImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_copy_rgba_to_clipboard(
            move || Ok((cached.to_rgba()?, cached.width, cached.height)),
            window,
            cx,
        );
    }

    /// 后台按 SVG 原尺寸高倍光栅化 Mermaid 并写入剪贴板，避免阻塞 UI 线程或被编辑区 760px 宽度压糊。
    pub(in crate::workspace) fn copy_mermaid_image_to_clipboard(
        &self,
        code: String,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_copy_rgba_to_clipboard(
            move || mermaid_engine::render_mermaid_for_copy(&code, dark),
            window,
            cx,
        );
    }

    /// 后台按矢量原尺寸高倍光栅化（图片查看器里的 Mermaid、SVG、白板）并写入剪贴板。
    pub(in crate::workspace) fn copy_vector_to_clipboard(
        &self,
        vector: Arc<VectorView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_copy_rgba_to_clipboard(move || vector.render_for_copy(), window, cx);
    }

    pub(in crate::workspace) fn copy_image_to_clipboard(
        &self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base_dir = self.asset_base_dir();
        self.spawn_copy_rgba_to_clipboard(
            move || image_cache::load_image_for_copy(&url, base_dir.as_deref()),
            window,
            cx,
        );
    }

    pub(in crate::workspace) fn copy_selection(&self, as_markdown: bool, window: &mut Window, cx: &mut Context<Self>) {
        // 选中了单元格：复制成 Markdown 表格
        if self.valid_table_sel().is_some() {
            self.copy_table_selection(window, cx);
            return;
        }
        // 选中单张图片时：Ctrl+C 直接复制真实 PNG + DIB 图片像素；Ctrl+Shift+C 复制 Markdown 图片语法
        if let Some((_, _, alt, url)) = self.selected_image_info() {
            if as_markdown {
                cx.write_to_clipboard(ClipboardItem::new_string(format!("![{alt}]({url})")));
            } else {
                self.copy_image_to_clipboard(url, window, cx);
            }
            return;
        }

        // 跨块选区复制成 Markdown，粘贴回来结构不丢
        if let Some((start, end)) = self.cross_selection() {
            let markdown = self.doc.selection_markdown(start, end);
            cx.write_to_clipboard(ClipboardItem::new_string(markdown));
            return;
        }
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let range = self.selected_byte_range();
        if range.is_empty() {
            if (as_markdown || self.prefs.copy_cut_line_without_selection)
                && let Some(blk) = self.doc.blocks.get(self.current_block_index())
            {
                let text = if as_markdown || self.prefs.copy_markdown_by_default {
                    blk.to_markdown()
                } else {
                    self.doc.leaf_rendered_text(addr).replace(HARD_BREAK, "\n")
                };
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            return;
        }
        let text = self.doc.leaf_rendered_text(addr);
        let s = clamp_str_boundary(&text, range.start);
        let e = clamp_str_boundary(&text, range.end);
        let raw_slice = &text[s..e];
        let use_markdown = as_markdown || self.prefs.copy_markdown_by_default;
        let copied = if use_markdown || raw_slice.contains(IMAGE_ATOM_CHAR) {
            if let Some(rt) = self.doc.leaf_rich_text(addr) {
                rt.slice(range).to_markdown()
            } else {
                raw_slice.to_string()
            }
        } else {
            raw_slice.replace(HARD_BREAK, "\n")
        };
        cx.write_to_clipboard(ClipboardItem::new_string(copied));
    }

    pub(in crate::workspace) fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.valid_table_sel().is_some() {
            self.copy_table_selection(window, cx);
            self.delete_table_selection(cx);
            return;
        }
        if self.cross_selection().is_some() {
            self.copy_selection(true, window, cx);
            let prev_len = self.doc.blocks.len();
            if self.delete_cross_selection() {
                let removed = prev_len.saturating_sub(self.doc.blocks.len());
                if removed > 0 {
                    self.trigger_flow_collapse(
                        self.current_block_index() + 1,
                        Some((removed as f32) * self.font_size() * 1.65),
                        cx,
                    );
                }
                self.schedule_caret_reveal(window, cx);
                cx.notify();
            }
            return;
        }
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let range = self.selected_byte_range();
        if !range.is_empty() {
            self.copy_selection(true, window, cx);
            self.sync_doc_cursor();
            let (pos, _) = self.doc.replace_in_leaf(addr, range, "");
            self.selected_image = None;
            self.place_caret(addr, Caret::new(pos), false);
            cx.notify();
        } else if self.prefs.copy_cut_line_without_selection {
            // 无选区时剪切当前整行/块（按“默认复制 Markdown 源码”偏好写入剪贴板）
            self.copy_selection(false, window, cx);
            let len = self.doc.leaf_rendered_text(addr).len();
            if len > 0 {
                self.sync_doc_cursor();
                let (pos, _) = self.doc.replace_in_leaf(addr, 0..len, "");
                self.selected_image = None;
                self.place_caret(addr, Caret::new(pos), false);
                cx.notify();
            } else if let LeafAddr::Block(idx) = addr
                && self.doc.blocks.len() > 1
            {
                let del_h = self.measured_block_height(idx);
                let next_idx = self.doc.delete_block(idx);
                self.trigger_flow_collapse(idx, del_h, cx);
                self.selected_image = None;
                self.place_caret(LeafAddr::Block(next_idx), Caret::new(0), false);
                cx.notify();
            }
        }
    }


    /// 统一剪贴板粘贴入口：是文字、表格还是图片由 [`ClipboardParts::kind`] 判断。
    pub(in crate::workspace) fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let html = clipboard_html();
        let text = clipboard_text(&item);
        match clipboard_kind(&item, html.as_ref(), self.cursor_in_raw_text_block()) {
            PasteKind::Sheet { rows, cells } => {
                let images = self.paste_sheet(text.unwrap_or_default(), html.as_ref(), rows, cells, window, cx);
                self.upload_pasted_images(images, window, cx);
                return;
            }
            // 图片解不开时还可以用文字
            PasteKind::Media if self.paste_media(&item, window, cx) => return,
            _ => {}
        }

        // 从网页、Word 复制的带格式内容转成 Markdown；转不出结构时按纯文本粘贴
        if self.prefs.paste_convert_html
            && !self.cursor_in_raw_text_block()
            && text.is_some_and(|t| !t.trim().is_empty())
            && let Some((markdown, images)) = html.as_ref().and_then(|html| self.html_as_markdown(html))
        {
            if !self.paste_grid(|| grid_from_markdown(&markdown), window, cx) {
                self.paste_text(&markdown, window, cx);
            }
            self.upload_pasted_images(images, window, cx);
            return;
        }
        let Some(text) = item.text() else {
            return;
        };
        if !self.paste_grid(|| grid_from_markdown(&text).or_else(|| grid_from_tsv(&text, false)), window, cx) {
            self.paste_text(&text, window, cx);
        }
    }

    /// 粘贴 Excel、WPS 或网页表格里的格子：光标在表格里按格填入，在表格外插成表格，只有一格时当文字插入。
    /// 返回其中存到本地的图。
    fn paste_sheet(
        &mut self,
        text: &str,
        html: Option<&ClipboardHtml>,
        rows: usize,
        cells: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<PastedImage> {
        if self.cursor_in_raw_text_block() {
            let text = if cells == 1 { single_cell_text(text) } else { text.to_string() };
            self.paste_text(&text, window, cx);
            return Vec::new();
        }
        let (markdown, images) = html
            .filter(|_| self.prefs.paste_convert_html)
            .and_then(|html| self.html_as_markdown(html))
            .map_or((None, Vec::new()), |(markdown, images)| (Some(markdown), images));
        if cells == 1 {
            let in_cell = matches!(self.cursor_leaf, Some(LeafAddr::TableCell { .. }));
            // 单元格里放不下多个段落
            let markdown = markdown
                .map(|md| if in_cell { md.trim_end().replace("\\\n", "<br>") } else { md })
                .filter(|md| !(in_cell && md.contains('\n')));
            let content = markdown.unwrap_or_else(|| {
                let text = single_cell_text(text);
                let literal = if in_cell { escape_inline_text(&text) } else { escape_plain_text(&text) };
                literal.replace('\n', "<br>")
            });
            // 选中了单元格就整格换掉，否则插在光标处
            let fill = in_cell && self.valid_table_sel().is_some();
            if !(fill && self.paste_grid(|| Some(vec![vec![RichText::from_markdown(&content)]]), window, cx))
                && !content.is_empty()
            {
                self.paste_text(&content, window, cx);
            }
            return images;
        }
        let grid = || {
            markdown
                .as_deref()
                .and_then(grid_from_markdown)
                .or_else(|| grid_from_sheet_text(text, rows))
                .or_else(|| grid_from_tsv(text, true))
        };
        if self.paste_grid(grid, window, cx) {
            return images;
        }
        let content = markdown.as_deref().unwrap_or(text);
        if !content.trim().is_empty() {
            self.paste_text(content, window, cx);
        }
        images
    }

    /// 粘贴剪贴板里的位图，或复制的图片、视频文件；都没有或解不开时返回 `false`。
    fn paste_media(&mut self, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // 1. 剪贴板含图片位图（如截图工具、微信、浏览器复制图片、或本编辑器复制的图片）
        for entry in item.entries() {
            if let ClipboardEntry::Image(clip_img) = entry {
                let raw_clip = clip_img.bytes();
                if let Ok(cached) = image_cache::decode_image_bytes(raw_clip, None) {
                    let stem = format!("paste-{}", platform::timestamp_slug());
                    let png_bytes = if raw_clip.starts_with(b"\x89PNG\r\n\x1a\n") {
                        raw_clip.to_vec()
                    } else {
                        match cached.to_png() {
                            Ok(bytes) => bytes,
                            Err(_) => continue,
                        }
                    };
                    self.insert_pasted_image_bytes(png_bytes, cached, stem, window, cx);
                    return true;
                }
            }
        }

        // 2. 剪贴板含本地图片或视频文件（资源管理器 Ctrl+C 复制图片/视频文件）
        for entry in item.entries() {
            if let ClipboardEntry::ExternalPaths(ext_paths) = entry {
                let mut image_paths = Vec::new();
                let mut video_paths = Vec::new();
                for p in ext_paths.paths() {
                    if !p.is_file() {
                        continue;
                    }
                    let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
                        continue;
                    };
                    if crate::markdown::richtext::is_image_extension(ext) {
                        image_paths.push(p.clone());
                    } else if crate::markdown::richtext::is_video_extension(ext) {
                        video_paths.push(p.clone());
                    }
                }
                if !image_paths.is_empty() || !video_paths.is_empty() {
                    let has_vid = !video_paths.is_empty();
                    let has_img = !image_paths.is_empty();
                    for path in image_paths {
                        self.insert_image_path(path, window, cx);
                    }
                    for path in video_paths {
                        self.insert_video_path(path, window, cx);
                    }
                    let uploading_only = has_img
                        && !has_vid
                        && self.prefs.image_insert_action == storage::ImageInsertAction::Upload;
                    if !uploading_only {
                        let locale = Self::locale(cx);
                        let notice = if has_vid && !has_img {
                            locale.text("video_inserted_notice")
                        } else {
                            locale.text("image_pasted_notice")
                        };
                        window.push_notification(Notification::success(notice), cx);
                    }
                    return true;
                }
            }
        }

        false
    }

    /// 光标在表格单元格里，而且剪贴板里是一片格子时按格填入，返回 `true`；否则什么都不做。
    fn paste_grid(
        &mut self,
        grid: impl FnOnce() -> Option<Vec<Vec<RichText>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // 选区跨了好几块时照常先删掉选中的内容再粘贴
        if self.mode != EditorViewMode::Wysiwyg
            || !matches!(self.cursor_leaf, Some(LeafAddr::TableCell { .. }))
            || self.cross_selection().is_some()
        {
            return false;
        }
        let Some(grid) = grid() else {
            return false;
        };
        self.caret_motion.borrow_mut().snap_next_move();
        self.overlay.slash_menu = None;
        if !self.paste_cells(&grid, cx) {
            return false;
        }
        self.schedule_caret_reveal(window, cx);
        true
    }

    /// 光标在代码块、公式块这类按原文编辑的块里（粘贴进去的就是字面文本）
    fn cursor_in_raw_text_block(&self) -> bool {
        matches!(
            self.cursor_leaf,
            Some(LeafAddr::Block(idx)) if self.doc.blocks.get(idx).is_some_and(|b| b.raw_text().is_some())
        )
    }

    /// 剪贴板里的 HTML 转成 Markdown，连同其中存到本地的图；内容里没有任何结构、格式时返回 `None`。
    /// 结果是块级内容（标题、列表、表格……）时末尾补一个换行，让 [`Self::paste_text`] 按块拆分插入。
    fn html_as_markdown(&self, html: &ClipboardHtml) -> Option<(String, Vec<PastedImage>)> {
        let mut images = Vec::new();
        let mut resolve = |src: &str| {
            let (url, stored) = self.store_pasted_html_image(src)?;
            images.extend(stored.map(|image| PastedImage { url: url_in_document(&url), ..image }));
            Some(url)
        };
        let mut markdown = crate::markdown::html_to_md::html_to_markdown(
            &html.fragment,
            html.source_url.as_deref(),
            &mut resolve,
        )?;
        let first = markdown.lines().next().unwrap_or("");
        let block_start = first.starts_with('#')
            || first.starts_with("> ")
            || first.starts_with("- ")
            || first.starts_with('|')
            || first.starts_with("```")
            || first == "---"
            || first
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if block_start && !markdown.contains('\n') {
            markdown.push('\n');
        }
        Some((markdown, images))
    }

    pub(in crate::workspace) fn source_editor_focused(&self, window: &Window, cx: &App) -> bool {
        self.source_editor.focus_handle(cx).is_focused(window)
    }

    /// 源码模式下输入框的 Paste 动作（Ctrl+V）在根节点先截获：图片插入对应的写法，网页、Word、Excel 的内容
    /// 插入转换后的 Markdown（一步撤销），返回 `true`；其余返回 `false`，交给输入框照常粘贴纯文本。
    pub(in crate::workspace) fn paste_into_source(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mode != EditorViewMode::SourceCode || !self.source_editor_focused(window, cx) {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let html = clipboard_html();
        let text = clipboard_text(&item).unwrap_or_default();
        let kind = clipboard_kind(&item, html.as_ref(), false);
        if kind == PasteKind::Media {
            return self.paste_media(&item, window, cx);
        }
        let markdown = html
            .as_ref()
            .filter(|_| self.prefs.paste_convert_html && !text.trim().is_empty())
            .and_then(|html| self.html_as_markdown(html));
        let (content, images) = match (markdown, kind) {
            (Some((markdown, images)), _) => (markdown.trim_end_matches('\n').to_string(), images),
            (None, PasteKind::Sheet { cells: 1, .. }) => (single_cell_text(text), Vec::new()),
            _ => return false,
        };
        if !content.is_empty() {
            self.source_editor.update(cx, |ed, cx| ed.replace(content, window, cx));
            self.upload_pasted_images(images, window, cx);
        }
        true
    }

    /// 源码模式：剪贴板里是截图或本地图片、视频文件时插入对应的写法并返回 `true`，否则什么都不做。
    pub(in crate::workspace) fn paste_media_into_source(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        cx.read_from_clipboard().is_some_and(|item| {
            clipboard_kind(&item, clipboard_html().as_ref(), false) == PasteKind::Media
                && self.paste_media(&item, window, cx)
        })
    }

    /// Ctrl+Shift+V：只取剪贴板里的纯文本，不转换 HTML、不插图片，Markdown 符号按字面显示。
    pub(in crate::workspace) fn paste_plain_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if self.mode != EditorViewMode::Wysiwyg {
            self.source_editor.update(cx, |ed, cx| ed.replace(text, window, cx));
            return;
        }
        if self.cursor_in_raw_text_block() {
            self.paste_text(&text, window, cx);
            return;
        }
        if self.paste_grid(|| grid_from_tsv(&text, true), window, cx) {
            return;
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let literal = crate::markdown::html_to_md::escape_plain_text(&normalized);
        self.paste_text(&literal, window, cx);
    }

    pub(in crate::workspace) fn paste_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.caret_motion.borrow_mut().snap_next_move();
        self.delete_cross_selection();
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        self.overlay.slash_menu = None;
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let range = self.selected_byte_range();

        // 在普通富文本块中粘贴多行 Markdown 时，自动解析结构化块并优雅拼接
        if normalized.contains('\n')
            && let LeafAddr::Block(idx) = addr
            && !matches!(
            self.doc.blocks.get(idx),
            Some(b) if b.raw_text().is_some()
            )
        {
            let prev_len = self.doc.blocks.len();
            let (new_addr, new_caret) =
                self.doc.paste_markdown_blocks(idx, range, &normalized);
            let added = self.doc.blocks.len().saturating_sub(prev_len);
            if added > 0 {
                self.trigger_flow_expand(
                    idx + 1,
                    Some((added as f32) * self.font_size() * 1.65),
                    cx,
                );
            }
            self.place_caret(new_addr, Caret::new(new_caret), false);
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }

        // 单行含 Markdown / <img> 的文本直接转为富文本插入
        if !normalized.contains('\n') && self.doc.leaf_rich_text(addr).is_some() {
            let parsed = RichText::from_markdown(&normalized);
            let added_len = parsed.rendered_len();
            self.doc.push_undo();
            if let Some(rt) = self.doc.leaf_rich_text_mut(addr) {
                let start = rt.delete_range(range);
                let (mut left, right) = rt.split_at(start);
                left.append(parsed);
                left.append(right);
                *rt = left;
                self.doc.dirty = true;
                self.place_caret(addr, Caret::new(start + added_len), false);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
        }

        let added_nl = normalized.chars().filter(|&c| c == '\n').count();
        let (pos, _) = self.doc.replace_in_leaf(addr, range, &normalized);
        if added_nl > 0 {
            self.trigger_flow_expand(
                addr.block_index() + 1,
                Some((added_nl as f32) * self.font_size() * 1.5),
                cx,
            );
        }
        self.place_caret(addr, Caret::new(pos), false);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::html_to_md::html_to_markdown;
    use crate::markdown::richtext::RichDoc;

    /// 上传要在文档里找到这张图，对不上就会悄悄不传
    #[test]
    fn pasted_pictures_are_found_again_in_the_document() {
        let html = "<h2>标题</h2><p>甲 <img src=\"data:x\" alt=\"图\"> 乙</p><table><tr><td><img src=\"data:x\"></td></tr></table>";
        for url in ["C:/图片/a.png", "C:/My Pictures/a (1).png", "./a%20b.png", "C:/a_b*c*&amp;/d.png", "C:/x[1]<2>.png", "../a'b.png"] {
            let markdown = html_to_markdown(html, None, &mut |_| Some(url.to_string())).unwrap();
            let urls = RichDoc::from_markdown(&markdown, None).image_urls();
            assert_eq!(urls, [url_in_document(url), url_in_document(url)], "{markdown}");
        }
    }
}
