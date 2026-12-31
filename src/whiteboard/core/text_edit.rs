//! 正在编辑的文字：光标、选区和输入法的临时文字。位置都是 UTF-8 字节偏移，
//! 系统输入法用 UTF-16 偏移，这里负责两边的换算。还有按词、按段跳光标和双击选词。

use std::ops::Range;

#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    /// 正在编辑的元素
    pub id: String,
    /// 光标，也是选区会动的那一头
    pub cursor: usize,
    /// 选区不动的那一头；和光标重合时没有选中文字
    pub anchor: usize,
    /// 输入法还没确认的文字
    pub marked: Option<Range<usize>>,
    /// 上下移动光标时想停在的横坐标（相对元素），左右移动和打字后清掉
    pub goal: Option<f32>,
    /// 光标正好在自动换行的地方时，画在上一行末尾而不是下一行开头（点在那一行行尾时）
    pub wrap_end: bool,
}

impl TextEdit {
    /// 光标放在 cursor，没有选区。
    pub fn at(id: String, cursor: usize) -> Self {
        Self { id, cursor, anchor: cursor, marked: None, goal: None, wrap_end: false }
    }

    /// 选中 range，光标在末尾。
    pub fn selecting(id: String, range: Range<usize>) -> Self {
        Self { id, cursor: range.end, anchor: range.start, marked: None, goal: None, wrap_end: false }
    }

    /// 选中的字节范围，可能是空的。
    pub fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    pub fn has_selection(&self) -> bool {
        self.cursor != self.anchor
    }

    /// 光标挪到 to；extend 时选区不动的一头留在原地，否则选区收起来。
    pub fn move_to(&mut self, to: usize, extend: bool) {
        self.cursor = to;
        self.wrap_end = false;
        if !extend {
            self.anchor = to;
        }
    }

    /// 正文里 `replaced` 那一段换成了 `new_len` 字节的新文字：光标、选区和输入法的临时文字跟着挪。
    /// 紧挨在后面的算在后面，光标停在新文字的末尾。
    pub fn follow_splice(&mut self, replaced: &Range<usize>, new_len: usize) {
        let follow = |at: usize| {
            if at >= replaced.end {
                at - replaced.len() + new_len
            } else {
                at.min(replaced.start)
            }
        };
        self.cursor = follow(self.cursor);
        self.anchor = follow(self.anchor);
        self.marked = self.marked.take().map(|marked| follow(marked.start)..follow(marked.end));
        self.goal = None;
        self.wrap_end = false;
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.anchor = range.start;
        self.cursor = range.end;
        self.wrap_end = false;
    }
}

pub fn utf16_offset(content: &str, offset: usize) -> usize {
    content[..offset].encode_utf16().count()
}

pub fn byte_offset(content: &str, utf16_offset: usize) -> usize {
    let mut count = 0;
    for (index, character) in content.char_indices() {
        if count >= utf16_offset {
            return index;
        }
        count += character.len_utf16();
    }
    content.len()
}

pub fn byte_range(content: &str, range: &Range<usize>) -> Range<usize> {
    byte_offset(content, range.start)..byte_offset(content, range.end)
}

pub fn utf16_range(content: &str, range: &Range<usize>) -> Range<usize> {
    utf16_offset(content, range.start)..utf16_offset(content, range.end)
}

pub fn previous_boundary(content: &str, cursor: usize) -> usize {
    content[..cursor].char_indices().next_back().map_or(0, |(index, _)| index)
}

pub fn next_boundary(content: &str, cursor: usize) -> usize {
    content[cursor..].chars().next().map_or(cursor, |character| cursor + character.len_utf8())
}

pub fn line_start(content: &str, cursor: usize) -> usize {
    content[..cursor].rfind('\n').map_or(0, |index| index + 1)
}

pub fn line_end(content: &str, cursor: usize) -> usize {
    content[cursor..].find('\n').map_or(content.len(), |index| cursor + index)
}

/// 字的类别：同一类连在一起算一个词。中日韩文字连成一串算一个词（和 Windows 记事本一样），标点单独成类。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Wide,
    Punctuation,
}

fn class(character: char) -> Class {
    let wide_punctuation = matches!(
        character,
        '\u{3000}'..='\u{303f}' | '\u{ff00}'..='\u{ff0f}' | '\u{ff1a}'..='\u{ff20}' | '\u{ff3b}'..='\u{ff40}' | '\u{ff5b}'..='\u{ff65}' | '\u{2018}'..='\u{201f}' | '\u{2026}'
    );
    if character.is_whitespace() {
        Class::Space
    } else if wide_punctuation {
        Class::Punctuation
    } else if character >= '\u{2e80}' {
        Class::Wide
    } else if character.is_alphanumeric() || character == '_' {
        Class::Word
    } else {
        Class::Punctuation
    }
}

/// Ctrl+右：跳过当前这个词，再跳过后面的空白。换行单独停一次。
pub fn next_word(content: &str, cursor: usize) -> usize {
    let mut characters = content[cursor..].char_indices();
    let Some((_, first)) = characters.next() else {
        return cursor;
    };
    if first == '\n' {
        return cursor + 1;
    }
    let kind = class(first);
    let mut in_space = kind == Class::Space;
    for (index, character) in characters {
        let here = class(character);
        let stop = character == '\n' || if in_space { here != Class::Space } else { here != kind && here != Class::Space };
        if stop {
            return cursor + index;
        }
        in_space |= here == Class::Space;
    }
    content.len()
}

