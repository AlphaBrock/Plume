//! 文档解析（`from_markdown`）、往返保真序列化（`emit` / `to_markdown`）、引用定义同步、露出状态与撤销重做栈。

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use crate::markdown::{Block, leading_spaces, list_content_column};
use crate::markdown::blocks::{Ctn, parse_blocks};
use crate::markdown::richtext::{
    BlockOrigin, CursorSnapshot, MAX_UNDO_STEPS, ReplacedContent, RichDoc, SourceMap, UndoSnapshot,
    next_global_block_id,
};
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::text_util::{clamp_str_boundary, with_prefix};
use crate::markdown::style::parse_alert_blockquote_source_with_emoji;
use crate::storage::fileio::FileFormat;

/// 新写出的嵌套列表每层缩进的空格数
pub(super) const LIST_INDENT: usize = 4;

/// 撤销快照里的块副本：不带行内解析缓存，免得快照一直攥着整篇文档的解析结果（撤销恢复后用到时再建）
fn snapshot_block(block: &RichBlock) -> Arc<RichBlock> {
    let mut copy = block.clone();
    copy.release_inline_views();
    Arc::new(copy)
}

/// `emit_with_source_sync` 的单次序列化结果：包含完整 Markdown 原文、精确 0-based 目标行列、
/// 目标块在源码中的起止行区间（`start..end`，半开），以及全篇标题块的源码行索引（供源码模式大纲 Scroll-Spy）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSyncTarget {
    pub markdown: String,
    pub line: usize,
    pub col: usize,
    pub block_lines: Range<usize>,
    pub total_lines: usize,
    pub heading_lines: Vec<(usize, usize)>,
}

/// 剥离行首的 `> ` 引用前缀，返回剩余切片在原行中的起始字节偏移。
fn skip_quote_prefixes(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    loop {
        let start = i;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            i += 1;
            if i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
        } else {
            return start;
        }
    }
}

/// 解析 GFM 表格单行中各个单元格的内容字节范围（跳过未转义 `|` 与首尾空白，保留 `\|`）。
fn table_cell_byte_ranges(line: &str) -> Vec<Range<usize>> {
    let base = skip_quote_prefixes(line);
    let trimmed_end = line.trim_end_matches(['\r', '\n', ' ', '\t']).len();
    if base >= trimmed_end {
        return Vec::new();
    }
    let slice = &line[base..trimmed_end];
    let bytes = slice.as_bytes();
    let mut pipes = Vec::new();
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'|' {
            pipes.push(base + i);
        }
    }
    let mut raw_spans: Vec<Range<usize>> = Vec::new();
    let leading_pipe = bytes.first() == Some(&b'|');
    let trailing_pipe =
        bytes.len() > 1 && bytes.last() == Some(&b'|') && pipes.last() == Some(&(trimmed_end - 1));
    let mut start = if leading_pipe { base + 1 } else { base };
    for &p in &pipes {
        if leading_pipe && p == base {
            continue;
        }
        if trailing_pipe && p == trimmed_end - 1 {
            break;
        }
        raw_spans.push(start..p);
        start = p + 1;
    }
    if !trailing_pipe && start <= trimmed_end {
        raw_spans.push(start..trimmed_end);
    }
    raw_spans
        .into_iter()
        .map(|r| {
            let cell = &line[r.clone()];
            let lead_ws = cell.len() - cell.trim_start_matches([' ', '\t']).len();
            let trail_ws = cell.len() - cell.trim_end_matches([' ', '\t']).len();
            let content_start = r.start + lead_ws;
            let content_end = r.end.saturating_sub(trail_ws);
            if content_start <= content_end {
                content_start..content_end
            } else {
                // 空单元格（如 `|   |`）：把光标落到 `|` 后第一个空格之后，方便直接输入
                let fallback = (r.start + usize::from(cell.starts_with(' '))).min(r.end);
                fallback..fallback
            }
        })
        .collect()
}

/// 计算单行文本前方的 Markdown 块级语法前缀字节长度（包含容器引用/列表缩进与标题/列表/任务/脚注标记）。
fn structural_block_prefix_bytes(line: &str, block: &RichBlock) -> usize {
    let mut i = skip_quote_prefixes(line);
    let bytes = line.as_bytes();
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    match block {
        RichBlock::Heading { .. } => {
            let hash_start = i;
            while i < bytes.len() && bytes[i] == b'#' {
                i += 1;
            }
            if i > hash_start && i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            } else {
                i = hash_start;
            }
            i
        }
        RichBlock::BulletListItem { .. } => {
            if i < bytes.len()
                && matches!(bytes[i], b'-' | b'*' | b'+')
                && i + 1 < bytes.len()
                && matches!(bytes[i + 1], b' ' | b'\t')
            {
                return i + 2;
            }
            i
        }
        RichBlock::TaskListItem { .. } => {
            if i < bytes.len() && matches!(bytes[i], b'-' | b'*' | b'+') {
                let mut j = i + 1;
                if j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                    if j + 3 <= bytes.len()
                        && bytes[j] == b'['
                        && matches!(bytes[j + 1], b' ' | b'x' | b'X')
                        && bytes[j + 2] == b']'
                    {
                        j += 3;
                        if j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                            j += 1;
                        }
                        return j;
                    }
                }
            }
            i
        }
        RichBlock::OrderedListItem { .. } => {
            let num_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i > num_start
                && i < bytes.len()
                && matches!(bytes[i], b'.' | b')')
                && i + 1 < bytes.len()
                && matches!(bytes[i + 1], b' ' | b'\t')
            {
                return i + 2;
            }
            num_start
        }
        RichBlock::FootnoteDef { .. } => {
            if line[i..].starts_with("[^")
                && let Some(close) = line[i + 2..].find("]:")
            {
                let mut j = i + 2 + close + 2;
                if j < bytes.len() && bytes[j] == b' ' {
                    j += 1;
                }
                return j;
            }
            i
        }
        _ => i,
    }
}

/// 计算块内容行 `inner_line` 在完整序列化行 `line_text` 中的起始字节偏移（即 Markdown 语法前缀字节数）。
fn line_content_prefix_bytes(line_text: &str, inner_line: &str, block: &RichBlock) -> usize {
    if !inner_line.is_empty() {
        if line_text.ends_with(inner_line) {
            return line_text.len() - inner_line.len();
        }
        if let Some(pos) = line_text.find(inner_line) {
            return pos;
        }
    }
    structural_block_prefix_bytes(line_text, block).min(line_text.len())
}

