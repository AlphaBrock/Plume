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
    opts.gfm_strikethrough_single_tilde = false;
    opts.constructs.math_flow = true;
    opts.constructs.math_text = true;
    opts.constructs.frontmatter = true;
    opts
}

/// 开头是否真有一段闭合的前言（`---` / `+++` 恰好三个，后面只能跟空格）。
///
/// markdown-rs 1.0.0 打开 `constructs.frontmatter` 后，开头像前言却没有闭合的文档会解析错：
/// 后面的列表、引用、表格全部退化成段落。所以没有闭合前言时要把这个选项关掉，
/// 判断规则必须和 markdown-rs 自己的一致，否则真前言会被当成分隔线加正文。
pub(crate) fn has_frontmatter(src: &str) -> bool {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let fence = match src.get(..3) {
        Some(f @ ("---" | "+++")) => f,
        _ => return false,
    };
    let is_fence = |line: &str| line.trim_end_matches([' ', '\t']) == fence;
    let mut lines = src.split(['\n', '\r']);
    lines.next().is_some_and(is_fence) && lines.any(is_fence)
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
            (Some(a), Some(b)) => {
                // 开头是转义字符（`\[`、`\*`）时，markdown-rs 给的位置在反斜杠之后，要把反斜杠算回来
                let escaped = self.src[..a.start].ends_with('\\');
                self.inline_src(a.start - usize::from(escaped)..b.end, path)
            }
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
        if let Some(prev) = self.out.last()
            && lines.start < prev.lines.end
        {
            return;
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
                let text = span(node)
                    .and_then(|r| atx_heading_text(&self.src[r]))
                    .unwrap_or_else(|| self.children_src(&h.children, path));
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
                    let empty_task = it.checked.is_none().then(|| empty_task_marker(&text)).flatten();
                    let text = if empty_task.is_some() { String::new() } else { text };
                    let block = if let Some(checked) = it.checked.or(empty_task) {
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

/// `#` 标题的文字，不是这种标题（`===` 下划线标题）返回 None。
/// 直接从原文取：markdown-rs 会把 `# #1 foo` 里属于正文的 `#` 也当成标题符号丢掉。
fn atx_heading_text(raw: &str) -> Option<String> {
    let rest = raw.trim_start_matches('#');
    let hashes = raw.len() - rest.len();
    let blank = |c| c == ' ' || c == '\t';
    if !(1..=6).contains(&hashes) || raw.contains('\n') || !(rest.is_empty() || rest.starts_with(blank)) {
        return None;
    }
    let text = rest.trim_matches(blank);
    // 收尾的一串 `#`：前面是空白（或整个就是它）才算收尾符号
    let body = text.trim_end_matches('#');
    Some(if body.is_empty() || body.ends_with(blank) { body.trim_end_matches(blank) } else { text }.to_string())
}

/// 空任务项 `- [ ]` 后面没有文字时，markdown-rs 按普通列表项解析，文字就是方括号本身
fn empty_task_marker(text: &str) -> Option<bool> {
    match text {
        "[ ]" => Some(false),
        "[x]" | "[X]" => Some(true),
        _ => None,
    }
}

/// 去掉外层的 n 层引用符号（保留这一层）
fn strip_outer(line: &str, n: usize) -> String {
    strip_cont_line(line, n).to_string()
}

/// 只切块用的解析选项：在 [`block_options`] 基础上关掉纯行内构造。
///
/// 压平成叶子块只用到行内内容首尾子节点的源码位置（行内内容由编辑器另外按叶子解析），
/// 而 CommonMark/GFM 的块结构先于行内确定、不受行内构造影响，所以关掉它们切出的块完全一样；
/// 省掉的是整篇文档的行内事件与语法树（5MB 文档解析峰值原先约 1.4GB）。
/// 仍保留：字符转义/实体（代码块信息串等“字符串”内容要解码）、任务列表勾选框（列表项要用）。
pub fn block_structure_options() -> ParseOptions {
    let mut opts = block_options();
    let c = &mut opts.constructs;
    c.attention = false;
    c.autolink = false;
    c.code_text = false;
    c.gfm_autolink_literal = false;
    c.gfm_label_start_footnote = false;
    c.gfm_strikethrough = false;
    c.hard_break_escape = false;
    c.hard_break_trailing = false;
    c.html_text = false;
    c.label_start_image = false;
    c.label_start_link = false;
    c.label_end = false;
    c.math_text = false;
    opts
}

/// 引用最多认这么多层。解析和释放语法树都是逐层递归的，几百层就会把栈用光、整个程序退出
const MAX_QUOTE_DEPTH: usize = 100;

/// 有哪一行的引用套得太深，整篇就不按引用解析（`>` 当普通文字显示，原文不变）。正常文档不会走到这里
pub(crate) fn limit_quote_depth(opts: &mut ParseOptions, src: &str) {
    let too_deep = src.lines().any(|line| {
        line.bytes()
            .take_while(|b| matches!(b, b'>' | b' ' | b'\t' | b'-' | b'*' | b'+' | b'.' | b')' | b'0'..=b'9'))
            .filter(|&b| b == b'>')
            .count()
            > MAX_QUOTE_DEPTH
    });
    if too_deep {
        opts.constructs.block_quote = false;
    }
}

/// 超过这么大的文档分段解析（见 [`parse_blocks`]）
const PARSE_CHUNK_BYTES: usize = 256 * 1024;

/// 解析整篇（已统一为 LF）。
///
/// markdown-rs 一次解析的事件与语法树大约是原文的 150 倍，5MB 文档一次解析峰值近 1GB，
/// 所以长文档在“空行后顶格的 ATX 标题”处切成约 256KB 的段分别解析再拼起来：
/// 标题不能续接任何前面的结构，空行后顶格的行也会结束列表、引用、脚注定义与缩进代码，
/// 唯一能跨过去的是没闭合的围栏代码、`$$` 公式和 `<pre>`/注释等 HTML 块——它们会一直吞到段尾，
/// 所以段里最后一个顶层节点只要越过段末的空行，就放弃这个切点、并到下一个切点再解析。
/// YAML/TOML 前言里可能有 `# 注释` 和空行，前言结束前不切。
pub fn parse_blocks(src: &str) -> Vec<Parsed> {
    parse_blocks_chunked(src, PARSE_CHUNK_BYTES)
}

pub(crate) fn parse_blocks_chunked(src: &str, chunk_bytes: usize) -> Vec<Parsed> {
    let mut out = Vec::new();
    for_each_chunk(src, chunk_bytes, block_structure_options(), |chunk, _, start_line, root| {
        append_walked(&mut out, chunk, root, start_line);
    });
    out
}

/// 按完整语法（含行内）解析全文，长文档分段进行。`f` 收到段的原文、在全文里的字节偏移和语法树
pub(crate) fn for_each_parsed_chunk(src: &str, mut f: impl FnMut(&str, usize, &Node)) {
    for_each_chunk(src, PARSE_CHUNK_BYTES, block_options(), |chunk, at, _, root| f(chunk, at, root));
}

/// 分段解析（切点规则见 [`parse_blocks`]），逐段交给 `f`：段的原文、起始字节偏移、起始行号、语法树
fn for_each_chunk(src: &str, chunk_bytes: usize, mut opts: ParseOptions, mut f: impl FnMut(&str, usize, usize, &Node)) {
    opts.constructs.frontmatter = has_frontmatter(src);
    limit_quote_depth(&mut opts, src);
    if src.len() <= chunk_bytes.saturating_mul(2) {
        if let Ok(root) = to_mdast(src, &opts) {
            f(src, 0, 0, &root);
        }
        return;
    }
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(src.match_indices('\n').map(|(i, _)| i + 1))
        .filter(|&i| i < src.len())
        .collect();
    let line = |k: usize| {
        let end = line_starts.get(k + 1).map_or(src.len(), |&n| n - 1);
        &src[line_starts[k]..end]
    };
    let first_allowed = frontmatter_end_line(src, &line_starts, &line);
    let candidates: Vec<usize> = (first_allowed.max(1)..line_starts.len())
        .filter(|&k| is_atx_heading_line(line(k)) && line(k - 1).trim().is_empty())
        .collect();

    let mut start_line = 0usize;
    let mut next = 0usize;
    loop {
        let start_off = line_starts[start_line];
        // 下一个至少隔开 min_len 的切点。被拒（段尾有没闭合的结构）就把 min_len 翻倍再找更远的切点，
        // 这样哪怕前面有个永不闭合的围栏，重复解析的总量也只是几何级数（与全文同阶），不会退化成平方
        let mut min_len = chunk_bytes;
        let mut accepted = None;
        while let Some(&l) = candidates.get(next) {
            next += 1;
            if line_starts[l] < start_off + min_len {
                continue;
            }
            let chunk = &src[start_off..line_starts[l]];
            let Ok(root) = to_mdast(chunk, &opts) else { break };
            // 切点前一行是空行，段尾至少是“最后一行内容的换行 + 空行”；节点范围可以含自己那行的换行，
            // 再往后就是吞进了空行（没闭合的围栏代码等会一直吞到段尾）
            let trimmed = chunk.trim_end().len();
            let content_end = chunk[trimmed..].find('\n').map_or(chunk.len(), |i| trimmed + i + 1);
            let swallower = root
                .children()
                .into_iter()
                .flatten()
                .find(|n| span(n).is_some_and(|r| r.end > content_end));
            let Some(swallower) = swallower else {
                accepted = Some((l, root));
                break;
            };
            // 吞掉段尾的是顶层围栏代码 / `$$` 公式时，直接按文本找它的闭合行，不再一轮轮翻倍重解析：
            // 找不到就是一直到文末都是这一块，剩下的整段一次解析；找到了就跳到闭合行之后的切点。
            // 切点照样要过上面的检查，扫错了也只是慢一点，不会切错
            let opener = span(swallower).map(|r| start_off + r.start);
            match opener.and_then(|at| fence_close_line(src, &line_starts, at)) {
                Some(FenceClose::Never) => break,
                Some(FenceClose::At(close_line)) => {
                    while candidates.get(next).is_some_and(|&c| c <= close_line) {
                        next += 1;
                    }
                }
                None => min_len = min_len.saturating_mul(2),
            }
        }
        match accepted {
            Some((l, root)) => {
                f(&src[start_off..line_starts[l]], start_off, start_line, &root);
                start_line = l;
            }
            None => {
                let rest = &src[start_off..];
                if let Ok(root) = to_mdast(rest, &opts) {
                    f(rest, start_off, start_line, &root);
                }
                return;
            }
        }
        // 前言只可能在全文开头
        opts.constructs.frontmatter = false;
    }
}

enum FenceClose {
    /// 闭合行的行号
    At(usize),
    /// 到文末都没闭合
    Never,
}

/// `at`（全文字节偏移）开始的那一行若是顶层围栏代码（```` ``` ```` / `~~~`）或 `$$` 公式的开头，
/// 按 CommonMark 规则往后找闭合行：缩进不超过 3 个空格、同一种字符且不短于开头、后面只有空白。
/// 不是这两种开头（列表、引用、HTML 块等）返回 None，交给通用的翻倍重试。
fn fence_close_line(src: &str, line_starts: &[usize], at: usize) -> Option<FenceClose> {
    let first = line_starts.partition_point(|&s| s <= at).checked_sub(1)?;
    let line = |k: usize| {
        let end = line_starts.get(k + 1).map_or(src.len(), |&n| n - 1);
        src[line_starts[k]..end].strip_suffix('\r').unwrap_or(&src[line_starts[k]..end])
    };
    let open = unindent_fence(line(first))?;
    let ch = *open.as_bytes().first()?;
    if !matches!(ch, b'`' | b'~' | b'$') {
        return None;
    }
    let run = open.bytes().take_while(|&b| b == ch).count();
    if run < if ch == b'$' { 2 } else { 3 } {
        return None;
    }
    // 反引号围栏的信息串里不能再有反引号，否则这行根本不是围栏
    if ch == b'`' && open[run..].contains('`') {
        return None;
    }
    let closes = |s: &str| {
        unindent_fence(s).is_some_and(|t| {
            let n = t.bytes().take_while(|&b| b == ch).count();
            n >= run && t[n..].trim().is_empty()
        })
    };
    Some(
        (first + 1..line_starts.len())
            .find(|&k| closes(line(k)))
            .map_or(FenceClose::Never, FenceClose::At),
    )
}

/// 去掉不超过 3 个空格的缩进；缩进更多（缩进代码 / 不算围栏）返回 None
fn unindent_fence(s: &str) -> Option<&str> {
    let spaces = s.len() - s.trim_start_matches(' ').len();
    (spaces <= 3).then(|| &s[spaces..])
}

/// 顶格的 ATX 标题行：1~6 个 `#` 后接空白或行尾
fn is_atx_heading_line(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes) && matches!(line.as_bytes().get(hashes), None | Some(b' ' | b'\t'))
}

/// 开头是 `---`/`+++` 前言时，第一个可切的行号（闭合行之后）；没有前言为 0
fn frontmatter_end_line<'s>(src: &str, line_starts: &[usize], line: &impl Fn(usize) -> &'s str) -> usize {
    let fence = match line(0).trim_end() {
        "---" if src.starts_with("---") => "---",
        "+++" if src.starts_with("+++") => "+++",
        _ => return 0,
    };
    (1..line_starts.len())
        .find(|&k| line(k).trim_end() == fence)
        .map_or(0, |k| k + 1)
}

/// 把一段的解析结果压平，行号挪回全文坐标后接上
fn append_walked(out: &mut Vec<Parsed>, chunk: &str, root: &Node, line_offset: usize) {
    for mut p in walk_root(chunk, root) {
        p.lines = p.lines.start + line_offset..p.lines.end + line_offset;
        out.push(p);
    }
}

#[cfg(test)]
pub(crate) fn parse_blocks_with(src: &str, opts: &ParseOptions) -> Vec<Parsed> {
    match to_mdast(src, opts) {
        Ok(root) => walk_root(src, &root),
        Err(_) => Vec::new(),
    }
}

fn walk_root(src: &str, root: &Node) -> Vec<Parsed> {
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
    fn absurdly_deep_quotes_do_not_overflow_the_stack() {
        let src = format!("# t\n\n{} deep\n\nend\n", ">".repeat(5000));
        // 和线程默认的栈一样大；导出走的是另外两处解析
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let doc = crate::markdown::richtext::RichDoc::from_markdown(&src, None);
                assert_eq!(doc.to_markdown(), src);
                assert_eq!(doc.blocks.len(), 3);
                assert!(crate::export::html::render_pdf_html("t", &src, &crate::export::scope::ExportScope::new(None)).0.contains("deep"));
                assert!(crate::export::docx::render_docx("t", &src, &crate::export::scope::ExportScope::new(None)).is_ok());
            })
            .unwrap()
            .join()
            .unwrap();
        // 正常的多层引用照旧
        assert!(matches!(parse_blocks("> > > a\n")[0].block, Block::Blockquote { .. }));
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

    fn debug_blocks(parsed: &[Parsed]) -> Vec<String> {
        parsed.iter().map(|p| format!("{p:?}")).collect()
    }

    /// 分段解析（这里故意用极小的段，几乎每个标题都是候选切点）必须与整篇一次解析逐块一致，
    /// 包括围栏代码 / `$$` / `<pre>` / 注释里夹着“空行 + 顶格 # 行”、前言里的 `# 注释`、列表与引用跨标题等情况。
    #[test]
    fn chunked_parse_matches_whole_document_parse() {
        let doc = concat!(
            "---\ntitle: x\n\n# yaml comment\n---\n\n",
            "# A\n\npara *em* [link](u) `code`\n\n",
            "```bash\necho hi\n\n# not a heading\n\n## still code\n```\n\n",
            "# B\n\n$$\nx\n\n# tex comment\n$$\n\n",
            "# C\n\n<pre>\nline\n\n# inside pre\n</pre>\n\n",
            "# D\n\n<!--\ncomment\n\n# inside comment\n-->\n\n",
            "# E\n\n1. one\n1. two\n\n# F\n\n1. three\n\n",
            "> quote\n> more\n\n# G\n\n- [x] task\n  continued\n\n",
            "[^1]: note\n    indented continuation\n\n# H\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n",
            "~~~\nunclosed tilde fence\n\n# swallowed\n\n# also swallowed\n",
        );
        let whole = debug_blocks(&parse_blocks_with(doc, &block_structure_options()));
        for chunk in [1, 8, 32, 64, 128] {
            let chunked = debug_blocks(&parse_blocks_chunked(doc, chunk));
            assert_eq!(chunked, whole, "chunk size {chunk}");
        }
        // 只切块的选项与完整行内解析切出的块一致
        let full = debug_blocks(&parse_blocks_with(doc, &block_options()));
        assert_eq!(whole, full);
    }

    /// 开头就有个永不闭合的围栏时每个切点都会被拒：结果仍与整篇一致，且重复解析按几何级数增长
    /// （按旧的逐个切点重试，这里要解析约 2000 次越来越长的前缀）
    #[test]
    fn chunked_parse_with_unclosed_fence_stays_linear_and_correct() {
        let mut doc = String::from("```\nnever closed\n\n");
        for i in 0..2000 {
            doc.push_str(&format!("# heading {i}\n\nbody {i}\n\n"));
        }
        let whole = debug_blocks(&parse_blocks_with(&doc, &block_structure_options()));
        let started = std::time::Instant::now();
        let chunked = debug_blocks(&parse_blocks_chunked(&doc, 64));
        assert_eq!(chunked, whole);
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn chunked_parse_skips_to_fence_closers_and_matches_whole_parse() {
        let mut doc = String::new();
        for i in 0..300 {
            doc.push_str(&format!("# s{i}\n\npara {i}\n\n"));
            if i % 40 == 5 {
                // 代码里也有“空行 + 顶格标题”，切在这里就切错了
                doc.push_str("````md\n# not a heading\n\n# still code\n\n```\nnested\n```\n\n````\n\n");
            }
            if i % 70 == 9 {
                doc.push_str("$$\n# tex comment\n\nx\n$$\n\n");
            }
            if i % 90 == 3 {
                // 闭合行缩进 4 格不算闭合：要一直吞到下一个真闭合行
                doc.push_str("```\ncode\n\n    ```\n\n# inside\n\n```\n\n");
            }
        }
        doc.push_str("~~~\nnever closed\n\n# inside forever\n\n");
        for i in 0..50 {
            doc.push_str(&format!("# tail {i}\n\nbody\n\n"));
        }
        let whole = debug_blocks(&parse_blocks_with(&doc, &block_structure_options()));
        for chunk in [48, 64, 200, 1024] {
            assert_eq!(debug_blocks(&parse_blocks_chunked(&doc, chunk)), whole, "chunk {chunk}");
        }
    }
}