/// Ctrl+左：跳过前面的空白，再跳到这个词的开头。换行单独停一次。
pub fn previous_word(content: &str, cursor: usize) -> usize {
    let mut characters = content[..cursor].char_indices().rev().peekable();
    while let Some(&(index, character)) = characters.peek() {
        if character == '\n' {
            // 紧挨着换行时跨过它，停在上一行末尾
            return if index + 1 == cursor { index } else { index + 1 };
        }
        if class(character) != Class::Space {
            break;
        }
        characters.next();
    }
    let Some(&(_, first)) = characters.peek() else {
        return 0;
    };
    let kind = class(first);
    for (index, character) in characters {
        if character == '\n' || class(character) != kind {
            return index + character.len_utf8();
        }
    }
    0
}

/// 双击选中的那个词：offset 处的字连同前后同类的字。点在词和空白之间时选词。
pub fn word_at(content: &str, offset: usize) -> Range<usize> {
    let after = content[offset..].chars().next().filter(|character| *character != '\n').map(class);
    let before = content[..offset].chars().next_back().filter(|character| *character != '\n').map(class);
    let kind = match (before, after) {
        (_, Some(kind)) if kind != Class::Space => kind,
        (Some(kind), _) => kind,
        (None, Some(kind)) => kind,
        (None, None) => return offset..offset,
    };
    let same = |character: char| character != '\n' && class(character) == kind;
    let start = content[..offset]
        .char_indices()
        .rev()
        .find(|(_, character)| !same(*character))
        .map_or(0, |(index, character)| index + character.len_utf8());
    let end = content[offset..]
        .char_indices()
        .find(|(_, character)| !same(*character))
        .map_or(content.len(), |(index, _)| offset + index);
    start..end
}

/// 三击选中的一段：offset 所在的那一行，到换行符为止。
pub fn paragraph_at(content: &str, offset: usize) -> Range<usize> {
    line_start(content, offset)..line_end(content, offset)
}

pub fn text_start(_: &str, _: usize) -> usize {
    0
}

pub fn text_end(content: &str, _: usize) -> usize {
    content.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_offsets_handle_surrogate_pairs() {
        let content = "a😀中";
        assert_eq!(utf16_offset(content, content.len()), 4);
        assert_eq!(byte_offset(content, 3), 5);
        assert_eq!(byte_offset(content, 99), content.len());
        assert_eq!(byte_range(content, &(1..3)), 1..5);
        assert_eq!(utf16_range(content, &(1..5)), 1..3);
    }

    #[test]
    fn cursor_moves_by_whole_characters() {
        let content = "a中b";
        assert_eq!(previous_boundary(content, 4), 1);
        assert_eq!(next_boundary(content, 1), 4);
        assert_eq!(previous_boundary(content, 0), 0);
        assert_eq!(next_boundary(content, content.len()), content.len());
    }

    #[test]
    fn words_jump_over_runs_of_the_same_kind() {
        let content = "hello, world  中文字。ok\nnext";
        assert_eq!(next_word(content, 0), 5);
        assert_eq!(next_word(content, 5), 7);
        assert_eq!(next_word(content, 7), 14);
        let wide = content.find('中').unwrap();
        assert_eq!(next_word(content, wide), content.find('。').unwrap());
        let newline = content.find('\n').unwrap();
        assert_eq!(next_word(content, newline), newline + 1);
        assert_eq!(previous_word(content, 12), 7);
        assert_eq!(previous_word(content, 7), 5);
        assert_eq!(previous_word(content, newline + 1), newline);
        assert_eq!(previous_word(content, content.len()), newline + 1);
        assert_eq!(previous_word(content, 0), 0);
    }

    #[test]
    fn double_click_picks_the_word_under_the_pointer() {
        let content = "hello world\n中文字，好";
        assert_eq!(word_at(content, 2), 0..5);
        assert_eq!(word_at(content, 5), 0..5);
        assert_eq!(word_at(content, 11), 6..11);
        let wide = content.find('文').unwrap();
        assert_eq!(word_at(content, wide), content.find('中').unwrap()..content.find('，').unwrap());
        assert_eq!(paragraph_at(content, wide), 12..content.len());
        assert_eq!(word_at("", 0), 0..0);
    }

    #[test]
    fn selection_keeps_its_anchor_while_extending() {
        let mut edit = TextEdit::at("a".into(), 3);
        edit.move_to(6, true);
        assert_eq!(edit.selection(), 3..6);
        edit.move_to(1, true);
        assert_eq!(edit.selection(), 1..3);
        edit.move_to(2, false);
        assert!(!edit.has_selection());
    }

    #[test]
    fn line_boundaries_stop_at_newlines() {
        let content = "ab\ncd\nef";
        assert_eq!((line_start(content, 4), line_end(content, 4)), (3, 5));
        assert_eq!((line_start(content, 1), line_end(content, 7)), (0, 8));
    }
}