/// 将字符串中的 0-based 字符列号转换为合法 UTF-8 字节偏移。
fn char_col_to_byte(s: &str, col: usize) -> usize {
    s.char_indices()
        .nth(col)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

/// 一个叶子里要上色的 (字节区间, 颜色) 列表
type ColorRanges = Vec<(Range<usize>, gpui_kit::Hsla)>;

impl RichDoc {
    pub fn alloc_id(&mut self) -> u64 {
        next_global_block_id()
    }

    #[inline]
    /// 只有当前内容、不带撤销历史的一份拷贝，拿到后台线程改了再序列化用
    pub fn copy_without_history(&mut self) -> Self {
        let undo = std::mem::take(&mut self.undo_stack);
        let redo = std::mem::take(&mut self.redo_stack);
        let copy = self.clone();
        (self.undo_stack, self.redo_stack) = (undo, redo);
        copy
    }

    pub fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn from_markdown(source: &str, file_path: Option<PathBuf>) -> Self {
        let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
        // 第 k 行从 line_starts[k] 开始，到下一行开头的换行符之前结束
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(normalized.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_end = |line: usize| {
            line_starts
                .get(line + 1)
                .map_or(normalized.len(), |next| next - 1)
        };
        let alloc = next_global_block_id;
        let mut blocks = Vec::new();
        let mut source_map = SourceMap::default();
        let mut prev_end = 0usize;
        let mut nest: HashMap<u64, Vec<Ctn>> = HashMap::new();
        for parsed in parse_blocks(&normalized) {
            let (b, span, path) = (parsed.block, Some(parsed.lines), parsed.path);
            let block = match b {
                Block::Frontmatter { yaml } => RichBlock::Frontmatter { id: alloc(), yaml },
                Block::Heading { level, text } => RichBlock::Heading {
                    id: alloc(),
                    level,
                    content: RichText::from_markdown(&text),
                },
                Block::Paragraph { text } => RichBlock::Paragraph {
                    id: alloc(),
                    content: RichText::from_markdown(&text),
                },
                Block::Blockquote { text } => {
                    let quote_src = text
                        .split('\n')
                        .map(|l| format!("> {l}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if let Some((kind, emoji, _, body)) =
                        parse_alert_blockquote_source_with_emoji(&quote_src)
                    {
                        RichBlock::Alert {
                            id: alloc(),
                            kind,
                            emoji,
                            content: RichText::from_markdown(&body),
                        }
                    } else {
                        RichBlock::Blockquote {
                            id: alloc(),
                            content: RichText::from_markdown(&text),
                        }
                    }
                }
                Block::BulletListItem { indent, text } => RichBlock::BulletListItem {
                    id: alloc(),
                    indent,
                    content: RichText::from_markdown(&text),
                },
                Block::OrderedListItem {
                    indent,
                    number,
                    text,
                } => RichBlock::OrderedListItem {
                    id: alloc(),
                    indent,
                    number,
                    content: RichText::from_markdown(&text),
                },
                Block::TaskListItem {
                    indent,
                    checked,
                    text,
                } => RichBlock::TaskListItem {
                    id: alloc(),
                    indent,
                    checked,
                    content: RichText::from_markdown(&text),
                },
                Block::CodeBlock { lang, code } => RichBlock::CodeBlock {
                    id: alloc(),
                    lang,
                    code,
                },
                Block::Table {
                    alignments,
                    headers,
                    rows,
                } => RichBlock::Table {
                    id: alloc(),
                    alignments,
                    headers: headers.iter().map(|h| RichText::from_markdown(h)).collect(),
                    rows: rows
                        .iter()
                        .map(|r| r.iter().map(|c| RichText::from_markdown(c)).collect())
                        .collect(),
                },
                Block::ThematicBreak => RichBlock::ThematicBreak { id: alloc() },
                Block::MathBlock { tex } => RichBlock::MathBlock { id: alloc(), tex },
                Block::HtmlBlock { html } => RichBlock::HtmlBlock { id: alloc(), html },
                Block::Definition { text } => RichBlock::Definition { id: alloc(), text },
                Block::FootnoteDef { label, text } => RichBlock::FootnoteDef {
                    id: alloc(),
                    label,
                    content: RichText::from_markdown(&text),
                },
                Block::Toc => RichBlock::Toc { id: alloc() },
            };
            let origin_nest = path.clone();
            if !path.is_empty() {
                nest.insert(block.id(), path);
            }
            if let Some(span) = span {
                let start = line_starts[span.start];
                let end = line_end(span.end - 1);
                source_map.origins.insert(
                    block.id(),
                    BlockOrigin {
                        parsed_fp: block.content_fingerprint(),
                        parsed_kind: std::mem::discriminant(&block),
                        parsed_is_list_item: block.is_list_item(),
                        nest: origin_nest,
                        text: normalized[start..end].to_string(),
                        order: source_map.count,
                        gap_before: normalized[prev_end..start].to_string(),
                    },
                );
                source_map.count += 1;
                prev_end = end;
            }
            blocks.push(block);
        }
        source_map.trailing = normalized[prev_end..].to_string();
        // 文档里至少有一个可以输入的段落
        if blocks.is_empty() {
            blocks.push(RichBlock::Paragraph {
                id: alloc(),
                content: RichText::default(),
            });
        }

        let mut doc = Self {
            blocks,
            file_path,
            dirty: false,
            revision: 0,
            defs_revision: 0,
            file_format: FileFormat::default(),
            source: Arc::new(source_map),
            cursor_snapshot: CursorSnapshot::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            typing: None,
            undo_pushes: 0,
            defs: Arc::from(""),
            revealed: None,
            nest,
            indent_width: LIST_INDENT,
            align_indent: false,
        };
        doc.refresh_defs();
        doc
    }

    /// 生成 Markdown，同时给出每块在结果中的起始字节位置。
    /// 没改过的块写原文；原来相邻的两块之间保留原来的空行，哪怕其中一块改过，
    /// 这样列表项下的续行、缩进的代码块不会因为上一项被编辑而脱离列表。
    /// 返回完整 Markdown 文本与每个块在结果中的字节区间 `start..end`（不含块间空行与结尾换行）。
    pub(crate) fn emit_with_spans(&self) -> (String, Vec<Range<usize>>) {
        let mut out = String::new();
        let mut spans: Vec<Range<usize>> = Vec::with_capacity(self.blocks.len());
        // (上一块引用, 上一块的原文)
        type PrevOrigin<'a> = Option<&'a BlockOrigin>;
        let mut prev: Option<(&RichBlock, PrevOrigin)> = None;
        // 当前这串列表的 (层级, 内容列, 无序标记, 行首空格)：新写的子项每层缩进 4 个空格
        // （夹在上级内容列和内容列 + 3 之间，有序列表下也不会脱离父项或变成代码块），同级沿用上一项的缩进；
        // 无序标记沿用原文或同级上一项的（CommonMark 里换了 - * + 就是另一个列表）
        let mut list_stack: Vec<(u8, usize, char, usize)> = Vec::new();
        let empty: Vec<Ctn> = Vec::new();
        let mut prev_path: &[Ctn] = &empty;
        let mut cur_quotes = 0usize;
        // 这串列表里（或它前面紧挨着的地方）有没有块被改过、挪过：没有就照抄原文；
        // 有的话，照抄之前要核对原来的缩进在新的上级下面还合不合法，否则子项会脱离父项、甚至变成代码块
        let mut list_disturbed = false;
        // 文末的空段落只是给光标落脚的位置（点文档底部空白处会追加一个），没有内容，不写进文件
        let written = self.blocks.len()
            - self
                .blocks
                .iter()
                .rev()
                .take_while(|b| {
                    matches!(b, RichBlock::Paragraph { content, .. } if content.is_empty())
                        && self.nest.get(&b.id()).is_none_or(Vec::is_empty)
                })
                .count();
        for block in &self.blocks[..written] {
            let origin = self.source.origins.get(&block.id());
            let order = origin.map(|o| o.order);
            let path: &[Ctn] = self.nest.get(&block.id()).map_or(&empty, Vec::as_slice);
            let quotes = path.iter().filter(|c| **c == Ctn::Quote).count();
            if quotes != cur_quotes {
                // 进出引用就是另一串列表
                list_stack.clear();
                cur_quotes = quotes;
            }
            let common = path.iter().zip(prev_path.iter()).take_while(|(a, b)| a == b).count();
            let indent_step = self.indent_width;
            let align_indent = self.align_indent;
            let item_col = |stack: &[(u8, usize, char, usize)], level: u8| {
                stack
                    .iter()
                    .rev()
                    .find(|(l, ..)| *l == level)
                    .map_or(usize::from(level) * indent_step + 2, |&(_, col, ..)| col)
            };
            match prev {
                None => {
                    if let Some(o) = origin.filter(|o| o.order == 0) {
                        out.push_str(&o.gap_before);
                    }
                }
                Some((prev_block, prev_meta)) => {
                    let adjacent = matches!((prev_meta, order), (Some(p), Some(c)) if c == p.order + 1);
                    // 相邻两块容器路径都没变才沿用原文间隔；中间只有一个换行时，两块的种类也都不能变
                    // （列表项之间互换不算），否则引用、标题改成的段落会贴着上一块，重新打开就并成一段。
                    let same_kind = |b: &RichBlock, o: &BlockOrigin| {
                        o.parsed_kind == std::mem::discriminant(b) || (o.parsed_is_list_item && b.is_list_item())
                    };
                    let reuse_gap = match (prev_meta, origin) {
                        (Some(p), Some(o))
                            if adjacent && o.nest.as_slice() == path && p.nest.as_slice() == prev_path =>
                        {
                            o.gap_before.matches('\n').count() >= 2
                                || (same_kind(prev_block, p) && same_kind(block, o))
                        }
                        _ => false,
                    };
                    if reuse_gap {
                        if let Some(o) = origin {
                            out.push_str(&o.gap_before);
                        }
                    } else {
                        // 仅当两块处于相同容器路径（避免引用内列表后接顶层列表误合并）时才紧凑换行
                        let tight =
                            prev_block.is_list_item() && block.is_list_item() && path == prev_path;
                        if tight {
                            out.push('\n');
                        } else {
                            // 空行也要带上两块共同的容器前缀，否则引用会断成两个
                            let blank = with_prefix("", &path[..common], |l| item_col(&list_stack, l));
                            out.push('\n');
                            out.push_str(&blank);
                            out.push('\n');
                        }
                    }
                }
            }
            let block_start = out.len();
            let pristine =
                origin.filter(|o| o.parsed_fp == block.content_fingerprint() && o.nest.as_slice() == path);
            let in_original_place = match prev {
                None => order == Some(0),
                Some((_, p)) => matches!((p, order), (Some(p), Some(c)) if c == p.order + 1),
            };
            if pristine.is_none() || !in_original_place {
                list_disturbed = true;
            } else if !block.is_list_item() && !path.iter().any(|c| matches!(c, Ctn::Item(_))) {
                list_disturbed = false;
            }
            // 测量原文列宽/前导空格前先剥离 `quotes` 层 `> ` 引用前缀，避免引用内嵌套列表缩进被误算成 0 级
            fn strip_quote_prefixes(mut r: &str, quotes: usize) -> &str {
                for _ in 0..quotes {
                    let t = r.trim_start_matches(' ');
                    if let Some(after) = t.strip_prefix('>') {
                        r = after.strip_prefix(' ').unwrap_or(after);
                    } else {
                        break;
                    }
                }
                r
            }
            if let Some(level) = block.list_indent() {
                let mut sibling = None;
                while let Some(&(l, _, bullet, lead)) = list_stack.last() {
                    if l < level {
                        break;
                    }
                    if l == level {
                        sibling = Some((bullet, lead));
                    }
                    list_stack.pop();
                }
                let sibling_bullet = sibling.map(|(b, _)| b);
                let original_bullet = origin.and_then(|o| {
                    strip_quote_prefixes(&o.text, quotes)
                        .trim_start()
                        .chars()
                        .next()
                        .filter(|c| matches!(c, '-' | '*' | '+'))
                });
                let bullet = original_bullet.or(sibling_bullet).unwrap_or('-');
                // 行首空格在当前上级下面的合法范围：最外层 0–3 格，子项从上级内容列起最多再多 3 格
                let parent_col = list_stack.last().map(|&(_, col, ..)| col);
                let fits = |lead: usize| (parent_col.unwrap_or(0)..=parent_col.unwrap_or(0) + 3).contains(&lead);
                let verbatim = pristine.filter(|o| {
                    !list_disturbed || fits(leading_spaces(strip_quote_prefixes(&o.text, quotes)))
                });
                let (content_col, leading) = if let Some(o) = verbatim {
                    out.push_str(&o.text);
                    let inner = strip_quote_prefixes(&o.text, quotes);
                    (list_content_column(inner), leading_spaces(inner))
                } else {
                    let leading = match sibling {
                        Some((_, lead)) => lead,
                        // 原文里就有的项，原来的缩进在上级下面仍然合法就照旧（原样写着的子项才还挂在它下面）；
                        // 新写的、换了层级的或上级没了的才重新算
                        None => origin
                            .map(|o| leading_spaces(strip_quote_prefixes(&o.text, quotes)))
                            .filter(|&l| fits(l))
                            .unwrap_or_else(|| match parent_col {
                                Some(col) if align_indent => col,
                                Some(col) => (usize::from(level) * indent_step).clamp(col, col + 3),
                                // 上面没有上级项：缩进到 4 格以上会变成代码块
                                None => 0,
                            }),
                    };
                    let (text, col) = block.to_markdown_at(leading, bullet);
                    out.push_str(&with_prefix(&text, path, |l| item_col(&list_stack, l)));
                    (col, leading)
                };
                list_stack.push((level, content_col, bullet, leading));
            } else {
                let in_item = path.iter().any(|c| matches!(c, Ctn::Item(_)));
                if !in_item {
                    list_stack.clear();
                }
                match pristine {
                    Some(o) => out.push_str(&o.text),
                    None => {
                        // 列表项里缩进的代码块（旧写法没记容器），改过之后照原来的缩进写回
                        let leading = match (block, origin) {
                            (RichBlock::CodeBlock { .. }, Some(o)) if path.is_empty() => leading_spaces(&o.text),
                            _ => 0,
                        };
                        let text = block.to_markdown_at(leading, '-').0;
                        out.push_str(&with_prefix(&text, path, |l| item_col(&list_stack, l)));
                    }
                }
            }
            spans.push(block_start..out.len());
            prev = Some((block, origin));
            prev_path = path;
        }
        let ends_original =
            matches!(prev, Some((_, Some(o))) if o.order + 1 == self.source.count);
        if ends_original || self.source.count == 0 {
            out.push_str(&self.source.trailing);
        } else if self.source.trailing.contains('\n') {
            out.push('\n');
        }
        let tail = out.len();
        spans.resize(self.blocks.len(), tail..tail);
        (out, spans)
    }

    fn emit(&self) -> (String, Vec<usize>) {
        let (out, spans) = self.emit_with_spans();
        let starts = spans.into_iter().map(|r| r.start).collect();
        (out, starts)
    }

    /// 测试用：假装第 `idx` 块被改过（内容不变但不再用原文），其余块照常，返回保存结果和这块的原文。
    #[cfg(test)]
    pub fn regenerate_block(&self, idx: usize) -> Option<(String, String)> {
        let mut doc = self.clone();
        let id = doc.blocks.get(idx)?.id();
        let origin = Arc::make_mut(&mut doc.source).origins.get_mut(&id)?;
        let original = origin.text.clone();
        origin.parsed_fp = origin.parsed_fp.wrapping_add(1);
        Some((doc.emit().0, original))
    }

    /// 测试用：忽略原文，全部重新生成，检查“解析 → 生成 → 解析”不丢东西。
    #[cfg(test)]
    pub fn regenerate_all(&self) -> String {
        let mut doc = self.clone();
        doc.source = Arc::default();
        doc.emit().0
    }

    fn heading_lines_from_spans(&self, text: &str, spans: &[Range<usize>]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut cur_line = 0usize;
        let mut prev_byte = 0usize;
        for (idx, span) in spans.iter().enumerate() {
            let start = span.start.min(text.len());
            if start > prev_byte {
                cur_line += text[prev_byte..start].matches('\n').count();
                prev_byte = start;
            }
            if matches!(self.blocks.get(idx), Some(RichBlock::Heading { .. })) {
                out.push((idx, cur_line));
            }
        }
        out
    }

    /// 返回文档内全部标题块对应的 `(block_index, 0-based source_line)`，供源码模式大纲实时 Scroll-Spy。
    pub fn heading_source_lines(&self) -> Vec<(usize, usize)> {
        let (text, spans) = self.emit_with_spans();
        self.heading_lines_from_spans(&text, &spans)
    }

    /// 返回指定块在 `to_markdown()` 输出中的 0-based 半开行区间 `start..end`。
    pub fn block_source_line_range(&self, block_index: usize) -> Range<usize> {
        let (text, spans) = self.emit_with_spans();
        let total_lines = text.matches('\n').count() + 1;
        let Some(span) = spans.get(block_index) else {
            let end = total_lines.saturating_sub(1);
            return end..end + 1;
        };
        let start = span.start.min(text.len());
        let end = span.end.min(text.len()).max(start);
        let start_line = text[..start].matches('\n').count();
        let inner_newlines = text[start..end].matches('\n').count();
        let end_line = (start_line + inner_newlines + 1)
            .min(total_lines)
            .max(start_line + 1);
        start_line..end_line
    }

    /// 返回指定块在 `to_markdown()` 输出中的 0-based 起始行号（供测试核对）。
    #[cfg(test)]
    pub fn block_start_line(&self, block_index: usize) -> usize {
        self.block_source_line_range(block_index).start
    }

    /// 一次 `emit_with_spans()` 同时产出完整 Markdown 原文、精准目标行列、目标块源码行范围与全篇标题行表：
    /// - 当 `block_progress` 为 `Some(frac)`（无光标滚动阅读态）时，多行块（长代码块/表格/公式/引用）
    ///   按视口在块内的纵向进度插值定位到对应内部行，避免跳回几十行外的块头；
    /// - 当 `block_progress` 为 `None`（光标/选中锚定态）时，精准计入 Markdown 块前缀、容器嵌套前缀与表格列偏移。
    pub fn emit_with_source_sync(
        &self,
        addr: LeafAddr,
        disp_offset: usize,
        block_progress: Option<f32>,
    ) -> SourceSyncTarget {
        let (text, spans) = self.emit_with_spans();
        let total_lines = text.matches('\n').count() + 1;
        let heading_lines = self.heading_lines_from_spans(&text, &spans);
        if self.blocks.is_empty() {
            return SourceSyncTarget {
                markdown: text,
                line: 0,
                col: 0,
                block_lines: 0..1,
                total_lines,
                heading_lines,
            };
        }
        let block_idx = addr.block_index().min(self.blocks.len() - 1);
        let span = spans
            .get(block_idx)
            .cloned()
            .unwrap_or(text.len()..text.len());
        let block_start = span.start.min(text.len());
        let block_end = span.end.min(text.len()).max(block_start);
        let base_line = text[..block_start].matches('\n').count();
        let block_line_count = text[block_start..block_end].matches('\n').count() + 1;
        let block_end_line = (base_line + block_line_count)
            .min(total_lines)
            .max(base_line + 1);
        let block_lines = base_line..block_end_line;
        let line_str_at = |target_line: usize| -> &str {
            text.split('\n')
                .nth(target_line)
                .map(|l| l.trim_end_matches('\r'))
                .unwrap_or("")
        };

        if let Some(frac) = block_progress {
            let max_delta = block_lines.len().saturating_sub(1);
            let delta = ((max_delta as f32) * frac.clamp(0.0, 1.0)).round() as usize;
            let line = (base_line + delta).min(total_lines.saturating_sub(1));
            return SourceSyncTarget {
                markdown: text,
                line,
                col: 0,
                block_lines,
                total_lines,
                heading_lines,
            };
        }

        let (raw_line, raw_col) = match addr {
            LeafAddr::TableCell {
                block,
                row,
                col: cell_col,
            } => {
                let target_line = match row {
                    None => base_line,
                    Some(r) => (base_line + 2 + r).min(block_end_line.saturating_sub(1)),
                };
                let line_text = line_str_at(target_line);
                let cell_ranges = table_cell_byte_ranges(line_text);
                let target_col = if let Some(cell_range) = cell_ranges.get(cell_col) {
                    let prefix_chars = line_text[..cell_range.start].chars().count();
                    let inner_chars = match self.blocks.get(block) {
                        Some(RichBlock::Table { headers, rows, .. }) => {
                            let cell_rt = match row {
                                None => headers.get(cell_col),
                                Some(r) => rows.get(r).and_then(|r| r.get(cell_col)),
                            };
                            cell_rt.map_or(0, |rt| {
                                let src = rt.src();
                                let src_off = clamp_str_boundary(src, rt.to_src(disp_offset, false));
                                src[..src_off].chars().count()
                            })
                        }
                        _ => 0,
                    };
                    let cell_max_chars = line_text[cell_range.clone()].chars().count();
                    prefix_chars + inner_chars.min(cell_max_chars)
                } else {
                    0
                };
                (target_line, target_col)
            }
            LeafAddr::Block(idx) => match self.blocks.get(idx) {
                Some(
                    RichBlock::CodeBlock { code: raw, .. }
                    | RichBlock::MathBlock { tex: raw, .. }
                    | RichBlock::Frontmatter { yaml: raw, .. },
                ) => {
                    let end = clamp_str_boundary(raw, disp_offset);
                    let prefix = &raw[..end];
                    let inner_lines = prefix.matches('\n').count();
                    let inner_line = raw.split('\n').nth(inner_lines).unwrap_or("");
                    let target_line =
                        (base_line + 1 + inner_lines).min(block_end_line.saturating_sub(1));
                    let line_text = line_str_at(target_line);
                    let lead_bytes = if !inner_line.is_empty() && line_text.ends_with(inner_line) {
                        line_text.len() - inner_line.len()
                    } else {
                        skip_quote_prefixes(line_text)
                    };
                    let inner_col = prefix
                        .rsplit('\n')
                        .next()
                        .map(|s| s.chars().count())
                        .unwrap_or(0);
                    (target_line, line_text[..lead_bytes].chars().count() + inner_col)
                }
                Some(
                    RichBlock::HtmlBlock { html: raw, .. }
                    | RichBlock::Definition { text: raw, .. },
                ) => {
                    let end = clamp_str_boundary(raw, disp_offset);
                    let prefix = &raw[..end];
                    let inner_lines = prefix.matches('\n').count();
                    let inner_line = raw.split('\n').nth(inner_lines).unwrap_or("");
                    let target_line = (base_line + inner_lines).min(block_end_line.saturating_sub(1));
                    let line_text = line_str_at(target_line);
                    let lead_bytes = if !inner_line.is_empty() && line_text.ends_with(inner_line) {
                        line_text.len() - inner_line.len()
                    } else {
                        skip_quote_prefixes(line_text)
                    };
                    let inner_col = prefix
                        .rsplit('\n')
                        .next()
                        .map(|s| s.chars().count())
                        .unwrap_or(0);
                    (target_line, line_text[..lead_bytes].chars().count() + inner_col)
                }
                Some(block) => {
                    if let Some(rt) = block.rich_text() {
                        let src = rt.src();
                        let src_off = clamp_str_boundary(src, rt.to_src(disp_offset, false));
                        let prefix = &src[..src_off];
                        let extra_header = usize::from(matches!(block, RichBlock::Alert { .. }));
                        let inner_lines = prefix.matches('\n').count();
                        let inner_line = src.split('\n').nth(inner_lines).unwrap_or("");
                        let target_line = (base_line + extra_header + inner_lines)
                            .min(block_end_line.saturating_sub(1));
                        let line_text = line_str_at(target_line);
                        let prefix_bytes = line_content_prefix_bytes(line_text, inner_line, block);
                        let inner_col = prefix
                            .rsplit('\n')
                            .next()
                            .map(|s| s.chars().count())
                            .unwrap_or(0);
                        (target_line, line_text[..prefix_bytes].chars().count() + inner_col)
                    } else {
                        (base_line, 0)
                    }
                }
                None => (base_line, 0),
            },
        };

        let line = raw_line.min(total_lines.saturating_sub(1));
        let line_char_len = line_str_at(line).chars().count();
        SourceSyncTarget {
            markdown: text,
            line,
            col: raw_col.min(line_char_len),
            block_lines,
            total_lines,
            heading_lines,
        }
    }

    /// 将 WYSIWYG 叶子地址与显示字节偏移映射为 `to_markdown()` 源码中的 0-based `(line, col)`，
    /// 以及源码总行数，供切入源码模式时精准定位到当前编辑/阅读行。
    #[cfg(test)]
    pub fn source_position_for_leaf(&self, addr: LeafAddr, disp_offset: usize) -> (usize, usize, usize) {
        let sync = self.emit_with_source_sync(addr, disp_offset, None);
        (sync.line, sync.col, sync.total_lines)
    }

    /// 将源码中的 0-based `(target_line, target_col)` 精准反查为 WYSIWYG 的 `(LeafAddr, disp_offset)`，
    /// 保留块内字符偏移、代码块/公式块内部行偏移以及表格单元格的精确行列位置。
    pub fn wysiwyg_target_for_source_position(
        &self,
        target_line: usize,
        target_col: usize,
    ) -> (LeafAddr, usize) {
        if self.blocks.is_empty() {
            return (LeafAddr::Block(0), 0);
        }
        let (text, spans) = self.emit_with_spans();
        let mut best_idx = 0usize;
        let mut best_start_line = 0usize;
        let mut cur_line = 0usize;
        let mut prev_byte = 0usize;
        for (idx, span) in spans.iter().enumerate() {
            let clamped = span.start.min(text.len());
            if clamped > prev_byte {
                cur_line += text[prev_byte..clamped].matches('\n').count();
                prev_byte = clamped;
            }
            if cur_line <= target_line {
                best_idx = idx;
                best_start_line = cur_line;
            } else {
                break;
            }
        }
        let block_idx = best_idx.min(self.blocks.len() - 1);
        let line_text = text
            .split('\n')
            .nth(target_line)
            .map(|l| l.trim_end_matches('\r'))
            .unwrap_or("");
        let rel_line = target_line.saturating_sub(best_start_line);

        match &self.blocks[block_idx] {
            RichBlock::Table { headers, rows, .. } => {
                let row = if rel_line <= 1 || rows.is_empty() {
                    None
                } else {
                    Some((rel_line - 2).min(rows.len() - 1))
                };
                let cell_ranges = table_cell_byte_ranges(line_text);
                let target_byte = char_col_to_byte(line_text, target_col);
                let max_cols = match row {
                    None => headers.len(),
                    Some(r) => rows.get(r).map_or(headers.len(), Vec::len),
                };
                if max_cols == 0 {
                    return (LeafAddr::Block(block_idx), 0);
                }
                let mut cell_col = 0usize;
                let mut inner_chars = 0usize;
                for (ci, r) in cell_ranges.iter().enumerate() {
                    if ci >= max_cols {
                        break;
                    }
                    if target_byte <= r.end || ci + 1 == cell_ranges.len().min(max_cols) {
                        cell_col = ci;
                        if target_byte > r.start {
                            let clamped = target_byte.min(r.end);
                            inner_chars = line_text[r.start..clamped].chars().count();
                        }
                        break;
                    }
                }
                let disp_off = match row {
                    None => headers.get(cell_col),
                    Some(r) => rows.get(r).and_then(|cells| cells.get(cell_col)),
                }
                .map_or(0, |rt| {
                    let src_byte = char_col_to_byte(rt.src(), inner_chars);
                    rt.to_disp(src_byte)
                });
                (
                    LeafAddr::TableCell {
                        block: block_idx,
                        row,
                        col: cell_col,
                    },
                    disp_off,
                )
            }
            RichBlock::CodeBlock { code: raw, .. }
            | RichBlock::MathBlock { tex: raw, .. }
            | RichBlock::Frontmatter { yaml: raw, .. } => {
                if rel_line == 0 {
                    return (LeafAddr::Block(block_idx), 0);
                }
                let inner_line_idx = rel_line - 1;
                let mut byte_acc = 0usize;
                for (li, seg) in raw.split('\n').enumerate() {
                    if li == inner_line_idx {
                        let lead_bytes = if !seg.is_empty() && line_text.ends_with(seg) {
                            line_text.len() - seg.len()
                        } else {
                            skip_quote_prefixes(line_text)
                        };
                        let inner_col =
                            target_col.saturating_sub(line_text[..lead_bytes].chars().count());
                        return (
                            LeafAddr::Block(block_idx),
                            byte_acc + char_col_to_byte(seg, inner_col),
                        );
                    }
                    byte_acc += seg.len() + 1;
                }
                (LeafAddr::Block(block_idx), raw.len())
            }
            RichBlock::HtmlBlock { html: raw, .. }
            | RichBlock::Definition { text: raw, .. } => {
                let mut byte_acc = 0usize;
                for (li, seg) in raw.split('\n').enumerate() {
                    if li == rel_line {
                        let lead_bytes = if !seg.is_empty() && line_text.ends_with(seg) {
                            line_text.len() - seg.len()
                        } else {
                            skip_quote_prefixes(line_text)
                        };
                        let inner_col =
                            target_col.saturating_sub(line_text[..lead_bytes].chars().count());
                        return (
                            LeafAddr::Block(block_idx),
                            byte_acc + char_col_to_byte(seg, inner_col),
                        );
                    }
                    byte_acc += seg.len() + 1;
                }
                (LeafAddr::Block(block_idx), raw.len())
            }
            block => {
                if let Some(rt) = block.rich_text() {
                    let extra_header = usize::from(matches!(block, RichBlock::Alert { .. }));
                    if rel_line < extra_header {
                        return (LeafAddr::Block(block_idx), 0);
                    }
                    let inner_line_idx = rel_line - extra_header;
                    let src = rt.src();
                    let mut byte_acc = 0usize;
                    for (li, seg) in src.split('\n').enumerate() {
                        if li == inner_line_idx {
                            let prefix_bytes = line_content_prefix_bytes(line_text, seg, block);
                            let inner_col = target_col
                                .saturating_sub(line_text[..prefix_bytes].chars().count());
                            let src_byte = byte_acc + char_col_to_byte(seg, inner_col);
                            return (LeafAddr::Block(block_idx), rt.to_disp(src_byte));
                        }
                        byte_acc += seg.len() + 1;
                    }
                    return (LeafAddr::Block(block_idx), rt.to_disp(src.len()));
                }
                (LeafAddr::Block(block_idx), 0)
            }
        }
    }

    /// 将源码中的 0-based 行号反查为最接近的文档块索引（供测试核对）。
    #[cfg(test)]
    pub fn block_index_for_source_line(&self, target_line: usize) -> usize {
        self.wysiwyg_target_for_source_position(target_line, 0)
            .0
            .block_index()
    }

    /// 更新编辑器「默认缩进宽度（2/4）」与「对齐缩进」偏好，影响后续新增或改层的列表序列化。
    pub fn set_indent_prefs(&mut self, spaces: u8, align: bool) {
        self.indent_width = if spaces == 2 { 2 } else { 4 };
        self.align_indent = align;
    }

    pub fn to_markdown(&self) -> String {
        self.emit().0
    }

    pub fn replace_from_markdown(&mut self, source: &str) {
        self.push_undo();
        let rebuilt = Self::from_markdown(source, self.file_path.clone());
        self.blocks = rebuilt.blocks;
        self.nest = rebuilt.nest;
        self.source = rebuilt.source;
        self.revealed = None;
        self.refresh_defs();
        self.dirty = true;
        self.bump_revision();
    }

    /// 重新解析出的文档沿用旧文档里内容没变的块的 ID。`pairs` 是 `(旧序号, 新序号)`。
    /// 块 ID 不变，按 ID 缓存的排版、Mermaid / 公式 / 图片预览都不失效，界面不闪。
    /// 新块的 ID 都是刚从全局计数器分配的，比任何旧 ID 都大，换过来不会撞车。
    pub fn reuse_block_ids(&mut self, old: &[RichBlock], pairs: &[(usize, usize)]) {
        let source = Arc::make_mut(&mut self.source);
        for &(o, n) in pairs {
            let (Some(old_block), Some(new_block)) = (old.get(o), self.blocks.get_mut(n)) else {
                continue;
            };
            let (old_id, new_id) = (old_block.id(), new_block.id());
            if old_id == new_id {
                continue;
            }
            let unchanged_fp = new_block.content_fingerprint();
            new_block.set_id(old_id);
            let renamed_fp = new_block.content_fingerprint();
            if let Some(path) = self.nest.remove(&new_id) {
                self.nest.insert(old_id, path);
            }
            if let Some(mut origin) = source.origins.remove(&new_id) {
                // 原文指纹含块 ID：换了 ID 也要跟着换，否则会被当成改过的块重新序列化，丢掉原写法
                if origin.parsed_fp == unchanged_fp {
                    origin.parsed_fp = renamed_fp;
                }
                source.origins.insert(old_id, origin);
            }
        }
    }

    /// 源码模式切回所见即所得时用：换上重新解析的内容、容器嵌套和原文划分，保留路径、格式、修改状态与撤销历史。
    /// 返回换下来的旧内容，调用方可以挪到别的线程去释放（大文档逐块析构不便宜）。
    pub fn adopt_content(&mut self, rebuilt: RichDoc) -> ReplacedContent {
        let blocks = std::mem::replace(&mut self.blocks, rebuilt.blocks);
        let nest = std::mem::replace(&mut self.nest, rebuilt.nest);
        let source = std::mem::replace(&mut self.source, rebuilt.source);
        self.revealed = None;
        self.refresh_defs();
        self.bump_revision();
        ReplacedContent { _blocks: blocks, _nest: nest, _source: source }
    }

    /// 同步工作区当前光标位置到文档快照中，确保每次 `push_undo` 与 `undo/redo` 均能精确还原光标所在行与字节偏移。
    /// 文档里的链接定义和脚注定义原文（引用式链接、脚注编号解析用），变了才下发给每个叶子
    pub fn refresh_defs(&mut self) {
        let mut defs = String::new();
        for b in &self.blocks {
            match b {
                RichBlock::Definition { text, .. } => {
                    defs.push_str(text);
                    defs.push('\n');
                    continue;
                }
                RichBlock::FootnoteDef { label, content, .. } => {
                    defs.push_str(&format!("[^{label}]: {}\n", content.src().replace('\n', " ")));
                    continue;
                }
                _ => {}
            }
            let Some(rt) = b.rich_text() else { continue };
            for line in rt.src().lines() {
                let t = line.trim_start();
                if t.starts_with('[') && t.contains("]:") {
                    defs.push_str(t);
                    defs.push('\n');
                }
            }
        }
        if *self.defs == *defs {
            return;
        }
        self.defs = Arc::from(defs.as_str());
        self.defs_revision = self.defs_revision.wrapping_add(1);
        let defs = self.defs.clone();
        for b in &mut self.blocks {
            match b {
                RichBlock::Table { headers, rows, .. } => {
                    for c in headers.iter_mut().chain(rows.iter_mut().flatten()) {
                        c.set_defs(&defs);
                    }
                }
                other => {
                    if let Some(rt) = other.rich_text_mut() {
                        rt.set_defs(&defs);
                    }
                }
            }
        }
    }

    pub fn clear_reveal(&mut self) {
        if let Some(old) = self.revealed.take()
            && let Some(rt) = self.leaf_rich_text_mut(old)
        {
            rt.set_reveal(None);
        }
    }

    /// 当前露出符号的叶子：(leaf_key, 符号的显示范围)
    pub fn revealed_markers(&self) -> Option<(u64, Vec<Range<usize>>)> {
        let leaf = self.revealed?;
        let ranges = self.leaf_rich_text(leaf)?.marker_ranges();
        (!ranges.is_empty()).then(|| (self.leaf_key_for(leaf), ranges)).and_then(|(k, r)| Some((k?, r)))
    }

    /// 收集当前帧待渲染块中所有行内前景色区间（`<font color="...">` / `<span style="color:...">` / 长 `<sub>` 说明）
    /// 并与当前活动叶子的露出语法符号灰显区间合并，供 `RenderContext::with_foreground_ranges` 一次性注入。
    pub fn visible_foreground_ranges(
        &self,
        render_flags: &[bool],
        marker_color: gpui_kit::Hsla,
        dimmed_color: gpui_kit::Hsla,
    ) -> Vec<(u64, ColorRanges)> {
        let mut by_key: std::collections::HashMap<u64, ColorRanges> =
            std::collections::HashMap::new();

        let mut push_rt = |key: u64, rt: &RichText| {
            let dimmed = rt.dimmed_ranges();
            let colors = rt.color_ranges();
            if dimmed.is_empty() && colors.is_empty() {
                return;
            }
            let entry = by_key.entry(key).or_default();
            for r in dimmed {
                entry.push((r, dimmed_color));
            }
            for (r, [red, green, blue, alpha]) in colors {
                if alpha == 0 {
                    continue;
                }
                let hex = ((red as u32) << 24)
                    | ((green as u32) << 16)
                    | ((blue as u32) << 8)
                    | (alpha as u32);
                entry.push((r, gpui_kit::rgba(hex).into()));
            }
        };

        for (idx, block) in self.blocks.iter().enumerate() {
            if !render_flags.get(idx).copied().unwrap_or(false) {
                continue;
            }
            match block {
                RichBlock::Table { headers, rows, .. } => {
                    for (col, rt) in headers.iter().enumerate() {
                        if let Some(key) = self.leaf_key_for(LeafAddr::TableCell {
                            block: idx,
                            row: None,
                            col,
                        }) {
                            push_rt(key, rt);
                        }
                    }
                    for (row_i, row) in rows.iter().enumerate() {
                        for (col, rt) in row.iter().enumerate() {
                            if let Some(key) = self.leaf_key_for(LeafAddr::TableCell {
                                block: idx,
                                row: Some(row_i),
                                col,
                            }) {
                                push_rt(key, rt);
                            }
                        }
                    }
                }
                _ => {
                    if let Some(rt) = block.rich_text()
                        && let Some(key) = self.leaf_key_for(LeafAddr::Block(idx))
                    {
                        push_rt(key, rt);
                    }
                }
            }
        }

        if let Some((key, ranges)) = self.revealed_markers() {
            let entry = by_key.entry(key).or_default();
            for r in ranges {
                entry.push((r, marker_color));
            }
        }

        by_key.into_iter().collect()
    }

    /// 光标或选区变了：锚点和光标从显示偏移换成源码偏移，按新光标决定露出哪些符号，再换回显示偏移。
    /// 只有折叠的光标露出符号；返回新的 (锚点, 光标) 显示偏移。
    pub fn sync_reveal(
        &mut self,
        head_leaf: Option<LeafAddr>,
        head: usize,
        anchor_leaf: Option<LeafAddr>,
        anchor: usize,
    ) -> (usize, usize) {
        let anchor_leaf = anchor_leaf.or(head_leaf);
        let to_src = |doc: &Self, leaf: Option<LeafAddr>, off: usize| {
            leaf.and_then(|l| doc.leaf_rich_text(l)).map(|rt| rt.to_src(off, false))
        };
        let head_src = to_src(self, head_leaf, head);
        let anchor_src = to_src(self, anchor_leaf, anchor);
        let collapsed = anchor_leaf == head_leaf && anchor == head;
        let target = head_leaf.filter(|_| head_src.is_some());
        if self.revealed != target
            && let Some(old) = self.revealed.take()
            && let Some(rt) = self.leaf_rich_text_mut(old)
        {
            rt.set_reveal(None);
        }
        if let (Some(leaf), Some(hs)) = (target, head_src) {
            if let Some(rt) = self.leaf_rich_text_mut(leaf) {
                let next_reveal = if collapsed {
                    Some(hs)
                } else if anchor_leaf == head_leaf
                    && let Some(asrc) = anchor_src
                    && let Some(prev_rev) = rt.reveal_offset()
                {
                    // 同一叶子内双击选词/拖选：只要选区仍落在当前已展开的行内语法元素（如 `<sub>`/`<sup>`/公式）内，
                    // 就保持展开态，避免双击选词瞬间塌回原子渲染视图。
                    let (lo, hi) = if asrc <= hs { (asrc, hs) } else { (hs, asrc) };
                    if rt.selection_inside_revealed_elem(prev_rev, lo, hi) {
                        Some(lo)
                    } else {
                        None
                    }
                } else {
                    None
                };
                rt.set_reveal(next_reveal);
            }
            self.revealed = Some(leaf);
        }
        let back = |doc: &Self, leaf: Option<LeafAddr>, s: Option<usize>, fallback: usize| match (leaf, s) {
            (Some(l), Some(s)) => doc.leaf_rich_text(l).map_or(fallback, |rt| rt.to_disp(s)),
            _ => fallback,
        };
        let new_head = back(self, head_leaf, head_src, head);
        let new_anchor = back(self, anchor_leaf, anchor_src, anchor);
        (new_anchor, new_head)
    }

    pub fn set_cursor_snapshot(&mut self, leaf: Option<LeafAddr>, anchor: usize, head: usize) {
        self.cursor_snapshot = CursorSnapshot { leaf, anchor, head };
    }

    /// 构造带结构共享的撤销快照：优先按同下标、其次按块 ID 复用参考快照中未改动的 `Arc<RichBlock>` 与 `Arc<nest>`。
    fn build_snapshot(&self, reference: Option<&UndoSnapshot>) -> UndoSnapshot {
        let mut by_id: Option<HashMap<u64, &Arc<RichBlock>>> = None;
        let blocks = match reference {
            Some(prev) => self
                .blocks
                .iter()
                .enumerate()
                .map(|(idx, cur)| {
                    if let Some(prev_arc) = prev.blocks.get(idx)
                        && **prev_arc == *cur
                    {
                        return Arc::clone(prev_arc);
                    }
                    let index = by_id.get_or_insert_with(|| {
                        prev.blocks
                            .iter()
                            .map(|arc| (arc.id(), arc))
                            .collect()
                    });
                    if let Some(prev_arc) = index.get(&cur.id())
                        && ***prev_arc == *cur
                    {
                        return Arc::clone(prev_arc);
                    }
                    snapshot_block(cur)
                })
                .collect(),
            None => self.blocks.iter().map(snapshot_block).collect(),
        };
        let nest = match reference {
            Some(prev) if *prev.nest == self.nest => Arc::clone(&prev.nest),
            _ => Arc::new(self.nest.clone()),
        };
        UndoSnapshot {
            blocks,
            nest,
            source: Arc::clone(&self.source),
            cursor: self.cursor_snapshot.clone(),
        }
    }

    pub fn push_undo(&mut self) {
        self.typing = None;
        self.bump_revision();
        if self.undo_stack.last().is_some_and(|top| {
            top.blocks.len() == self.blocks.len()
                && top.blocks.iter().zip(&self.blocks).all(|(a, b)| **a == *b)
                && *top.nest == self.nest
                && Arc::ptr_eq(&top.source, &self.source)
        }) {
            return;
        }
        let snap = self.build_snapshot(self.undo_stack.last());
        self.undo_stack.push(snap);
        self.undo_pushes += 1;
        if self.undo_stack.len() > MAX_UNDO_STEPS {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    #[cfg(test)]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// 撤销栈的深度：外部用它判断自上次记录之后有没有别的修改。
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    /// 把撤销栈到了 `depth` 层之后的几步并成一步（一个菜单动作里先后改了几次文档时用）。
    pub fn merge_undo_since(&mut self, depth: usize) {
        self.undo_stack.truncate(depth + 1);
    }

    /// 测试用：返回最后两个撤销快照共享同一 `Arc<RichBlock>` 指针的块数。
    #[cfg(test)]
    pub(crate) fn undo_shared_block_count(&self) -> usize {
        if self.undo_stack.len() < 2 {
            return 0;
        }
        let a = &self.undo_stack[self.undo_stack.len() - 2];
        let b = &self.undo_stack[self.undo_stack.len() - 1];
        a.blocks
            .iter()
            .zip(&b.blocks)
            .filter(|(x, y)| Arc::ptr_eq(x, y))
            .count()
    }

    fn restore_history_step(&mut self, is_undo: bool) -> Option<CursorSnapshot> {
        self.typing = None;
        let snap = if is_undo {
            self.undo_stack.pop()?
        } else {
            self.redo_stack.pop()?
        };
        let current = self.build_snapshot(Some(&snap));
        self.blocks = snap.blocks.iter().map(|b| (**b).clone()).collect();
        self.nest = (*snap.nest).clone();
        self.source = snap.source;
        self.cursor_snapshot = snap.cursor.clone();
        if is_undo {
            self.redo_stack.push(current);
        } else {
            self.undo_stack.push(current);
        }
        self.dirty = true;
        self.refresh_defs();
        self.bump_revision();
        Some(snap.cursor)
    }

    pub fn undo(&mut self) -> Option<CursorSnapshot> {
        self.restore_history_step(true)
    }

    pub fn redo(&mut self) -> Option<CursorSnapshot> {
        self.restore_history_step(false)
    }

}
