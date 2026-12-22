//! 源码与所见即所得之间的位置换算：叶子里的偏移对应源码的哪一行哪一列，反过来也一样。

use std::ops::Range;

use crate::markdown::richtext::RichDoc;
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::text_util::clamp_str_boundary;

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

impl RichDoc {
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
}
