//! 所见即所得模式的查找与替换。
//!
//! 命中按看得见的文字算，光标处露出的符号、链接地址不参与，光标停在哪里结果都一样；
//! 替换改的是 Markdown 源码，被命中切断的粗体、链接等在两边补齐符号。

use std::borrow::Cow;
use std::ops::Range;

use crate::markdown::inline::{self, Kind};
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::text_util::parallel_map;
use crate::markdown::richtext::{RichDoc, SearchHit};
use crate::search::{Matcher, Piece, Replacement, apply_edits};

/// 图片、公式、表情等在显示文字里占的字符
const ATOM: char = '\u{FFFC}';

impl RichDoc {
    /// 在每个段落、单元格、代码块的文字里查找，按文档顺序排列。命中不跨块
    pub fn search_with(&self, matcher: &Matcher) -> Vec<SearchHit> {
        // 没解析过的段落要解析了才知道显示什么，大文档时分给几个线程
        let found = parallel_map(self.ordered_leaves(), |(leaf_key, addr)| {
            let text = self.find_text(addr);
            let ranges: Vec<_> = matcher.find_iter(&text).filter(|r| !only_atoms(&text[r.clone()])).collect();
            (leaf_key, addr, ranges)
        });
        let mut hits = Vec::with_capacity(found.iter().map(|(.., ranges)| ranges.len()).sum());
        for (leaf_key, addr, ranges) in found {
            hits.extend(ranges.into_iter().map(|byte_range| SearchHit {
                block_index: addr.block_index(),
                leaf_key,
                addr,
                byte_range,
            }));
        }
        hits
    }

    /// 查找用的文字：不露出任何符号的显示文字
    pub fn find_text(&self, addr: LeafAddr) -> Cow<'_, str> {
        match self.leaf_rich_text(addr) {
            Some(rt) => Cow::Borrowed(rt.hidden_text()),
            None => Cow::Owned(self.leaf_rendered_text(addr)),
        }
    }

    /// 这个叶子正露着符号时，把命中换算成现在的显示范围（画高亮用）；没露出时原样返回
    pub fn shown_hit_ranges(&self, addr: LeafAddr, ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
        match self.leaf_rich_text(addr) {
            Some(rt) if self.revealed == Some(addr) => rt.shown_ranges(ranges),
            _ => ranges,
        }
    }

    /// 替换 `hits`（刚由 [`Self::search_with`] 找出来的，按顺序），返回换了几处。整次算一步撤销
    pub fn replace_hits(&mut self, hits: &[SearchHit], matcher: &Matcher, replacement: &str) -> usize {
        let replacement = matcher.replacement(replacement);
        // 先收起光标处露出的符号，命中是按收起后的文字算的
        self.clear_reveal();
        let leaves = hits.chunk_by(|a, b| a.addr == b.addr).collect();
        let replaced = parallel_map(leaves, |leaf: &[SearchHit]| {
            let addr = leaf[0].addr;
            let ranges: Vec<_> = leaf.iter().map(|h| h.byte_range.clone()).collect();
            let (new, n) = match self.leaf_rich_text(addr) {
                Some(rt) => rt.replace_ranges(&ranges, matcher, &replacement, self.is_single_line(addr)),
                None => {
                    let text = self.leaf_rendered_text(addr);
                    let edits: Vec<_> =
                        ranges.iter().map(|r| (r.clone(), matcher.expand(&text, r, &replacement))).collect();
                    (apply_edits(&text, &edits), edits.len())
                }
            };
            (addr, new, n)
        });
        let count = replaced.iter().map(|(.., n)| n).sum();
        if count == 0 {
            return 0;
        }
        self.push_undo();
        for (addr, new, _) in replaced.into_iter().filter(|(.., n)| *n > 0) {
            if let Some(rt) = self.leaf_rich_text_mut(addr) {
                let caret = new.len();
                rt.replace_source(new, caret);
            } else if let Some(
                RichBlock::CodeBlock { code: raw, .. }
                | RichBlock::Frontmatter { yaml: raw, .. }
                | RichBlock::MathBlock { tex: raw, .. }
                | RichBlock::HtmlBlock { html: raw, .. }
                | RichBlock::Definition { text: raw, .. },
            ) = self.blocks.get_mut(addr.block_index())
            {
                *raw = new;
            }
        }
        self.dirty = true;
        self.bump_revision();
        self.refresh_defs();
        count
    }

    /// 标题和单元格只能写一行，里面的换行要写成 `<br>`
    pub(super) fn is_single_line(&self, addr: LeafAddr) -> bool {
        match addr {
            LeafAddr::TableCell { .. } => true,
            LeafAddr::Block(i) => matches!(self.blocks.get(i), Some(RichBlock::Heading { .. })),
        }
    }
}

