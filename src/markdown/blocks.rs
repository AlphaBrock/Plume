//! 块级结构：用 markdown-rs 解析，压平成编辑器的叶子块。每块带原文行号范围和容器路径
//! （外面套了几层引用、是哪一层列表项下的续块），不改成树。
//!
//! 只有一段的引用仍是一个 Blockquote 叶子；引用里有多段、列表、代码时，里面每块各带一层 `Ctn::Quote`。
//! 列表项的第一段是列表项本身，之后的段落、代码等是带 `Ctn::Item(层级)` 的续块。

use std::ops::Range;

use markdown::mdast::{AlignKind, Node};
use markdown::{ParseOptions, to_mdast};

use crate::markdown::{Block, TableAlign};
use crate::markdown::style::parse_alert_blockquote_source;

/// 容器：引用，或某一层列表项的内容区
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ctn {
    Quote,
    Item(u8),
}

#[derive(Clone, Debug)]
pub struct Parsed {
    pub block: Block,
    /// 原文行号范围（从 0 开始，不含结尾）
    pub lines: Range<usize>,
    pub path: Vec<Ctn>,
}

pub fn block_options() -> ParseOptions {
    let mut opts = ParseOptions::gfm();
    opts.constructs.math_flow = true;
    opts.constructs.math_text = true;
    opts.constructs.frontmatter = true;
    opts
}

fn span(node: &Node) -> Option<Range<usize>> {
    node.position().map(|p| p.start.offset..p.end.offset)
}

fn line_span(node: &Node) -> Option<Range<usize>> {
    node.position().map(|p| p.start.line - 1..p.end.line)
}

/// 续行去掉引用符号和行首空白（段落续行的行首空白本来就不算内容）
fn strip_cont_line(line: &str, quotes: usize) -> &str {
    let mut rest = line;
    for _ in 0..quotes {
        let t = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = t.strip_prefix('>') {
            rest = after.strip_prefix(' ').unwrap_or(after);
        } else {
            break;
        }
    }
    rest.trim_start_matches([' ', '\t'])
}

struct Walker<'a> {
    src: &'a str,
    /// 按行切好的原文（按行号取行用）
    lines: Vec<&'a str>,
    out: Vec<Parsed>,
}

impl<'a> Walker<'a> {
    fn quotes(path: &[Ctn]) -> usize {
        path.iter().filter(|c| **c == Ctn::Quote).count()
    }

    /// 一段行内内容的源码：续行去掉容器前缀
    fn inline_src(&self, r: Range<usize>, path: &[Ctn]) -> String {
        let text = &self.src[r];
        let q = Self::quotes(path);
        let mut out = String::with_capacity(text.len());
        for (k, line) in text.split('\n').enumerate() {
            if k > 0 {
                out.push('\n');
                out.push_str(strip_cont_line(line, q));
            } else {
                out.push_str(line);
            }
        }
        out
    }

    /// 节点的整段原文（续行去掉引用符号，保留缩进以外的内容）
    fn raw_src(&self, node: &Node, path: &[Ctn]) -> String {
        span(node).map_or_else(String::new, |r| self.inline_src(r, path))
    }

    fn children_src(&self, kids: &[Node], path: &[Ctn]) -> String {
        match (kids.first().and_then(span), kids.last().and_then(span)) {
            (Some(a), Some(b)) => self.inline_src(a.start..b.end, path),
            _ => String::new(),
        }
    }

    fn push(&mut self, block: Block, lines: Range<usize>, path: &[Ctn]) {
        // 结尾的空行不算这一块的（改过这块重新生成时，空行要留给块和块之间）
        let mut lines = lines;
        while lines.end > lines.start + 1
            && self
                .lines
                .get(lines.end - 1)
                .is_some_and(|l| strip_cont_line(l, Self::quotes(path)).trim().is_empty())
        {
            lines.end -= 1;
        }
        // 两块不能共用一行（原文按行记）：落在上一块里的直接并进上一块，不单独成块
        if let Some(prev) = self.out.last() {
            if lines.start < prev.lines.end {
                return;
            }
        }
        self.out.push(Parsed {
            block,
            lines,
            path: path.to_vec(),
        });
    }

    fn flow(&mut self, nodes: &[Node], path: &mut Vec<Ctn>, list_level: Option<u8>) {
        for node in nodes {
            self.node(node, path, list_level);
        }
    }

