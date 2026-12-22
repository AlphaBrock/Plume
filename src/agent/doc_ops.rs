//! AI 写入的编辑引擎（纯函数，不依赖 GPUI）。设计见 `docs/AGENT_MCP_DESIGN.md` 第 6.1 节。
//!
//! 所有写操作都换算成对 Markdown 全文的文本拼接：块引用或 `old_text` 先换算成字节区间，拼接后重新解析，
//! 再按块指纹做最长公共子序列匹配，得出哪些块变了。
//!
//! 拼接在**原始文本**上进行：区间先在换行统一成 `\n` 的文本上算好，再映射回原始字节，
//! 所以没被修改的部分（BOM、每一处 `\r\n` 或 `\n`）原样保留，Git diff 只有改动的那几行。

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use super::tools::{ToolError, block_ref};
use crate::markdown::richtext::{RichBlock, RichDoc};

const BOM: &str = "\u{feff}";

/// 一个文件的原始文本，以及换行统一成 `\n` 之后的版本和两者之间的偏移映射
pub(crate) struct Source {
    bom: bool,
    /// 去掉 BOM 后的原始文本
    raw: String,
    /// `\r\n` 统一成 `\n` 后的文本，所有区间都按它计算
    pub(crate) norm: String,
    /// `norm` 里哪些 `\n` 在原文中是 `\r\n`（按位置升序）
    crlf_at: Vec<usize>,
    /// 新插入文字用的换行符：沿用文件里占多数的那种
    eol: &'static str,
}

/// 在 `norm` 上的一处拼接：把 `range` 换成 `text`（`text` 用 `\n` 换行）
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Splice {
    pub(crate) range: Range<usize>,
    pub(crate) text: String,
}

impl Source {
    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Result<Self, ToolError> {
        let text = String::from_utf8(bytes)
            .map_err(|_| ToolError::new("unsupported_file", "The file is not UTF-8 encoded text"))?;
        Ok(Self::from_text(text))
    }

    pub(crate) fn from_text(text: String) -> Self {
        let (bom, raw) = match text.strip_prefix(BOM) {
            Some(rest) => (true, rest.to_string()),
            None => (false, text),
        };
        let mut norm = String::with_capacity(raw.len());
        let mut crlf_at = Vec::new();
        let mut rest = raw.as_str();
        while let Some(pos) = rest.find("\r\n") {
            norm.push_str(&rest[..pos]);
            crlf_at.push(norm.len());
            norm.push('\n');
            rest = &rest[pos + 2..];
        }
        norm.push_str(rest);
        let lf_total = norm.matches('\n').count();
        let eol = if !crlf_at.is_empty() && crlf_at.len() >= lf_total - crlf_at.len() {
            "\r\n"
        } else {
            "\n"
        };
        Self { bom, raw, norm, crlf_at, eol }
    }

    pub(crate) fn is_crlf(&self) -> bool {
        self.eol == "\r\n"
    }

    pub(crate) fn has_bom(&self) -> bool {
        self.bom
    }

    /// `norm` 中的偏移对应原始文本里的偏移
    fn raw_offset(&self, n: usize) -> usize {
        n + self.crlf_at.partition_point(|&p| p < n)
    }

    /// 应用一批拼接（按位置排序、互不重叠），返回要写盘的字节和新的 `norm` 文本
    pub(crate) fn apply(&self, splices: &[Splice]) -> (Vec<u8>, String) {
        let mut raw_out = String::with_capacity(self.raw.len() + 64);
        let mut norm_out = String::with_capacity(self.norm.len() + 64);
        if self.bom {
            raw_out.push_str(BOM);
        }
        let (mut raw_at, mut norm_at) = (0usize, 0usize);
        for s in splices {
            let (rs, re) = (self.raw_offset(s.range.start), self.raw_offset(s.range.end));
            raw_out.push_str(&self.raw[raw_at..rs]);
            norm_out.push_str(&self.norm[norm_at..s.range.start]);
            let text = s.text.replace("\r\n", "\n");
            raw_out.push_str(&text.replace('\n', self.eol));
            norm_out.push_str(&text);
            raw_at = re;
            norm_at = s.range.end;
        }
        raw_out.push_str(&self.raw[raw_at..]);
        norm_out.push_str(&self.norm[norm_at..]);
        (raw_out.into_bytes(), norm_out)
    }
}

