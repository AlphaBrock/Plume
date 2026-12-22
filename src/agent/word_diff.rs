//! AI 修改前后的文字对比：按词比较，中日韩文字按字比较。审阅时用它标出新加的字、在旧版本上划掉删去的字，
//! 时间线上的“+a −b”也由它算出。
//!
//! 算法是对词序列求最长公共子序列；先去掉相同的开头和结尾，剩下的部分太长（两边词数相乘超过上限）
//! 就不细分，整段算删掉再加上，保证在 UI 线程上耗时可控。

use std::collections::HashMap;
use std::ops::Range;

/// 两边词数相乘的上限：超过就整段算改动
pub(crate) const LCS_CELLS: usize = 250_000;

/// 一次对比的结果，区间都是字节下标
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WordDiff {
    /// 新文本里新加的部分
    pub(crate) inserted: Vec<Range<usize>>,
    /// 旧文本里删去的部分
    pub(crate) deleted: Vec<Range<usize>>,
    /// 新加了几个词（中日韩文字按字算，空白不算）
    pub(crate) words_added: usize,
    pub(crate) words_removed: usize,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // 平假名、片假名
        | 0x3400..=0x4DBF // 扩展 A
        | 0x4E00..=0x9FFF // 基本汉字
        | 0xAC00..=0xD7AF // 韩文
        | 0xF900..=0xFAFF
        | 0x20000..=0x2FFFF)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Space,
    Word,
    Single,
}

/// 切成词：连续的字母数字算一个词，连续的空白算一段，中日韩文字和标点每个字符单独算
fn tokenize(s: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut last: Option<Kind> = None;
    for (i, c) in s.char_indices() {
        let kind = if c.is_whitespace() {
            Kind::Space
        } else if is_cjk(c) || !(c.is_alphanumeric() || c == '_') {
            Kind::Single
        } else {
            Kind::Word
        };
        let end = i + c.len_utf8();
        match (last, out.last_mut()) {
            (Some(k), Some(r)) if k == kind && kind != Kind::Single => r.end = end,
            _ => out.push(i..end),
        }
        last = Some(kind);
    }
    out
}

fn is_word(s: &str, r: &Range<usize>) -> bool {
    !s[r.clone()].chars().all(char::is_whitespace)
}

/// 相邻（或只隔着空白）的区间并成一段
fn merge(text: &str, ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(prev) if text[prev.end..r.start].chars().all(char::is_whitespace) => prev.end = r.end,
            _ => out.push(r),
        }
    }
    out
}

/// 对比旧文本和新文本
#[cfg(test)]
pub(crate) fn diff_words(old: &str, new: &str) -> WordDiff {
    diff_words_within(old, new, &mut usize::MAX.clone())
}

/// 同上，但一连串对比共用一份工作量 `budget`（两边词数相乘的累计）：用完以后不再细分，整段算改动
pub(crate) fn diff_words_within(old: &str, new: &str, budget: &mut usize) -> WordDiff {
    let a = tokenize(old);
    let b = tokenize(new);
    // 去掉相同的开头和结尾
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && old[a[pre].clone()] == new[b[pre].clone()] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && old[a[a.len() - 1 - suf].clone()] == new[b[b.len() - 1 - suf].clone()] {
        suf += 1;
    }
    let a_mid = &a[pre..a.len() - suf];
    let b_mid = &b[pre..b.len() - suf];

    let mut deleted_tokens: Vec<Range<usize>> = Vec::new();
    let mut inserted_tokens: Vec<Range<usize>> = Vec::new();
    let cells = a_mid.len().saturating_mul(b_mid.len());
    if cells > LCS_CELLS.min(*budget) || cells == 0 {
        deleted_tokens.extend(a_mid.iter().cloned());
        inserted_tokens.extend(b_mid.iter().cloned());
    } else {
        let (n, m) = (a_mid.len(), b_mid.len());
        *budget -= cells;
        // 每个不同的词编一个号，比较时只比号码
        let mut ids: HashMap<&str, u32> = HashMap::new();
        let mut intern = |word| {
            let next = ids.len() as u32;
            *ids.entry(word).or_insert(next)
        };
        let av: Vec<u32> = a_mid.iter().map(|r| intern(&old[r.clone()])).collect();
        let bv: Vec<u32> = b_mid.iter().map(|r| intern(&new[r.clone()])).collect();
        // lcs[i][j]：a[i..] 和 b[j..] 的最长公共子序列长度
        let mut lcs = vec![0u32; (n + 1) * (m + 1)];
        let at = |i: usize, j: usize| i * (m + 1) + j;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[at(i, j)] = if av[i] == bv[j] { lcs[at(i + 1, j + 1)] + 1 } else { lcs[at(i + 1, j)].max(lcs[at(i, j + 1)]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if av[i] == bv[j] {
                i += 1;
                j += 1;
            } else if lcs[at(i + 1, j)] >= lcs[at(i, j + 1)] {
                deleted_tokens.push(a_mid[i].clone());
                i += 1;
            } else {
                inserted_tokens.push(b_mid[j].clone());
                j += 1;
            }
        }
        deleted_tokens.extend(a_mid[i..].iter().cloned());
        inserted_tokens.extend(b_mid[j..].iter().cloned());
    }
    let words_removed = deleted_tokens.iter().filter(|r| is_word(old, r)).count();
    let words_added = inserted_tokens.iter().filter(|r| is_word(new, r)).count();
    // 只剩空白的改动不标
    let deleted: Vec<_> = deleted_tokens.into_iter().filter(|r| is_word(old, r)).collect();
    let inserted: Vec<_> = inserted_tokens.into_iter().filter(|r| is_word(new, r)).collect();
    WordDiff { inserted: merge(new, inserted), deleted: merge(old, deleted), words_added, words_removed }
}

/// 两段文字有多像（0–1）：相同的词占两边词数之和的比例，用来判断改前改后的块是不是同一块
pub(crate) fn similarity(old: &str, new: &str, d: &WordDiff) -> f32 {
    let (a, b) = (count_words(old), count_words(new));
    if a + b == 0 {
        return 1.0;
    }
    let same = a.saturating_sub(d.words_removed);
    2.0 * same as f32 / (a + b) as f32
}

/// 一段文字里有哪些词（不管顺序，排好序），用来先粗筛两段像不像
pub(crate) struct WordBag(Vec<u32>);

/// 给一批文字各做一个 [`WordBag`]，词的编号在这一批里通用
pub(crate) fn word_bags<'a>(texts: impl Iterator<Item = &'a String>) -> Vec<WordBag> {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    texts
        .map(|text| {
            let mut words: Vec<u32> = tokenize(text)
                .into_iter()
                .filter(|r| is_word(text, r))
                .map(|r| {
                    let next = ids.len() as u32;
                    *ids.entry(&text[r]).or_insert(next)
                })
                .collect();
            words.sort_unstable();
            WordBag(words)
        })
        .collect()
}