    fn node(&mut self, node: &Node, path: &mut Vec<Ctn>, list_level: Option<u8>) {
        let Some(lines) = line_span(node) else {
            return;
        };
        match node {
            Node::Yaml(y) => self.push(Block::Frontmatter { yaml: y.value.clone() }, lines, path),
            Node::Heading(h) => {
                let text = self.children_src(&h.children, path);
                self.push(Block::Heading { level: h.depth, text }, lines, path);
            }
            Node::Paragraph(p) => {
                let text = self.children_src(&p.children, path);
                let block = if text.trim() == "[TOC]" {
                    Block::Toc
                } else {
                    Block::Paragraph { text }
                };
                self.push(block, lines, path);
            }
            Node::Blockquote(b) => {
                // 提示块：整段引用一个叶子
                let quote_src: String = lines
                    .clone()
                    .filter_map(|l| self.lines.get(l).copied())
                    .map(|l| {
                        // 外层容器的前缀去掉，只剩这一层引用
                        strip_outer(l, Self::quotes(path))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Some((kind, _, body)) = parse_alert_blockquote_source(&quote_src) {
                    let _ = kind;
                    self.push(
                        Block::Blockquote {
                            text: quote_src
                                .split('\n')
                                .map(|l| strip_cont_line(l, 1).to_string())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        },
                        lines,
                        path,
                    );
                    let _ = body;
                    return;
                }
                match b.children.as_slice() {
                    [] => self.push(Block::Blockquote { text: String::new() }, lines, path),
                    [Node::Paragraph(p)] => {
                        let mut inner = path.clone();
                        inner.push(Ctn::Quote);
                        let text = self.children_src(&p.children, &inner);
                        self.push(Block::Blockquote { text }, lines, path);
                    }
                    kids => {
                        path.push(Ctn::Quote);
                        self.flow(kids, path, None);
                        path.pop();
                    }
                }
            }
            Node::List(list) => {
                let level = list_level.map_or(0, |l| l + 1);
                let start = list.start.unwrap_or(1);
                for (k, item) in list.children.iter().enumerate() {
                    let Node::ListItem(it) = item else { continue };
                    let Some(item_lines) = line_span(item) else { continue };
                    let item_r = span(item).unwrap_or(0..0);
                    let first = it.children.first();
                    let first_lines = first.and_then(line_span);
                    let same_line = first_lines.as_ref().is_some_and(|l| l.start == item_lines.start);
                    let (text, consumed, end_line) = match first {
                        Some(Node::Paragraph(p)) if same_line => (
                            self.children_src(&p.children, path),
                            1,
                            first_lines.clone().unwrap().end,
                        ),
                        // 列表项第一行就是别的块（标题、代码）：原文当作列表项文字
                        Some(other) if same_line => (
                            self.raw_src(other, path),
                            1,
                            first_lines.clone().unwrap().end,
                        ),
                        _ => (String::new(), 0, item_lines.start + 1),
                    };
                    let _ = item_r;
                    let block = if let Some(checked) = it.checked {
                        Block::TaskListItem {
                            indent: level,
                            checked,
                            text,
                        }
                    } else if list.ordered {
                        Block::OrderedListItem {
                            indent: level,
                            number: start + k as u32,
                            text,
                        }
                    } else {
                        Block::BulletListItem { indent: level, text }
                    };
                    self.push(block, item_lines.start..end_line, path);
                    for child in it.children.iter().skip(consumed) {
                        if matches!(child, Node::List(_)) {
                            self.node(child, path, Some(level));
                        } else {
                            path.push(Ctn::Item(level));
                            self.node(child, path, None);
                            path.pop();
                        }
                    }
                }
            }
            Node::Code(c) => {
                let mut lang = c.lang.clone().unwrap_or_default();
                if let Some(meta) = &c.meta {
                    lang.push(' ');
                    lang.push_str(meta);
                }
                self.push(
                    Block::CodeBlock {
                        lang,
                        code: c.value.clone(),
                    },
                    lines,
                    path,
                );
            }
            Node::Math(m) => self.push(Block::MathBlock { tex: m.value.clone() }, lines, path),
            Node::Html(h) => {
                // 单独一行的行内标签（常见的是 `<img>`）显示上和段落里一样，当段落处理才能显示成图片
                let v = h.value.trim();
                let lower = v.to_ascii_lowercase();
                let inline_tag = ["<img", "<a ", "<br", "<b>", "<i>", "<span", "<kbd", "<sup", "<sub", "<u>", "<mark", "<em>", "<strong"]
                    .iter()
                    .any(|t| lower.starts_with(t));
                if inline_tag && !v.contains('\n') {
                    let text = self.raw_src(node, path);
                    self.push(Block::Paragraph { text }, lines, path);
                } else {
                    self.push(Block::HtmlBlock { html: h.value.clone() }, lines, path);
                }
            }
            Node::Definition(_) => {
                let text = self.raw_src(node, path);
                self.push(Block::Definition { text }, lines, path);
            }
            Node::FootnoteDefinition(f) => {
                let label = f.label.clone().unwrap_or_else(|| f.identifier.clone());
                match f.children.as_slice() {
                    [Node::Paragraph(p)] => {
                        let text = self.children_src(&p.children, path);
                        self.push(Block::FootnoteDef { label, text }, lines, path);
                    }
                    _ => {
                        let text = self.raw_src(node, path);
                        self.push(Block::Definition { text }, lines, path);
                    }
                }
            }
            Node::Table(t) => {
                let alignments: Vec<TableAlign> = t
                    .align
                    .iter()
                    .map(|a| match a {
                        AlignKind::Left => TableAlign::Left,
                        AlignKind::Right => TableAlign::Right,
                        AlignKind::Center => TableAlign::Center,
                        AlignKind::None => TableAlign::None,
                    })
                    .collect();
                let mut rows: Vec<Vec<String>> = Vec::new();
                for row in &t.children {
                    let Node::TableRow(r) = row else { continue };
                    let cells = r
                        .children
                        .iter()
                        .map(|cell| match cell {
                            Node::TableCell(c) => self.children_src(&c.children, path).trim().to_string(),
                            _ => String::new(),
                        })
                        .collect::<Vec<_>>();
                    rows.push(cells);
                }
                let cols = alignments.len();
                let mut iter = rows.into_iter();
                let mut headers = iter.next().unwrap_or_default();
                headers.resize(cols, String::new());
                let rows = iter
                    .map(|mut r| {
                        r.resize(cols, String::new());
                        r
                    })
                    .collect();
                self.push(
                    Block::Table {
                        alignments,
                        headers,
                        rows,
                    },
                    lines,
                    path,
                );
            }
            Node::ThematicBreak(_) => self.push(Block::ThematicBreak, lines, path),
            other => {
                let text = self.raw_src(other, path);
                self.push(Block::Paragraph { text }, lines, path);
            }
        }
    }
}

/// 去掉外层的 n 层引用符号（保留这一层）
fn strip_outer(line: &str, n: usize) -> String {
    strip_cont_line(line, n).to_string()
}

/// 解析整篇（已统一为 LF）
pub fn parse_blocks(src: &str) -> Vec<Parsed> {
    let Ok(root) = to_mdast(src, &block_options()) else {
        return Vec::new();
    };
    let mut w = Walker {
        src,
        lines: src.split('\n').collect(),
        out: Vec::new(),
    };
    if let Some(kids) = root.children() {
        let mut path = Vec::new();
        w.flow(kids, &mut path, None);
    }
    w.out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<String> {
        parse_blocks(src)
            .iter()
            .map(|p| {
                let name = format!("{:?}", p.block);
                let name = name.split([' ', '{', '(']).next().unwrap_or("").to_string();
                format!("{name}{:?}@{:?}", p.path, p.lines)
            })
            .collect()
    }

    #[test]
    fn nested_quote_list_and_code() {
        let k = kinds("> a\n> > b\n> - c\n> ```\n> x\n> ```\n");
        assert_eq!(
            k,
            [
                "Paragraph[Quote]@0..1",
                "Blockquote[Quote]@1..2",
                "BulletListItem[Quote]@2..3",
                "CodeBlock[Quote]@3..6"
            ]
        );
    }

    #[test]
    fn list_item_paragraphs_and_code_are_continuations() {
        let k = kinds("- a\n  续行\n\n  第二段\n\n      code\n- b\n");
        assert_eq!(
            k,
            [
                "BulletListItem[]@0..2",
                "Paragraph[Item(0)]@3..4",
                "CodeBlock[Item(0)]@5..6",
                "BulletListItem[]@6..7"
            ]
        );
    }

    #[test]
    fn new_block_kinds() {
        let k = kinds("p\n\n    indented\n\n$$\nx\n$$\n\n<div>\nhi\n</div>\n\n[r]: http://x\n\n[^1]: note\n\n[TOC]\n");
        assert_eq!(
            k,
            [
                "Paragraph[]@0..1",
                "CodeBlock[]@2..3",
                "MathBlock[]@4..7",
                "HtmlBlock[]@8..11",
                "Definition[]@12..13",
                "FootnoteDef[]@14..15",
                "Toc[]@16..17"
            ]
        );
    }

    #[test]
    fn lazy_continuation_stays_in_quote() {
        let p = parse_blocks("> a\nlazy\n");
        assert_eq!(p.len(), 1);
        assert!(matches!(&p[0].block, Block::Blockquote { text } if text == "a\nlazy"));
    }

    #[test]
    fn code_info_string_keeps_meta() {
        let p = parse_blocks("```rust title=\"x\"\nfn a(){}\n```\n");
        assert!(matches!(&p[0].block, Block::CodeBlock { lang, .. } if lang == "rust title=\"x\""));
    }

    #[test]
    fn ordered_lists_with_parenthesis() {
        let p = parse_blocks("3) x\n4) y\n");
        assert!(matches!(&p[0].block, Block::OrderedListItem { number: 3, .. }));
        assert!(matches!(&p[1].block, Block::OrderedListItem { number: 4, .. }));
    }
}