/// 解析后的块布局：每块在 `norm` 里的字节区间（支持借用内存 `RichDoc`，避免不必要整份克隆）
pub(crate) struct Layout<'a> {
    pub(crate) doc: Cow<'a, RichDoc>,
    pub(crate) spans: Vec<Range<usize>>,
}

impl Layout<'static> {
    /// 解析文本并定位每一块。正常情况下解析再写出的文本和原文逐字节相同，区间可以直接用在原文上；
    /// 万一不同（解析器没能保留的写法），返回 `None`，调用方应拒绝按块编辑，避免改错位置。
    pub(crate) fn parse(norm: &str) -> Option<Self> {
        let doc = RichDoc::from_markdown(norm, None);
        let (emitted, spans) = doc.emit_with_spans();
        (emitted == norm && spans.len() == doc.blocks.len()).then_some(Self {
            doc: Cow::Owned(doc),
            spans,
        })
    }

    /// 内存里的文档（所有权版本）：按它写出的文本定位每一块。返回布局和文本。
    pub(crate) fn from_doc(doc: RichDoc) -> (Self, String) {
        let (emitted, spans) = doc.emit_with_spans();
        (
            Self {
                doc: Cow::Owned(doc),
                spans,
            },
            emitted,
        )
    }
}

impl<'a> Layout<'a> {
    /// 零克隆借用内存文档构造布局，供窗口侧 AI 编辑与块定位使用。
    pub(crate) fn from_doc_ref(doc: &'a RichDoc) -> (Self, String) {
        let (emitted, spans) = doc.emit_with_spans();
        (
            Self {
                doc: Cow::Borrowed(doc),
                spans,
            },
            emitted,
        )
    }

    pub(crate) fn block_markdown<'b>(&self, norm: &'b str, index: usize) -> &'b str {
        self.spans.get(index).and_then(|r| norm.get(r.clone())).unwrap_or_default()
    }

    /// 解析块引用 `b<序号>~<指纹>`：序号处指纹一致就命中；否则全文找指纹相同的块，恰好一个也算命中
    pub(crate) fn resolve_ref(&self, norm: &str, r: &str) -> Result<usize, ToolError> {
        let parsed = r
            .strip_prefix('b')
            .and_then(|rest| rest.split_once('~'))
            .and_then(|(idx, fp)| Some((idx.parse::<usize>().ok()?, u32::from_str_radix(fp, 16).ok()?)));
        let Some((index, fp)) = parsed else {
            return Err(ToolError::invalid(format!(
                "`{r}` is not a block ref; refs look like `b3~1f2e3d4c` and come from read_doc"
            )));
        };
        let fp_of = |b: &RichBlock| b.content_fingerprint_ignoring_id() as u32;
        if self.doc.blocks.get(index).is_some_and(|b| fp_of(b) == fp) {
            return Ok(index);
        }
        let matches: Vec<usize> = (0..self.doc.blocks.len()).filter(|&i| fp_of(&self.doc.blocks[i]) == fp).collect();
        if let [only] = matches[..] {
            return Ok(only);
        }
        let current = self.doc.blocks.get(index).map(|b| {
            format!(
                "\nThe block now at position {index} is `{}`:\n{}\n",
                block_ref(index, b),
                truncate(self.block_markdown(norm, index), 400)
            )
        });
        Err(ToolError::new(
            "stale_ref",
            format!(
                "Block `{r}` has changed or no longer exists.{}\nRead the document again to get fresh refs.",
                current.unwrap_or_default()
            ),
        ))
    }
}

/// `edit_doc` 的一项修改
#[derive(Clone, Debug)]
pub(crate) enum BlockEdit {
    Replace { r: String, markdown: String },
    InsertBefore { r: String, markdown: String },
    InsertAfter { r: String, markdown: String },
    Delete { r: String },
}