/// 只命中了图片、公式这些占位字符（`\W`、`\s*` 之类会碰上），没有命中文字
fn only_atoms(text: &str) -> bool {
    text.contains(ATOM) && text.chars().all(|c| c == ATOM || c.is_whitespace())
}

/// 命中在源码里要改的范围和换成的内容
type SrcReplace = (Range<usize>, String);

impl RichText {
    /// 把 `ranges`（不露出符号时的显示范围，按顺序）换掉，返回 (新源码, 换了几处)
    fn replace_ranges(
        &self,
        ranges: &[Range<usize>],
        matcher: &Matcher,
        replacement: &Replacement,
        single_line: bool,
    ) -> (String, usize) {
        let text = self.rendered_text();
        let pieces = |r: &Range<usize>| matcher.pieces(&text, r, replacement);
        let edits: Vec<SrcReplace> =
            ranges.iter().filter_map(|r| self.match_edit(r, &pieces(r), single_line)).collect();
        if edits.windows(2).all(|w| w[0].0.end <= w[1].0.start) {
            return (apply_edits(self.src(), &edits), edits.len());
        }
        // 两处命中把同一段格式切得只剩空白，改动碰到了一起：从后往前一处处来，每次按新的源码重新解析
        let mut now = self.clone();
        let mut count = 0;
        for r in ranges.iter().rev() {
            let src = self.to_src(r.start, true)..self.to_src(r.end, false);
            let at = now.to_disp(src.start)..now.to_disp(src.end.max(src.start));
            if now.rendered_text().get(at.clone()) != Some(&text[r.clone()]) {
                continue;
            }
            let moved: Vec<Piece> = pieces(r)
                .into_iter()
                .map(|p| match p {
                    Piece::Group(g) => Piece::Group(g.start - r.start + at.start..g.end - r.start + at.start),
                    text => text,
                })
                .collect();
            if let Some(edit) = now.match_edit(&at, &moved, single_line) {
                let new = apply_edits(now.src(), &[edit]);
                let caret = new.len();
                now.replace_source(new, caret);
                count += 1;
            }
        }
        (now.src().to_string(), count)
    }

