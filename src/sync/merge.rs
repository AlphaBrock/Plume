//! 把两份文件合成一份：按行比较，每处不同由用户选留哪边。没有不同的行原样保留，换行符、空行都不动。

use std::collections::HashMap;
use std::ops::Range;

use crate::storage::fileio::{self, TextEncoding};

/// 超过这个大小不逐处比较，只能整份选一边
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const BOM: &str = "\u{feff}";

/// 中间不同的部分两边行数相乘超过这个数就不再细分，整段算一处不同
const LCS_CELLS: usize = 4_000_000;

/// 比较结果里的一段
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chunk {
    Same(String),
    /// 两边不同的一处；只有一边有内容时另一边为空
    Differ { ours: String, theirs: String },
}

/// 一处不同留哪边
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Ours,
    Theirs,
    /// 两边都留，先放 ours
    Both,
}

impl Chunk {
    /// 用户还没选时的默认：只有一边有的内容留下来，两边都改了的先留 ours
    pub fn default_choice(&self) -> Choice {
        match self {
            Self::Differ { ours, .. } if ours.is_empty() => Choice::Theirs,
            _ => Choice::Ours,
        }
    }
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// 比较时不管行尾的换行符：一边是 CRLF、一边是 LF，或者最后一行没有换行，不算不同
fn key(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

/// 公共子序列里的行号对，按先后排好
fn matching_lines(a: &[&str], b: &[&str]) -> Vec<(usize, usize)> {
    let prefix = a.iter().zip(b).take_while(|(x, y)| key(x) == key(y)).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| key(x) == key(y)).count();
    let (ra, rb) = (prefix..a.len() - suffix, prefix..b.len() - suffix);
    let mut out: Vec<(usize, usize)> = (0..prefix).map(|i| (i, i)).collect();
    middle(a, b, ra.clone(), rb.clone(), &mut out);
    out.extend((0..suffix).map(|i| (ra.end + i, rb.end + i)));
    out
}

fn middle(a: &[&str], b: &[&str], ra: Range<usize>, rb: Range<usize>, out: &mut Vec<(usize, usize)>) {
    if ra.is_empty() || rb.is_empty() {
        return;
    }
    if ra.len().saturating_mul(rb.len()) > LCS_CELLS {
        // 太长：用两边都只出现一次的行把它切开再各自比较
        let anchors = unique_anchors(a, b, &ra, &rb);
        let (mut from_a, mut from_b) = (ra.start, rb.start);
        for &(i, j) in &anchors {
            small(a, b, from_a..i, from_b..j, out);
            out.push((i, j));
            (from_a, from_b) = (i + 1, j + 1);
        }
        small(a, b, from_a..ra.end, from_b..rb.end, out);
        return;
    }
    small(a, b, ra, rb, out);
}

/// 两边都只出现一次的同样的行，取先后顺序一致的最长一串
fn unique_anchors(a: &[&str], b: &[&str], ra: &Range<usize>, rb: &Range<usize>) -> Vec<(usize, usize)> {
    let mut seen: HashMap<&str, (usize, usize, usize, usize)> = HashMap::new();
    for i in ra.clone() {
        let e = seen.entry(key(a[i])).or_default();
        (e.0, e.1) = (e.0 + 1, i);
    }
    for j in rb.clone() {
        let e = seen.entry(key(b[j])).or_default();
        (e.2, e.3) = (e.2 + 1, j);
    }
    let mut pairs: Vec<(usize, usize)> =
        seen.into_iter().filter(|(k, e)| !k.trim().is_empty() && e.0 == 1 && e.2 == 1).map(|(_, e)| (e.1, e.3)).collect();
    pairs.sort_unstable();
    // 按 b 的行号求最长递增子序列
    let mut tails: Vec<usize> = Vec::new();
    let mut prev = vec![usize::MAX; pairs.len()];
    for ix in 0..pairs.len() {
        let at = tails.partition_point(|&t| pairs[t].1 < pairs[ix].1);
        if at > 0 {
            prev[ix] = tails[at - 1];
        }
        if at == tails.len() {
            tails.push(ix);
        } else {
            tails[at] = ix;
        }
    }
    let mut chain = Vec::new();
    let mut cur = tails.last().copied().unwrap_or(usize::MAX);
    while cur != usize::MAX {
        chain.push(pairs[cur]);
        cur = prev[cur];
    }
    chain.reverse();
    chain
}

fn small(a: &[&str], b: &[&str], ra: Range<usize>, rb: Range<usize>, out: &mut Vec<(usize, usize)>) {
    let (n, m) = (ra.len(), rb.len());
    if n == 0 || m == 0 || n.saturating_mul(m) > LCS_CELLS {
        return;
    }
    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if key(a[ra.start + i]) == key(b[rb.start + j]) {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if key(a[ra.start + i]) == key(b[rb.start + j]) {
            out.push((ra.start + i, rb.start + j));
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
}

/// 比较两份文本。相同的部分取 `ours` 的写法
pub fn compare(ours: &str, theirs: &str) -> Vec<Chunk> {
    let (a, b) = (lines(ours), lines(theirs));
    let mut pairs = matching_lines(&a, &b);
    // 只靠空行对上的不算分界，否则一段改动会被段落间的空行切得很碎
    drop_blank_bridges(&a, &b, &mut pairs);
    let mut out: Vec<Chunk> = Vec::new();
    let (mut i, mut j) = (0, 0);
    for (pa, pb) in pairs.into_iter().chain([(a.len(), b.len())]) {
        if pa > i || pb > j {
            out.push(Chunk::Differ { ours: a[i..pa].concat(), theirs: b[j..pb].concat() });
        }
        if pa < a.len() && pb < b.len() {
            match out.last_mut() {
                Some(Chunk::Same(text)) => text.push_str(a[pa]),
                _ => out.push(Chunk::Same(a[pa].to_string())),
            }
        }
        (i, j) = (pa + 1, pb + 1);
    }
    out
}

/// 去掉夹在两处“两边都有内容”的改动之间、只有空行的匹配
fn drop_blank_bridges(a: &[&str], b: &[&str], pairs: &mut Vec<(usize, usize)>) {
    let mut keep = vec![true; pairs.len()];
    let mut start = 0;
    while start < pairs.len() {
        // 一串连续的匹配
        let mut end = start + 1;
        while end < pairs.len() && pairs[end] == (pairs[end - 1].0 + 1, pairs[end - 1].1 + 1) {
            end += 1;
        }
        let blank = pairs[start..end].iter().all(|&(i, _)| key(a[i]).trim().is_empty());
        if blank && start > 0 && end < pairs.len() {
            let before = pairs[start - 1];
            let after = pairs[end];
            let both_before = pairs[start].0 > before.0 + 1 && pairs[start].1 > before.1 + 1;
            let both_after = after.0 > pairs[end - 1].0 + 1 && after.1 > pairs[end - 1].1 + 1;
            if both_before && both_after && a.len() + b.len() > 0 {
                keep[start..end].fill(false);
            }
        }
        start = end;
    }
    let mut it = keep.iter();
    pairs.retain(|_| *it.next().unwrap_or(&true));
}

/// 按每处的选择拼出结果；`choices` 和不同处一一对应，缺的用默认选择
pub fn assemble(chunks: &[Chunk], choices: &[Choice]) -> String {
    let mut out = String::new();
    let mut picked = choices.iter().copied();
    for chunk in chunks {
        match chunk {
            Chunk::Same(text) => push_line_safe(&mut out, text),
            Chunk::Differ { ours, theirs } => match picked.next().unwrap_or_else(|| chunk.default_choice()) {
                Choice::Ours => push_line_safe(&mut out, ours),
                Choice::Theirs => push_line_safe(&mut out, theirs),
                Choice::Both => {
                    push_line_safe(&mut out, ours);
                    // 两段正文挨在一起会并成一段，中间补一个空行
                    if is_paragraph_edge(ours, theirs) {
                        push_line_safe(&mut out, "\n");
                    }
                    push_line_safe(&mut out, theirs);
                }
            },
        }
    }
    out
}

/// 两份文本文件的比较结果，能按选择写回字节。编码、BOM 和换行符都跟着 ours
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextMerge {
    pub chunks: Vec<Chunk>,
    bom: bool,
    encoding: TextEncoding,
}

impl TextMerge {
    /// 图片等不是文本的、编码认不出的、太大的返回 `None`
    pub fn new(ours: &[u8], theirs: &[u8]) -> Option<Self> {
        if ours.len().max(theirs.len()) > MAX_TEXT_BYTES || ours.contains(&0) || theirs.contains(&0) {
            return None;
        }
        let (ours, encoding) = fileio::decode_text(ours.to_vec()).ok()?;
        let (theirs, _) = fileio::decode_text(theirs.to_vec()).ok()?;
        let (bom, ours) = ours.strip_prefix(BOM).map_or((false, ours.as_str()), |t| (true, t));
        let mut theirs = theirs.strip_prefix(BOM).unwrap_or(&theirs).replace("\r\n", "\n");
        if ours.contains("\r\n") {
            theirs = theirs.replace('\n', "\r\n");
        }
        Some(Self { chunks: compare(ours, &theirs), bom, encoding })
    }

    pub fn build(&self, choices: &[Choice]) -> Vec<u8> {
        let text = format!("{}{}", if self.bom { BOM } else { "" }, assemble(&self.chunks, choices));
        fileio::encode_text(&text, self.encoding).into_owned()
    }
}

/// 前一段最后一行没有换行（文件末尾）时补上，不让两行粘在一起
fn push_line_safe(out: &mut String, text: &str) {
    if !text.is_empty() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(text);
}

fn is_paragraph_edge(before: &str, after: &str) -> bool {
    let plain = |line: Option<&str>| {
        line.is_some_and(|l| {
            let t = l.trim_start();
            !t.trim().is_empty() && !t.starts_with(['-', '*', '+', '|', '>', '#', '`', '~']) && !t.starts_with(|c: char| c.is_ascii_digit())
        })
    };
    plain(before.lines().next_back()) && plain(after.lines().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn difference_count(chunks: &[Chunk]) -> usize {
        chunks.iter().filter(|c| matches!(c, Chunk::Differ { .. })).count()
    }

    fn differ(ours: &str, theirs: &str) -> Chunk {
        Chunk::Differ { ours: ours.into(), theirs: theirs.into() }
    }

    #[test]
    fn files_keep_their_encoding_and_line_endings() {
        let ours = [b"\xef\xbb\xbf".as_slice(), "一\r\n二\r\n".as_bytes()].concat();
        let merged = TextMerge::new(&ours, "一\n二\n三\n".as_bytes()).unwrap();
        assert_eq!(difference_count(&merged.chunks), 1, "换行符不同不算改动");
        assert_eq!(merged.build(&[Choice::Ours]), ours);
        assert_eq!(merged.build(&[Choice::Theirs]), [ours.as_slice(), "三\r\n".as_bytes()].concat());
        // GBK 写的“你”和 UTF-8 的对方
        let gbk = TextMerge::new(b"\xc4\xe3\n", "你\n好\n".as_bytes()).unwrap();
        assert_eq!(gbk.build(&[Choice::Theirs]), b"\xc4\xe3\n\xba\xc3\n");
        assert!(TextMerge::new(b"\x89PNG\0", b"a").is_none());
    }

    #[test]
    fn equal_text_has_no_differences() {
        assert_eq!(compare("", ""), []);
        assert_eq!(compare("a\n\nb\n", "a\n\nb\n"), [Chunk::Same("a\n\nb\n".into())]);
        // 只有换行符不同也不算，取 ours 的写法
        assert_eq!(compare("a\r\nb", "a\nb\n"), [Chunk::Same("a\r\nb".into())]);
    }

    #[test]
    fn edits_additions_and_removals() {
        let ours = "# T\n\none\n\ntwo changed here\n\nthree\n";
        let theirs = "# T\n\none\n\ntwo\n\nthree\n\nfour\n";
        let chunks = compare(ours, theirs);
        assert_eq!(chunks, [
            Chunk::Same("# T\n\none\n\n".into()),
            differ("two changed here\n", "two\n"),
            Chunk::Same("\nthree\n".into()),
            differ("", "\nfour\n"),
        ]);
        assert_eq!(difference_count(&chunks), 2);
        // 默认：改过的留 ours，只有对方有的也留下
        assert_eq!(assemble(&chunks, &[]), "# T\n\none\n\ntwo changed here\n\nthree\n\nfour\n");
        assert_eq!(assemble(&chunks, &[Choice::Theirs, Choice::Ours]), "# T\n\none\n\ntwo\n\nthree\n");
        assert_eq!(assemble(&chunks, &[Choice::Both, Choice::Ours]), "# T\n\none\n\ntwo changed here\n\ntwo\n\nthree\n");
    }

    #[test]
    fn every_side_can_be_rebuilt_exactly() {
        let cases = [
            ("a\nb\nc\n", "x\nb\ny\n"),
            ("a\n\nb\n\nc", "a\n\nB\n\nC\n"),
            ("", "only theirs\n"),
            ("same\r\n\r\nmore\r\n", "same\r\n\r\nother\r\n"),
            ("- a\n- b\n- c\n", "- c\n- a\n"),
        ];
        for (ours, theirs) in cases {
            let chunks = compare(ours, theirs);
            let n = difference_count(&chunks);
            assert_eq!(assemble(&chunks, &vec![Choice::Ours; n]), ours, "{chunks:?}");
            let back = assemble(&chunks, &vec![Choice::Theirs; n]);
            assert_eq!(back.lines().collect::<Vec<_>>(), theirs.lines().collect::<Vec<_>>(), "{chunks:?}");
        }
    }

    #[test]
    fn neighbouring_rewritten_paragraphs_stay_one_difference() {
        let chunks = compare("keep\n\nalpha one\n\nbeta one\n\nend\n", "keep\n\nalpha two\n\nbeta two\n\nend\n");
        assert_eq!(difference_count(&chunks), 1, "{chunks:?}");
        assert_eq!(chunks[1], differ("alpha one\n\nbeta one\n", "alpha two\n\nbeta two\n"));
    }

    #[test]
    fn keeping_both_list_items_or_lines_without_newline() {
        let chunks = compare("- a\n- mine\n- z\n", "- a\n- yours\n- z\n");
        assert_eq!(assemble(&chunks, &[Choice::Both]), "- a\n- mine\n- yours\n- z\n");
        let chunks = compare("top\nmine", "top\nyours");
        assert_eq!(assemble(&chunks, &[Choice::Both]), "top\nmine\n\nyours");
    }

    #[test]
    fn long_documents_still_find_the_small_differences() {
        // 首尾都不同，中间几千行相同：不能整篇算一处
        let body: String = (0..6000).map(|i| format!("line {i}\n")).collect();
        let chunks = compare(&format!("mine\n{body}end mine\n"), &format!("yours\n{body}end yours\n"));
        assert_eq!(difference_count(&chunks), 2);
    }
}
