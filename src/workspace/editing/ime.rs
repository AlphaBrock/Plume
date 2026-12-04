//! Windows 中文输入法（IME）`EntityInputHandler` 实现：UTF-16 偏移映射与候选取词框定位。

use super::super::*;

impl EntityInputHandler for MarkdownWorkspace {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let addr = self.cursor_leaf?;
        let text = self.doc.leaf_rendered_text(addr);
        let rt_helper = TextUnits::new(text.clone());
        let start = rt_helper.utf16_to_utf8(range_utf16.start);
        let end = rt_helper.utf16_to_utf8(range_utf16.end);
        let u16_start = rt_helper.utf8_to_utf16(start);
        let u16_end = rt_helper.utf8_to_utf16(end);
        *adjusted_range = Some(u16_start..u16_end);
        Some(text[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let addr = self.cursor_leaf?;
        let text = self.doc.leaf_rendered_text(addr);
        let rt_helper = TextUnits::new(text);
        let sel = self.selected_byte_range();
        let start = rt_helper.utf8_to_utf16(sel.start);
        let end = rt_helper.utf8_to_utf16(sel.end);
        Some(UTF16Selection {
            range: start..end,
            reversed: self.cursor_head.index < self.cursor_anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let addr = self.cursor_leaf?;
        let marked = self.ime_marked_range.as_ref()?;
        let text = self.doc.leaf_rendered_text(addr);
        let rt_helper = TextUnits::new(text);
        Some(rt_helper.utf8_to_utf16(marked.start)..rt_helper.utf8_to_utf16(marked.end))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ime_marked_range.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_home || self.mode != EditorViewMode::Wysiwyg {
            return;
        }
        if !text.is_empty() && text.chars().all(char::is_control) {
            return;
        }
        // 打字时取消单元格选区，字落在光标所在格
        self.table_ui.sel = None;
        // 有跨块选区时输入先替换掉整个选区
        let range_utf16 = if self.delete_cross_selection() {
            None
        } else {
            range_utf16
        };
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        // 输入法上屏：组合开始时已记过撤销，接着那一步，撤销时不会退回到拼音
        let composing = self.ime_marked_range.is_some();
        let replace_range = if let Some(u16_range) = range_utf16 {
            let rendered = self.doc.leaf_rendered_text(addr);
            let helper = TextUnits::new(rendered);
            helper.utf16_to_utf8(u16_range.start)..helper.utf16_to_utf8(u16_range.end)
        } else if let Some(marked) = self.ime_marked_range.take() {
            marked
        } else {
            self.selected_byte_range()
        };
        self.ime_marked_range = None;
        let insert_pos = replace_range.start.min(replace_range.end);
        let (caret, transformed) = self.doc.type_in_leaf(addr, replace_range, text, true, composing);
        // 刚敲的字正好占满一行时，光标留在这一行末尾（不跳到下一行行首）
        self.place_caret(addr, Caret::upstream(caret), false);

        // 触发 `/`（兼容中文输入法全角 `／`）斜杠快速插入菜单或 ```` ``` ```` 围栏代码块语言匹配菜单
        if transformed {
            self.slash_menu = None;
            self.fence_menu = None;
        } else if (text == "/" || text == "／") && self.doc.leaf_rich_text(addr).is_some() {
            let rendered = self.doc.leaf_rendered_text(addr);
            let at_start_or_space = insert_pos == 0
                || rendered[..clamp_str_boundary(&rendered, insert_pos)]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            if at_start_or_space {
                self.fence_menu = None;
                self.block_menu = None;
                self.emoji_picker = None;
                self.slash_anim_epoch = self.slash_anim_epoch.wrapping_add(1);
                self.slash_menu = Some(SlashMenuState {
                    addr,
                    trigger_offset: Some(insert_pos),
                    query: String::new(),
                    selected: 0,
                    sub: None,
                    table_hover: None,
                });
            }
        } else if self.slash_menu.is_some() {
            self.sync_slash_query_after_edit(addr, caret, cx);
        } else {
            self.sync_fence_menu(addr, caret);
        }

        self.refresh_search(cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_home || self.mode != EditorViewMode::Wysiwyg {
            return;
        }
        let range_utf16 = if self.delete_cross_selection() {
            None
        } else {
            range_utf16
        };
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let first_mark = self.ime_marked_range.is_none();
        let replace_range = if let Some(u16_range) = range_utf16 {
            let rendered = self.doc.leaf_rendered_text(addr);
            let helper = TextUnits::new(rendered);
            helper.utf16_to_utf8(u16_range.start)..helper.utf16_to_utf8(u16_range.end)
        } else if let Some(marked) = self.ime_marked_range.take() {
            marked
        } else {
            self.selected_byte_range()
        };
        let start = replace_range.start.min(replace_range.end);
        // 组合开始记一步撤销（或接着连续输入），组合过程中的拼音不记撤销、不触发快捷语法
        let end = if first_mark {
            self.doc.type_in_leaf(addr, replace_range, new_text, false, false).0
        } else {
            self.doc.replace_in_leaf_silent(addr, replace_range, new_text)
        };
        if new_text.is_empty() {
            self.ime_marked_range = None;
        } else {
            self.ime_marked_range = Some(start..end);
        }
        let caret_pos = if let Some(rel_u16) = new_selected_range_utf16 {
            let helper = TextUnits::new(new_text.to_string());
            start + helper.utf16_to_utf8(rel_u16.end)
        } else {
            end
        };
        self.anchor_leaf = None;
        self.cursor_anchor = caret_pos;
        self.cursor_head = Caret {
            index: caret_pos,
            affinity: CaretAffinity::Downstream,
        };
        self.sync_doc_cursor();
        self.reset_caret_blink();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let addr = self.cursor_leaf?;
        let key = self.doc.leaf_key_for(addr)?;
        let rendered = self.doc.leaf_rendered_text(addr);
        let helper = TextUnits::new(rendered);
        let byte_idx = helper.utf16_to_utf8(range_utf16.start);
        let geoms = self.geometries.borrow();
        let geom = geoms.get(&key)?;
        let pos = geom.position_for_index(byte_idx);
        let h = geom.line_height().max(px(18.0));
        Some(Bounds::new(pos, size(px(2.0), h)))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let addr = self.cursor_leaf?;
        let key = self.doc.leaf_key_for(addr)?;
        let geoms = self.geometries.borrow();
        let geom = geoms.get(&key)?;
        let byte_idx = geom.index_for_position(point);
        let rendered = self.doc.leaf_rendered_text(addr);
        Some(TextUnits::new(rendered).utf8_to_utf16(byte_idx))
    }
}
