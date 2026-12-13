//! 所见即所得编辑核心：光标/选区管理、块级插入、键鼠交互、剪贴板粘贴与中文输入法（IME）桥接。

mod block_actions;
mod ime;
pub(crate) mod keymap;
mod navigation;
mod pointer_clipboard;

use std::ops::Range;
use std::time::Instant;

use gpui_kit::{Context, Window, point, px};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::input::Position;

use crate::markdown::lang;
use crate::markdown::richtext::{DocPos, LeafAddr, RichBlock, RichDoc, clamp_str_boundary};
use crate::markdown::style as plugins_md;
use crate::ui::motion;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, FenceMenuState, TableEdit, estimate_block_height};

impl MarkdownWorkspace {
    pub(in crate::workspace) fn reset_caret_blink(&mut self) {
        self.caret_blink_on = true;
        self.caret_blink_epoch = self.caret_blink_epoch.wrapping_add(1);
        self.caret_motion.borrow_mut().snap_full_brightness();
    }

    /// 光标所在叶子里被选中的字节范围。跨块选区时只是光标这一端所在叶子的那部分。
    pub(in crate::workspace) fn selected_byte_range(&self) -> Range<usize> {
        if let (Some(anchor), Some(head)) = (self.anchor_pos(), self.head_pos())
            && anchor.leaf != head.leaf
        {
            let len = self.doc.leaf_rendered_text(head.leaf).len();
            return match self.doc.order_positions(anchor, head) {
                Some((start, _)) if start == anchor => 0..head.offset,
                _ => head.offset..len,
            };
        }
        let a = self.cursor_anchor;
        let b = self.cursor_head.index;
        a.min(b)..a.max(b)
    }

    pub(in crate::workspace) fn anchor_pos(&self) -> Option<DocPos> {
        Some(DocPos {
            leaf: self.anchor_leaf.or(self.cursor_leaf)?,
            offset: self.cursor_anchor,
        })
    }

    pub(in crate::workspace) fn head_pos(&self) -> Option<DocPos> {
        Some(DocPos {
            leaf: self.cursor_leaf?,
            offset: self.cursor_head.index,
        })
    }

    /// 两端在不同叶子的选区，按文档顺序返回 (开始, 结束)。
    pub(in crate::workspace) fn cross_selection(&self) -> Option<(DocPos, DocPos)> {
        let (anchor, head) = (self.anchor_pos()?, self.head_pos()?);
        if anchor.leaf == head.leaf {
            return None;
        }
        self.doc.order_positions(anchor, head)
    }

    pub(in crate::workspace) fn has_selection(&self) -> bool {
        self.cross_selection().is_some() || !self.selected_byte_range().is_empty()
    }

    /// 有跨块选区就先删掉，光标落到删除处。返回是否删了。
    pub(in crate::workspace) fn delete_cross_selection(&mut self) -> bool {
        let Some((start, end)) = self.cross_selection() else {
            return false;
        };
        self.sync_doc_cursor();
        let pos = self.doc.delete_across(start, end);
        self.selected_image = None;
        self.overlay.slash_menu = None;
        self.place_caret(pos.leaf, Caret::new(pos.offset), false);
        true
    }

    /// 输入框（Mermaid 源码、图片地址等）改内容前调用：同一个输入框连续修改只记一步撤销。
    pub(in crate::workspace) fn record_input_undo(&mut self, target: u64) {
        if self.input_undo != Some((target, self.doc.undo_depth())) {
            self.doc.push_undo();
            self.input_undo = Some((target, self.doc.undo_depth()));
        }
    }

    pub(in crate::workspace) fn current_block_index(&self) -> usize {
        match self.cursor_leaf {
            Some(LeafAddr::Block(i)) | Some(LeafAddr::TableCell { block: i, .. }) => {
                i.min(self.doc.blocks.len().saturating_sub(1))
            }
            None => 0,
        }
    }

