//! `[[双链]]` 语法：`[[文件名]]`、`[[文件名#标题]]`、`[[文件名|显示文本]]`、`[[#本文标题]]`。
//!
//! wikilink 不是 CommonMark 标准，markdown-rs 不认识它。这里先按文字找出候选，再对照 markdown-rs 的语法树：
//! 落在代码、公式、HTML、普通链接里的不算。编辑器、反向链接扫描、改名更新链接和导出都用这一套判定。

use std::ops::Range;

use markdown::mdast::Node;

/// 源码里的一个双链，各范围都是源码字节偏移
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiLink {
    /// 整个 `[[…]]`
    pub src: Range<usize>,
    /// 文件部分（不含 `#标题`），指向本文标题时为空
    pub target: Range<usize>,
    /// `#` 后面的标题
    pub heading: Option<Range<usize>>,
    /// `|` 后面的显示文本
    pub label: Option<Range<usize>>,
}

impl WikiLink {
    /// 显示出来的部分：有显示文本就是它，否则是 `[[` 和 `]]` 之间的全部
    pub fn shown(&self) -> Range<usize> {
        self.label.clone().unwrap_or(self.src.start + 2..self.src.end - 2)
    }

    /// 编辑器里代表它的地址，形如 `[[文件名#标题]]`（见 [`parse_url`]）
    pub fn url(&self, src: &str) -> String {
        let end = self.heading.as_ref().map_or(self.target.end, |h| h.end);
        format!("[[{}]]", &src[self.target.start..end])
    }
}

/// 把 `[[文件名#标题]]` 形式的地址拆成文件和标题；不是这种形式返回 `None`
pub fn parse_url(url: &str) -> Option<(&str, Option<&str>)> {
    let inner = url.trim().strip_prefix("[[")?.strip_suffix("]]")?;
    if inner.trim().is_empty() || inner.contains(['[', ']', '|', '\n']) {
        return None;
    }
    Some(match inner.split_once('#') {
        Some((file, heading)) => (file.trim(), Some(heading.trim()).filter(|h| !h.is_empty())),
        None => (inner.trim(), None),
    })
}

/// 写出一个双链；`label` 和目标一样就省掉
pub fn write(url: &str, label: &str) -> Option<String> {
    parse_url(url)?;
    let inner = url.trim().strip_prefix("[[")?.strip_suffix("]]")?;
    let label = label.trim();
    if label.is_empty() || label == inner {
        return Some(format!("[[{inner}]]"));
    }
    // 显示文本里不能有方括号和换行，写不成双链
    (!label.contains(['[', ']', '\n'])).then(|| format!("[[{inner}|{label}]]"))
}

/// 文件名能不能写进双链（`#`、`|`、方括号有特殊含义）
pub fn can_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['[', ']', '#', '|', '^', '`', '\n'])
}

/// 位置 `at` 前面有奇数个反斜杠（即 `at` 处的字符被转义了）
fn escaped(bytes: &[u8], at: usize) -> bool {
    bytes[..at].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1
}

/// 只按文字找 `[[…]]`，不管它是不是在代码里。
/// 前面有 `!` 的是嵌入（`![[图.png]]`），不当链接。
pub fn candidates(src: &str) -> Vec<WikiLink> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = src[from..].find("[[") {
        let start = from + rel;
        from = start + 1;
        if escaped(bytes, start) || (start > 0 && bytes[start - 1] == b'!' && !escaped(bytes, start - 1)) {
            continue;
        }
        let body = start + 2;
        let Some(len) = src[body..].find(['[', ']', '\n', '\r', '`']) else {
            // 后面再没有能结束的字符，也就不会再有双链
            break;
        };
        let end = body + len;
        if !src[end..].starts_with("]]") || escaped(bytes, end) {
            continue;
        }
        // 表格单元格里竖线要写成 `\|`，两种写法都认
        let bar = src[body..end].find('|').map(|i| body + i);
        let (link_end, label) = match bar {
            Some(b) => (if escaped(bytes, b) { b - 1 } else { b }, Some(b + 1..end)),
            None => (end, None),
        };
        let label = label.filter(|l| !src[l.clone()].trim().is_empty());
        if bar.is_some() && label.is_none() {
            continue;
        }
        let hash = src[body..link_end].find('#').map(|i| body + i);
        let target = body..hash.unwrap_or(link_end);
        let heading = hash.map(|h| h + 1..link_end).filter(|h| !src[h.clone()].trim().is_empty());
        if src[target.clone()].trim().is_empty() && heading.is_none() {
            continue;
        }
        out.push(WikiLink { src: start..end + 2, target, heading, label });
        from = end + 2;
    }
    out
}

/// 对照语法树筛掉代码、公式、HTML、普通链接里的候选。
///
/// 第二个返回值为真时，有的双链内部被 markdown-rs 当成了别的语法（比如文档里定义过同名的 `[a]: url`，
/// `[[a]]` 里面就成了引用链接；或者文件名里的 `*` 被当成强调），需要用 [`mask`] 盖住后重新解析。
pub(crate) fn confirm(kids: &[Node], found: Vec<WikiLink>) -> (Vec<WikiLink>, bool) {
    if found.is_empty() {
        return (found, false);
    }
    let mut keep = vec![true; found.len()];
    let mut broken = vec![false; found.len()];
    for n in kids {
        check(n, &found, &mut keep, &mut broken);
    }
    let needs_mask = keep.iter().zip(&broken).any(|(k, b)| *k && *b);
    let kept = found.into_iter().zip(keep).filter_map(|(w, k)| k.then_some(w)).collect();
    (kept, needs_mask)
}

