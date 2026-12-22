//! 拼写检查的状态：查过的词和当前画面上要标的位置。

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use crate::markdown::richtext::LeafAddr;

/// 最多记住多少个词，超过就从头记
const MAX_KNOWN: usize = 10_000;

/// 画面上有哪些词由什么决定：文档版本、光标露出的符号、显示的块
#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::workspace) struct PageKey {
    pub(in crate::workspace) doc: (u64, u64),
    pub(in crate::workspace) reveal: Option<(LeafAddr, Option<usize>)>,
    pub(in crate::workspace) blocks: Range<usize>,
}

pub(in crate::workspace) struct PageWord {
    pub(in crate::workspace) leaf_key: u64,
    pub(in crate::workspace) range: Range<usize>,
    pub(in crate::workspace) word: String,
}

pub(in crate::workspace) type SpellMarks = Rc<Vec<(u64, Range<usize>)>>;

#[derive(Default)]
pub(in crate::workspace) struct SpellState {
    /// 查过的词对不对
    known: HashMap<String, bool>,
    /// 正在等着查或在查
    pub(in crate::workspace) busy: bool,
    /// 系统里没有可用的词典：不再发起检查
    pub(in crate::workspace) no_dictionary: bool,
    page: Option<(PageKey, Vec<PageWord>)>,
    marks: Option<SpellMarks>,
}

impl SpellState {
    pub(in crate::workspace) fn set_page(&mut self, key: PageKey, words: impl FnOnce() -> Vec<PageWord>) {
        if self.page.as_ref().is_none_or(|(k, _)| *k != key) {
            self.page = Some((key, words()));
            self.marks = None;
        }
    }

    /// 画面上拼错的词
    pub(in crate::workspace) fn marks(&mut self) -> SpellMarks {
        let (known, page) = (&self.known, &self.page);
        self.marks
            .get_or_insert_with(|| {
                let words = page.iter().flat_map(|(_, words)| words);
                Rc::new(words.filter(|w| known.get(&w.word) == Some(&false)).map(|w| (w.leaf_key, w.range.clone())).collect())
            })
            .clone()
    }

    /// 画面上没查过的词，去掉重复；`typing` 是光标正停在末尾的那个词，还没打完，先不查
    pub(in crate::workspace) fn unknown(&self, typing: Option<(u64, usize)>) -> Vec<String> {
        let words = self.page.iter().flat_map(|(_, words)| words);
        let mut out: Vec<String> = words
            .filter(|w| typing != Some((w.leaf_key, w.range.end)) && !self.known.contains_key(&w.word))
            .map(|w| w.word.clone())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    pub(in crate::workspace) fn learn(&mut self, words: Vec<(String, bool)>) {
        if self.known.len() + words.len() > MAX_KNOWN {
            self.known.clear();
        }
        self.known.extend(words);
        self.marks = None;
    }

    pub(in crate::workspace) fn is_wrong(&self, word: &str) -> bool {
        self.known.get(word) == Some(&false)
    }

    /// 加进词典之后：不分大小写都算对
    pub(in crate::workspace) fn accept(&mut self, word: &str) {
        let word = word.to_lowercase();
        for (w, ok) in &mut self.known {
            *ok |= w.to_lowercase() == word;
        }
        self.marks = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(rev: u64) -> PageKey {
        PageKey { doc: (1, rev), reveal: None, blocks: 0..1 }
    }

    fn page() -> Vec<PageWord> {
        let word = |range, word: &str| PageWord { leaf_key: 7, range, word: word.into() };
        vec![word(0..3, "Teh"), word(4..7, "cat"), word(8..11, "teh"), word(12..15, "cat")]
    }

    #[test]
    fn only_unseen_words_are_asked_and_wrong_ones_marked() {
        let mut s = SpellState::default();
        s.set_page(key(1), page);
        assert_eq!(s.unknown(None), ["Teh", "cat", "teh"]);
        assert_eq!(s.unknown(Some((7, 11))), ["Teh", "cat"]);
        assert!(s.marks().is_empty());
        s.learn(vec![("Teh".into(), false), ("cat".into(), true), ("teh".into(), false)]);
        assert!(s.unknown(None).is_empty());
        assert_eq!(*s.marks(), [(7, 0..3), (7, 8..11)]);
        s.accept("teh");
        assert!(s.marks().is_empty() && !s.is_wrong("Teh"));
    }

    #[test]
    fn the_page_is_split_again_only_when_it_changes() {
        let mut s = SpellState::default();
        s.set_page(key(1), page);
        s.set_page(key(1), || panic!("没变不用重新切词"));
        s.set_page(key(2), Vec::new);
        assert!(s.unknown(None).is_empty());
    }
}
