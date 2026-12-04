//! 通用代码与专用格式（JSON/YAML/TOML/HTML/CSS/Diff/Markdown/TeX/HTTP）词法扫描器。

use std::ops::Range;

use super::{HighlightSpan, Syntax, SyntaxPalette, Tok, color_of};

fn is_ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn is_ident(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}


fn push(out: &mut Vec<HighlightSpan>, r: Range<usize>, t: Tok, pal: SyntaxPalette) {
    if r.start < r.end {
        out.push((r, color_of(t, pal), t == Tok::Comment));
    }
}

/// 从 `i` 开始的引号字符串结尾（处理反斜杠转义；非模板字符串不跨行）。
fn string_end(text: &str, i: usize, q: char) -> usize {
    let mut esc = false;
    for (k, ch) in text[i + q.len_utf8()..].char_indices() {
        let at = i + q.len_utf8() + k;
        if esc {
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == q {
            return at + ch.len_utf8();
        } else if ch == '\n' && q != '`' {
            return at;
        }
    }
    text.len()
}

fn number_end(text: &str, i: usize) -> usize {
    let b = text.as_bytes();
    let mut j = i;
    while j < b.len()
        && (b[j].is_ascii_alphanumeric()
            || b[j] == b'_'
            || (b[j] == b'.' && j + 1 < b.len() && b[j + 1].is_ascii_digit()))
    {
        j += 1;
    }
    j
}

/// 在双引号字符串内顺带切出 `$var` / `${var}` 变量高亮（其余仍按字符串着色）。
fn push_interpolated_dq_string(
    out: &mut Vec<HighlightSpan>,
    text: &str,
    start: usize,
    end: usize,
    pal: SyntaxPalette,
) {
    let mut seg = start;
    let mut j = start + 1;
    let mut esc = false;
    while j < end {
        let ch = text[j..end].chars().next().unwrap();
        if esc {
            esc = false;
            j += ch.len_utf8();
            continue;
        }
        if ch == '\\' {
            esc = true;
            j += 1;
            continue;
        }
        if ch == '$' {
            let mut k = j + 1;
            if text[k..end].starts_with('{') {
                if let Some(rel) = text[k..end].find('}') {
                    k += rel + 1;
                }
            } else {
                while let Some(c2) = text[k..end].chars().next().filter(|c| is_ident(*c)) {
                    k += c2.len_utf8();
                }
            }
            if k > j + 1 {
                push(out, seg..j, Tok::String, pal);
                push(out, j..k, Tok::Type, pal);
                seg = k;
                j = k;
                continue;
            }
        }
        j += ch.len_utf8();
    }
    push(out, seg..end, Tok::String, pal);
}

pub(super) fn code(s: &Syntax, text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut prev_word: Option<&str> = None;
    let has = |list: &[&str], w: &str| {
        if s.case_insensitive {
            list.iter().any(|k| k.eq_ignore_ascii_case(w))
        } else {
            list.contains(&w)
        }
    };
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if s.line_comments.iter().any(|lc| rest.starts_with(lc)) {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if let Some((open, close)) = s.block_comment
            && rest.starts_with(open)
        {
            let end = rest[open.len()..]
                .find(close)
                .map_or(text.len(), |k| i + open.len() + k + close.len());
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if s.py_strings && s.quotes.contains(ch) {
            let triple: String = std::iter::repeat_n(ch, 3).collect();
            if rest.starts_with(&triple) {
                let end = rest[3..]
                    .find(&triple)
                    .map_or(text.len(), |k| i + 3 + k + 3);
                push(&mut out, i..end, Tok::String, pal);
                i = end;
                prev_word = None;
                continue;
            }
        }
        if s.quotes.contains(ch) {
            // Rust 生命周期 ('a) 不是字符串
            let lifetime = ch == '\''
                && s.bang_macros
                && !rest[1..].chars().nth(1).is_some_and(|c| c == '\'')
                && !rest[1..].starts_with('\\');
            if !lifetime {
                let end = string_end(text, i, ch);
                if s.interp_dq_vars && ch == '"' {
                    push_interpolated_dq_string(&mut out, text, i, end, pal);
                } else {
                    push(&mut out, i..end, Tok::String, pal);
                }
                i = end;
                prev_word = None;
                continue;
            }
        }
        if !s.sigil_vars.is_empty() && s.sigil_vars.contains(ch) {
            let mut j = i + ch.len_utf8();
            if text[j..].starts_with('{') {
                j = text[j..].find('}').map_or(text.len(), |k| j + k + 1);
            } else {
                while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c)) {
                    j += c2.len_utf8();
                }
            }
            if j > i + 1 {
                let w = &text[i..j];
                let tok = if has(s.literals, w) {
                    Tok::Literal
                } else {
                    Tok::Type
                };
                push(&mut out, i..j, tok, pal);
                i = j;
                continue;
            }
        }
        if ch.is_ascii_digit() {
            let end = number_end(text, i);
            push(&mut out, i..end, Tok::Number, pal);
            i = end;
            prev_word = None;
            continue;
        }
        if is_ident_start(ch) {
            let mut j = i;
            while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c)) {
                j += c2.len_utf8();
            }
            let w = &text[i..j];
            let next = text[j..].chars().next();
            if s.py_strings
                && w.len() <= 2
                && w.chars().all(|c| "fFrRbBuU".contains(c))
                && let Some(q) = next.filter(|q| s.quotes.contains(*q))
            {
                let end = string_end(text, j, q);
                push(&mut out, i..end, Tok::String, pal);
                i = end;
                prev_word = None;
                continue;
            }
            let tok = if prev_word.is_some_and(|p| has(s.defs, p)) {
                Some(Tok::Title)
            } else if s.bang_macros && next == Some('!') {
                j += 1;
                Some(Tok::BuiltIn)
            } else if has(s.keywords, w) {
                Some(Tok::Keyword)
            } else if has(s.literals, w) {
                Some(Tok::Literal)
            } else if has(s.types, w) {
                Some(Tok::Type)
            } else if has(s.builtins, w) {
                Some(Tok::BuiltIn)
            } else if s.caps_types && w.chars().next().is_some_and(|c| c.is_uppercase()) {
                Some(Tok::Type)
            } else {
                None
            };
            if let Some(t) = tok {
                push(&mut out, i..j, t, pal);
            }
            prev_word = Some(w);
            i = j;
            continue;
        }
        if !ch.is_whitespace() {
            prev_word = None;
        }
        i += ch.len_utf8();
    }
    out
}