    /// 当光标位于正文中的脚注引用 `[^label]` 内时，跟踪其绑定的目标 `FootnoteDef`：
    /// 若用户直接修改了 `[^old]` → `[^new]`（无论第 1 次、第 2 次还是多次更新），且文档中没有其他引用仍指向 `old`、
    /// 也没有其他定义占用 `new`，则自动把目标 `FootnoteDef` 的标签同步更新为 `new` 并刷新全局 `defs`。
    pub(in crate::workspace) fn sync_inline_footnote_target(&mut self) {
        let Some(addr) = self.cursor_leaf else {
            self.editing_footnote_def = None;
            return;
        };
        if let LeafAddr::Block(bi) = addr
            && matches!(self.doc.blocks.get(bi), Some(RichBlock::FootnoteDef { .. }))
        {
            self.editing_footnote_def = None;
            return;
        }
        let syntax = self
            .doc
            .leaf_rich_text(addr)
            .and_then(|rt| rt.footnote_syntax_at(self.cursor_head.index));
        let Some((_, label)) = syntax else {
            self.editing_footnote_def = None;
            return;
        };
        if let Some((tracked_addr, def_id, prev_label)) = self.editing_footnote_def.clone()
            && tracked_addr == addr
        {
            if label.is_empty() {
                // 退格清空标签的中间态 `[^]`：保留绑定，等待用户输入新值
                return;
            }
            if label.eq_ignore_ascii_case(&prev_label) {
                return;
            }
            if let Some((_, existing_id, existing_exact, _)) = self.doc.find_footnote_def(&label)
            {
                self.editing_footnote_def = Some((addr, existing_id, existing_exact));
                return;
            }
            if self.doc.footnote_ref_count(&prev_label) == 0
                && self.doc.rename_footnote_label_only(def_id, &label)
            {
                self.editing_footnote_def = Some((addr, def_id, label));
                return;
            }
            self.editing_footnote_def = None;
            return;
        }
        if !label.is_empty()
            && let Some((_, def_id, exact, _)) = self.doc.find_footnote_def(&label)
        {
            self.editing_footnote_def = Some((addr, def_id, exact));
            return;
        }
        self.editing_footnote_def = None;
    }

    pub(in crate::workspace) fn sync_doc_cursor(&mut self) {
        // 先同步行内正在编辑的脚注引用与目标定义，再刷新光标露出范围
        if self.ime_marked_range.is_none() {
            self.sync_inline_footnote_target();
            let (anchor, head) = self.doc.sync_reveal(
                self.cursor_leaf,
                self.cursor_head.index,
                self.anchor_leaf,
                self.cursor_anchor,
            );
            self.cursor_anchor = anchor;
            self.cursor_head.index = head;
        }
        self.doc.set_cursor_snapshot(
            self.cursor_leaf,
            self.cursor_anchor,
            self.cursor_head.index,
        );
    }

