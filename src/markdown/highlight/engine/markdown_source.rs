//! Markdown 源码的着色：逐行扫描标题、强调、链接等标记，并把围栏代码块的高亮拼进去。

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

use crate::markdown::highlight::palette::{
    LINE_KIND_CODE, LINE_KIND_H1, LINE_KIND_H2, LINE_KIND_NORMAL,
};

use super::{
    MAX_HIGHLIGHT_LINE_BYTES, SemanticHighlights, find_syntax, global_engine, hash_source_key,
    is_plain_lang, parse_builtin, parse_with_syntax,
};

pub(in crate::markdown::highlight) struct ParsedMarkdownSource {
    pub highlights: SemanticHighlights,
    pub line_kinds: Vec<u8>,
    pub fenced_blocks: Vec<(String, Range<usize>)>,
}

#[inline]
fn next_char_step(line: &str, i: usize) -> usize {
    let b = line.as_bytes()[i];
    if b < 0x80 {
        1
    } else {
        line[i..].chars().next().map_or(1, char::len_utf8)
    }
}

fn push_span(out: &mut SemanticHighlights, start: usize, end: usize, name: &'static str) {
    if start >= end {
        return;
    }
    if let Some((last_r, _)) = out.last()
        && start < last_r.end
    {
        return;
    }
    out.push((start..end, name));
}