fn clean_markdown(md: &str) -> String {
    md.replace("\r\n", "\n").trim_matches('\n').to_string()
}

/// 新内容以列表标记开头（`- `、`* `、`+ `、`1. `、`1) `）
fn starts_as_list_item(md: &str) -> bool {
    let t = md.trim_start_matches([' ', '\t']);
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") {
        return true;
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") "))
}

/// 块第一行开头的引用标记（`> `、`>> ` 之类），不在引用里时为空
fn quote_prefix(text: &str) -> &str {
    let line = text.lines().next().unwrap_or_default();
    let end = line.find(|c: char| c != '>' && c != ' ').unwrap_or(line.len());
    let prefix = &line[..end];
    if prefix.contains('>') { prefix } else { "" }
}

/// 插在第 `anchor` 块旁边时用的分隔（`neighbor` 是插入点另一侧的块）：
/// - 新内容是列表项且旁边也是列表项：沿用列表项之间原来的分隔，紧凑列表不会变松散；
/// - 新内容带着和旁边块相同的引用标记：沿用原来的分隔（通常是 `>` 空行），留在同一个引用里；
/// - 否则空一行，避免新段落被 CommonMark 懒续行并进列表项。
fn separator(layout: &Layout<'_>, norm: &str, anchor: usize, neighbor: Option<usize>, md: &str) -> String {
    let n = layout.spans.len();
    let blocks = &layout.doc.blocks;
    let quote = quote_prefix(layout.block_markdown(norm, anchor));
    let quote_of = |i: usize| quote_prefix(layout.block_markdown(norm, i)).trim_end();
    // 两块之间原来的分隔（a 紧挨在 b 前面）
    let gap_between = |a: usize, b: usize| (b == a + 1 && b < n).then(|| norm[layout.spans[a].end..layout.spans[b].start].to_string());
    let pair = |i: usize| if i < anchor { (i, anchor) } else { (anchor, i) };

    if blocks[anchor].is_list_item() && starts_as_list_item(md.trim_start_matches(['>', ' '])) {
        let list_neighbor = |i: usize| i < n && blocks[i].is_list_item() && quote_of(i) == quote.trim_end();
        // 先看插入点另一侧，再看锚点的另一侧，取列表项之间的分隔
        let other_side = neighbor.map(|nb| if nb > anchor { anchor.checked_sub(1) } else { Some(anchor + 1) }).unwrap_or(None);
        for i in [neighbor, other_side].into_iter().flatten() {
            if list_neighbor(i) {
                let (a, b) = pair(i);
                if let Some(gap) = gap_between(a, b) {
                    return gap;
                }
            }
        }
        // 新内容自己带着引用标记，紧凑列表单换行即可
        return "\n".to_string();
    }
    if !quote.is_empty() && quote_prefix(md).trim_end() == quote.trim_end() {
        if let Some(nb) = neighbor.filter(|&i| quote_of(i) == quote.trim_end()) {
            let (a, b) = pair(nb);
            if let Some(gap) = gap_between(a, b) {
                return gap;
            }
        }
        return format!("\n{}\n", quote.trim_end());
    }
    "\n\n".to_string()
}