/// JSON / JSONC：区分键名（钢蓝）与字符串值（暖赭）、数字/布尔/null、注释。
pub(super) fn json(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if rest.starts_with("//") {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if let Some(body) = rest.strip_prefix("/*") {
            let end = body.find("*/").map_or(text.len(), |k| i + 2 + k + 2);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if ch == '"' {
            let end = string_end(text, i, '"');
            let after = text[end..].trim_start_matches([' ', '\t']);
            let tok = if after.starts_with(':') {
                Tok::Attr
            } else {
                Tok::String
            };
            push(&mut out, i..end, tok, pal);
            i = end;
            continue;
        }
        if ch.is_ascii_digit() || (ch == '-' && rest[1..].starts_with(|c: char| c.is_ascii_digit())) {
            let end = number_end(text, i + usize::from(ch == '-'));
            push(&mut out, i..end, Tok::Number, pal);
            i = end;
            continue;
        }
        if is_ident_start(ch) {
            let mut j = i;
            while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c)) {
                j += c2.len_utf8();
            }
            if matches!(&text[i..j], "true" | "false" | "null") {
                push(&mut out, i..j, Tok::Literal, pal);
            }
            i = j;
            continue;
        }
        i += ch.len_utf8();
    }
    out
}

/// YAML / TOML / INI：支持节标题 `[section]`、键名、引号值、数字、布尔与 `#` 注释。
pub(super) fn kv_config(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        let line_end = line_start + line.len();
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();
        let start = line_start + lead;

        if trimmed.starts_with('#') || trimmed.starts_with(';') {
            push(&mut out, start..line_end, Tok::Comment, pal);
            line_start = line_end + 1;
            continue;
        }
        if trimmed.starts_with('[') && trimmed.trim_end().ends_with(']') {
            let end = line_start + line.trim_end().len();
            push(&mut out, start..end, Tok::Title, pal);
            line_start = line_end + 1;
            continue;
        }

        // 查找键值对分隔符（`:` 或 `=`），跳过前缀 `- `
        let key_start = if let Some(after_dash) = trimmed.strip_prefix("- ") {
            start + (trimmed.len() - after_dash.len())
        } else {
            start
        };
        let mut cursor = key_start;
        let key_slice = &text[key_start..line_end];
        if !key_slice.starts_with('"') && !key_slice.starts_with('\'') {
            let sep_rel = key_slice.find(':').or_else(|| key_slice.find('='));
            if let Some(rel) = sep_rel {
                let key_part = &key_slice[..rel];
                if !key_part.is_empty()
                    && !key_part.contains('#')
                    && key_part
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ' '))
                {
                    let trimmed_len = key_part.trim_end().len();
                    push(&mut out, key_start..key_start + trimmed_len, Tok::Attr, pal);
                    cursor = key_start + rel + 1;
                }
            }
        }

        // 扫描值部分：注释、引号、数字、布尔/null
        let mut i = cursor;
        while i < line_end {
            let rest = &text[i..line_end];
            let ch = rest.chars().next().unwrap();
            if ch == '#' && (i == cursor || text[..i].ends_with([' ', '\t'])) {
                push(&mut out, i..line_end, Tok::Comment, pal);
                break;
            }
            if ch == '"' || ch == '\'' {
                let end = string_end(&text[..line_end], i, ch);
                push(&mut out, i..end, Tok::String, pal);
                i = end;
                continue;
            }
            if ch.is_ascii_digit()
                && (i == cursor || text[..i].ends_with(|c: char| !c.is_alphanumeric() && c != '_'))
            {
                let end = number_end(&text[..line_end], i);
                push(&mut out, i..end, Tok::Number, pal);
                i = end;
                continue;
            }
            if is_ident_start(ch) {
                let mut j = i;
                while let Some(c2) = text[j..line_end]
                    .chars()
                    .next()
                    .filter(|c| is_ident(*c) || *c == '-')
                {
                    j += c2.len_utf8();
                }
                if matches!(
                    &text[i..j],
                    "true" | "false" | "null" | "yes" | "no" | "on" | "off"
                ) {
                    push(&mut out, i..j, Tok::Literal, pal);
                }
                i = j;
                continue;
            }
            i += ch.len_utf8();
        }
        line_start = line_end + 1;
    }
    out
}