/// 在 `**...**` 内部允许嵌套行内代码（例如 `**Microsoft Word (\`.docx\`)**`），保持严格有序不重叠。
fn emit_styled_with_inline_code(
    out: &mut SemanticHighlights,
    offset: usize,
    line: &str,
    range: Range<usize>,
    base_name: &'static str,
) {
    let bytes = line.as_bytes();
    let mut i = range.start;
    let mut seg_start = range.start;
    while i < range.end {
        if bytes[i] == b'`' {
            let ticks = bytes[i..range.end].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + ticks;
            let mut closed = None;
            while j + ticks <= range.end {
                if bytes[j..j + ticks].iter().all(|&b| b == b'`')
                    && (j + ticks == range.end || bytes[j + ticks] != b'`')
                {
                    closed = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(close_start) = closed {
                push_span(out, offset + seg_start, offset + i, base_name);
                push_span(out, offset + i, offset + i + ticks, "md.code.delim");
                push_span(out, offset + i + ticks, offset + close_start, "md.code.inline");
                push_span(
                    out,
                    offset + close_start,
                    offset + close_start + ticks,
                    "md.code.delim",
                );
                i = close_start + ticks;
                seg_start = i;
                continue;
            }
            i += ticks;
            continue;
        }
        i += next_char_step(line, i);
    }
    push_span(out, offset + seg_start, offset + range.end, base_name);
}

fn scan_inline_markdown(
    out: &mut SemanticHighlights,
    offset: usize,
    line: &str,
    scan_from: usize,
    in_quote: bool,
) {
    if line.len() > MAX_HIGHLIGHT_LINE_BYTES || scan_from >= line.len() {
        return;
    }
    let bytes = line.as_bytes();
    let has_table_pipes = bytes[scan_from..].iter().filter(|&&b| b == b'|').count() >= 2;
    let mut i = scan_from;
    let mut plain_start = scan_from;

    let flush_quote_gap = |out: &mut SemanticHighlights, from: usize, to: usize| {
        if in_quote && from < to {
            push_span(out, offset + from, offset + to, "md.quote");
        }
    };

    while i < bytes.len() {
        match bytes[i] {
            // 反斜杠转义（\* \` \[ 等）：直接跳过，避免误判语法定界符
            b'\\' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() => {
                i += 2;
            }
            // 行内代码 `` `code` ``（最高优先级，内部 HTML 标签与星号不二次拆解）
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                let mut j = i + ticks;
                let mut closed = None;
                while j + ticks <= bytes.len() {
                    if bytes[j..j + ticks].iter().all(|&b| b == b'`')
                        && (j + ticks == bytes.len() || bytes[j + ticks] != b'`')
                    {
                        closed = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(close_start) = closed {
                    flush_quote_gap(out, plain_start, i);
                    push_span(out, offset + i, offset + i + ticks, "md.code.delim");
                    push_span(out, offset + i + ticks, offset + close_start, "md.code.inline");
                    push_span(
                        out,
                        offset + close_start,
                        offset + close_start + ticks,
                        "md.code.delim",
                    );
                    i = close_start + ticks;
                    plain_start = i;
                } else {
                    i += ticks;
                }
            }
            // 行内数学公式 `$...$`
            b'$' if i + 1 < bytes.len()
                && bytes[i + 1] != b'$'
                && !bytes[i + 1].is_ascii_whitespace() =>
            {
                if let Some(rel) = line[i + 1..].find('$') {
                    let close = i + 1 + rel;
                    if close > i + 1
                        && !bytes[close - 1].is_ascii_whitespace()
                        && bytes.get(close + 1) != Some(&b'$')
                    {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + close + 1, "md.math");
                        i = close + 1;
                        plain_start = i;
                        continue;
                    }
                }
                i += 1;
            }
            // 粗斜体 `***...***`
            b'*' if i + 2 < bytes.len() && bytes[i + 1] == b'*' && bytes[i + 2] == b'*' => {
                if let Some(rel) = line[i + 3..].find("***") {
                    let close = i + 3 + rel;
                    if close > i + 3 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 3, "md.syntax");
                        push_span(out, offset + i + 3, offset + close, "md.strong_italic");
                        push_span(out, offset + close, offset + close + 3, "md.syntax");
                        i = close + 3;
                        plain_start = i;
                        continue;
                    }
                }
                i += 3;
            }
            // 粗体 `**...**`（支持内部嵌套行内代码）
            b'*' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                if let Some(rel) = line[i + 2..].find("**") {
                    let close = i + 2 + rel;
                    if close > i + 2 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 2, "md.syntax");
                        emit_styled_with_inline_code(out, offset, line, i + 2..close, "md.strong");
                        push_span(out, offset + close, offset + close + 2, "md.syntax");
                        i = close + 2;
                        plain_start = i;
                        continue;
                    }
                }
                i += 2;
            }
            // 删除线 `~~...~~`
            b'~' if i + 1 < bytes.len() && bytes[i + 1] == b'~' => {
                if let Some(rel) = line[i + 2..].find("~~") {
                    let close = i + 2 + rel;
                    if close > i + 2 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 2, "md.syntax");
                        push_span(out, offset + i + 2, offset + close, "md.strike");
                        push_span(out, offset + close, offset + close + 2, "md.syntax");
                        i = close + 2;
                        plain_start = i;
                        continue;
                    }
                }
                i += 2;
            }
            // 高亮标记 `==...==`
            b'=' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                if let Some(rel) = line[i + 2..].find("==") {
                    let close = i + 2 + rel;
                    if close > i + 2 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 2, "md.syntax");
                        push_span(out, offset + i + 2, offset + close, "md.highlight");
                        push_span(out, offset + close, offset + close + 2, "md.syntax");
                        i = close + 2;
                        plain_start = i;
                        continue;
                    }
                }
                i += 2;
            }
            // 斜体 `*...*`（排除空格开头/结尾及连续星号）
            b'*' if i + 1 < bytes.len()
                && bytes[i + 1] != b'*'
                && !bytes[i + 1].is_ascii_whitespace() =>
            {
                let mut j = i + 1;
                let mut closed = None;
                while j < bytes.len() {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'*' {
                        if bytes.get(j + 1) == Some(&b'*') {
                            j += 2;
                            continue;
                        }
                        if j > i + 1 && !bytes[j - 1].is_ascii_whitespace() {
                            closed = Some(j);
                        }
                        break;
                    }
                    j += next_char_step(line, j);
                }
                if let Some(close) = closed {
                    flush_quote_gap(out, plain_start, i);
                    push_span(out, offset + i, offset + i + 1, "md.syntax");
                    push_span(out, offset + i + 1, offset + close, "md.italic");
                    push_span(out, offset + close, offset + close + 1, "md.syntax");
                    i = close + 1;
                    plain_start = i;
                } else {
                    i += 1;
                }
            }
            // 脚注引用 `[^id]` 或图片/链接 `![alt](url)` / `[text](url)`
            b'!' | b'[' => {
                let is_img = bytes[i] == b'!';
                let open_bracket = if is_img { i + 1 } else { i };
                if open_bracket >= bytes.len() || bytes[open_bracket] != b'[' {
                    i += 1;
                    continue;
                }
                // 脚注引用 `[^id]`
                if !is_img && bytes.get(open_bracket + 1) == Some(&b'^')
                    && let Some(rel) = line[open_bracket + 2..].find(']')
                {
                    let close = open_bracket + 2 + rel;
                    if close > open_bracket + 2 && close - open_bracket <= 48 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + close + 1, "md.footnote");
                        i = close + 1;
                        plain_start = i;
                        continue;
                    }
                }
                // 双链 `[[文件名#标题|显示文本]]`
                if !is_img && bytes.get(open_bracket + 1) == Some(&b'[')
                    && let Some(rel) = line[open_bracket + 2..].find("]]")
                {
                    let inner = open_bracket + 2..open_bracket + 2 + rel;
                    if rel > 0 && !line[inner.clone()].contains(['[', ']']) {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + inner.start, "md.syntax");
                        push_span(out, offset + inner.start, offset + inner.end, "md.link.text");
                        push_span(out, offset + inner.end, offset + inner.end + 2, "md.syntax");
                        i = inner.end + 2;
                        plain_start = i;
                        continue;
                    }
                }
                // 链接或图片 `[text](url)`
                if let Some(rel_rb) = line[open_bracket + 1..].find("](") {
                    let rb = open_bracket + 1 + rel_rb;
                    // 跳过中间嵌套 `[` 以免跨段误配
                    if !line[open_bracket + 1..rb].contains('[') {
                        let url_start = rb + 2;
                        if let Some(rel_rp) = line[url_start..].find(')') {
                            let url_end = url_start + rel_rp;
                            flush_quote_gap(out, plain_start, i);
                            push_span(out, offset + i, offset + open_bracket + 1, "md.syntax");
                            push_span(out, offset + open_bracket + 1, offset + rb, "md.link.text");
                            push_span(out, offset + rb, offset + url_start, "md.syntax");
                            push_span(out, offset + url_start, offset + url_end, "md.link.uri");
                            push_span(out, offset + url_end, offset + url_end + 1, "md.syntax");
                            i = url_end + 1;
                            plain_start = i;
                            continue;
                        }
                    }
                }
                i += 1;
            }
            // HTML 注释 `<!-- ... -->`、自动链接 `<https://...>` 与 HTML 标签 `<tag ...>`
            b'<' if i + 1 < bytes.len() => {
                if line[i..].starts_with("<!--")
                    && let Some(rel) = line[i + 4..].find("-->")
                {
                    let end = i + 4 + rel + 3;
                    flush_quote_gap(out, plain_start, i);
                    push_span(out, offset + i, offset + end, "comment");
                    i = end;
                    plain_start = i;
                    continue;
                }
                if (line[i + 1..].starts_with("http://") || line[i + 1..].starts_with("https://"))
                    && let Some(rel) = line[i + 1..].find('>')
                {
                    let close = i + 1 + rel;
                    if !line[i + 1..close].contains(char::is_whitespace) {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 1, "md.syntax");
                        push_span(out, offset + i + 1, offset + close, "md.link.uri");
                        push_span(out, offset + close, offset + close + 1, "md.syntax");
                        i = close + 1;
                        plain_start = i;
                        continue;
                    }
                }
                if (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'/')
                    && let Some(rel) = line[i + 1..].find('>')
                {
                    let end = i + 1 + rel + 1;
                    if end - i <= 200 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + end, "md.html.tag");
                        i = end;
                        plain_start = i;
                        continue;
                    }
                }
                i += 1;
            }
            b'|' if has_table_pipes => {
                flush_quote_gap(out, plain_start, i);
                push_span(out, offset + i, offset + i + 1, "md.syntax");
                i += 1;
                plain_start = i;
            }
            _ => {
                i += next_char_step(line, i);
            }
        }
    }

    flush_quote_gap(out, plain_start, bytes.len());
}