/// 把一批块级修改换算成拼接。任何一个引用失效，整批报错。
pub(crate) fn block_edits_to_splices(layout: &Layout<'_>, norm: &str, edits: &[BlockEdit]) -> Result<Vec<Splice>, ToolError> {
    if edits.is_empty() {
        return Err(ToolError::invalid("`edits` must contain at least one edit"));
    }
    let n = layout.spans.len();
    // 从哪一块起到文末全部删掉：这一段前面的空行也要一起去掉，由其中第一块负责
    let mut deleted = vec![false; n];
    for edit in edits {
        if let BlockEdit::Delete { r } = edit {
            deleted[layout.resolve_ref(norm, r)?] = true;
        }
    }
    let tail = deleted.iter().rposition(|d| !d).map_or(0, |last_kept| last_kept + 1);
    // (拼接, 原顺序)：同一位置的多处插入按给出的顺序排
    let mut out: Vec<(Splice, usize)> = Vec::with_capacity(edits.len());
    for (seq, edit) in edits.iter().enumerate() {
        let splice = match edit {
            BlockEdit::Replace { r, markdown } => {
                let i = layout.resolve_ref(norm, r)?;
                let md = clean_markdown(markdown);
                if md.is_empty() {
                    return Err(ToolError::invalid("`replace` needs non-empty `markdown`; use `delete` to remove a block"));
                }
                Splice { range: layout.spans[i].clone(), text: md }
            }
            BlockEdit::InsertBefore { r, markdown } => {
                let i = layout.resolve_ref(norm, r)?;
                let md = non_empty(markdown)?;
                let sep = separator(layout, norm, i, i.checked_sub(1), &md);
                let at = layout.spans[i].start;
                Splice { range: at..at, text: format!("{md}{sep}") }
            }
            BlockEdit::InsertAfter { r, markdown } => {
                let i = layout.resolve_ref(norm, r)?;
                let md = non_empty(markdown)?;
                let sep = separator(layout, norm, i, (i + 1 < n).then_some(i + 1), &md);
                let at = layout.spans[i].end;
                Splice { range: at..at, text: format!("{sep}{md}") }
            }
            BlockEdit::Delete { r } => {
                let i = layout.resolve_ref(norm, r)?;
                let start = if i == tail && i > 0 { layout.spans[i - 1].end } else { layout.spans[i].start };
                let end = if i + 1 < n { layout.spans[i + 1].start } else { layout.spans[i].end };
                Splice { range: start..end, text: String::new() }
            }
        };
        out.push((splice, seq));
    }
    out.sort_by_key(|(s, seq)| (s.range.start, s.range.end, *seq));
    for pair in out.windows(2) {
        let (a, b) = (&pair[0].0, &pair[1].0);
        if b.range.start < a.range.end {
            return Err(ToolError::invalid(
                "Two edits touch the same block; combine them into one `replace`",
            ));
        }
    }
    Ok(out.into_iter().map(|(s, _)| s).collect())
}

fn non_empty(markdown: &str) -> Result<String, ToolError> {
    let md = clean_markdown(markdown);
    if md.is_empty() {
        return Err(ToolError::invalid("`markdown` must not be empty"));
    }
    Ok(md)
}

/// `replace_text`：`old_text` 必须恰好出现 `expected` 次
pub(crate) fn replace_text_splices(norm: &str, old_text: &str, new_text: &str, expected: usize) -> Result<Vec<Splice>, ToolError> {
    let old = old_text.replace("\r\n", "\n");
    if old.is_empty() {
        return Err(ToolError::invalid("`old_text` must not be empty"));
    }
    let hits: Vec<usize> = norm.match_indices(&old).map(|(i, _)| i).collect();
    if hits.is_empty() {
        return Err(ToolError::new(
            "not_found",
            "`old_text` was not found. It must match the document text exactly, including whitespace and Markdown syntax; read the document again.",
        ));
    }
    if hits.len() != expected {
        return Err(ToolError::new(
            "ambiguous",
            format!(
                "`old_text` occurs {} times but `expected_count` is {expected}. Add surrounding text to make it unique, or set `expected_count` to {} to replace all.",
                hits.len(),
                hits.len()
            ),
        ));
    }
    let new = new_text.replace("\r\n", "\n");
    Ok(hits.into_iter().map(|i| Splice { range: i..i + old.len(), text: new.clone() }).collect())
}

