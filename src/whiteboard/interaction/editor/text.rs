//! 文字编辑：开始和结束、输入、光标移动、选字。

use std::ops::Range;

use crate::whiteboard::core::layout;
use crate::whiteboard::core::model::{
    Element, FillStyle, Kind, Rect, STICKY_COLOR, STICKY_SIZE, Style, Vec2, vec2,
};
use crate::whiteboard::core::text_edit::{self, TextEdit};

use super::{Drag, Editor, Modifiers, TEXT_HIT_MARGIN, Tool};

impl Editor {
    // ---- 文字 ----

    fn line_height(&self, style: &Style) -> f32 {
        (self.measure)("Ag", style.font_size, style.font).1
    }

    /// 文字元素的大小跟着内容走；形状和便签放不下里面的文字时长高。
    pub(crate) fn remeasure(&mut self, id: &str) {
        let measure = self.measure;
        if let Some(element) = self.element_mut(id) {
            if element.kind == Kind::Text {
                let lines = element.text.split('\n').count() as f32;
                let style = element.style;
                let width = measure(&element.text, style.font_size, style.font).0;
                // 居中的往两边长，靠右的往左边长
                let grown = width - element.width;
                element.x -= grown / 2. + style.align_in(Kind::Text).shift(grown);
                element.width = width;
                element.height = lines * measure("Ag", style.font_size, style.font).1;
            } else if element.kind.is_container() && !element.text.is_empty() {
                element.height = element.height.max(layout::needed_height(element, measure));
            }
        }
    }

    /// 便签点一下就放下，大小固定，接着直接输入文字。
    pub(super) fn start_sticky(&mut self, point: Vec2) {
        self.begin();
        let (id, seed) = (self.new_id(), self.new_seed());
        let origin = point - vec2(STICKY_SIZE / 2., STICKY_SIZE / 2.);
        let mut element = Element::new(Kind::Sticky, id.clone(), seed, self.style, origin);
        (element.width, element.height) = (STICKY_SIZE, STICKY_SIZE);
        // 便签总是从黄色开始，不跟着上一个形状的背景色走；放下以后可以在面板里换
        element.style.background = Some(STICKY_COLOR);
        element.style.fill = FillStyle::Solid;
        element.style.align = None;
        element.date = self.today.clone();
        self.elements.push(element);
        self.selected.clear();
        self.leave_tool();
        self.editing = Some(TextEdit::at(id, 0));
    }

    pub(super) fn start_text(&mut self, point: Vec2) {
        self.begin();
        let (id, seed) = (self.new_id(), self.new_seed());
        // 点的位置是第一行的中间
        let origin = point - vec2(0., self.line_height(&self.style) / 2.);
        self.elements.push(Element::new(Kind::Text, id.clone(), seed, self.style, origin));
        self.remeasure(&id);
        self.selected.clear();
        self.leave_tool();
        self.editing = Some(TextEdit::at(id, 0));
    }

    /// 在画面中间新建一个文字，光标停在里面。
    pub fn start_text_in_view(&mut self, viewport: Vec2) {
        self.start_text(self.camera.to_scene(viewport * 0.5));
    }

    /// 双击已有的文字或形状开始编辑：全部选中，接着打字就替换掉。
    pub(super) fn edit_text(&mut self, id: &str) {
        let Some(element) = self.element(id) else {
            return;
        };
        let all = 0..element.text.len();
        self.begin();
        self.selected.clear();
        self.editing = Some(TextEdit::selecting(id.to_string(), all));
    }

    /// 正在编辑的是哪种元素的文字。
    pub fn editing_kind(&self) -> Option<Kind> {
        self.editing.as_ref().and_then(|edit| self.element(&edit.id)).map(|element| element.kind)
    }

    /// 结束编辑。没有内容的文字元素不保留。
    pub fn commit_text(&mut self) {
        let Some(edit) = self.editing.take() else {
            return;
        };
        let empty_text = |element: &Element| element.kind == Kind::Text && element.text.trim().is_empty();
        if self.element(&edit.id).is_some_and(empty_text) {
            self.elements.retain(|element| element.id != edit.id);
        } else if self.selects() {
            self.selected = vec![edit.id];
        }
        self.finish();
    }

    /// 画完一个以后回到选择工具；连续使用时留在原来的工具上。
    pub(super) fn leave_tool(&mut self) {
        if !self.keep_tool {
            self.tool = Tool::Select;
        }
    }

    /// 正在编辑的文字内容和光标。
    pub fn editing_text(&self) -> Option<(&str, &TextEdit)> {
        let edit = self.editing.as_ref()?;
        Some((self.element(&edit.id)?.text.as_str(), edit))
    }

    fn edit(&mut self, action: impl FnOnce(&mut String, &mut TextEdit)) {
        let Some(mut edit) = self.editing.take() else {
            return;
        };
        if let Some(element) = self.element_mut(&edit.id) {
            action(&mut element.text, &mut edit);
        }
        self.remeasure(&edit.id);
        self.editing = Some(edit);
    }

