//! 查找用的匹配器：文档内查找、代码块内查找和跨工作区搜索共用，同一个查询在哪里都命中同样的内容。
//!
//! 源码模式的命中由编辑器组件自己算（它要画高亮），规则必须和这里一致，
//! `matches_the_source_editor` 测试拿两边逐项比对。
//!
//! 规则：在整段文本里找，`^` `$` 按行，`.` 不跨行，写了 `\n`、`\s` 的能跨行；空匹配（`^`、`a*` 的空位）不算命中。

use std::borrow::Cow;
use std::ops::Range;

use regex::{Regex, RegexBuilder};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    /// 只匹配整个单词：命中前后紧挨着的字符都不是字母、数字或下划线
    pub whole_word: bool,
    /// 按正则表达式匹配
    pub regex: bool,
}

impl SearchOptions {
    /// 把选中的文字填进查找框时该写成什么：正则模式下要转义，否则选中 `a(b` 会变成写错的表达式
    pub fn query_for(&self, text: &str) -> String {
        if self.regex { regex::escape(text) } else { text.to_string() }
    }
}

/// 编译好的查询
#[derive(Clone, Debug)]
pub struct Matcher {
    re: Regex,
    /// 普通模式的全词匹配在找到后再检查前后字符；正则模式已经写进表达式
    check_words: bool,
    regex: bool,
}

/// 替换内容的一段：现成的文字，或命中里的一段原文（捕获组，按所在文本的字节范围）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Group(Range<usize>),
}

/// 解析好的替换内容。正则模式下认 `$1`、`${name}`、`$$` 和 `\n`、`\t`、`\\`，普通模式原样
#[derive(Clone, Debug)]
pub struct Replacement {
    parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Text(String),
    Group(usize),
}

impl Matcher {
    /// 查询为空返回 `Ok(None)`；正则写错返回错误说明。
    pub fn new(query: &str, opts: &SearchOptions) -> Result<Option<Self>, String> {
        if query.is_empty() {
            return Ok(None);
        }
        let compile = |pattern: &str| {
            RegexBuilder::new(pattern)
                .case_insensitive(!opts.case_sensitive)
                .multi_line(true)
                .crlf(true)
                .build()
                .map_err(|e| e.to_string())
        };
        let re = if !opts.regex {
            // 纯 ASCII 的查询只折叠 ASCII 大小写：否则 `k` 会命中开尔文符号 `K`
            let ascii = query.is_ascii();
            RegexBuilder::new(&regex::escape(query))
                .case_insensitive(!opts.case_sensitive)
                .unicode(!ascii)
                .build()
                .map_err(|e| e.to_string())?
        } else {
            // 先单独编译一遍：`a)(b` 本身不成立，套上下面的括号反而成立了
            let re = compile(query)?;
            if opts.whole_word {
                // 前后边界写进表达式，`cat|catalog` 才能找到整词 catalog。
                // `(?x)` 的表达式可能以注释结尾，补一个换行免得把右括号也注释掉
                compile(&format!(r"\b{{start-half}}(?:{query})\b{{end-half}}"))
                    .or_else(|_| compile(&format!("\\b{{start-half}}(?:{query}\n)\\b{{end-half}}")))?
            } else {
                re
            }
        };
        Ok(Some(Self {
            re,
            check_words: opts.whole_word && !opts.regex,
            regex: opts.regex,
        }))
    }

    /// 按顺序给出 `text` 里所有命中的字节范围，互不重叠、都不为空
    pub fn find_iter<'t>(&'t self, text: &'t str) -> impl Iterator<Item = Range<usize>> + 't {
        let mut at = 0;
        std::iter::from_fn(move || {
            while at <= text.len() {
                let r = self.re.find_at(text, at)?.range();
                if r.is_empty() {
                    at = next_char_boundary(text, r.end);
                } else if self.check_words && !has_word_boundaries(text, &r) {
                    // 这一处不是整词：从它的下一个字符接着找，免得吞掉后面紧挨着的整词命中
                    at = next_char_boundary(text, r.start);
                } else {
                    at = r.end;
                    return Some(r);
                }
            }
            None
        })
    }

    pub fn find(&self, text: &str) -> Vec<Range<usize>> {
        self.find_iter(text).collect()
    }