/// 零正则单遍 Markdown 源码语义高亮（< 0.2ms / 50KB，不加载 `SyntaxSet`）：
/// - 完整区分 H1–H6 标题级别与 `#` 弱化前缀，并同步产出每行 1 字节的整行装饰类型；
/// - 高对比粗体/斜体/删除线/高亮、胶囊底色行内代码、链接/图片、引用、任务列表、公式、脚注、HTML 标签与 YAML Front Matter；
/// - 收集非纯文本围栏代码块区间，供后台按需调用 `syntect`（200+ 语言）精准拼入代码块内部高亮。
pub(in crate::markdown::highlight) fn parse_markdown_source(text: &str) -> ParsedMarkdownSource {
    let mut out = SemanticHighlights::with_capacity((text.len() / 20).min(4096));
    let mut line_kinds = Vec::with_capacity((text.len() / 40).min(2048));
    let mut fenced_blocks: Vec<(String, Range<usize>)> = Vec::new();
    let mut offset = 0usize;
    let mut line_idx = 0usize;
    let mut in_front_matter = false;
    let mut in_math_block = false;
    let mut fence_state: Option<(u8, usize, String, usize)> = None;

    for raw_line in LinesWithEndings::from(text) {
        let line_len = raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let bytes = line.as_bytes();
        let indent = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
        let trimmed = &bytes[indent..];
        let mut kind = LINE_KIND_NORMAL;

        // YAML Front Matter（仅文档第 0 行 `---` 开启）
        if line_idx == 0 && trimmed == b"---" {
            in_front_matter = true;
            push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }
        if in_front_matter {
            if trimmed == b"---" || trimmed == b"..." {
                in_front_matter = false;
                push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
            } else if let Some(colon) = line.find(':') {
                push_span(&mut out, offset + indent, offset + colon, "property");
                push_span(&mut out, offset + colon, offset + colon + 1, "md.syntax");
                if colon + 1 < line.len() {
                    push_span(&mut out, offset + colon + 1, offset + line.len(), "string");
                }
            } else if !line.is_empty() {
                push_span(&mut out, offset + indent, offset + line.len(), "string");
            }
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 围栏代码块内部与闭合
        if let Some((fch, flen, lang, body_start)) = fence_state.as_ref() {
            let run = trimmed.iter().take_while(|&&b| b == *fch).count();
            if run >= *flen && trimmed[run..].iter().all(|b| b.is_ascii_whitespace()) {
                if !line.is_empty() {
                    push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
                }
                let lang = lang.clone();
                let body_start = *body_start;
                if !is_plain_lang(&lang) && body_start < offset {
                    fenced_blocks.push((lang, body_start..offset));
                }
                fence_state = None;
            } else if !line.is_empty() {
                push_span(&mut out, offset, offset + line.len(), "md.code.block");
            }
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 块级公式 `$$`
        if trimmed == b"$$" {
            in_math_block = !in_math_block;
            push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }
        if in_math_block {
            if !line.is_empty() {
                push_span(&mut out, offset + indent, offset + line.len(), "md.math");
            }
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 围栏代码块起始行（``` / ~~~）
        if trimmed.len() >= 3 && (trimmed[0] == b'`' || trimmed[0] == b'~') {
            let fch = trimmed[0];
            let run = trimmed.iter().take_while(|&&b| b == fch).count();
            if run >= 3 && (fch == b'~' || !trimmed[run..].contains(&b'`')) {
                let fence_end = offset + indent + run;
                push_span(&mut out, offset + indent, fence_end, "md.fence");
                let lang_raw = line[indent + run..].trim();
                let lang_token = lang_raw
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches('{')
                    .trim_matches('}');
                if fence_end < offset + line.len() {
                    push_span(&mut out, fence_end, offset + line.len(), "md.fence.lang");
                }
                fence_state = Some((fch, run, lang_token.to_string(), offset + line_len));
                line_kinds.push(LINE_KIND_CODE);
                offset += line_len;
                line_idx += 1;
                continue;
            }
        }

        // ATX 标题行（`# ` .. `###### `）：按 6 级分别着重渲染，弱化 `#` 标记，H1/H2 附加整行淡色带
        if trimmed.first() == Some(&b'#') {
            let hashes = trimmed.iter().take_while(|&&b| b == b'#').count();
            if (1..=6).contains(&hashes)
                && (hashes == trimmed.len() || trimmed[hashes] == b' ' || trimmed[hashes] == b'\t')
            {
                let (marker_name, title_name, h_kind) = match hashes {
                    1 => ("md.h1.marker", "md.h1", LINE_KIND_H1),
                    2 => ("md.h2.marker", "md.h2", LINE_KIND_H2),
                    3 => ("md.h3.marker", "md.h3", LINE_KIND_NORMAL),
                    4 => ("md.h4.marker", "md.h4", LINE_KIND_NORMAL),
                    5 => ("md.h5.marker", "md.h5", LINE_KIND_NORMAL),
                    _ => ("md.h6.marker", "md.h6", LINE_KIND_NORMAL),
                };
                let marker_end = offset + indent + hashes;
                push_span(&mut out, offset + indent, marker_end, marker_name);
                if marker_end < offset + line.len() {
                    push_span(&mut out, marker_end, offset + line.len(), title_name);
                }
                line_kinds.push(h_kind);
                offset += line_len;
                line_idx += 1;
                continue;
            }
        }

        // 分割线（`---` / `***` / `___`）
        if trimmed.len() >= 3
            && matches!(trimmed[0], b'-' | b'*' | b'_')
            && trimmed
                .iter()
                .all(|&b| b == trimmed[0] || b == b' ' || b == b'\t')
        {
            push_span(&mut out, offset + indent, offset + line.len(), "md.hr");
            line_kinds.push(LINE_KIND_NORMAL);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 表格对齐分隔行（`| --- | :---: |`）
        if trimmed.first() == Some(&b'|')
            && trimmed.contains(&b'-')
            && trimmed
                .iter()
                .all(|&b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
        {
            push_span(&mut out, offset + indent, offset + line.len(), "md.hr");
            line_kinds.push(LINE_KIND_NORMAL);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        let mut scan_from = indent;
        let mut in_quote = false;

        // 脚注定义前缀 `[^id]:`
        if trimmed.starts_with(b"[^") {
            if let Some(rel) = line[indent + 2..].find("]:") {
                let end = indent + 2 + rel + 2;
                if end - indent <= 48 {
                    push_span(&mut out, offset + indent, offset + end, "md.footnote");
                    scan_from = end;
                }
            }
        } else if trimmed.first() == Some(&b'>') {
            // 引用前缀 (`> `)
            let mut q = indent;
            while q < bytes.len() && (bytes[q] == b'>' || bytes[q] == b' ') {
                q += 1;
            }
            push_span(&mut out, offset + indent, offset + q, "md.quote.marker");
            scan_from = q;
            in_quote = true;
        } else if trimmed.len() >= 2
            && matches!(trimmed[0], b'-' | b'*' | b'+')
            && matches!(trimmed[1], b' ' | b'\t')
        {
            // 无序列表 / 任务列表标记
            push_span(&mut out, offset + indent, offset + indent + 1, "md.list");
            scan_from = indent + 1;
            if bytes.len() >= indent + 5
                && bytes[indent + 2] == b'['
                && matches!(bytes[indent + 3], b' ' | b'x' | b'X')
                && bytes[indent + 4] == b']'
            {
                let box_style = if bytes[indent + 3] == b' ' {
                    "md.list"
                } else {
                    "md.task.done"
                };
                push_span(&mut out, offset + indent + 2, offset + indent + 5, box_style);
                scan_from = indent + 5;
            }
        } else {
            // 有序列表标记 (`1. `)
            let digits = trimmed.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0
                && digits <= 9
                && trimmed.get(digits).is_some_and(|&b| b == b'.' || b == b')')
                && trimmed
                    .get(digits + 1)
                    .is_some_and(|&b| b == b' ' || b == b'\t')
            {
                let m_end = indent + digits + 1;
                push_span(&mut out, offset + indent, offset + m_end, "md.list");
                scan_from = m_end;
            }
        }

        scan_inline_markdown(&mut out, offset, line, scan_from, in_quote);
        let _ = &mut kind;
        line_kinds.push(kind);
        offset += line_len;
        line_idx += 1;
    }

    // 文件末尾未闭合的围栏代码块同样参与后台语法高亮
    if let Some((_, _, lang, body_start)) = fence_state
        && !is_plain_lang(&lang) && body_start < text.len()
    {
        fenced_blocks.push((lang, body_start..text.len()));
    }

    ParsedMarkdownSource {
        highlights: out,
        line_kinds,
        fenced_blocks,
    }
}

/// 每个围栏代码块的 `syntect` 结果，按 (语言, 块内容) 的哈希记下，区间相对块起点。
pub(in crate::markdown::highlight) type FencedBlockCache = Arc<Mutex<HashMap<(u64, u64), Arc<SemanticHighlights>>>>;

/// 仅对 Markdown 文档内部的非纯文本围栏代码块调用 `syntect` 精准上色，
/// 外部标题/粗体/行内代码/链接等始终保留专属 `md.*` 高亮不被 TextMate 降级覆盖。
///
/// 内容没变的代码块直接复用 `cache` 里上次的结果：打一个字只重新上色正在改的那一块，
/// 不再每次把全篇几百个代码块都过一遍 `syntect`（大文档里那要好几个核跑满）。
/// 全部命中缓存时连 `SyntaxSet` 都不取，引擎照常空闲释放。
pub(in crate::markdown::highlight) fn splice_fenced_code_highlights(
    base: SemanticHighlights,
    fenced_blocks: &[(String, Range<usize>)],
    text: &str,
    cache: &FencedBlockCache,
) -> SemanticHighlights {
    if fenced_blocks.is_empty() {
        return base;
    }
    let previous = cache.lock().map(|c| c.clone()).unwrap_or_default();
    let mut current = HashMap::with_capacity(fenced_blocks.len());
    let mut syntaxes: Option<Arc<SyntaxSet>> = None;
    let mut parsed_blocks: Vec<(Range<usize>, SemanticHighlights)> =
        Vec::with_capacity(fenced_blocks.len());
    for (lang, range) in fenced_blocks {
        let Some(slice) = text.get(range.clone()) else {
            continue;
        };
        let key = hash_source_key(lang, slice);
        let spans = match current.get(&key).or_else(|| previous.get(&key)) {
            Some(hit) => Arc::clone(hit),
            None => {
                if let Some(builtin) = parse_builtin(lang, slice) {
                    Arc::new(builtin)
                } else {
                    let set = syntaxes.get_or_insert_with(|| global_engine().acquire());
                    let Some(syntax) = find_syntax(set, lang) else {
                        // 认不出的语言也记一笔空结果，免得每次按键都重新取引擎再查一遍
                        current.insert(key, Arc::new(Vec::new()));
                        continue;
                    };
                    Arc::new(parse_with_syntax(set, syntax, slice))
                }
            }
        };
        current.insert(key, Arc::clone(&spans));
        if !spans.is_empty() {
            let shifted = spans
                .iter()
                .map(|(r, name)| (r.start + range.start..r.end + range.start, *name))
                .collect();
            parsed_blocks.push((range.clone(), shifted));
        }
    }
    // 只留当前文档里还在的块，缓存大小跟着文档走
    if let Ok(mut c) = cache.lock() {
        *c = current;
    }
    if parsed_blocks.is_empty() {
        return base;
    }

    let mut merged = SemanticHighlights::with_capacity(base.len() + parsed_blocks.len() * 24);
    let mut block_ix = 0usize;
    let mut block_emitted = false;
    for (range, name) in base {
        while block_ix < parsed_blocks.len() && parsed_blocks[block_ix].0.end <= range.start {
            if !block_emitted {
                merged.extend(parsed_blocks[block_ix].1.iter().cloned());
            }
            block_ix += 1;
            block_emitted = false;
        }
        if block_ix < parsed_blocks.len() {
            let block_range = &parsed_blocks[block_ix].0;
            if range.start >= block_range.start && range.end <= block_range.end {
                if !block_emitted {
                    merged.extend(parsed_blocks[block_ix].1.iter().cloned());
                    block_emitted = true;
                }
                continue;
            }
        }
        merged.push((range, name));
    }
    while block_ix < parsed_blocks.len() {
        if !block_emitted {
            merged.extend(parsed_blocks[block_ix].1.iter().cloned());
        }
        block_ix += 1;
        block_emitted = false;
    }
    merged
}