    /// 当光标离开当前展开源码的 HTML 块（或块级公式）导致其回缩为 WYSIWYG 预览时：
    /// 提前按高度差同步补偿 `scroll_handle` 偏移并更新缓存高度，使当前画面锚点纹丝不动、仅更新滚动条（参考 Typora）。
    pub(in crate::workspace) fn collapse_expanded_block_keeping_viewport(
        &mut self,
        next_block_idx: Option<usize>,
    ) {
        let leaving_html = self.editing_html_id.and_then(|hid| {
            let idx = self.doc.blocks.iter().position(|b| b.id() == hid)?;
            if next_block_idx == Some(idx) {
                return None;
            }
            Some((idx, hid))
        });
        let leaving_math = self.cursor_leaf.and_then(|addr| {
            let idx = addr.block_index();
            if next_block_idx == Some(idx) {
                return None;
            }
            let blk = self.doc.blocks.get(idx)?;
            matches!(blk, RichBlock::MathBlock { .. }).then_some((idx, blk.id()))
        });

        if leaving_html.is_some() {
            self.editing_html_id = None;
        }

        let Some((old_idx, old_id)) = leaving_html.or(leaving_math) else {
            return;
        };

        let old_h = self
            .view_cache
            .measured
            .borrow()
            .blocks
            .get(&old_id)
            .map(|m| m.height);
        let Some(old_h) = old_h else {
            return;
        };
        let line_h = plugins_md::body_line_height(self.font_size());
        let collapsed_h = self
            .collapsed_block_heights
            .borrow()
            .get(&old_id)
            .copied()
            .or_else(|| {
                self.doc
                    .blocks
                    .get(old_idx)
                    .map(|b| estimate_block_height(b, line_h))
            })
            .unwrap_or(old_h);

        // 先将实测缓存回填为收起态高度：
        // 1. 离屏块立即同步缩短滚动条总高；
        // 2. 在屏/虚拟窗口内的块下一帧 planned_tops 与实际高度对齐，避免二次抖动。
        if let Some(entry) = self.view_cache.measured.borrow_mut().blocks.get_mut(&old_id) {
            entry.height = collapsed_h;
            entry.key.state[0] = false;
        }

        let cur_off = self.scroll_handle.offset();
        let scroll_top = -f32::from(cur_off.y);
        let old_top = self.view_cache.block_top(old_idx);
        let is_above_target = next_block_idx.is_some_and(|ni| old_idx < ni);
        let is_above_viewport = old_top + old_h <= scroll_top + 4.0;
        if let Some(next_scroll_top) = super::editor_view::compensated_scroll_top_on_collapse(
            scroll_top,
            old_h,
            collapsed_h,
            is_above_target || is_above_viewport,
        ) {
            self.scroll_handle
                .set_offset(point(cur_off.x, px(-next_scroll_top)));
        } else if old_h - collapsed_h > 6.0 {
            // 收起的 HTML / 公式块位于视口内且未补偿向上滚动：下方文档顺滑上收，与展开动效首尾呼应
            self.trigger_flow_collapse_inner(
                old_idx + 1,
                Some(old_h - collapsed_h),
                self.last_reduce_motion,
            );
        }
    }

    pub(in crate::workspace) fn place_caret(&mut self, addr: LeafAddr, caret: Caret, keep_anchor: bool) {
        self.collapse_expanded_block_keeping_viewport(Some(addr.block_index()));
        let text = self.doc.leaf_rendered_text(addr);
        let clamped_idx = clamp_str_boundary(&text, caret.index);
        let clamped = Caret {
            index: clamped_idx,
            affinity: caret.affinity,
        };
        if keep_anchor {
            // 扩展选区：跨到别的叶子时记下锚点原来所在的叶子
            if self.anchor_leaf.is_none() && self.cursor_leaf != Some(addr) {
                self.anchor_leaf = self.cursor_leaf;
            }
        } else {
            self.anchor_leaf = None;
            self.cursor_anchor = clamped.index;
        }
        self.cursor_leaf = Some(addr);
        if self.anchor_leaf == Some(addr) {
            self.anchor_leaf = None;
        }
        self.cursor_head = clamped;
        self.ime_marked_range = None;
        self.outline_prefer_cursor.set(true);
        self.sync_doc_cursor();
        self.reset_caret_blink();
    }

    /// 查找指定块索引之前最近的可编辑叶子及其末尾偏移（退格删空段/空代码块时绝不跳回首行）。
    pub(in crate::workspace) fn prev_editable_leaf_before(&self, removed_idx: usize) -> Option<(LeafAddr, usize)> {
        let leaves = self.doc.ordered_leaves();
        let target = leaves
            .iter()
            .rev()
            .find(|(_, a)| a.block_index() < removed_idx)
            .or_else(|| leaves.first())
            .map(|(_, a)| *a)?;
        let len = self.doc.leaf_rendered_text(target).len();
        Some((target, len))
    }

