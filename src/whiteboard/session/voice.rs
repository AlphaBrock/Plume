//! 白板里的语音输入：识别服务在工作区，这里只管把文字写到哪儿。
//! - 正在编辑的文字、便签、形状和画框名称：边说边写在光标处，未定稿的那段原地替换；
//! - 评论和回复的输入框：说完一句写入一句，正在说的由底部浮条预览；
//! - 途中移动光标或改了字：已写出的留在原处，剩下的写到新光标处；
//! - 换到别的文字或别的评论：听写停止，不接着往新地方写。

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::{App, Context, Window};

use crate::whiteboard::core::model::Kind;
use crate::whiteboard::interaction::editor::Editor;

use super::WhiteboardSession;
use super::comments::InputPlace;

type ToggleCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// 当作识别热词的画布文字最多取这么多字
const CONTEXT_CHARS: usize = 400;

#[derive(Default)]
pub(super) struct Voice {
    /// 工作区开关语音输入的入口
    toggle: Option<ToggleCallback>,
    /// 底部浮条正显示着：画布底部的提示往上让
    pub(super) bar_open: bool,
    /// 正在听写
    pub(super) listening: bool,
    writer: Writer,
    /// 这次听写写在哪里
    place: Option<Place>,
    /// 评论框里还没写入的这句话
    unsent: String,
}

/// 正在输入的地方
#[derive(Clone, PartialEq)]
enum Place {
    /// 画布上的元素
    Text(String),
    Comment(InputPlace),
}

/// 往正在编辑的文字里写。一句话先反复改写（未定稿），最后定稿一次。
#[derive(Default)]
struct Writer {
    /// 未定稿的文字：写在哪个元素里、什么位置、写的是什么
    draft: Option<(String, Range<usize>, String)>,
    /// 这次听写已经写过字了：之后遇到选区只收起，不把选中的字替换掉
    started: bool,
    /// 这句话已经留在别处的字数
    left_behind: usize,
}

fn skip_chars(text: &str, count: usize) -> &str {
    text.char_indices().nth(count).map_or("", |(at, _)| &text[at..])
}

impl Writer {
    /// 未定稿的那段还在原处、光标还跟在后面时返回它的范围。否则它就留在那儿了，后面的另外写。
    fn aligned(&mut self, editor: &Editor) -> Option<Range<usize>> {
        let (id, range, written) = self.draft.as_ref()?;
        let still = editor.editing_text().is_some_and(|(content, edit)| {
            let caret = match &edit.marked {
                Some(marked) => marked.start,
                None if edit.has_selection() => return false,
                None => edit.cursor,
            };
            edit.id == *id && caret == range.end && content.get(range.clone()) == Some(written.as_str())
        });
        if still {
            return Some(range.clone());
        }
        self.left_behind += written.chars().count();
        self.draft = None;
        None
    }

    /// 新的一段从哪儿开始写。输入法正在组字时写在组字前面。
    fn place(&self, editor: &Editor) -> Option<Range<usize>> {
        let (_, edit) = editor.editing_text()?;
        Some(match &edit.marked {
            Some(marked) => marked.start..marked.start,
            None if self.started => edit.cursor..edit.cursor,
            None => edit.selection(),
        })
    }

    fn write(&mut self, editor: &mut Editor, range: Range<usize>, text: &str) -> Range<usize> {
        // 画框名称只有一行
        let text = if editor.editing_kind() == Some(Kind::Frame) { text.replace('\n', " ") } else { text.to_string() };
        let written = range.start..range.start + text.len();
        editor.dictate_text(range, &text);
        self.started = true;
        written
    }

    fn partial(&mut self, editor: &mut Editor, text: &str) {
        let old = self.aligned(editor);
        let text = skip_chars(text, self.left_behind);
        let Some(range) = old.clone().or_else(|| self.place(editor)) else {
            return;
        };
        if old.is_none() && text.is_empty() {
            return;
        }
        if self.draft.as_ref().is_some_and(|(_, _, written)| written == text) {
            return;
        }
        let written = self.write(editor, range, text);
        self.draft = editor
            .editing_text()
            .map(|(content, edit)| (edit.id.clone(), written.clone(), content[written].to_string()));
    }