pub(super) fn markup(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(text.len(), |k| i + k + 3);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if rest.starts_with('<') {
            let mut j = i + 1;
            if text[j..].starts_with('/') || text[j..].starts_with('!') || text[j..].starts_with('?') {
                j += 1;
            }
            let name_start = j;
            while let Some(c2) = text[j..]
                .chars()
                .next()
                .filter(|c| is_ident(*c) || *c == '-' || *c == ':' || *c == '.')
            {
                j += c2.len_utf8();
            }
            push(&mut out, name_start..j, Tok::Tag, pal);
            while j < text.len() && !text[j..].starts_with('>') {
                let c2 = text[j..].chars().next().unwrap();
                if c2 == '"' || c2 == '\'' {
                    let end = string_end(text, j, c2);
                    push(&mut out, j..end, Tok::String, pal);
                    j = end;
                } else if is_ident_start(c2) {
                    let a = j;
                    while let Some(c3) = text[j..]
                        .chars()
                        .next()
                        .filter(|c| is_ident(*c) || *c == '-' || *c == ':')
                    {
                        j += c3.len_utf8();
                    }
                    push(&mut out, a..j, Tok::Attr, pal);
                } else {
                    j += c2.len_utf8();
                }
            }
            i = j;
            continue;
        }
        i += rest.chars().next().unwrap().len_utf8();
    }
    out
}