    /// 表格工具条：在光标所在单元格处插入/删除行列（光标不在这张表里时按末尾处理），
    /// 做完后光标落到原来那一格（或它挪到的位置）。
    pub(in crate::workspace) fn table_edit_at_cursor(&mut self, block: usize, edit: TableEdit) {
        let (rows, cols) = match self.doc.blocks.get(block) {
            Some(RichBlock::Table { rows, headers, .. }) => (rows.len(), headers.len()),
            _ => return,
        };
        let (row, col) = match self.cursor_leaf {
            Some(LeafAddr::TableCell { block: b, row, col }) if b == block => (row, col),
            _ => (rows.checked_sub(1), cols.saturating_sub(1)),
        };
        let target = match edit {
            // 在当前行上面/下面插一行（表头上面没有行，按第一行处理），光标跟到新行
            TableEdit::RowAbove | TableEdit::RowBelow => {
                let at = match (edit, row) {
                    (TableEdit::RowAbove, Some(r)) => r,
                    (_, None) => 0,
                    (_, Some(r)) => r + 1,
                };
                self.doc.table_insert_row(block, at);
                self.trigger_flow_expand_inner(block + 1, None, self.last_reduce_motion);
                (Some(at), col)
            }
            // 在当前列左边/右边插一列，光标跟到新列
            TableEdit::ColLeft | TableEdit::ColRight => {
                let at = if matches!(edit, TableEdit::ColLeft) { col } else { col + 1 };
                self.doc.table_insert_col(block, at);
                (row, at)
            }
            // 删当前行（表头不能删，此时删最后一行）
            TableEdit::RemoveRow => {
                let r = row.unwrap_or(rows.saturating_sub(1));
                if !self.doc.table_remove_row(block, r) {
                    return;
                }
                self.trigger_flow_collapse_inner(block + 1, None, self.last_reduce_motion);
                (row.map(|_| r.min(rows - 2)), col)
            }
            TableEdit::RemoveCol => {
                if !self.doc.table_remove_col(block, col) {
                    return;
                }
                (row, col.min(cols - 2))
            }
        };
        self.place_caret(
            LeafAddr::TableCell {
                block,
                row: target.0,
                col: target.1,
            },
            Caret::new(0),
            false,
        );
        self.clamp_cursor_after_doc_change();
    }

    pub(in crate::workspace) fn clamp_cursor_after_doc_change(&mut self) {
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let leaves = self.doc.ordered_leaves();
        let is_valid_leaf = leaves.iter().any(|(_, a)| *a == addr);
        if !is_valid_leaf {
            let old_block = addr.block_index();
            // 优先落到原位置之前最近的可编辑叶子末尾，其次落到其后最近叶子开头，绝不盲目跳回 Block(0)
            let nearest = leaves
                .iter()
                .rev()
                .find(|(_, a)| a.block_index() <= old_block)
                .map(|(_, a)| (*a, true))
                .or_else(|| leaves.first().map(|(_, a)| (*a, false)));
            if let Some((target, to_end)) = nearest {
                let len = if to_end {
                    self.doc.leaf_rendered_text(target).len()
                } else {
                    0
                };
                self.cursor_leaf = Some(target);
                self.anchor_leaf = None;
                self.cursor_anchor = len;
                self.cursor_head = Caret::new(len);
            } else {
                self.cursor_leaf = None;
                self.anchor_leaf = None;
                self.cursor_anchor = 0;
                self.cursor_head = Caret::new(0);
            }
            self.sync_doc_cursor();
            return;
        }
        let text = self.doc.leaf_rendered_text(addr);
        let len = text.len();
        self.anchor_leaf = None;
        self.cursor_anchor = clamp_str_boundary(&text, self.cursor_anchor.min(len));
        self.cursor_head.index = clamp_str_boundary(&text, self.cursor_head.index.min(len));
        self.sync_doc_cursor();
    }