/// `append_doc`：追加到文末，或追加到某个标题那一节的末尾（下一个同级或更高级标题之前）
pub(crate) fn append_splice(layout: &Layout<'_>, norm: &str, markdown: &str, after_heading: Option<&str>) -> Result<Splice, ToolError> {
    let md = non_empty(markdown)?;
    let blocks = &layout.doc.blocks;
    let Some(heading) = after_heading.map(|h| h.trim().trim_start_matches('#').trim()).filter(|h| !h.is_empty()) else {
        if norm.trim().is_empty() {
            return Ok(Splice { range: 0..norm.len(), text: format!("{md}\n") });
        }
        return Ok(match layout.spans.last() {
            Some(last) => Splice { range: last.end..last.end, text: format!("\n\n{md}") },
            None => Splice { range: norm.len()..norm.len(), text: format!("\n\n{md}\n") },
        });
    };
    let title_of = |b: &RichBlock| match b {
        RichBlock::Heading { level, content, .. } => Some((*level, content.plain_text().trim().to_string())),
        _ => None,
    };
    let mut found: Vec<(usize, u8)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| title_of(b).filter(|(_, t)| t == heading).map(|(l, _)| (i, l)))
        .collect();
    if found.is_empty() {
        found = blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| title_of(b).filter(|(_, t)| t.eq_ignore_ascii_case(heading)).map(|(l, _)| (i, l)))
            .collect();
    }
    let (start, level) = match found[..] {
        [one] => one,
        [] => {
            return Err(ToolError::new("not_found", format!("No heading named `{heading}`; use read_doc with view \"outline\"")));
        }
        _ => {
            return Err(ToolError::new(
                "ambiguous",
                format!("{} headings are named `{heading}`; use edit_doc with `insert_after` and a block ref instead", found.len()),
            ));
        }
    };
    let end = (start + 1..blocks.len())
        .find(|&i| title_of(&blocks[i]).is_some_and(|(l, _)| l <= level))
        .unwrap_or(blocks.len());
    let last = end - 1;
    let at = layout.spans[last].end;
    Ok(Splice { range: at..at, text: format!("\n\n{md}") })
}

/// 新旧块序列按内容指纹匹配没变的块，返回按顺序排好的 (旧序号, 新序号) 对。
pub(crate) fn match_blocks(old: &[RichBlock], new: &[RichBlock]) -> Vec<(usize, usize)> {
    let prints = |blocks: &[RichBlock]| blocks.iter().map(RichBlock::content_fingerprint_ignoring_id).collect::<Vec<u128>>();
    let mut pairs = Vec::new();
    match_prints(&prints(old), &prints(new), (0, 0), &mut pairs);
    pairs
}

/// 先去掉公共前后缀，中间部分做最长公共子序列；太大时先用两边都只出现一次的块对齐，再逐段匹配。
/// `at` 是 `a`、`b` 在整个序列里的起点
fn match_prints(a: &[u128], b: &[u128], at: (usize, usize), pairs: &mut Vec<(usize, usize)>) {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    pairs.extend((0..pre).map(|k| (at.0 + k, at.1 + k)));
    let (mid_a, mid_b) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let mid_at = (at.0 + pre, at.1 + pre);
    if !mid_a.is_empty() && !mid_b.is_empty() {
        if mid_a.len().saturating_mul(mid_b.len()) <= 4_000_000 {
            longest_common(mid_a, mid_b, mid_at, pairs);
        } else {
            let (mut i, mut j) = (0, 0);
            // 没有锚点就视为全部改变，只影响“哪些块变了”的提示，不影响正确性
            let anchors = unique_anchors(mid_a, mid_b);
            let end = (!anchors.is_empty()).then_some((mid_a.len(), mid_b.len()));
            for (x, y) in anchors.into_iter().chain(end) {
                match_prints(&mid_a[i..x], &mid_b[j..y], (mid_at.0 + i, mid_at.1 + j), pairs);
                if x < mid_a.len() {
                    pairs.push((mid_at.0 + x, mid_at.1 + y));
                }
                (i, j) = (x + 1, y + 1);
            }
        }
    }
    pairs.extend((0..suf).map(|k| (at.0 + a.len() - suf + k, at.1 + b.len() - suf + k)));
}