    /// 解析替换框里的内容
    pub fn replacement(&self, input: &str) -> Replacement {
        let mut parts = Vec::new();
        let mut text = String::new();
        if !self.regex {
            return Replacement { parts: vec![Part::Text(input.to_string())] };
        }
        let mut rest = input;
        while let Some(c) = rest.chars().next() {
            let (group, len) = match c {
                '$' => match self.group_ref(&rest[1..]) {
                    Some((group, len)) => (Some(group), 1 + len),
                    None => {
                        text.push('$');
                        (None, if rest.starts_with("$$") { 2 } else { 1 })
                    }
                },
                '\\' => {
                    let escaped = match rest.as_bytes().get(1) {
                        Some(b'n') => Some('\n'),
                        Some(b't') => Some('\t'),
                        Some(b'\\') => Some('\\'),
                        _ => None,
                    };
                    text.push(escaped.unwrap_or('\\'));
                    (None, if escaped.is_some() { 2 } else { 1 })
                }
                c => {
                    text.push(c);
                    (None, c.len_utf8())
                }
            };
            if let Some(group) = group {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.push(Part::Group(group));
            }
            rest = &rest[len..];
        }
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Replacement { parts }
    }

    /// `$` 后面的捕获组：(组号, 占几个字节)。`$1_x` 取第 1 组、`$12` 在只有一组时是第 1 组加 `2`；
    /// 表达式里没有这个组时返回 `None`，原样留着，不悄悄变成空
    fn group_ref(&self, after: &str) -> Option<(usize, usize)> {
        let lookup = |name: &str| match name.parse::<usize>() {
            Ok(ix) => (ix < self.re.captures_len()).then_some(ix),
            Err(_) => self.re.capture_names().position(|n| n == Some(name)),
        };
        if let Some(body) = after.strip_prefix('{') {
            let name = &body[..body.find('}')?];
            return Some((lookup(name)?, name.len() + 2));
        }
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let longest = if digits > 0 {
            digits
        } else {
            after.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count()
        };
        (1..=longest).rev().find_map(|len| Some((lookup(&after[..len])?, len)))
    }

    /// `text` 里 `range` 这处命中要换成的内容，捕获组给的是它在 `text` 里的范围。
    /// 捕获组要在整段文本里重新匹配一次：`^`、`\b` 取决于命中前后的字符
    pub fn pieces(&self, text: &str, range: &Range<usize>, replacement: &Replacement) -> Vec<Piece> {
        let has_groups = replacement.parts.iter().any(|p| matches!(p, Part::Group(_)));
        let caps = if has_groups { self.re.captures_at(text, range.start) } else { None };
        replacement
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(t) => Some(Piece::Text(t.clone())),
                // 没参与匹配的组（`(a)|(b)` 的另一边）是空的
                Part::Group(ix) => Some(Piece::Group(caps.as_ref()?.get(*ix)?.range())),
            })
            .collect()
    }

    /// 同 [`Self::pieces`]，直接拼成文字
    pub fn expand(&self, text: &str, range: &Range<usize>, replacement: &Replacement) -> String {
        self.pieces(text, range, replacement)
            .iter()
            .map(|p| match p {
                Piece::Text(t) => t.as_str(),
                Piece::Group(r) => &text[r.clone()],
            })
            .collect()
    }

    /// `text` 里所有命中和各自换成的内容，按顺序排好。命中只算一遍，换进去的文字不会再被匹配
    pub fn edits(&self, text: &str, replacement: &str) -> Vec<(Range<usize>, String)> {
        let replacement = self.replacement(replacement);
        self.find_iter(text).map(|r| {
            let new = self.expand(text, &r, &replacement);
            (r, new)
        }).collect()
    }
}

/// 把按顺序排好的改动写进 `text`
pub fn apply_edits(text: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (range, new) in edits {
        out.push_str(&text[last..range.start]);
        out.push_str(new);
        last = range.end;
    }
    out.push_str(&text[last..]);
    out
}

/// 把 CRLF 换行统一成 `\n`，和编辑器里的正文一致；没有 CRLF 时不复制
pub(super) fn to_lf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") { Cow::Owned(text.replace("\r\n", "\n")) } else { Cow::Borrowed(text) }
}

fn next_char_boundary(s: &str, i: usize) -> usize {
    let mut j = i + 1;
    while j < s.len() && !s.is_char_boundary(j) {
        j += 1;
    }
    j
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn has_word_boundaries(text: &str, r: &Range<usize>) -> bool {
    let before = text[..r.start].chars().next_back();
    let after = text[r.end..].chars().next();
    !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
}
