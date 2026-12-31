//! 轮播图代码块：语言写 `carousel`，各页之间用单独一行 `<!-- slide -->` 隔开，每页都是普通 Markdown。

use std::borrow::Cow;
use std::ops::Range;

use markdown::mdast::Node;

use crate::markdown::richtext::{RichBlock, RichDoc, code_lang};

/// 页与页之间的分隔行
pub const SEPARATOR: &str = "<!-- slide -->";

pub fn is_carousel_lang(lang: &str) -> bool {
    code_lang(lang).eq_ignore_ascii_case("carousel")
}

fn is_separator(line: &str) -> bool {
    line.trim()
        .strip_prefix("<!--")
        .and_then(|s| s.strip_suffix("-->"))
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("slide"))
}

/// 各页在 `code` 里的范围，至少一页。页里代码块中的分隔行是代码，不算。
fn page_ranges(code: &str) -> Vec<Range<usize>> {
    let mut pages = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let (mut start, mut at) = (0, 0);
    for line in code.split_inclusive('\n') {
        let end = at + line.len();
        let text = line.trim_end();
        match (fence, crate::markdown::parse_fence_open(text)) {
            (None, Some((mark, len, _))) => fence = Some((mark, len)),
            (Some((mark, len)), Some((m, n, info))) if m == mark && n >= len && info.is_empty() => fence = None,
            (None, None) if is_separator(text) => {
                pages.push(start..at);
                start = end;
            }
            _ => {}
        }
        at = end;
    }
    pages.push(start..code.len());
    pages
}

/// 按顺序拆出各页的 Markdown，去掉首尾空行
pub fn pages(code: &str) -> Vec<&str> {
    page_ranges(code).into_iter().map(|r| code[r].trim_matches(['\n', '\r'])).collect()
}

/// 整页唯一的一张图
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SolePicture<'a> {
    Image { alt: &'a str, url: &'a str },
    /// Mermaid 源码
    Mermaid(&'a str),
}

/// 整页只有一张图片时，返回 `(图注, 地址)`
pub fn sole_image(doc: &RichDoc) -> Option<(&str, &str)> {
    match sole_picture(doc)? {
        SolePicture::Image { alt, url } => Some((alt, url)),
        SolePicture::Mermaid(_) => None,
    }
}

/// 整页只有一张图片或一张 Mermaid 图时，返回它
pub fn sole_picture(doc: &RichDoc) -> Option<SolePicture<'_>> {
    let mut filled = doc.blocks.iter().filter(|b| !matches!(b, RichBlock::Paragraph { content, .. } if content.is_empty()));
    match (filled.next(), filled.next()) {
        (Some(RichBlock::Paragraph { content, .. }), None) => {
            content.sole_image().map(|(alt, url)| SolePicture::Image { alt, url })
        }
        (Some(block @ RichBlock::CodeBlock { code, .. }), None) if block.is_mermaid() => Some(SolePicture::Mermaid(code)),
        _ => None,
    }
}

/// 整页只有一张表格时，返回它
pub fn sole_table(doc: &RichDoc) -> Option<&RichBlock> {
    let mut filled = doc.blocks.iter().filter(|b| !matches!(b, RichBlock::Paragraph { content, .. } if content.is_empty()));
    match (filled.next(), filled.next()) {
        (Some(table @ RichBlock::Table { .. }), None) => Some(table),
        _ => None,
    }
}

/// 导出用：把轮播图换成按顺序排开的各页，图注写在图片下面。没有轮播图时原样返回。
pub fn expand_for_export<'a>(md: &'a str, options: &markdown::ParseOptions) -> Cow<'a, str> {
    const LANG: &[u8] = b"carousel";
    if !md.as_bytes().windows(LANG.len()).any(|w| w.eq_ignore_ascii_case(LANG)) {
        return Cow::Borrowed(md);
    }
    let mut found = Vec::new();
    if let Ok(tree) = markdown::to_mdast(md, options) {
        collect(&tree, &mut found);
    }
    if found.is_empty() {
        return Cow::Borrowed(md);
    }
    let mut out = String::with_capacity(md.len() + 64);
    let mut copied = 0;
    for (at, code) in found {
        out.push_str(&md[copied..at.start]);
        // 可能在引用或列表项里：每行开头补上外层的 `>` 和缩进，内容才还在原来的位置
        let line_start = md[..at.start].rfind('\n').map_or(0, |i| i + 1);
        let lead: String = md[line_start..at.start].chars().map(|c| if c == '>' { '>' } else { ' ' }).collect();
        for (i, line) in listed_pages(&code).iter().enumerate() {
            if i > 0 {
                out.push('\n');
                out.push_str(if line.is_empty() { lead.trim_end() } else { &lead });
            }
            out.push_str(line);
        }
        copied = at.end;
    }
    out.push_str(&md[copied..]);
    Cow::Owned(out)
}

fn collect(node: &Node, out: &mut Vec<(Range<usize>, String)>) {
    if let Node::Code(code) = node
        && code.lang.as_deref().is_some_and(is_carousel_lang)
        && let Some(pos) = &code.position
    {
        out.push((pos.start.offset..pos.end.offset, code.value.clone()));
    }
    for child in node.children().into_iter().flatten() {
        collect(child, out);
    }
}

