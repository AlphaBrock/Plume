//! 回车/退格/删除分块、水平与垂直光标移动、Tab 缩进与撤销重做同步。

use gpui_kit::{Context, Point, Window, px};
use gpui_kit::base::text::editor_host::Caret;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{
    LeafAddr, RichBlock, RichText, clamp_str_boundary, next_word_in_str, prev_word_in_str,
};
use crate::ui::motion;
use crate::workspace::{FlowShiftAnim, MarkdownWorkspace};
use crate::workspace::types::{EditorViewMode, HARD_BREAK_STR};

impl MarkdownWorkspace {
    /// 读取某块最近一次实测外高（删块或折叠前采集，供流式上收弹簧估算自然幅度）。
    pub(in crate::workspace) fn measured_block_height(&self, idx: usize) -> Option<f32> {
        let id = self.doc.blocks.get(idx)?.id();
        self.view_cache
            .measured
            .borrow()
            .blocks
            .get(&id)
            .map(|m| m.height)
    }

    /// 触发编辑器行/块新增或展开时的顺滑下移动效：新块与下方被推开的块整体从上方轻柔滑落至终位，
    /// 连续快速回车时自动平滑叠加残余位移（限幅 -48px），绝不阻断或延迟打字。
    pub(in crate::workspace) fn trigger_flow_expand(
        &mut self,
        from_idx: usize,
        step_px: Option<f32>,
        cx: &gpui_kit::App,
    ) {
        self.trigger_flow_expand_inner(from_idx, step_px, cx.reduce_motion());
    }

    pub(in crate::workspace) fn trigger_flow_expand_inner(
        &mut self,
        from_idx: usize,
        step_px: Option<f32>,
        reduce_motion: bool,
    ) {
        if reduce_motion {
            self.flow_shift_anim = None;
            return;
        }
        let default_step = (self.font_size() * 1.65 * 0.58).clamp(11.0, 22.0);
        let step = step_px
            .map(|h| (h * 0.58).clamp(default_step, 46.0))
            .unwrap_or(default_step);
        let initial = match &self.flow_shift_anim {
            Some(prev) if prev.spring.is_moving() => (prev.spring.value() - step).clamp(-48.0, 48.0),
            _ => -step,
        };
        let mut spring = motion::Spring::new(initial, motion::SPRING_LINE_ENTER)
            .with_rest(motion::PIXEL_REST);
        spring.animate_to(0.0);
        self.flow_shift_anim = Some(FlowShiftAnim { from_idx, spring });
    }

    /// 触发编辑器退格合并、删行/删块或折叠收起时的顺滑上收动效：下方块从原位轻柔上收至新位置，
    /// 与回车展开形成完全对称的物理手感；连续快速退格自动平滑叠加残余位移（限幅 +48px）。
    pub(in crate::workspace) fn trigger_flow_collapse(
        &mut self,
        from_idx: usize,
        step_px: Option<f32>,
        cx: &gpui_kit::App,
    ) {
        self.trigger_flow_collapse_inner(from_idx, step_px, cx.reduce_motion());
    }

    pub(in crate::workspace) fn trigger_flow_collapse_inner(
        &mut self,
        from_idx: usize,
        step_px: Option<f32>,
        reduce_motion: bool,
    ) {
        if reduce_motion {
            self.flow_shift_anim = None;
            return;
        }
        let default_step = (self.font_size() * 1.65 * 0.58).clamp(11.0, 22.0);
        let step = step_px
            .map(|h| (h * 0.58).clamp(default_step, 46.0))
            .unwrap_or(default_step);
        let initial = match &self.flow_shift_anim {
            Some(prev) if prev.spring.is_moving() => (prev.spring.value() + step).clamp(-48.0, 48.0),
            _ => step,
        };
        let mut spring = motion::Spring::new(initial, motion::SPRING_LINE_ENTER)
            .with_rest(motion::PIXEL_REST);
        spring.animate_to(0.0);
        self.flow_shift_anim = Some(FlowShiftAnim { from_idx, spring });
    }