fn longest_common(a: &[u128], b: &[u128], at: (usize, usize), pairs: &mut Vec<(usize, usize)>) {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * (m + 1) + j] = if a[i] == b[j] {
                dp[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                dp[(i + 1) * (m + 1) + j].max(dp[i * (m + 1) + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            pairs.push((at.0 + i, at.1 + j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * (m + 1) + j] >= dp[i * (m + 1) + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
}

/// 两边都恰好出现一次的块里，前后顺序一致的最长一串
fn unique_anchors(a: &[u128], b: &[u128]) -> Vec<(usize, usize)> {
    let once = |s: &[u128]| {
        let mut seen: HashMap<u128, Option<usize>> = HashMap::with_capacity(s.len());
        for (i, p) in s.iter().enumerate() {
            seen.entry(*p).and_modify(|at| *at = None).or_insert(Some(i));
        }
        seen
    };
    let (in_a, in_b) = (once(a), once(b));
    let both = a.iter().enumerate().filter_map(|(i, p)| {
        in_a.get(p).copied().flatten()?;
        Some((i, in_b.get(p).copied().flatten()?))
    });
    let both: Vec<(usize, usize)> = both.collect();
    // 最长递增子序列：`tails[k]` 是长度 k+1 的递增串里结尾最小的那个
    let mut tails: Vec<usize> = Vec::new();
    let mut prev = vec![usize::MAX; both.len()];
    for (ix, &(_, j)) in both.iter().enumerate() {
        let k = tails.partition_point(|&t| both[t].1 < j);
        if k > 0 {
            prev[ix] = tails[k - 1];
        }
        if k == tails.len() {
            tails.push(ix);
        } else {
            tails[k] = ix;
        }
    }
    let mut out = Vec::with_capacity(tails.len());
    let mut ix = tails.last().copied().unwrap_or(usize::MAX);
    while ix != usize::MAX {
        out.push(both[ix]);
        ix = prev[ix];
    }
    out.reverse();
    out
}

/// 在内存文档上应用拼接：重新解析新文本，按内容匹配沿用未变块的 ID。返回新文档、新文本和匹配对。
pub(crate) fn rebuild(old: &RichDoc, norm: &str, splices: &[Splice]) -> (RichDoc, String, Vec<(usize, usize)>) {
    let (_, new_norm) = Source::from_text(norm.to_string()).apply(splices);
    let mut rebuilt = RichDoc::from_markdown(&new_norm, old.file_path.clone());
    let pairs = match_blocks(&old.blocks, &rebuilt.blocks);
    rebuilt.reuse_block_ids(&old.blocks, &pairs);
    (rebuilt, new_norm, pairs)
}

/// 写入后的摘要：变了哪些块（带新引用）、删了几块
pub(crate) fn change_summary(old: &RichDoc, new_norm: &str) -> serde_json::Value {
    let new_doc = RichDoc::from_markdown(new_norm, None);
    let pairs = match_blocks(&old.blocks, &new_doc.blocks);
    change_summary_with(old, &new_doc, &pairs)
}

/// 同上，新文档和匹配对已经算好
pub(crate) fn change_summary_with(old: &RichDoc, new_doc: &RichDoc, pairs: &[(usize, usize)]) -> serde_json::Value {
    let (emitted, spans) = new_doc.emit_with_spans();
    let kept: std::collections::HashSet<usize> = pairs.iter().map(|&(_, j)| j).collect();
    let changed: Vec<serde_json::Value> = (0..new_doc.blocks.len())
        .filter(|j| !kept.contains(j))
        .take(50)
        .map(|j| {
            let md = spans.get(j).and_then(|r| emitted.get(r.clone())).unwrap_or_default();
            serde_json::json!({
                "ref": block_ref(j, &new_doc.blocks[j]),
                "markdown": truncate(md, 300),
            })
        })
        .collect();
    let changed_count = new_doc.blocks.len() - kept.len();
    serde_json::json!({
        "changed_blocks": changed,
        "changed_count": changed_count,
        "removed_count": old.blocks.len() - pairs.len(),
        "block_count": new_doc.blocks.len(),
    })
}

pub(crate) fn truncate(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests;