fn check(n: &Node, found: &[WikiLink], keep: &mut [bool], broken: &mut [bool]) {
    let Some(r) = n.position().map(|p| p.start.offset..p.end.offset) else {
        return;
    };
    let first = found.partition_point(|w| w.src.end <= r.start);
    if found.get(first).is_none_or(|w| w.src.start >= r.end) {
        return;
    }
    let mut descend = true;
    match n {
        Node::Text(_) => return,
        Node::InlineCode(_)
        | Node::InlineMath(_)
        | Node::Html(_)
        | Node::Image(_)
        | Node::ImageReference(_)
        | Node::FootnoteReference(_)
        | Node::Link(_)
        | Node::LinkReference(_)
        | Node::Code(_)
        | Node::Math(_)
        | Node::Yaml(_)
        | Node::Toml(_)
        | Node::Definition(_) => {
            descend = false;
            for (i, w) in found.iter().enumerate().skip(first).take_while(|(_, w)| w.src.start < r.end) {
                if w.src.start < r.start && r.end < w.src.end {
                    broken[i] = true;
                } else {
                    keep[i] = false;
                }
            }
        }
        Node::Strong(_) | Node::Emphasis(_) | Node::Delete(_) => {
            for (i, w) in found.iter().enumerate().skip(first).take_while(|(_, w)| w.src.start < r.end) {
                if !(r.start <= w.src.start && w.src.end <= r.end) {
                    broken[i] = true;
                }
            }
        }
        _ => {}
    }
    if descend {
        for k in n.children().into_iter().flatten() {
            check(k, found, keep, broken);
        }
    }
}

/// 盖住双链内部的占位字节：不是空白也不是标点，markdown-rs 不会拿它当语法
const MASK: u8 = 0x1f;

/// 把双链内部换成等长的占位字节，偏移都不变
pub(crate) fn mask(src: &str, links: &[WikiLink]) -> String {
    let mut bytes = src.as_bytes().to_vec();
    for w in links {
        bytes[w.src.start + 2..w.src.end - 2].fill(MASK);
    }
    String::from_utf8(bytes).unwrap_or_else(|_| src.to_string())
}

/// [`mask`] 之后解析出来的文字里，把占位字节换回原文。`links` 是落在这段文字里的双链
pub(crate) fn unmask(value: &str, src: &str, links: &[&WikiLink]) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    for w in links {
        let len = w.src.len() - 4;
        let Some(at) = rest.find(char::from(MASK)) else { break };
        if rest.len() < at + len {
            break;
        }
        out.push_str(&rest[..at]);
        out.push_str(&src[w.src.start + 2..w.src.end - 2]);
        rest = &rest[at + len..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(src: &str) -> Vec<(&str, Option<&str>, Option<&str>)> {
        let root = markdown::to_mdast(src, &crate::markdown::blocks::block_options()).unwrap();
        confirm(root.children().unwrap(), candidates(src))
            .0
            .into_iter()
            .map(|w| (&src[w.target], w.heading.map(|h| &src[h]), w.label.map(|l| &src[l])))
            .collect()
    }

    #[test]
    fn reads_the_supported_forms() {
        assert_eq!(found("看 [[笔记]] 和 [[a/b.md#标 题|显示]]。"), [
            ("笔记", None, None),
            ("a/b.md", Some("标 题"), Some("显示"))
        ]);
        assert_eq!(found("[[#本文标题]] [[[x]]]"), [("", Some("本文标题"), None), ("x", None, None)]);
        // 表格里竖线要转义
        assert_eq!(found("| a |\n| - |\n| [[n\\|文字]] |\n"), [("n", None, Some("文字"))]);
        for none in ["[[]]", "[[ ]]", "[[a]", "[[a\nb]]", "[[a|]]", "\\[[a]]", "![[图.png]]", "[[1, 2], [3, 4]]", "[[#]]"] {
            assert!(found(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn code_math_html_and_plain_links_are_not_wikilinks() {
        for none in [
            "`[[a]]`",
            "```\n[[a]]\n```",
            "    [[a]]",
            "$x_{[[a]]}$",
            "$$\n[[a]]\n$$",
            "<div>\n[[a]]\n</div>",
            "<!-- [[a]] -->",
            "[[a]](https://e.com)",
            "[见 [[a]] 处](https://e.com)",
            "---\nk: \"[[a]]\"\n---\n",
        ] {
            assert!(found(none).is_empty(), "{none}");
        }
        assert_eq!(found("**[[a]]** ~~[[b]]~~\n\n> - [[c]]\n").len(), 3);
    }

    #[test]
    fn same_named_definitions_do_not_take_over() {
        let src = "[[a]] 与 [a]\n\n[a]: https://e.com\n";
        assert_eq!(found(src), [("a", None, None)]);
        let root = markdown::to_mdast(src, &crate::markdown::blocks::block_options()).unwrap();
        assert!(confirm(root.children().unwrap(), candidates(src)).1);
    }

    #[test]
    fn mask_and_unmask_round_trip() {
        let src = "前 [[文件*名|显*示]] 后 [[b]]";
        let links = candidates(src);
        let masked = mask(src, &links);
        assert_eq!(masked.len(), src.len());
        assert!(!masked.contains('*'));
        assert_eq!(unmask(&masked, src, &links.iter().collect::<Vec<_>>()), src);
    }

    #[test]
    fn urls_parse_and_write_back() {
        assert_eq!(parse_url("[[a#b]]"), Some(("a", Some("b"))));
        assert_eq!(parse_url("[[#b]]"), Some(("", Some("b"))));
        assert_eq!(parse_url("a.md"), None);
        assert_eq!(write("[[a]]", "a").as_deref(), Some("[[a]]"));
        assert_eq!(write("[[a#b]]", "文字").as_deref(), Some("[[a#b|文字]]"));
        assert_eq!(write("[[a]]", "x]y"), None);
    }
}