    pub(in crate::workspace) fn handle_wysiwyg_enter(
        &mut self,
        ctrl: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 有跨块选区时先删掉，再在删除处回车
        self.delete_cross_selection();
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let range = self.selected_byte_range();

        if let LeafAddr::TableCell { block, row, col } = addr {
            if shift {
                let (caret, _) = self.doc.type_in_leaf(addr, range, HARD_BREAK_STR, false, false);
                self.place_caret(addr, Caret::new(caret), false);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
            let row_count = match self.doc.blocks.get(block) {
                Some(RichBlock::Table { rows, .. }) => rows.len(),
                _ => 0,
            };
            let next_row = match row {
                None => Some(0),
                Some(r) if r + 1 < row_count => Some(r + 1),
                Some(_) => {
                    self.doc.table_add_row(block);
                    self.trigger_flow_expand(block + 1, None, cx);
                    Some(row_count)
                }
            };
            self.place_caret(
                LeafAddr::TableCell {
                    block,
                    row: next_row,
                    col,
                },
                Caret::new(0),
                false,
            );
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }

        let LeafAddr::Block(idx) = addr else {
            return;
        };
        let Some(block) = self.doc.blocks.get(idx).cloned() else {
            return;
        };

        if matches!(
            block,
            RichBlock::CodeBlock { .. }
                | RichBlock::Frontmatter { .. }
                | RichBlock::MathBlock { .. }
                | RichBlock::HtmlBlock { .. }
                | RichBlock::Definition { .. }
                | RichBlock::Alert { .. }
        ) {
            // 提示块：光标在空的最后一行时回车，删掉这行、在提示块后面新开一段
            let exit_alert = matches!(block, RichBlock::Alert { .. }) && range.is_empty() && {
                let text = self.doc.leaf_rendered_text(addr);
                range.end == text.len() && (text.is_empty() || text.ends_with('\n'))
            };
            if ctrl || exit_alert {
                if exit_alert {
                    let text = self.doc.leaf_rendered_text(addr);
                    if text.ends_with('\n') {
                        let end = text.len();
                        self.doc.type_in_leaf(addr, end - 1..end, "", false, false);
                    }
                }
                let p = self.doc.new_empty_paragraph();
                let next = self.doc.insert_block_after(idx, p);
                self.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                self.trigger_flow_expand(next, None, cx);
            } else {
                // 代码块里是普通换行；引用和提示块里是硬换行，保存后在别的编辑器里也是换行
                let line_break = if block.raw_text().is_some() {
                    "\n"
                } else {
                    HARD_BREAK_STR
                };
                let (caret, _) = self.doc.type_in_leaf(addr, range, line_break, false, false);
                self.place_caret(addr, Caret::new(caret), false);
                self.trigger_flow_expand(idx + 1, None, cx);
            }
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }

        if shift {
            let (caret, _) = self.doc.type_in_leaf(addr, range, HARD_BREAK_STR, false, false);
            self.place_caret(addr, Caret::new(caret), false);
            self.trigger_flow_expand(idx + 1, None, cx);
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }

        self.sync_doc_cursor();
        let (left_rt, right_rt) = {
            let mut cur_rt = self
                .doc
                .blocks
                .get(idx)
                .and_then(RichBlock::rich_text)
                .cloned()
                .unwrap_or_default();
            let split_pos = if !range.is_empty() {
                cur_rt.delete_range(range.clone())
            } else {
                self.cursor_head.index
            };
            cur_rt.split_at(split_pos)
        };

        // 段落内输入 `[TOC]` / `---` / `***` / `___` 或 ```lang、引用内输入 `[!TIP]` 按回车：块级快捷转换
        if range.is_empty() {
            if self.doc.convert_alert_tag_on_enter(idx) {
                self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
            if let Some(next_addr) = self.doc.convert_toc_paragraph_on_enter(idx) {
                self.place_caret(next_addr, Caret::new(0), false);
                self.trigger_flow_expand(next_addr.block_index(), None, cx);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
            if let Some(RichBlock::Paragraph { content, .. }) = self.doc.blocks.get(idx) {
                let plain = content.rendered_text();
                let trimmed = plain.trim();
                if matches!(trimmed, "---" | "***" | "___") {
                    self.doc.push_undo();
                    let id = self.doc.blocks[idx].id();
                    self.doc.blocks[idx] = RichBlock::ThematicBreak { id };
                    let p = self.doc.new_empty_paragraph();
                    let next = self.doc.insert_block_after(idx, p);
                    self.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                    self.trigger_flow_expand(next, None, cx);
                    self.schedule_caret_reveal(window, cx);
                    cx.notify();
                    return;
                }
            }
            // 段落或列表项里 ```lang 回车：插代码块（列表项里挂到同层上一项下面）
            let fence_lang = self
                .doc
                .blocks
                .get(idx)
                .filter(|b| matches!(b, RichBlock::Paragraph { .. }) || b.is_list_item())
                .and_then(RichBlock::rich_text)
                .and_then(|rt| {
                    let plain = rt.rendered_text();
                    let lang = plain.trim().strip_prefix("```")?;
                    (!lang.contains('`')).then(|| lang.trim().to_string())
                });
            if let Some(lang_s) = fence_lang {
                self.doc.push_undo();
                let id = self.doc.blocks[idx].id();
                let is_mmd = lang_s.eq_ignore_ascii_case("mermaid");
                self.doc.fence_into_code_block(idx, lang_s);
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
                }
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
        }

        // 引用里的空段落回车：退出一层引用
        let quote_exit = range.is_empty()
            && match self.doc.blocks.get(idx) {
                Some(RichBlock::Blockquote { content, .. }) => content.is_empty(),
                Some(RichBlock::Paragraph { content, .. }) => {
                    content.is_empty() && self.doc.nest_of(idx).last() == Some(&Ctn::Quote)
                }
                _ => false,
            };
        if quote_exit {
            let old_x = self.block_visual_indent(idx);
            self.doc.push_undo();
            let id = self.doc.blocks[idx].id();
            if matches!(self.doc.blocks[idx], RichBlock::Blockquote { .. }) {
                self.doc.blocks[idx] = RichBlock::Paragraph {
                    id,
                    content: RichText::default(),
                };
            } else if let Some(path) = self.doc.nest.get_mut(&id) {
                path.pop();
                if path.is_empty() {
                    self.doc.nest.remove(&id);
                }
            }
            self.doc.dirty = true;
            let new_x = self.block_visual_indent(idx);
            self.animate_block_horizontal(id, old_x - new_x, cx);
            self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }

        // 空列表子内容段落按 Enter（Typora 双回车）：自动升为该层的下一个同级列表项并接续编号
        if range.is_empty() {
            let old_x = self.block_visual_indent(idx);
            let bid = self.doc.blocks.get(idx).map(RichBlock::id);
            if self.doc.enter_on_empty_list_continuation(idx) {
                if let Some(id) = bid {
                    let new_x = self.block_visual_indent(idx);
                    self.animate_block_horizontal(id, old_x - new_x, cx);
                }
                self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
        }

        // 空列表项按 Enter：深层的退回上一层接着那层编号，最外层的退出列表回到普通段落并重排后续编号
        let is_empty_list = range.is_empty()
            && self.doc.blocks.get(idx).is_some_and(|cur| {
                cur.is_list_item() && cur.rich_text().is_some_and(RichText::is_empty)
            });
        if is_empty_list {
            let old_x = self.block_visual_indent(idx);
            let bid = self.doc.blocks.get(idx).map(RichBlock::id);
            if self.doc.outdent_empty_list_item(idx) || self.doc.exit_empty_top_level_list_item(idx) {
                if let Some(id) = bid {
                    let new_x = self.block_visual_indent(idx);
                    self.animate_block_horizontal(id, old_x - new_x, cx);
                }
                self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
                return;
            }
        }

        let next_idx = self.doc.split_block_on_enter(idx, left_rt, right_rt);
        self.place_caret(LeafAddr::Block(next_idx), Caret::new(0), false);
        self.trigger_flow_expand(next_idx, None, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn handle_wysiwyg_backspace(
        &mut self,
        word: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.caret_motion.borrow_mut().snap_next_move();
        let prev_blocks = self.doc.blocks.len();
        if self.delete_cross_selection() {
            let removed = prev_blocks.saturating_sub(self.doc.blocks.len());
            if removed > 0 {
                let from_idx = self.current_block_index() + 1;
                self.trigger_flow_collapse(
                    from_idx,
                    Some((removed as f32) * self.font_size() * 1.65),
                    cx,
                );
            }
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let range = self.selected_byte_range();
        if !range.is_empty() {
            let text_before = self.doc.leaf_rendered_text(addr);
            let s = clamp_str_boundary(&text_before, range.start);
            let e = clamp_str_boundary(&text_before, range.end);
            let removed_lines = text_before[s..e]
                .chars()
                .filter(|&c| c == '\n' || c == '\r')
                .count();
            let (pos, _) = self.doc.replace_in_leaf(addr, range, "");
            self.place_caret(addr, Caret::new(pos), false);
            if removed_lines > 0 {
                self.trigger_flow_collapse(
                    addr.block_index() + 1,
                    Some((removed_lines as f32) * self.font_size() * 1.5),
                    cx,
                );
            }
            self.selected_image = None;
            self.sync_slash_query_after_edit(addr, pos, cx);
            self.sync_fence_menu(addr, pos);
            self.sync_emoji_autocomplete(addr, pos, cx);
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }
        let head = self.cursor_head.index;
        if head > 0 {
            let rendered_before = self.doc.leaf_rendered_text(addr);
            let head_clamped = clamp_str_boundary(&rendered_before, head);
            let prev = if word {
                if let Some(rt) = self.doc.leaf_rich_text(addr) {
                    rt.prev_word_boundary(head)
                } else {
                    prev_word_in_str(&rendered_before, head)
                }
            } else if let Some(rt) = self.doc.leaf_rich_text(addr) {
                rt.prev_boundary(head)
            } else {
                rendered_before[..head_clamped]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i)
            };
            // 光标恰好位于空配对符号中间（如 `(|)`、`""`、`**`）按退格时，同步删除成对右符号
            let mut del_end = head;
            if !word {
                let before_ch = rendered_before[..head_clamped].chars().next_back();
                let after_ch = rendered_before[head_clamped..].chars().next();
                if let (Some(open), Some(close)) = (before_ch, after_ch) {
                    let expected = super::ime::auto_pair_closing(
                        open,
                        self.prefs.auto_pair_brackets,
                        self.prefs.auto_pair_markdown,
                        self.doc.leaf_rich_text(addr).is_some(),
                    );
                    if expected == Some(close) {
                        del_end = head_clamped + close.len_utf8();
                    }
                }
            }
            let ps = clamp_str_boundary(&rendered_before, prev);
            let pe = clamp_str_boundary(&rendered_before, del_end);
            let removed_nl = rendered_before[ps..pe]
                .chars()
                .any(|c| c == '\n' || c == '\r');
            let (pos, _) = self.doc.type_in_leaf(addr, prev..del_end, "", false, false);
            self.place_caret(addr, Caret::new(pos), false);
            if removed_nl {
                self.trigger_flow_collapse(addr.block_index() + 1, None, cx);
            }
            self.selected_image = None;
            self.sync_slash_query_after_edit(addr, pos, cx);
            self.sync_fence_menu(addr, pos);
            self.sync_emoji_autocomplete(addr, pos, cx);
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }

        self.overlay.slash_menu = None;
        self.overlay.fence_menu = None;
        self.overlay.emoji_autocomplete = None;
        let LeafAddr::Block(idx) = addr else {
            return;
        };
        let Some(cur) = self.doc.blocks.get(idx).cloned() else {
            return;
        };
        match cur {
            RichBlock::BulletListItem { .. }
            | RichBlock::OrderedListItem { .. }
            | RichBlock::TaskListItem { .. } => {
                let old_x = self.block_visual_indent(idx);
                let bid = cur.id();
                self.sync_doc_cursor();
                if self.doc.backspace_at_start_of_list_item(idx) {
                    let new_x = self.block_visual_indent(idx);
                    self.animate_block_horizontal(bid, old_x - new_x, cx);
                    self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                    self.schedule_caret_reveal(window, cx);
                    cx.notify();
                }
            }
            RichBlock::Heading { id, content, .. }
            | RichBlock::Blockquote { id, content }
            | RichBlock::Alert { id, content, .. } => {
                let old_x = self.block_visual_indent(idx);
                self.sync_doc_cursor();
                self.doc.push_undo();
                self.doc.blocks[idx] = RichBlock::Paragraph { id, content };
                self.doc.dirty = true;
                let new_x = self.block_visual_indent(idx);
                self.animate_block_horizontal(id, old_x - new_x, cx);
                self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
            }
            RichBlock::Paragraph { content, .. } if idx > 0 => {
                let del_h = self.measured_block_height(idx);
                if matches!(self.doc.blocks[idx - 1], RichBlock::Toc { .. }) {
                    // 删除目录块下方的空白行时仅移除该空白行，保持上方目录块渲染样式不被降级为 `[TOC]` 源码
                    if content.is_empty() {
                        let fallback_idx = self.doc.delete_block(idx);
                        let leaves = self.doc.ordered_leaves();
                        let target = leaves
                            .iter()
                            .rev()
                            .find(|(_, a)| a.block_index() + 1 < idx)
                            .map(|(_, a)| (*a, self.doc.leaf_rendered_text(*a).len()))
                            .or_else(|| {
                                leaves
                                    .iter()
                                    .find(|(_, a)| a.block_index() >= idx - 1)
                                    .map(|(_, a)| (*a, 0))
                            })
                            .unwrap_or((LeafAddr::Block(fallback_idx), 0));
                        self.place_caret(target.0, Caret::new(target.1), false);
                        self.trigger_flow_collapse(idx, del_h, cx);
                        self.schedule_caret_reveal(window, cx);
                        cx.notify();
                    }
                } else if self.doc.blocks[idx - 1].rich_text().is_some() {
                    self.sync_doc_cursor();
                    if let Some(join_offset) = self.doc.merge_paragraph_into_prev(idx) {
                        self.place_caret(LeafAddr::Block(idx - 1), Caret::new(join_offset), false);
                        self.trigger_flow_collapse(idx, del_h, cx);
                        self.schedule_caret_reveal(window, cx);
                        cx.notify();
                    }
                } else if content.is_empty() {
                    self.sync_doc_cursor();
                    self.doc.delete_block(idx);
                    if let Some((target_leaf, end_offset)) = self.prev_editable_leaf_before(idx) {
                        self.place_caret(target_leaf, Caret::new(end_offset), false);
                    } else {
                        self.clamp_cursor_after_doc_change();
                    }
                    self.trigger_flow_collapse(idx, del_h, cx);
                    self.schedule_caret_reveal(window, cx);
                    cx.notify();
                }
            }
            RichBlock::CodeBlock { code, .. } if code.is_empty() && idx > 0 => {
                let del_h = self.measured_block_height(idx);
                self.sync_doc_cursor();
                self.doc.delete_block(idx);
                if let Some((target_leaf, end_offset)) = self.prev_editable_leaf_before(idx) {
                    self.place_caret(target_leaf, Caret::new(end_offset), false);
                } else {
                    self.clamp_cursor_after_doc_change();
                }
                self.trigger_flow_collapse(idx, del_h, cx);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    pub(in crate::workspace) fn handle_wysiwyg_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.caret_motion.borrow_mut().snap_next_move();
        let prev_blocks = self.doc.blocks.len();
        if self.delete_cross_selection() {
            let removed = prev_blocks.saturating_sub(self.doc.blocks.len());
            if removed > 0 {
                self.trigger_flow_collapse(
                    self.current_block_index() + 1,
                    Some((removed as f32) * self.font_size() * 1.65),
                    cx,
                );
            }
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let range = self.selected_byte_range();
        if !range.is_empty() {
            let text_before = self.doc.leaf_rendered_text(addr);
            let s = clamp_str_boundary(&text_before, range.start);
            let e = clamp_str_boundary(&text_before, range.end);
            let removed_lines = text_before[s..e]
                .chars()
                .filter(|&c| c == '\n' || c == '\r')
                .count();
            let (pos, _) = self.doc.replace_in_leaf(addr, range, "");
            self.place_caret(addr, Caret::new(pos), false);
            if removed_lines > 0 {
                self.trigger_flow_collapse(
                    addr.block_index() + 1,
                    Some((removed_lines as f32) * self.font_size() * 1.5),
                    cx,
                );
            }
            self.selected_image = None;
            self.schedule_caret_reveal(window, cx);
            cx.notify();
            return;
        }
        let text = self.doc.leaf_rendered_text(addr);
        let head = clamp_str_boundary(&text, self.cursor_head.index);
        let next_opt = if let Some(rt) = self.doc.leaf_rich_text(addr) {
            rt.next_boundary(head)
        } else if head < text.len() {
            Some(head + text[head..].chars().next().map_or(0, char::len_utf8))
        } else {
            None
        };
        if let Some(next) = next_opt {
            let ne = clamp_str_boundary(&text, next);
            let removed_nl = text[head..ne].chars().any(|c| c == '\n' || c == '\r');
            let (pos, _) = self.doc.type_in_leaf(addr, head..next, "", false, false);
            self.place_caret(addr, Caret::new(pos), false);
            if removed_nl {
                self.trigger_flow_collapse(addr.block_index() + 1, None, cx);
            }
            self.schedule_caret_reveal(window, cx);
            cx.notify();
        } else if let LeafAddr::Block(idx) = addr {
            if idx + 1 < self.doc.blocks.len()
                && self.doc.blocks[idx].rich_text().is_some()
                && matches!(self.doc.blocks[idx + 1], RichBlock::Toc { .. })
            {
                let del_h = self.measured_block_height(idx + 1);
                self.doc.delete_block(idx + 1);
                self.trigger_flow_collapse(idx + 1, del_h, cx);
                self.schedule_caret_reveal(window, cx);
                cx.notify();
            } else if idx + 1 < self.doc.blocks.len()
                && self.doc.blocks[idx].rich_text().is_some()
                && self.doc.blocks[idx + 1].rich_text().is_some()
            {
                let del_h = self.measured_block_height(idx + 1);
                self.sync_doc_cursor();
                if self.doc.merge_next_into_block(idx) {
                    self.trigger_flow_collapse(idx + 1, del_h, cx);
                    self.schedule_caret_reveal(window, cx);
                    cx.notify();
                }
            }
        }
    }

    pub(in crate::workspace) fn move_horizontal(&mut self, forward: bool, word: bool, shift: bool, cx: &mut Context<Self>) {
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let text = self.doc.leaf_rendered_text(addr);
        let head = clamp_str_boundary(&text, self.cursor_head.index);

        if !shift
            && let Some((start, end)) = self.cross_selection()
        {
            let to = if forward { end } else { start };
            self.place_caret(to.leaf, Caret::new(to.offset), false);
            self.ensure_caret_visible(cx);
            cx.notify();
            return;
        }
        if !shift && !self.selected_byte_range().is_empty() {
            let r = self.selected_byte_range();
            let target = if forward { r.end } else { r.start };
            self.place_caret(addr, Caret::new(target), false);
            self.ensure_caret_visible(cx);
            cx.notify();
            return;
        }

        if forward {
            let next_opt = if word {
                if head < text.len() {
                    let next = if let Some(rt) = self.doc.leaf_rich_text(addr) {
                        rt.next_word_boundary(head)
                    } else {
                        next_word_in_str(&text, head)
                    };
                    (next > head).then_some(next)
                } else {
                    None
                }
            } else if let Some(rt) = self.doc.leaf_rich_text(addr) {
                rt.next_boundary(head)
            } else if head < text.len() {
                Some(head + text[head..].chars().next().map_or(0, char::len_utf8))
            } else {
                None
            };
            if let Some(next) = next_opt {
                self.place_caret(addr, Caret::new(next), shift);
            } else {
                let leaves = self.doc.ordered_leaves();
                if let Some(pos) = leaves.iter().position(|(_, a)| *a == addr)
                    && let Some((_, next_addr)) = leaves.get(pos + 1)
                {
                    self.place_caret(*next_addr, Caret::new(0), shift);
                }
            }
        } else if head > 0 {
            let prev = if word {
                if let Some(rt) = self.doc.leaf_rich_text(addr) {
                    rt.prev_word_boundary(head)
                } else {
                    prev_word_in_str(&text, head)
                }
            } else if let Some(rt) = self.doc.leaf_rich_text(addr) {
                rt.prev_boundary(head)
            } else {
                text[..head]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i)
            };
            self.place_caret(addr, Caret::new(prev), shift);
        } else {
            let leaves = self.doc.ordered_leaves();
            if let Some(pos) = leaves.iter().position(|(_, a)| *a == addr)
                && pos > 0
            {
                let (_, prev_addr) = leaves[pos - 1];
                let prev_len = self.doc.leaf_rendered_text(prev_addr).len();
                self.place_caret(prev_addr, Caret::new(prev_len), shift);
            }
        }
        self.overlay.slash_menu = None;
        self.overlay.fence_menu = None;
        self.ensure_caret_visible(cx);
        cx.notify();
    }

    /// 光标所在显示行（自动换行后的那一行）的行首或行尾；还没排版时返回 None。
    pub(in crate::workspace) fn visual_line_edge(&self, addr: LeafAddr, end: bool) -> Option<Caret> {
        let key = self.doc.leaf_key_for(addr)?;
        let geoms = self.view_cache.geometries.borrow();
        let geom = geoms.get(&key)?;
        let pos = geom.position_for_caret(self.cursor_head);
        let b = geom.bounds();
        let y = pos.y + geom.line_height().max(px(18.0)) * 0.5;
        let x = if end { b.right() + px(10_000.) } else { b.left() - px(10_000.) };
        let caret = geom.caret_for_position(Point::new(x, y));
        // 行尾落在硬换行字符后面时退回到它前面（不然光标会跑到下一行行首）
        let text = self.doc.leaf_rendered_text(addr);
        if end && caret.index > 0 && text.as_bytes().get(caret.index - 1) == Some(&b'\n') && caret.index > self.cursor_head.index {
            return Some(Caret::new(caret.index - 1));
        }
        Some(caret)
    }

    pub(in crate::workspace) fn move_vertical(&mut self, down: bool, shift: bool, cx: &mut Context<Self>) {
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let Some(key) = self.doc.leaf_key_for(addr) else {
            return;
        };
        let geoms = self.view_cache.geometries.borrow();
        if let Some(geom) = geoms.get(&key) {
            let cur_pos = geom.position_for_caret(self.cursor_head);
            let lh = geom.line_height().max(px(18.0));
            let b = geom.bounds();
            let probe_y = if down {
                cur_pos.y + lh + lh * 0.4
            } else {
                cur_pos.y - lh * 0.5
            };
            if probe_y >= b.top() && probe_y <= b.bottom() {
                let mut next_caret = geom.caret_for_position(Point::new(cur_pos.x, probe_y));
                let mut skip_to_neighbor = false;
                if !shift
                    && let Some(rt) = self.doc.leaf_rich_text(addr)
                    && rt.is_synthetic_offset(next_caret.index)
                {
                    if down {
                        if let Some(after) = rt.next_boundary(next_caret.index) {
                            next_caret = Caret::new(after);
                        } else {
                            skip_to_neighbor = true;
                        }
                    } else {
                        let src = rt.to_src(next_caret.index, false);
                        next_caret = Caret::new(rt.to_disp(src));
                    }
                }
                if !skip_to_neighbor && next_caret != self.cursor_head {
                    drop(geoms);
                    self.place_caret(addr, next_caret, shift);
                    self.ensure_caret_visible(cx);
                    cx.notify();
                    return;
                }
            }
            let cur_x = cur_pos.x;
            let leaves = self.doc.ordered_leaves();
            if let Some(pos) = leaves.iter().position(|(_, a)| *a == addr) {
                let target_opt = if down {
                    leaves.get(pos + 1).copied()
                } else if pos > 0 {
                    leaves.get(pos - 1).copied()
                } else {
                    None
                };
                if let Some((next_key, next_addr)) = target_opt {
                    let next_caret = if let Some(next_geom) = geoms.get(&next_key) {
                        let nb = next_geom.bounds();
                        let ny = if down {
                            nb.top() + px(4.0)
                        } else {
                            (nb.bottom() - px(4.0)).max(nb.top())
                        };
                        next_geom.caret_for_position(Point::new(cur_x, ny))
                    } else if down {
                        Caret::new(0)
                    } else {
                        Caret::new(self.doc.leaf_rendered_text(next_addr).len())
                    };
                    drop(geoms);
                    self.place_caret(next_addr, next_caret, shift);
                    self.ensure_caret_visible(cx);
                    cx.notify();
                }
            }
        }
    }

    pub(in crate::workspace) fn handle_wysiwyg_tab(&mut self, shift: bool, cx: &mut Context<Self>) {
        // 跨块选区：选中的列表项一起缩进/取消缩进（同步触发横向弹簧滑移）
        if let Some((start, end)) = self.cross_selection() {
            let first = start.leaf.block_index();
            let last = end.leaf.block_index();
            let before: Vec<(usize, u64, f32)> = (first..=last.min(self.doc.blocks.len().saturating_sub(1)))
                .map(|i| (i, self.doc.blocks[i].id(), self.block_visual_indent(i)))
                .collect();
            if self.doc.indent_list_items(first, last, if shift { -1 } else { 1 }) {
                for (i, id, old_x) in before {
                    let new_x = self.block_visual_indent(i);
                    self.animate_block_horizontal(id, old_x - new_x, cx);
                }
            }
            cx.notify();
            return;
        }
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        match addr {
            LeafAddr::TableCell { block, row, col } => {
                // 最后一格按 Tab 在表尾加一行并跳过去（和 Enter 一样，不会跳出表格）
                if !shift
                    && let Some(RichBlock::Table { headers, rows, .. }) = self.doc.blocks.get(block)
                {
                    let last_row = rows.len().checked_sub(1);
                    if row == last_row && col + 1 >= headers.len() {
                        let at = rows.len();
                        self.doc.table_add_row(block);
                        self.trigger_flow_expand(block + 1, None, cx);
                        self.place_caret(LeafAddr::TableCell { block, row: Some(at), col: 0 }, Caret::new(0), false);
                        self.ensure_caret_visible(cx);
                        cx.notify();
                        return;
                    }
                }
                let leaves = self.doc.ordered_leaves();
                if let Some(pos) = leaves.iter().position(|(_, a)| *a == addr) {
                    let target = if shift {
                        pos.checked_sub(1).and_then(|i| leaves.get(i))
                    } else {
                        leaves.get(pos + 1)
                    };
                    if let Some((_, next_addr)) = target {
                        self.place_caret(*next_addr, Caret::new(0), false);
                        self.ensure_caret_visible(cx);
                        cx.notify();
                    }
                }
            }
            LeafAddr::Block(idx) => match self.doc.blocks.get(idx) {
                Some(
                    RichBlock::BulletListItem { .. }
                    | RichBlock::OrderedListItem { .. }
                    | RichBlock::TaskListItem { .. },
                ) => {
                    let old_x = self.block_visual_indent(idx);
                    let id = self.doc.blocks[idx].id();
                    self.sync_doc_cursor();
                    if self.doc.indent_list_items(idx, idx, if shift { -1 } else { 1 }) {
                        let new_x = self.block_visual_indent(idx);
                        self.animate_block_horizontal(id, old_x - new_x, cx);
                        cx.notify();
                    }
                }
                Some(RichBlock::Paragraph { .. }) => {
                    let old_x = self.block_visual_indent(idx);
                    let id = self.doc.blocks[idx].id();
                    self.sync_doc_cursor();
                    if self.doc.indent_paragraph_in_list(idx, if shift { -1 } else { 1 }) {
                        let new_x = self.block_visual_indent(idx);
                        self.animate_block_horizontal(id, old_x - new_x, cx);
                        cx.notify();
                    }
                }
                Some(RichBlock::CodeBlock { .. }) => {
                    let range = self.selected_byte_range();
                    let spaces = if self.prefs.default_indent == 2 { "  " } else { "    " };
                    let (pos, _) = self.doc.type_in_leaf(addr, range, spaces, false, false);
                    self.place_caret(addr, Caret::new(pos), false);
                    cx.notify();
                }
                _ => {}
            },
        }
    }

    /// `Ctrl+]` / `Ctrl+[`（Typora 风格）：增减列表项或列表子内容段落的缩进层级。
    pub(in crate::workspace) fn handle_wysiwyg_indent(&mut self, outdent: bool, cx: &mut Context<Self>) {
        let delta = if outdent { -1 } else { 1 };
        self.sync_doc_cursor();
        if let Some((start, end)) = self.cross_selection() {
            let first = start.leaf.block_index();
            let last = end.leaf.block_index();
            let before: Vec<(usize, u64, f32)> = (first..=last.min(self.doc.blocks.len().saturating_sub(1)))
                .map(|i| (i, self.doc.blocks[i].id(), self.block_visual_indent(i)))
                .collect();
            if self.doc.indent_list_items(first, last, delta) {
                for (i, id, old_x) in before {
                    let new_x = self.block_visual_indent(i);
                    self.animate_block_horizontal(id, old_x - new_x, cx);
                }
                cx.notify();
            }
            return;
        }
        if let Some(LeafAddr::Block(idx)) = self.cursor_leaf {
            let old_x = self.block_visual_indent(idx);
            let bid = self.doc.blocks.get(idx).map(RichBlock::id);
            if self.doc.indent_list_items(idx, idx, delta) {
                if let Some(id) = bid {
                    let new_x = self.block_visual_indent(idx);
                    self.animate_block_horizontal(id, old_x - new_x, cx);
                }
                cx.notify();
            }
        }
    }

    fn apply_history_cursor(
        &mut self,
        cursor: crate::markdown::richtext::CursorSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_transient_overlays();
        self.selected_image = None;
        self.ime_marked_range = None;
        self.table_ui.drag = None;
        self.block_drag = None;
        self.cursor_leaf = cursor.leaf;
        self.anchor_leaf = None;
        self.cursor_anchor = cursor.anchor;
        self.cursor_head = Caret::new(cursor.head);
        self.clamp_cursor_after_doc_change();
        self.reset_caret_blink();
        if self.mode != EditorViewMode::Wysiwyg {
            self.sync_source_editor_from_doc(false, window, cx);
        } else {
            self.schedule_caret_reveal(window, cx);
        }
        self.refresh_search(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn do_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prev_len = self.doc.blocks.len();
        self.sync_doc_cursor();
        if let Some(cursor) = self.doc.undo() {
            let new_len = self.doc.blocks.len();
            self.apply_history_cursor(cursor, window, cx);
            self.restore_auto_uploads(window, cx);
            if self.mode == EditorViewMode::Wysiwyg && new_len != prev_len {
                let cur_idx = self.current_block_index();
                let diff = new_len.abs_diff(prev_len) as f32;
                let step = Some(diff * self.font_size() * 1.65);
                if new_len > prev_len {
                    self.trigger_flow_expand(cur_idx, step, cx);
                } else {
                    self.trigger_flow_collapse(cur_idx + 1, step, cx);
                }
            }
        }
    }

    pub(in crate::workspace) fn do_redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prev_len = self.doc.blocks.len();
        self.sync_doc_cursor();
        if let Some(cursor) = self.doc.redo() {
            let new_len = self.doc.blocks.len();
            self.apply_history_cursor(cursor, window, cx);
            self.restore_auto_uploads(window, cx);
            if self.mode == EditorViewMode::Wysiwyg && new_len != prev_len {
                let cur_idx = self.current_block_index();
                let diff = new_len.abs_diff(prev_len) as f32;
                let step = Some(diff * self.font_size() * 1.65);
                if new_len > prev_len {
                    self.trigger_flow_expand(cur_idx, step, cx);
                } else {
                    self.trigger_flow_collapse(cur_idx + 1, step, cx);
                }
            }
        }
    }

}