/// 各页依次排开后的每一行
fn listed_pages(code: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for (i, page) in pages(code).into_iter().enumerate() {
        // 分隔行留着：它不显示，但能防止前后两页的列表连成一个
        if i > 0 {
            lines.extend(["", SEPARATOR, ""].map(String::from));
        }
        lines.extend(page.split('\n').map(String::from));
        if let Some((alt, _)) = sole_image(&RichDoc::from_markdown(page, None))
            && !alt.trim().is_empty()
        {
            lines.push(String::new());
            lines.push(format!("<sub>{}</sub>", escape_inline(alt.trim())));
        }
    }
    lines.push(String::new());
    lines
}

/// 图注按原样显示：Markdown 和 HTML 的符号都转义
fn escape_inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' | '\r' => out.push(' '),
            '<' => out.push_str("&lt;"),
            '&' => out.push_str("&amp;"),
            _ if c.is_ascii_punctuation() => out.extend(['\\', c]),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(md: &str) -> String {
        expand_for_export(md, &markdown::ParseOptions::gfm()).into_owned()
    }

    #[test]
    fn pages_split_on_the_separator_line_only() {
        assert_eq!(pages("a\n<!-- slide -->\nb\n<!--SLIDE-->\n\nc\n"), ["a", "b", "c"]);
        assert_eq!(pages("一页"), ["一页"]);
        assert_eq!(pages(""), [""]);
        // 空页也占一页
        assert_eq!(pages("a\n<!-- slide -->\n\n<!-- slide -->\nb"), ["a", "", "b"]);
        assert_eq!(pages("a <!-- slide --> b"), ["a <!-- slide --> b"]);
        // 页里代码块中的分隔行是代码
        let nested = "```html\n<!-- slide -->\n```\n<!-- slide -->\nb";
        assert_eq!(pages(nested), ["```html\n<!-- slide -->\n```", "b"]);
    }

    #[test]
    fn a_page_with_one_image_gives_its_caption_and_address() {
        let doc = |md: &str| RichDoc::from_markdown(md, None);
        assert_eq!(sole_image(&doc("![图注（1×2）](C:/a/b.png)")), Some(("图注（1×2）", "C:/a/b.png")));
        assert_eq!(sole_image(&doc("![x](file:///C:/a.png)")), Some(("x", "file:///C:/a.png")));
        assert_eq!(sole_image(&doc("![x](a.png)\n\n说明")), None);
        assert_eq!(sole_image(&doc("文字")), None);
        assert_eq!(sole_image(&doc("")), None);
        assert_eq!(sole_picture(&doc("```mermaid\nflowchart LR\nA-->B\n```")), Some(SolePicture::Mermaid("flowchart LR\nA-->B")));
        assert_eq!(sole_picture(&doc("```rust\nfn a() {}\n```")), None);
    }

    #[test]
    fn a_page_with_one_table_and_nothing_else_is_recognised() {
        let doc = |md: &str| RichDoc::from_markdown(md, None);
        let table = "| a | b |\n| --- | --- |\n| 1 | 2 |";
        assert!(sole_table(&doc(table)).is_some());
        assert!(sole_table(&doc(&format!("{table}\n\n说明"))).is_none());
        assert!(sole_table(&doc(&format!("{table}\n\n文字\n\n{table}"))).is_none());
        assert!(sole_table(&doc("文字")).is_none());
        assert!(sole_table(&doc("")).is_none());
    }

    #[test]
    fn an_untouched_carousel_is_saved_byte_for_byte() {
        let md = "前\n\n````Carousel  \n![图](C:/a/图 1.png)\n<!--slide-->\n\n<!-- slide -->\n```rust\nfn a() {}\n```\n\n````\n\n后\n";
        let mut doc = RichDoc::from_markdown(md, None);
        assert!(doc.blocks.iter().any(RichBlock::is_carousel));
        assert_eq!(doc.to_markdown(), md);
        // 改别的段落也不动它
        let last = doc.blocks.len() - 1;
        doc.replace_in_leaf(crate::markdown::richtext::LeafAddr::Block(last), 0..0, "改");
        assert_eq!(doc.to_markdown(), md.replace("\n\n后", "\n\n改后"));
    }

    #[test]
    fn export_lists_every_page_in_order() {
        let md = "前\n\n````carousel\n![图*1*](a.png)\n<!-- slide -->\n- 二\n\n```rust\nfn a() {}\n```\n````\n后\n";
        assert_eq!(
            expand(md),
            "前\n\n![图*1*](a.png)\n\n<sub>图1</sub>\n\n<!-- slide -->\n\n- 二\n\n```rust\nfn a() {}\n```\n\n后\n"
        );
        let plain = "a\n\n```rust\ncarousel\n```\n";
        assert_eq!(expand(plain), plain);
    }

    #[test]
    fn export_keeps_a_nested_carousel_inside_its_quote_or_list_item() {
        let quoted = "> 引\n>\n> ```carousel\n> 一\n> <!-- slide -->\n> 二\n> ```\n\n尾\n";
        assert_eq!(expand(quoted), "> 引\n>\n> 一\n>\n> <!-- slide -->\n>\n> 二\n>\n\n尾\n");
        let listed = "- ```carousel\n  一\n  <!-- slide -->\n  二\n  ```\n- 下一项\n";
        assert_eq!(expand(listed), "- 一\n\n  <!-- slide -->\n\n  二\n\n- 下一项\n");
    }
}