pub(super) fn css(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut depth: i32 = 0;
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if let Some(body) = rest.strip_prefix("/*") {
            let end = body.find("*/").map_or(text.len(), |k| i + 2 + k + 2);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if rest.starts_with("//") {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        match ch {
            '{' => depth += 1,
            '}' => depth = (depth - 1).max(0),
            '"' | '\'' => {
                let end = string_end(text, i, ch);
                push(&mut out, i..end, Tok::String, pal);
                i = end;
                continue;
            }
            _ => {}
        }
        if ch.is_ascii_digit() || (ch == '#' && depth > 0) {
            let mut j = i + 1;
            while j < text.len()
                && (text.as_bytes()[j].is_ascii_alphanumeric()
                    || text.as_bytes()[j] == b'.'
                    || text.as_bytes()[j] == b'%')
            {
                j += 1;
            }
            push(&mut out, i..j, Tok::Number, pal);
            i = j;
            continue;
        }
        if is_ident_start(ch) || matches!(ch, '-' | '.' | '#' | '@' | '$') {
            let mut j = i + ch.len_utf8();
            while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c) || *c == '-') {
                j += c2.len_utf8();
            }
            let after = text[j..].trim_start_matches([' ', '\t']).chars().next();
            let tok = if ch == '@' {
                Tok::Keyword
            } else if ch == '$' {
                Tok::Type
            } else if depth > 0 && matches!(after, Some(':' | '(')) {
                Tok::BuiltIn
            } else if depth == 0 {
                match ch {
                    '.' => Tok::Type,
                    '#' => Tok::Title,
                    _ => Tok::Tag,
                }
            } else {
                i = j;
                continue;
            };
            push(&mut out, i..j, tok, pal);
            i = j;
            continue;
        }
        i += ch.len_utf8();
    }
    out
}

pub(super) fn diff(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let r = at..at + line.len();
        if line.starts_with('+') {
            push(&mut out, r, Tok::BuiltIn, pal);
        } else if line.starts_with('-') {
            push(&mut out, r, Tok::Tag, pal);
        } else if line.starts_with("@@") {
            push(&mut out, r, Tok::Type, pal);
        }
        at += line.len() + 1;
    }
    out
}

pub(super) fn markdown(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let r = at..at + line.len();
        let t = line.trim_start();
        if t.starts_with('#') {
            push(&mut out, r, Tok::Tag, pal);
        } else if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("> ") {
            let lead = line.len() - t.len();
            push(&mut out, at + lead..at + lead + 1, Tok::Title, pal);
        }
        at += line.len() + 1;
    }
    out
}

pub(super) fn tex(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if ch == '%' {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, i..end, Tok::Comment, pal);
            i = end;
            continue;
        }
        if ch == '\\' {
            let mut j = i + 1;
            while let Some(c2) = text[j..].chars().next().filter(|c| c.is_alphabetic()) {
                j += c2.len_utf8();
            }
            if j == i + 1 && j < text.len() {
                j += text[j..].chars().next().unwrap().len_utf8();
            }
            push(&mut out, i..j, Tok::Keyword, pal);
            i = j;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = number_end(text, i);
            push(&mut out, i..end, Tok::Number, pal);
            i = end;
            continue;
        }
        i += ch.len_utf8();
    }
    out
}

pub(super) fn http(text: &str, pal: SyntaxPalette) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let mut at = 0;
    for (line_no, line) in text.split('\n').enumerate() {
        let end = at + line.len();
        if line_no == 0 {
            if let Some(sp) = line.find(' ') {
                push(&mut out, at..at + sp, Tok::Keyword, pal);
                let rest = &line[sp + 1..];
                if let Some(sp2) = rest.find(' ') {
                    push(&mut out, at + sp + 1..at + sp + 1 + sp2, Tok::String, pal);
                }
            }
        } else if let Some(colon) = line.find(':') {
            let name = &line[..colon];
            if !name.is_empty() && !name.contains(' ') {
                push(&mut out, at..at + colon, Tok::Attr, pal);
            }
        }
        at = end + 1;
    }
    out
}

