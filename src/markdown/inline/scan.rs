//! 行内源码对齐（`align`）与自定义行内扩展语法扫描（高亮、上标、表情短码）。

use std::ops::Range;

use crate::markdown::inline::Kind;

/// 文本节点里源码和显示的对应片段
#[derive(Clone, Debug)]
pub(super) struct Piece {
    pub(super) src: Range<usize>,
    pub(super) disp: String,
    pub(super) exact: bool,
}

/// 把文本节点的源码和 markdown-rs 给出的值逐字对齐：转义和实体折成一个单元，
/// 续行开头被去掉的空白隐藏，代码里的换行显示成空格。
/// `allow_escapes` 仅对普通文本为 `true`；行内代码里的反斜杠与 `&...;` 是字面量，不做转义折叠。
/// `&…;` 里的名字写的是不是 `&` 自己（`&amp;`、`&#38;`、`&#x26;`）
fn is_ampersand(name: &str) -> bool {
    let code = name.strip_prefix('#').and_then(|n| match n.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => n.parse().ok(),
    });
    matches!(name, "amp" | "AMP") || code == Some(u32::from('&'))
}

pub(super) fn align(src: &str, base: usize, value: &str, allow_escapes: bool) -> Vec<Piece> {
    let mut out = Vec::new();
    let (mut i, mut k) = (0usize, 0usize);
    let bytes = src.as_bytes();
    while i < src.len() {
        let sc = src[i..].chars().next().unwrap();
        let vc = value[k..].chars().next();
        if allow_escapes && sc == '\\' && i + 1 < src.len() {
            let nc = bytes[i + 1] as char;
            if nc.is_ascii_punctuation() && vc == Some(nc) {
                out.push(Piece {
                    src: base + i..base + i + 2,
                    disp: nc.to_string(),
                    exact: false,
                });
                i += 2;
                k += 1;
                continue;
            }
        }
        if allow_escapes && sc == '&'
            && let Some(semi) = src[i..].find(';').filter(|&s| (2..=32).contains(&s))
        {
            let name = &src[i + 1..i + semi];
            let looks = name.starts_with('#') || name.chars().all(|c| c.is_ascii_alphanumeric());
            // 解码后还是 `&` 的也是一个整体，否则光标会落进 `&amp;` 中间；别的 `&` 就是它自己
            if looks
                && let Some(vc) = vc
                && (vc != '&' || is_ampersand(name))
            {
                out.push(Piece {
                    src: base + i..base + i + semi + 1,
                    disp: vc.to_string(),
                    exact: false,
                });
                i += semi + 1;
                k += vc.len_utf8();
                continue;
            }
        }
        if Some(sc) == vc {
            out.push(Piece {
                src: base + i..base + i + sc.len_utf8(),
                disp: sc.to_string(),
                exact: true,
            });
            i += sc.len_utf8();
            k += sc.len_utf8();
            continue;
        }
        if sc == '\n' && vc == Some(' ') {
            out.push(Piece {
                src: base + i..base + i + 1,
                disp: " ".into(),
                exact: true,
            });
            i += 1;
            k += 1;
            continue;
        }
        if sc == ' ' || sc == '\t' || sc == '\n' {
            out.push(Piece {
                src: base + i..base + i + 1,
                disp: String::new(),
                exact: false,
            });
            i += 1;
            continue;
        }
        // 对不上：剩下的整体当一个单元
        out.push(Piece {
            src: base + i..base + src.len(),
            disp: value[k..].to_string(),
            exact: false,
        });
        return out;
    }
    if k < value.len()
        && let Some(last) = out.last_mut()
    {
        last.disp.push_str(&value[k..]);
        last.exact = false;
    }
    out
}

/// 文本里 markdown-rs 未内置的行内扩展（双链见 [`crate::markdown::wikilink`]）：`==高亮==`、`^上标^`、`:表情:`
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
    pub(crate) kind: Kind,
    /// 显示偏移（相对文本节点）
    pub(crate) open: Range<usize>,
    pub(crate) close: Range<usize>,
    pub(crate) emoji: Option<&'static str>,
    /// 双链的地址
    pub(crate) url: Option<String>,
}

pub(crate) fn find_patterns(disp: &str) -> Vec<Pattern> {
    let mut out = Vec::new();
    let b = disp.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' && b.get(i + 1) == Some(&b'=') && b.get(i + 2).is_some_and(|c| !c.is_ascii_whitespace() && *c != b'=')
            && let Some(rel) = disp[i + 2..].find("==")
        {
            let end = i + 2 + rel;
            let inner = &disp[i + 2..end];
            if !inner.contains('\n') && !inner.ends_with(char::is_whitespace) {
                out.push(Pattern {
                    kind: Kind::Highlight,
                    open: i..i + 2,
                    close: end..end + 2,
                    emoji: None,
                    url: None,
                });
                i = end + 2;
                continue;
            }
        }
        if b[i] == b'^'
            && let Some(rel) = disp[i + 1..].find('^')
        {
            let end = i + 1 + rel;
            let inner = &disp[i + 1..end];
            if !inner.is_empty() && !inner.contains(char::is_whitespace) {
                out.push(Pattern {
                    kind: Kind::Sup,
                    open: i..i + 1,
                    close: end..end + 1,
                    emoji: None,
                    url: None,
                });
                i = end + 1;
                continue;
            }
        }
        if b[i] == b':'
            && let Some(rel) = disp[i + 1..].find(':')
        {
            let end = i + 1 + rel;
            let name = &disp[i + 1..end];
            if (1..=40).contains(&name.len())
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_+-".contains(&c))
                && let Some(emoji) = crate::markdown::emoji::lookup(name)
            {
                out.push(Pattern {
                    kind: Kind::Emoji,
                    open: i..i + 1,
                    close: end..end + 1,
                    emoji: Some(emoji),
                    url: None,
                });
                i = end + 1;
                continue;
            }
        }
        i += disp[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