    /// range 是字节范围；没有给时替换输入法的临时文字，再没有就替换选中的文字（没选中就是在光标处插入）。
    /// mark 表示新文字还没确认，下次输入会替换它。
    pub fn replace_text(&mut self, range: Option<Range<usize>>, new_text: &str, mark: bool) {
        self.edit(|content, edit| {
            let target = range.or(edit.marked.take()).unwrap_or(edit.selection());
            let target = target.start.min(content.len())..target.end.min(content.len());
            let start = target.start;
            content.replace_range(target, new_text);
            edit.move_to(start + new_text.len(), false);
            edit.goal = None;
            edit.marked = (mark && !new_text.is_empty()).then(|| start..start + new_text.len());
        });
    }

    /// 语音输入：把 `range` 换成 `new_text`，光标停在新文字后面。输入法正在组字时不打断它，只跟着挪位置。
    pub fn dictate_text(&mut self, range: Range<usize>, new_text: &str) {
        self.edit(|content, edit| {
            content.replace_range(range.clone(), new_text);
            edit.follow_splice(&range, new_text.len());
            if edit.marked.is_none() {
                edit.move_to(range.start + new_text.len(), false);
            }
        });
    }

    pub fn unmark_text(&mut self) {
        self.edit(|_, edit| edit.marked = None);
    }

    pub fn insert_text(&mut self, text: &str) {
        self.replace_text(None, &text.replace("\r\n", "\n"), false);
    }

    /// 删掉选中的文字；没选中时删掉光标到 target（比如前一个字、前一个词）之间的文字。
    fn delete_toward(&mut self, target: fn(&str, usize) -> usize) {
        self.edit(|content, edit| {
            let range = if edit.has_selection() {
                edit.selection()
            } else {
                let to = target(content, edit.cursor);
                edit.cursor.min(to)..edit.cursor.max(to)
            };
            content.replace_range(range.clone(), "");
            edit.move_to(range.start, false);
            edit.goal = None;
            edit.marked = None;
        });
    }

    pub fn delete_backward(&mut self) {
        self.delete_toward(text_edit::previous_boundary);
    }

    pub fn delete_forward(&mut self) {
        self.delete_toward(text_edit::next_boundary);
    }

    pub fn delete_word_backward(&mut self) {
        self.delete_toward(text_edit::previous_word);
    }

    pub fn delete_word_forward(&mut self) {
        self.delete_toward(text_edit::next_word);
    }

    /// 用 text_edit 里的函数移动光标，比如 line_end、next_word。extend 时（按着 Shift）扩大选区。
    pub fn move_cursor(&mut self, target: fn(&str, usize) -> usize, extend: bool) {
        self.edit(|content, edit| {
            edit.move_to(target(content, edit.cursor), extend);
            edit.goal = None;
        });
    }

    /// 左右方向键：有选区又没按 Shift 时，光标落到选区的那一头，选区收起来；否则走一个字。
    pub fn move_horizontal(&mut self, forward: bool, extend: bool) {
        self.edit(|content, edit| {
            let to = match (edit.has_selection() && !extend, forward) {
                (true, false) => edit.selection().start,
                (true, true) => edit.selection().end,
                (false, false) => text_edit::previous_boundary(content, edit.cursor),
                (false, true) => text_edit::next_boundary(content, edit.cursor),
            };
            edit.move_to(to, extend);
            edit.goal = None;
        });
    }

    /// 上下方向键：到上一行或下一行里横坐标最近的地方。第一行再往上到开头，最后一行再往下到结尾。
    pub fn move_vertical(&mut self, down: bool, extend: bool) {
        let Some(edit) = self.editing.clone() else {
            return;
        };
        let Some(element) = self.element(&edit.id) else {
            return;
        };
        let measure = self.measure;
        let layout = layout::layout(element, measure);
        let index = layout::caret_line(&layout, edit.cursor, edit.wrap_end);
        let goal = edit.goal.unwrap_or_else(|| self.caret_x(element, &layout, &edit));
        let target = if down { Some(index + 1).filter(|index| *index < layout.lines.len()) } else { index.checked_sub(1) };
        let (to, wrap_end) = match target {
            Some(target) => layout::offset_on_line(element, &layout, target, goal, measure),
            None if down => (element.text.len(), false),
            None => (0, false),
        };
        if let Some(edit) = self.editing.as_mut() {
            edit.move_to(to, extend);
            edit.wrap_end = wrap_end;
            edit.goal = Some(goal);
        }
    }

    /// Ctrl+A：选中正在编辑的全部文字。
    pub fn select_all_text(&mut self) {
        self.edit(|content, edit| edit.select(0..content.len()));
    }

    /// 选中的文字，复制和剪切用。
    pub fn selected_text(&self) -> Option<String> {
        let (content, edit) = self.editing_text()?;
        edit.has_selection().then(|| content[edit.selection()].to_string())
    }

    /// 光标相对元素的横坐标（元素没转时）。
    fn caret_x(&self, element: &Element, layout: &layout::TextLayout, edit: &TextEdit) -> f32 {
        let line = &layout.lines[layout::caret_line(layout, edit.cursor, edit.wrap_end)];
        let prefix = &element.text[line.range.start..edit.cursor.clamp(line.range.start, line.range.end)];
        line.origin.x + (self.measure)(prefix, layout.font_size, layout.font).0
    }