    /// 一处命中（显示范围 `m`）对应的源码改动。换进去的内容沿用所在位置的格式；
    /// 切断了不能从中间断开的元素（没有显示文字的双链）时不换，返回 `None`
    fn match_edit(&self, m: &Range<usize>, pieces: &[Piece], single_line: bool) -> Option<SrcReplace> {
        let (v, src) = (self.view(), self.src());
        let mut a = v.to_src(m.start, true);
        let mut b = v.to_src(m.end, false).max(a);
        // 按和命中的关系分开（都是外层在前）：包住命中的、尾部被切断的、头部被切断的；整个在命中里的一起换掉
        let (mut around, mut cut_tail, mut cut_head) = (Vec::new(), Vec::new(), Vec::new());
        for e in v.elems.iter().filter(|e| e.inner != e.src && !is_atom(e.kind)) {
            let d = v.to_disp(e.inner.start)..v.to_disp(e.inner.end);
            if d.is_empty() || d.end <= m.start || m.end <= d.start {
                continue;
            }
            if d.start <= m.start && m.end <= d.end {
                a = a.max(e.inner.start);
                b = b.min(e.inner.end);
                around.push((e, d));
            } else if m.start <= d.start && d.end <= m.end {
                a = a.min(e.src.start);
                b = b.max(e.src.end);
            } else if !e.splittable() {
                return None;
            } else if d.start < m.start {
                cut_tail.push(e);
            } else {
                cut_head.push(e);
            }
        }
        let b0 = b.max(a);
        b = b0;

        let in_code = around.iter().any(|(e, _)| e.kind == Kind::Code);
        let line_break = if around.iter().any(|(e, _)| {
            matches!(e.kind, Kind::Code | Kind::Highlight) || !e.holds_break(src)
        }) {
            " "
        } else if single_line || !around.is_empty() {
            "<br>"
        } else {
            "\\\n"
        };
        // 命中这一段单独成立的 Markdown，捕获组从里面取，带着自己的粗体、链接和图片
        let whole = std::cell::LazyCell::new(|| {
            let mut part = if cut_tail.is_empty() && cut_head.is_empty() {
                RichText::from_markdown(&src[a..b0])
            } else {
                self.slice(m.clone())
            };
            part.set_defs(self.defs());
            part
        });
        let mut text = String::new();
        for piece in pieces {
            match piece {
                Piece::Text(t) => text.push_str(&t.replace('\n', line_break)),
                Piece::Group(g) if in_code => text.push_str(&v.display[g.clone()]),
                Piece::Group(g) if whole.rendered_text() == v.display[m.clone()] => {
                    // 两头的空白留在格式外面，`**粗 **` 不成立
                    let shown = &v.display[g.clone()];
                    let core = shown.trim();
                    let lead = shown.len() - shown.trim_start().len();
                    let start = g.start - m.start + lead;
                    text.push_str(&shown[..lead]);
                    if !core.is_empty() {
                        text.push_str(whole.slice(start..start + core.len()).src());
                        text.push_str(&shown[lead + core.len()..]);
                    }
                }
                Piece::Group(g) => {
                    let start = v.to_src(g.start, true);
                    text.push_str(&src[start..v.to_src(g.end, false).max(start)]);
                }
            }
        }

        // 切断的格式：剩下的部分补上符号，挨着的空白移到符号外面
        if let Some(inner) = cut_tail.last() {
            let ws = trailing_ws(&src[inner.inner.start..a]);
            let close: String = cut_tail.iter().rev().map(|e| &src[e.inner.end..e.src.end]).collect();
            text = format!("{close}{}{text}", &src[a - ws..a]);
            a -= ws;
        }
        if let Some(inner) = cut_head.last() {
            let ws = leading_ws(&src[b..inner.inner.end]);
            let open: String = cut_head.iter().map(|e| &src[e.src.start..e.inner.start]).collect();
            text = format!("{text}{}{open}", &src[b..b + ws]);
            b += ws;
        }
        if cut_tail.is_empty() && cut_head.is_empty() {
            // 内容全没了的格式连符号一起去掉，否则留下 `****`、`[](地址)`
            if text.trim().is_empty()
                && let Some(at) = around.iter().position(|(_, d)| d == m)
            {
                (a, b) = (around[at].0.src.start, around[at].0.src.end);
                around.truncate(at);
            }
            // 粗体、斜体的符号里侧不能是空白：换完两头有空白时移到外面
            around.retain(|(e, _)| {
                matches!(e.kind, Kind::Strong | Kind::Emphasis | Kind::Delete | Kind::Highlight)
            });
            if let Some((outer, _)) = around.iter().find(|(_, d)| d.end == m.end) {
                if text.trim().is_empty() {
                    let inner = around.last().map_or(outer, |(e, _)| e);
                    let ws = trailing_ws(&src[inner.inner.start..a]);
                    text.insert_str(0, &src[a - ws..a]);
                    a -= ws;
                }
                let ws = trailing_ws(&text);
                if ws > 0 {
                    text.insert_str(text.len() - ws, &src[b..outer.src.end]);
                    b = outer.src.end;
                }
            } else if let Some((outer, _)) = around.iter().find(|(_, d)| d.start == m.start)
                && text.trim().is_empty()
            {
                let inner = around.last().map_or(outer, |(e, _)| e);
                let ws = leading_ws(&src[b..inner.inner.end]);
                text.push_str(&src[b..b + ws]);
                b += ws;
            }
            if let Some((outer, _)) = around.iter().find(|(_, d)| d.start == m.start) {
                let ws = leading_ws(&text);
                if ws > 0 {
                    text.insert_str(ws, &src[outer.src.start..a]);
                    a = outer.src.start;
                }
            }
        }
        // 换进去的反斜杠后面紧跟换行时会合成硬换行，写成 `\\`
        if text.ends_with('\\')
            && !in_code
            && inline::starts_with_break(&src[b..])
            && inline::ends_with_lone_backslash(&format!("{}{text}", &src[..a]))
        {
            text.push('\\');
        }
        Some((a..b, text))
    }
}

/// 显示成一个占位字符的元素，不能只命中一部分
fn is_atom(kind: Kind) -> bool {
    matches!(kind, Kind::Image | Kind::Math | Kind::FootnoteRef | Kind::Break | Kind::Comment | Kind::Emoji)
}

fn trailing_ws(s: &str) -> usize {
    s.len() - s.trim_end().len()
}

fn leading_ws(s: &str) -> usize {
    s.len() - s.trim_start().len()
}