impl WordBag {
    /// [`similarity`] 的上限：两边共有的词再多，按顺序对得上的也不会比这更多
    pub(crate) fn similarity_bound(&self, other: &Self) -> f32 {
        let (a, b) = (&self.0, &other.0);
        if a.is_empty() && b.is_empty() {
            return 1.0;
        }
        let (mut i, mut j, mut same) = (0, 0, 0usize);
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    same += 1;
                    i += 1;
                    j += 1;
                }
            }
        }
        2.0 * same as f32 / (a.len() + b.len()) as f32
    }
}

/// 一段文字里词的个数（整块新加或整块删掉时用）
pub(crate) fn count_words(s: &str) -> usize {
    tokenize(s).iter().filter(|r| is_word(s, r)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces<'a>(s: &'a str, rs: &[Range<usize>]) -> Vec<&'a str> {
        rs.iter().map(|r| &s[r.clone()]).collect()
    }

    #[test]
    fn english_words() {
        let old = "Plume brings AI tools into the editor.";
        let new = "Plume 0.6 brings AI tools into the editor, with review.";
        let d = diff_words(old, new);
        assert_eq!(pieces(new, &d.inserted), vec!["0.6", ", with review"]);
        assert!(d.deleted.is_empty());
        assert_eq!(d.words_added, 6);
    }

    #[test]
    fn replaced_word_is_both_deleted_and_inserted() {
        let d = diff_words("ship it today", "ship it tomorrow");
        assert_eq!(pieces("ship it tomorrow", &d.inserted), vec!["tomorrow"]);
        assert_eq!(pieces("ship it today", &d.deleted), vec!["today"]);
        assert_eq!((d.words_added, d.words_removed), (1, 1));
    }

    #[test]
    fn cjk_is_compared_by_character() {
        let old = "今天下午开会讨论搜索";
        let new = "明天下午开会讨论全局搜索";
        let d = diff_words(old, new);
        assert_eq!(pieces(new, &d.inserted), vec!["明", "全局"]);
        assert_eq!(pieces(old, &d.deleted), vec!["今"]);
        assert_eq!((d.words_added, d.words_removed), (3, 1));
    }

    #[test]
    fn identical_and_empty() {
        assert_eq!(diff_words("same text", "same text"), WordDiff::default());
        let d = diff_words("", "brand new");
        assert_eq!(pieces("brand new", &d.inserted), vec!["brand new"]);
        assert_eq!(count_words("两个字 and two"), 5);
    }

    #[test]
    fn bag_bound_is_never_below_the_real_similarity() {
        let texts: Vec<String> = [
            "ship it today", "today it ship", "今天下午开会讨论搜索", "明天下午开会讨论全局搜索", "", "  ", "a a a b", "a b b",
        ].map(String::from).to_vec();
        let bags = word_bags(texts.iter());
        for (x, bx) in texts.iter().zip(&bags) {
            for (y, by) in texts.iter().zip(&bags) {
                assert!(bx.similarity_bound(by) + 1e-6 >= similarity(x, y, &diff_words(x, y)), "{x} / {y}");
            }
        }
    }

    #[test]
    fn shared_budget_stops_fine_grained_diffs() {
        let mut budget = 10;
        let d = diff_words_within("x one two y", "x three four y", &mut budget);
        assert_eq!((d.words_added, budget), (2, 1));
        assert_eq!(diff_words_within("x one two y", "x three four y", &mut budget).inserted.len(), 1);
        assert_eq!(budget, 1);
    }

    #[test]
    fn huge_inputs_fall_back_to_whole_replacement() {
        let old: String = (0..800).map(|i| format!("a{i} ")).collect();
        let new: String = (0..800).map(|i| format!("b{i} ")).collect();
        let d = diff_words(&old, &new);
        assert_eq!(d.words_removed, 800);
        assert_eq!(d.words_added, 800);
        assert_eq!(d.inserted.len(), 1);
    }
}