    /// 光标的上下两端（画布坐标）和文字颜色。
    pub fn caret(&self) -> Option<(Vec2, Vec2, crate::whiteboard::core::model::Color)> {
        let (_, edit) = self.editing_text()?;
        let element = self.element(&edit.id)?;
        let layout = layout::layout(element, self.measure);
        let line = &layout.lines[layout::caret_line(&layout, edit.cursor, edit.wrap_end)];
        let top = vec2(element.x + self.caret_x(element, &layout, edit), element.y + line.origin.y);
        let center = element.center();
        let place = |point: Vec2| point.rotated_around(center, element.angle);
        Some((place(top), place(top + vec2(0., layout.line_height)), layout.color))
    }

    /// 选中的文字要铺底色的地方（画布坐标），没有选区时没有。
    pub fn text_selection(&self) -> Option<(&Element, Vec<[Vec2; 4]>)> {
        let (_, edit) = self.editing_text()?;
        if !edit.has_selection() {
            return None;
        }
        let element = self.element(&edit.id)?;
        let layout = layout::layout(element, self.measure);
        Some((element, layout::range_quads(element, &layout, &edit.selection(), true, self.measure)))
    }

    /// 点在 point（画布坐标）处是不是落在正在编辑的文字上：文字周围一圈、形状和便签整个里面、画框的名称那一行。
    /// 落在上面时返回对应的字符边界。
    fn text_offset_at(&self, point: Vec2) -> Option<(usize, bool)> {
        let edit = self.editing.as_ref()?;
        let element = self.element(&edit.id)?;
        let local = point.rotated_around(element.center(), -element.angle);
        let layout = layout::layout(element, self.measure);
        let margin = self.reach(TEXT_HIT_MARGIN);
        let area = match element.kind {
            Kind::Frame => {
                let line = &layout.lines[0];
                let width = (self.measure)(&element.text, layout.font_size, layout.font).0;
                Rect { x: element.x + line.origin.x, y: element.y + line.origin.y, w: width, h: layout.line_height }
            }
            kind if kind.is_container() => Rect { x: element.x, y: element.y, w: element.width, h: element.height },
            kind if kind.is_linear() => layout::label_box(element, &layout, self.measure),
            _ => Rect { x: element.x, y: element.y, w: element.width, h: element.height.max(layout.height()) },
        };
        if !area.expanded(margin).contains(local) {
            return None;
        }
        Some(layout::offset_at(element, &layout, local, self.measure))
    }

    /// 鼠标是不是停在正在编辑的文字上，用来换成文字光标。
    pub fn over_text(&self, screen: Vec2) -> bool {
        self.text_offset_at(self.camera.to_scene(screen)).is_some()
    }

    /// 编辑文字时按在文字上：单击放光标（按着 Shift 扩大选区）并可以拖着选，双击选词，三击选一整段。
    /// 没按在正在编辑的文字上时返回 false，由调用的地方结束编辑。
    pub(super) fn text_down(&mut self, point: Vec2, modifiers: Modifiers, clicks: usize) -> bool {
        let Some((offset, wrap_end)) = self.text_offset_at(point) else {
            return false;
        };
        let Some((content, edit)) = self.editing_text() else {
            return false;
        };
        let mut next = edit.clone();
        next.marked = None;
        next.goal = None;
        match clicks {
            0 | 1 => {
                next.move_to(offset, modifiers.shift);
                next.wrap_end = wrap_end;
                self.drag = Drag::Text;
            }
            2 => next.select(text_edit::word_at(content, offset)),
            _ => next.select(text_edit::paragraph_at(content, offset)),
        }
        self.editing = Some(next);
        true
    }

    /// 正在编辑的文字里离 point（画布坐标）最近的字符边界，点在文字外面也算。
    fn nearest_offset(&self, point: Vec2) -> Option<(usize, bool)> {
        let edit = self.editing.as_ref()?;
        let element = self.element(&edit.id)?;
        let local = point.rotated_around(element.center(), -element.angle);
        let layout = layout::layout(element, self.measure);
        Some(layout::offset_at(element, &layout, local, self.measure))
    }

    /// 输入法问屏幕上某一点对应第几个字。
    pub fn text_index_at(&self, screen: Vec2) -> Option<usize> {
        self.nearest_offset(self.camera.to_scene(screen)).map(|(offset, _)| offset)
    }

    /// 正在按住拖着选字。
    pub fn selecting_text(&self) -> bool {
        self.drag == Drag::Text
    }

    /// 按住拖动选字：光标跟着鼠标走，拖出文字范围时停在最近的那一行。
    pub(super) fn drag_text(&mut self, point: Vec2) {
        let Some((offset, wrap_end)) = self.nearest_offset(point) else {
            return;
        };
        if let Some(edit) = self.editing.as_mut() {
            edit.move_to(offset, true);
            edit.wrap_end = wrap_end;
        }
    }
}