    pub(in crate::workspace) fn apply_code_lang_by_id(
        &mut self,
        block_id: u64,
        new_lang: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_doc_cursor();
        let trimmed = new_lang.trim().to_string();
        let changed = self.doc.set_code_block_lang_by_id(block_id, trimmed.clone());
        self.editing_code_lang_id = None;
        if changed && trimmed.eq_ignore_ascii_case("mermaid") {
            self.clamp_cursor_after_doc_change();
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn commit_code_lang_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block_id) = self.editing_code_lang_id else {
            return;
        };
        let typed = self.code_lang_input.read(cx).value().trim().to_string();
        let chosen = if typed.is_empty() {
            String::new()
        } else {
            let matches = lang::filter_languages(&typed);
            if matches.first().is_some_and(|spec| {
                spec.token.eq_ignore_ascii_case(&typed)
                    || spec.label.eq_ignore_ascii_case(&typed)
                    || spec.aliases.iter().any(|a| a.eq_ignore_ascii_case(&typed))
                    || matches.len() == 1
                    || spec.token.starts_with(&typed.to_ascii_lowercase())
            }) {
                matches[0].token.to_string()
            } else {
                typed
            }
        };
        self.apply_code_lang_by_id(block_id, chosen, window, cx);
    }

    pub(in crate::workspace) fn apply_table_resize_from_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block_id) = self.table_resize_block_id else {
            return;
        };
        let Some(idx) = self.doc.blocks.iter().position(|b| b.id() == block_id) else {
            self.table_resize_block_id = None;
            cx.notify();
            return;
        };
        let (cur_cols, cur_total_rows) = match self.doc.blocks.get(idx) {
            Some(RichBlock::Table { headers, rows, .. }) => (headers.len(), rows.len() + 1),
            _ => return,
        };
        let cols = self
            .table_cols_input
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(cur_cols)
            .clamp(1, 20);
        let total_rows = self
            .table_rows_input
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .unwrap_or(cur_total_rows)
            .clamp(2, 50);
        self.resize_table_block(idx, cols, total_rows, window, cx);
    }

    pub(in crate::workspace) fn resize_table_block(
        &mut self,
        idx: usize,
        cols: usize,
        total_rows: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_doc_cursor();
        self.doc.table_resize(idx, cols, total_rows);
        self.table_resize_block_id = None;
        self.table_resize_hover = None;
        self.clamp_cursor_after_doc_change();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// 同步输入 ```` ``` ```` 后的语言下拉匹配状态（普通段落或列表项行首 ```` ``` ```` 触发）。
    pub(in crate::workspace) fn sync_fence_menu(&mut self, addr: LeafAddr, caret: usize) {
        let LeafAddr::Block(idx) = addr else {
            self.overlay.fence_menu = None;
            return;
        };
        if !self
            .doc
            .blocks
            .get(idx)
            .is_some_and(|b| matches!(b, RichBlock::Paragraph { .. }) || b.is_list_item())
        {
            self.overlay.fence_menu = None;
            return;
        }
        let text = self.doc.leaf_rendered_text(addr);
        let end = clamp_str_boundary(&text, caret);
        let prefix = &text[..end];
        let Some(after_ticks) = prefix.strip_prefix("```") else {
            self.overlay.fence_menu = None;
            return;
        };
        if after_ticks.contains('`') || after_ticks.contains('\n') || after_ticks.len() > 24 {
            self.overlay.fence_menu = None;
            return;
        }
        let query = after_ticks.trim().to_string();
        let query_changed = self
            .overlay.fence_menu
            .as_ref()
            .is_none_or(|f| f.addr != addr || f.query != query);
        let count = lang::filter_languages(&query).len();
        let selected = self
            .overlay.fence_menu
            .as_ref()
            .filter(|f| f.addr == addr && f.query == query)
            .map_or(0, |f| if count == 0 { 0 } else { f.selected.min(count - 1) });
        if query_changed {
            self.overlay.fence_scroll.scroll_to_item(0);
        }
        self.overlay.fence_menu = Some(FenceMenuState {
            addr,
            query,
            selected,
        });
    }

    pub(in crate::workspace) fn apply_fence_language(
        &mut self,
        lang_token: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(fence) = self.overlay.fence_menu.take() else {
            return;
        };
        let LeafAddr::Block(idx) = fence.addr else {
            return;
        };
        if idx >= self.doc.blocks.len() {
            return;
        }
        self.sync_doc_cursor();
        self.doc.push_undo();
        let id = self.doc.blocks[idx].id();
        let is_mmd = lang_token.eq_ignore_ascii_case("mermaid");
        // 段落原地变代码块；列表项里的挂到同层上一项下面
        self.doc.fence_into_code_block(idx, lang_token);
        if is_mmd {
            self.editing_mermaid_id = Some(id);
            self.with_sync_suppressed(|this| {
                this.mermaid_input.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.focus(window, cx);
                });
            });
        } else {
            self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
            window.focus(&self.focus_handle, cx);
        }
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    /// 选取当前 WYSIWYG 视图中最符合用户关注位置的源码目标 `(md, line, col, total_lines, rel_y)`，
    /// 全程仅调用一次 `emit_with_source_position()`：
    /// - 若当前光标在可视视口内，精确定位到光标所在行与列，并保留其在屏幕中的纵向比例 `rel_y`；
    /// - 若用户滚动浏览到远处（光标在视口外），则定位到当前视口顶部第一个可见块的首行。
    fn wysiwyg_source_sync_target(&self) -> (String, usize, usize, usize, f32) {
        let viewport = self.scroll_handle.bounds();
        let view_top = f32::from(viewport.top());
        let view_h = f32::from(viewport.size.height);
        let view_bottom = view_top + view_h;

        if view_h > 10.0 {
            if let Some(addr) = self.cursor_leaf
                && let Some(key) = self.doc.leaf_key_for(addr)
                && let Some(geom) = self.view_cache.geometries.borrow().get(&key)
            {
                let caret_y = f32::from(geom.position_for_caret(self.cursor_head).y);
                let lh = f32::from(geom.line_height()).max(18.0);
                if caret_y + lh >= view_top - 4.0 && caret_y <= view_bottom + 4.0 {
                    let rel_y = ((caret_y - view_top) / view_h).clamp(0.10, 0.78);
                    let (md, line, col, total) = self
                        .doc
                        .emit_with_source_position(addr, self.cursor_head.index);
                    return (md, line, col, total, rel_y);
                }
            }

            let scroll_top = (-f32::from(self.scroll_handle.offset().y)).max(0.0);
            let tops = self.view_cache.block_tops.borrow();
            if tops.len() > 1 {
                let first_vis = tops
                    .iter()
                    .skip(1)
                    .position(|&bottom| bottom > scroll_top + 16.0)
                    .unwrap_or(0)
                    .min(self.doc.blocks.len().saturating_sub(1));
                let (md, line, col, total) = self
                    .doc
                    .emit_with_source_position(LeafAddr::Block(first_vis), 0);
                return (md, line, col, total, 0.08);
            }
        }

        let addr = self.cursor_leaf.unwrap_or(LeafAddr::Block(0));
        let (md, line, col, total) = self
            .doc
            .emit_with_source_position(addr, self.cursor_head.index);
        (md, line, col, total, 0.25)
    }

    /// 在切入源码模式后将光标与视口滚动同步到 `(target_line, target_col)`：
    /// - 首帧即通过 `set_scroll_offset` 预设大致纵向偏移，杜绝“先闪到开头再跳过去”；
    /// - 下一帧待 `Editor` 完成软换行精确排版后做一次精修，确保目标行稳居 `rel_y` 附近。
    fn scroll_source_editor_to_target(
        &self,
        target_line: usize,
        target_col: usize,
        total_lines: usize,
        rel_y: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let last_line = total_lines.saturating_sub(1);
        let line = target_line.min(last_line) as u32;
        let col = target_col as u32;
        let view_h = f32::from(window.viewport_size().height).max(400.0);
        let approx_lh = (self.font_size() * 1.65).max(16.0);
        let approx_scroll_y = ((target_line as f32 * approx_lh) - view_h * rel_y.clamp(0.08, 0.80)).max(0.0);

        self.source_editor.update(cx, |ed, cx| {
            ed.set_cursor_position(Position::new(line, col), window, cx);
            if approx_scroll_y > 1.0 {
                ed.set_scroll_offset(point(px(0.0), px(-approx_scroll_y)), cx);
            }
        });

        let entity = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = entity.update(cx, |this, cx| {
                if this.mode != EditorViewMode::SourceCode {
                    return;
                }
                let vh = f32::from(window.viewport_size().height).max(400.0);
                let lh = (this.font_size() * 1.65).max(16.0);
                let visible_lines = (vh / lh).max(6.0);
                let lower_pad = ((1.0 - rel_y.clamp(0.08, 0.80)) * visible_lines).round() as usize;
                let anchor_line = target_line.saturating_add(lower_pad).min(last_line) as u32;
                this.source_editor.update(cx, |ed, cx| {
                    if anchor_line > line {
                        ed.set_cursor_position(Position::new(anchor_line, 0), window, cx);
                    }
                    ed.set_cursor_position(Position::new(line, col), window, cx);
                });
                cx.notify();
            });
        });
    }

    pub(in crate::workspace) fn set_mode(&mut self, next: EditorViewMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == next {
            return;
        }
        self.close_whiteboard_editor_if_open(window, cx);
        self.close_anchored_overlays();
        self.cancel_smooth_scroll();
        let was_wysiwyg = self.mode == EditorViewMode::Wysiwyg;
        if was_wysiwyg && next != EditorViewMode::Wysiwyg {
            let (md, target_line, target_col, total_lines, rel_y) =
                self.wysiwyg_source_sync_target();
            self.close_inline_video_runtime();
            self.editing_video_id = None;
            self.editing_mermaid_id = None;
            self.selected_image = None;
            self.ime_marked_range = None;
            self.sync_source_editor_with_markdown(md, true, window, cx);
            self.mode = next;
            self.source.mode_entered_at = Some(Instant::now());
            self.scroll_source_editor_to_target(
                target_line,
                target_col,
                total_lines,
                rel_y,
                window,
                cx,
            );
        } else if !was_wysiwyg && next == EditorViewMode::Wysiwyg {
            let src_line = self.source_editor.read(cx).cursor_position().line as usize;
            if self.source.edited_since_sync {
                let raw = self.source_editor.read(cx).text().to_string();
                let was_dirty = self.doc.dirty;
                let rebuilt = RichDoc::from_markdown(&raw, self.doc.file_path.clone());
                self.doc.adopt_content(rebuilt);
                self.doc.dirty = was_dirty;
                self.source.edited_since_sync = false;
                self.source.synced_key = Some(self.doc_cache_key());
            }
            // 后台解析可能已把源码采用进文档（此时上面跳过），所见即所得的几何缓存一律作废
            self.view_cache.geometries.borrow_mut().clear();
            let target_block = self.doc.block_index_for_source_line(src_line);
            let target_addr = LeafAddr::Block(target_block);
            self.place_caret(target_addr, Caret::new(0), false);
            self.mode = next;
            self.source.mode_entered_at = None;
            window.focus(&self.focus_handle, cx);
            self.scroll_to_leaf(target_addr, window, cx);
        } else {
            self.mode = next;
        }
        self.editor_view_anim_epoch = self.editor_view_anim_epoch.wrapping_add(1);
        self.editor_view_anim_dir = if next == EditorViewMode::SourceCode {
            motion::ViewDirection::Left
        } else {
            motion::ViewDirection::Right
        };
        self.refresh_search(cx);
        cx.notify();
    }

}