    /// `stopping`：已经按了停止，这是最后一句的定稿。
    fn commit(&mut self, editor: &mut Editor, text: &str, stopping: bool) {
        let had_draft = self.draft.is_some();
        let old = self.aligned(editor);
        let skip = self.left_behind;
        // 定稿可能只到这句话的前半段，剩下的字数留给后面的定稿去扣
        self.left_behind = skip.saturating_sub(text.chars().count());
        // 停止时整句已经写在原处，之后光标又动过：不再往新位置补标点
        if stopping && old.is_none() && (had_draft || skip > 0) {
            return;
        }
        let text = skip_chars(text, skip);
        let Some(range) = old.clone().or_else(|| self.place(editor)) else {
            return;
        };
        if old.is_some() || !text.is_empty() {
            self.write(editor, range, text);
        }
        self.draft = None;
    }
}

impl WhiteboardSession {
    /// 界面上的麦克风按钮按下时调用谁。
    pub fn set_voice_toggle(&mut self, toggle: impl Fn(&mut Window, &mut App) + 'static) {
        self.voice.toggle = Some(Rc::new(toggle));
    }

    pub(super) fn toggle_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(toggle) = self.voice.toggle.clone() {
            // 工作区会回头更新本会话，等这次更新结束再调用
            window.defer(cx, move |window, cx| toggle(window, cx));
        }
    }

    pub fn set_voice_state(&mut self, bar_open: bool, listening: bool) {
        (self.voice.bar_open, self.voice.listening) = (bar_open, listening);
    }

    /// 画布上的文字，给识别当热词。
    pub fn voice_context(&self) -> String {
        let mut out = String::new();
        for text in self.editor.elements.iter().map(|element| element.text.trim()).filter(|text| !text.is_empty()) {
            out.push_str(text);
            out.push(' ');
            if out.chars().count() >= CONTEXT_CHARS {
                break;
            }
        }
        out
    }

    /// 开始听写：没有在输入文字时在画面中间新建一个。对话框开着、没地方写时返回 `false`。
    pub fn voice_begin(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mermaid_open() || self.formula_open() || self.export_open() {
            return false;
        }
        self.voice.writer = Writer::default();
        self.voice.unsent.clear();
        if self.editor.editing.is_none() && !self.comments.busy() {
            self.editor.start_text_in_view(self.size);
        }
        self.voice.place = self.input_place();
        self.voice_focus(window, cx);
        self.after(cx);
        true
    }

    fn input_place(&self) -> Option<Place> {
        match &self.editor.editing {
            Some(edit) => Some(Place::Text(edit.id.clone())),
            None => self.comments.input_place().map(Place::Comment),
        }
    }

    /// 开始听写时的那个文字或评论框还在输入。
    pub fn voice_ready(&self) -> bool {
        let here = self.input_place();
        here.is_some() && here == self.voice.place
    }

    /// 文字写进评论框而不是画布。
    pub fn voice_in_comment(&self) -> bool {
        self.editor.editing.is_none() && self.comments.busy()
    }

    /// 焦点还给正在输入的地方。
    pub fn voice_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.voice_in_comment() {
            self.comment_input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.focus, cx);
        }
    }

    /// 正在说的这句话到目前为止的全文。
    pub fn voice_partial(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.voice_ready() {
            return;
        }
        if self.voice_in_comment() {
            self.voice.unsent = text.to_string();
            return;
        }
        self.voice.writer.partial(&mut self.editor, text);
        self.after(cx);
    }

    /// 一句话定稿。
    pub fn voice_commit(&mut self, text: &str, stopping: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.voice_ready() {
            return;
        }
        if self.voice_in_comment() {
            let writer = &mut self.voice.writer;
            let rest = skip_chars(text, writer.left_behind).to_string();
            writer.left_behind = writer.left_behind.saturating_sub(text.chars().count());
            self.voice.unsent.clear();
            if !rest.is_empty() {
                self.comment_input.update(cx, |input, cx| input.insert(rest, window, cx));
                cx.notify();
            }
            return;
        }
        self.voice.writer.commit(&mut self.editor, text, stopping);
        self.after(cx);
    }

    /// 评论要发出去了：正在说、还没写进输入框的半句话一起发，之后不再写第二遍。
    pub(super) fn take_unsent_voice(&mut self) -> String {
        let unsent = std::mem::take(&mut self.voice.unsent);
        let rest = skip_chars(&unsent, self.voice.writer.left_behind).to_string();
        self.voice.writer.left_behind += rest.chars().count();
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::vec2;
    use crate::whiteboard::core::text_edit;

    fn measure(text: &str, size: f32, _: crate::whiteboard::core::model::Font) -> (f32, f32) {
        (text.chars().count() as f32 * size, size)
    }

    fn typing(text: &str) -> Editor {
        let mut editor = Editor::new(measure, 1);
        editor.start_text_in_view(vec2(800., 600.));
        editor.insert_text(text);
        editor
    }

    fn content(editor: &Editor) -> &str {
        editor.editing_text().map_or("", |(content, _)| content)
    }

    #[test]
    fn a_sentence_is_rewritten_in_place_until_it_settles() {
        let (mut editor, mut voice) = (typing("标题"), Writer::default());
        voice.partial(&mut editor, "今天");
        voice.partial(&mut editor, "今天开回");
        voice.partial(&mut editor, "今天开会讨论");
        assert_eq!(content(&editor), "标题今天开会讨论");
        voice.commit(&mut editor, "今天开会讨论。", false);
        voice.partial(&mut editor, "下一");
        voice.commit(&mut editor, "下一句。", true);
        assert_eq!(content(&editor), "标题今天开会讨论。下一句。");
    }

    #[test]
    fn moving_the_caret_leaves_what_was_said_and_goes_on_there() {
        let (mut editor, mut voice) = (typing("头尾"), Writer::default());
        voice.partial(&mut editor, "一二");
        editor.move_cursor(text_edit::text_start, false);
        voice.partial(&mut editor, "一二三四");
        assert_eq!(content(&editor), "三四头尾一二");
        voice.commit(&mut editor, "一二三四。", false);
        assert_eq!(content(&editor), "三四。头尾一二");
    }

    #[test]
    fn stopping_after_the_caret_moved_adds_nothing_elsewhere() {
        let (mut editor, mut voice) = (typing("头尾"), Writer::default());
        voice.partial(&mut editor, "一二");
        editor.move_cursor(text_edit::text_start, false);
        voice.commit(&mut editor, "一二。", true);
        assert_eq!(content(&editor), "头尾一二");
    }

    #[test]
    fn typing_with_an_input_method_is_not_disturbed() {
        let (mut editor, mut voice) = (typing(""), Writer::default());
        voice.partial(&mut editor, "一二");
        // 输入法在后面组字
        editor.replace_text(None, "pin", true);
        voice.partial(&mut editor, "一二三");
        assert_eq!(content(&editor), "一二三pin");
        editor.replace_text(None, "拼", false);
        assert_eq!(content(&editor), "一二三拼");
        // 打完字光标在后面：剩下的接着往后写
        voice.partial(&mut editor, "一二三四");
        assert_eq!(content(&editor), "一二三拼四");
    }

    #[test]
    fn the_first_words_replace_a_selection_but_later_ones_do_not() {
        let (mut editor, mut voice) = (typing("旧文字"), Writer::default());
        editor.select_all_text();
        voice.partial(&mut editor, "新的");
        assert_eq!(content(&editor), "新的");
        voice.commit(&mut editor, "新的。", false);
        editor.select_all_text();
        voice.partial(&mut editor, "再来");
        assert_eq!(content(&editor), "新的。再来");
    }

    #[test]
    fn nothing_is_written_when_no_text_is_being_edited() {
        let (mut editor, mut voice) = (typing("字"), Writer::default());
        editor.commit_text();
        let before = editor.elements.clone();
        voice.partial(&mut editor, "一二");
        voice.commit(&mut editor, "一二。", false);
        assert_eq!(editor.elements, before);
    }
}
