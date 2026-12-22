//! 把剪贴板里的 HTML（浏览器、Word、Excel、Google Docs 复制的内容）转成 Markdown。
//!
//! 复用 [`super::html_ast`] 的容错 DOM 解析，只做"降级成 Markdown"这一步：
//! 标题、列表（含 Word 的 `mso-list` 段落列表）、表格、链接、图片、代码、引用、粗体斜体删除线。
//! Word 的 `mso-` 样式、条件注释、`<o:p>` 等一律丢弃；只读取粗细、斜体、删除线和隐藏这几项 CSS。
//!
//! 图片地址交给调用方的回调处理（data URI 与本地图片存进媒体库，远程图片原样保留）。
//! 内容里没有任何结构或格式时返回 `None`，调用方按纯文本粘贴，结果与以前一样。

use super::html_ast::{DomElement, DomNode, parse_dom};

/// 段落内硬换行的占位符，收尾时换成 `\` + 换行（表格里换成 `<br>`）
const HARD: char = '\u{E000}';

/// 把一段 HTML 片段转成 Markdown。
///
/// - `base_url`：CF_HTML 的 `SourceURL`，用来把相对链接和图片地址补成绝对地址。
/// - `resolve_image`：拿到（已补全的）图片地址，返回写进文档的地址；返回 `None` 时丢掉这张图。
///
/// 片段里没有任何 Markdown 能表达的结构或格式，或者看起来是代码编辑器（VS Code 等）
/// 复制出来的带高亮纯文本时，返回 `None`，调用方应改用剪贴板里的纯文本。
pub fn html_to_markdown(
    html: &str,
    base_url: Option<&str>,
    resolve_image: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<String> {
    let dom = parse_fragment(html);
    if dom.iter().any(is_code_editor_markup) {
        return None;
    }
    let mut conv = Converter {
        base_url: base_url.filter(|b| b.starts_with("http://") || b.starts_with("https://") || b.starts_with("file:")),
        resolve_image,
        rich: false,
        lang_hint: None,
    };
    let mut blocks = Vec::new();
    conv.blocks(&dom, &mut blocks);
    if !conv.rich {
        return None;
    }
    let out = join_blocks(&blocks, "\n\n");
    let out = out.trim_matches('\n').to_string();
    (!out.trim().is_empty()).then_some(out)
}

/// 剪贴板里那段 HTML 整体是什么
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlShape {
    /// 从头到尾就是一张表格（Excel、WPS、网页表格）
    Table { rows: usize, cells: usize },
    /// 只有一张图片，没有文字（浏览器的「复制图片」），外面套着排版表格也算
    Image,
    Other,
}

pub fn html_shape(html: &str) -> HtmlShape {
    fn scan<'e>(nodes: &'e [DomNode], tables: &mut Vec<&'e DomElement>, images: &mut usize, text: &mut bool) {
        for node in nodes {
            match node {
                DomNode::Text(_) => *text |= !is_whitespace_text(node),
                DomNode::Element(el) if is_skipped_tag(&el.tag) || is_hidden(el) => {}
                DomNode::Element(el) if el.tag == "img" => *images += 1,
                DomNode::Element(el) if el.tag == "table" => tables.push(el),
                DomNode::Element(el) => scan(&el.children, tables, images, text),
            }
        }
    }
    let dom = parse_fragment(html);
    let (mut tables, mut images, mut text) = (Vec::new(), 0, false);
    scan(&dom, &mut tables, &mut images, &mut text);
    match (tables.as_slice(), images, text) {
        ([], 1, false) => HtmlShape::Image,
        ([table], 0, false) => {
            let (mut inner, mut images, mut text) = (Vec::new(), 0, false);
            scan(&table.children, &mut inner, &mut images, &mut text);
            if !text && images > 0 {
                return if images == 1 { HtmlShape::Image } else { HtmlShape::Other };
            }
            let (mut rows, mut caption, mut nested) = (Vec::new(), None, false);
            collect_rows(table, &mut rows, &mut caption, &mut nested);
            rows.retain(|row| !is_filler_row(row));
            let cells = rows.iter().map(|row| row_cells(row).count()).sum();
            if nested || caption.is_some() || cells == 0 {
                HtmlShape::Other
            } else {
                HtmlShape::Table { rows: rows.len(), cells }
            }
        }
        _ => HtmlShape::Other,
    }
}

/// 解析剪贴板片段。Excel 的 `<table>` 写在片段标记外面，标记之间是 `<col>` 和 `<tr>`：把外层补回去
fn parse_fragment(html: &str) -> Vec<DomNode> {
    let dom = parse_dom(html);
    let first = dom.iter().find(|n| match n {
        DomNode::Text(_) => !is_whitespace_text(n),
        DomNode::Element(el) => !is_skipped_tag(&el.tag),
    });
    let is_part = |n: &DomNode| {
        matches!(n, DomNode::Element(el) if matches!(
            el.tag.as_str(),
            "tr" | "td" | "th" | "tbody" | "thead" | "tfoot" | "col" | "colgroup"
        ))
    };
    if !first.is_some_and(is_part) {
        return dom;
    }
    let element = |tag: &str, children| DomElement { tag: tag.to_string(), attrs: Default::default(), children };
    let is_cell = |n: &DomNode| matches!(n, DomNode::Element(el) if matches!(el.tag.as_str(), "td" | "th"));
    // 只选中一行里的几格时可能连 `<tr>` 都没有
    let (cells, mut rows): (Vec<_>, Vec<_>) = dom.into_iter().partition(is_cell);
    if !cells.is_empty() {
        rows.insert(0, DomNode::Element(element("tr", cells)));
    }
    vec![DomNode::Element(element("table", rows))]
}

/// 把纯文本转成"按字面显示"的 Markdown：转义行内标记和行首块标记，供"粘贴为纯文本"使用。
pub fn escape_plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut esc = String::new();
        escape_text(line.trim_start().trim_end_matches('\r'), &mut esc);
        out.push_str(&escape_line_start(&esc));
    }
    out
}

/// 只转义行内标记，用在表格单元格这类不会有块标记的地方。
pub fn escape_inline_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_text(text, &mut out);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    List,
    Other,
}

struct Block {
    text: String,
    kind: BlockKind,
}

fn join_blocks(blocks: &[Block], sep: &str) -> String {
    let mut out = String::new();
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(&b.text);
    }
    out
}

#[derive(Clone, Copy, Default)]
struct InlineState {
    bold: bool,
    italic: bool,
    strike: bool,
    link: bool,
    /// 标题、表格单元格：硬换行不能变成 `\` + 换行
    single_line: bool,
}

struct Converter<'a> {
    base_url: Option<&'a str>,
    resolve_image: &'a mut dyn FnMut(&str) -> Option<String>,
    /// 输出里出现过任何结构或格式
    rich: bool,
    /// 外层容器 class 里带的代码语言（GitHub 的 `highlight-source-rust` 之类）
    lang_hint: Option<String>,
}

// ============================================================================
// 元素分类与样式读取
// ============================================================================

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn is_skipped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "head" | "title" | "meta" | "link" | "style" | "script" | "noscript" | "template" | "svg"
            | "button" | "select" | "textarea" | "object" | "iframe" | "canvas" | "xml"
    )
}

fn attr<'e>(el: &'e DomElement, name: &str) -> Option<&'e str> {
    el.attrs.get(name).map(String::as_str)
}

/// 读取内联 `style` 里某个属性的值（小写、去掉 `!important`）
fn css(el: &DomElement, prop: &str) -> Option<String> {
    let style = attr(el, "style")?;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(prop) {
            return Some(
                v.trim()
                    .trim_end_matches("!important")
                    .trim()
                    .to_ascii_lowercase(),
            );
        }
    }
    None
}

/// 有合并单元格时 Excel 会在末尾补一行隐藏的空行来定列宽。隐藏的行里有内容就照常保留，不悄悄丢掉
fn is_filler_row(row: &DomElement) -> bool {
    let mut text = String::new();
    raw_text(&row.children, &mut text);
    is_hidden(row) && text.trim().is_empty()
}

fn is_hidden(el: &DomElement) -> bool {
    if el.attrs.contains_key("hidden") {
        return true;
    }
    if css(el, "display").is_some_and(|v| v == "none") {
        return true;
    }
    // Word 列表段落里的项目符号和编号（"1."、"·"），另外按层级重建
    css(el, "mso-list").is_some_and(|v| v == "ignore")
}

fn css_bold(el: &DomElement) -> Option<bool> {
    let w = css(el, "font-weight")?;
    Some(match w.as_str() {
        "bold" | "bolder" => true,
        "normal" | "lighter" => false,
        n => n.parse::<u32>().is_ok_and(|n| n >= 600),
    })
}

fn css_italic(el: &DomElement) -> Option<bool> {
    let s = css(el, "font-style")?;
    Some(s == "italic" || s == "oblique")
}

fn css_strike(el: &DomElement) -> bool {
    css(el, "text-decoration")
        .or_else(|| css(el, "text-decoration-line"))
        .is_some_and(|v| v.contains("line-through"))
}

fn element_children(el: &DomElement) -> impl Iterator<Item = &DomElement> {
    el.children.iter().filter_map(|n| match n {
        DomNode::Element(e) => Some(e),
        DomNode::Text(_) => None,
    })
}

fn has_block_descendant(nodes: &[DomNode]) -> bool {
    nodes.iter().any(|n| match n {
        DomNode::Element(e) => is_block_tag(&e.tag) || has_block_descendant(&e.children),
        DomNode::Text(_) => false,
    })
}

fn is_whitespace_text(node: &DomNode) -> bool {
    matches!(node, DomNode::Text(t) if t.chars().all(char::is_whitespace))
}

/// VS Code 一类代码编辑器复制出来的是 `white-space: pre` 的 `<div>` 套 `<span>`（只有颜色样式）。
/// 这种内容当纯文本粘贴才对：用户多半复制的是 Markdown 源码或代码。
fn is_code_editor_markup(node: &DomNode) -> bool {
    let DomNode::Element(el) = node else {
        return false;
    };
    if el.tag == "div"
        && css(el, "white-space").is_some_and(|v| v.starts_with("pre"))
        && only_div_span_br(&el.children)
    {
        return true;
    }
    if matches!(el.tag.as_str(), "html" | "body") {
        return el.children.iter().any(is_code_editor_markup);
    }
    false
}

fn only_div_span_br(nodes: &[DomNode]) -> bool {
    nodes.iter().all(|n| match n {
        DomNode::Text(_) => true,
        DomNode::Element(e) => {
            matches!(e.tag.as_str(), "div" | "span" | "br") && only_div_span_br(&e.children)
        }
    })
}

/// Word 列表段落：`style="mso-list:l0 level2 lfo1"`，返回层级（从 1 开始）
fn word_list_level(el: &DomElement) -> Option<usize> {
    let v = css(el, "mso-list")?;
    if v == "ignore" || v == "none" {
        return None;
    }
    let pos = v.find("level")?;
    let digits: String = v[pos + 5..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|&n| n >= 1)
}

/// 找出 Word 列表段落里被 `mso-list:Ignore` 包着的编号文字
fn word_list_marker(el: &DomElement) -> Option<String> {
    for child in element_children(el) {
        if css(child, "mso-list").is_some_and(|v| v == "ignore") {
            let mut s = String::new();
            raw_text(&child.children, &mut s);
            return Some(s.replace('\u{a0}', " ").trim().to_string());
        }
        if let Some(m) = word_list_marker(child) {
            return Some(m);
        }
    }
    None
}

fn is_ordered_marker(marker: &str) -> bool {
    let Some(body) = marker
        .strip_suffix('.')
        .or_else(|| marker.strip_suffix(')'))
    else {
        return false;
    };
    let body = body.trim_start_matches('(');
    !body.is_empty()
        && (body.chars().all(|c| c.is_ascii_digit())
            || (body.chars().count() == 1 && body.chars().all(|c| c.is_ascii_alphabetic()))
            || body.chars().all(|c| "ivxlcdmIVXLCDM".contains(c)))
}

fn class_lang(el: &DomElement) -> Option<String> {
    let class = attr(el, "class")?;
    for c in class.split_whitespace() {
        for prefix in ["language-", "lang-", "highlight-source-", "highlight-text-"] {
            if let Some(l) = c.strip_prefix(prefix)
                && !l.is_empty()
            {
                return Some(l.to_ascii_lowercase());
            }
        }
    }
    attr(el, "data-lang")
        .or_else(|| attr(el, "data-language"))
        .filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || "+-#._".contains(c)))
        .map(str::to_ascii_lowercase)
}

// ============================================================================
// 文本转义与空白处理
// ============================================================================

/// 转义会被当成 Markdown 行内标记的字符
fn escape_text(s: &str, out: &mut String) {
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        let needs = match c {
            '\\' | '`' | '*' | '[' | ']' | '~' | '$' => true,
            // 词中间的下划线不构成强调（snake_case），不必转义
            '_' => !(prev.is_some_and(char::is_alphanumeric) && next.is_some_and(char::is_alphanumeric)),
            '<' => next.is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, '/' | '!' | '?')),
            '=' => next == Some('=') || prev == Some('='),
            _ => false,
        };
        if needs {
            out.push('\\');
        }
        out.push(c);
    }
}

/// 转义行首会被当成块标记的写法（`# `、`> `、`- `、`+ `、`1. `）
fn escape_line_start(line: &str) -> String {
    let bytes = line.as_bytes();
    match bytes.first() {
        Some(b'#' | b'>') => return format!("\\{line}"),
        Some(b'-' | b'+') if matches!(bytes.get(1), None | Some(b' ' | b'-')) => {
            return format!("\\{line}");
        }
        Some(b'0'..=b'9') => {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits <= 9
                && matches!(bytes.get(digits), Some(b'.' | b')'))
                && matches!(bytes.get(digits + 1), None | Some(b' '))
            {
                return format!("{}\\{}", &line[..digits], &line[digits..]);
            }
        }
        _ => {}
    }
    line.to_string()
}

/// 追加一段文本（已折叠空白），避免出现连续空格。
/// 缓冲区开头的空格保留：它可能是行内元素左侧的分隔空格，段落收尾时再统一去掉首尾空白。
fn push_collapsed(out: &mut String, text: &str) {
    for c in text.chars() {
        if c == ' ' && out.ends_with([' ', '\n', HARD]) {
            continue;
        }
        out.push(c);
    }
}

/// HTML 空白折叠：任意空白（含不换行空格）连成一个空格
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() || c == '\u{a0}' {
            if !in_ws {
                out.push(' ');
            }
            in_ws = true;
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

/// 原样取文本（`<pre>` 内容、编号文字）：`<br>` 换成换行，块元素前补换行
fn raw_text(nodes: &[DomNode], out: &mut String) {
    for n in nodes {
        match n {
            DomNode::Text(t) => out.push_str(t),
            DomNode::Element(e) => {
                if is_skipped_tag(&e.tag) {
                    continue;
                }
                if e.tag == "br" {
                    out.push('\n');
                    continue;
                }
                let block = is_block_tag(&e.tag);
                if block && !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                raw_text(&e.children, out);
                if block && !out.ends_with('\n') && matches!(e.tag.as_str(), "div" | "p" | "li" | "tr") {
                    out.push('\n');
                }
            }
        }
    }
}

/// 段落收尾：去掉首尾空白，硬换行占位换成 `\` + 换行（或 `<br>`），并转义行首块标记
fn finish_inline(s: &str, single_line: bool) -> String {
    let mut lines: Vec<String> = s
        .split(HARD)
        .map(|seg| seg.trim_matches(|c: char| c == ' ' || c == '\n').to_string())
        .collect();
    while lines.first().is_some_and(String::is_empty) {
        lines.remove(0);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if single_line {
        return lines.join("<br>");
    }
    // 连续的空行合并掉：段内不能有真正的空行
    lines.retain(|l| !l.is_empty());
    lines
        .iter()
        .map(|l| escape_line_start(l))
        .collect::<Vec<_>>()
        .join("\\\n")
}

fn indent_lines(text: &str, indent: &str) -> String {
    text.split('\n')
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{indent}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn code_span(content: &str) -> String {
    let longest = longest_run(content, '`');
    let fence = "`".repeat(longest + 1);
    if content.starts_with('`') || content.ends_with('`') {
        format!("{fence} {content} {fence}")
    } else {
        format!("{fence}{content}{fence}")
    }
}

fn longest_run(s: &str, ch: char) -> usize {
    let mut best = 0;
    let mut cur = 0;
    for c in s.chars() {
        if c == ch {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

/// 链接 / 图片地址：含空格或括号时用 `<…>` 包起来（和 Plume 插入图片的写法一致）
pub(crate) fn format_link_url(url: &str) -> String {
    if url.contains([' ', '(', ')']) && !url.contains(['<', '>', '\n']) {
        format!("<{url}>")
    } else {
        url.replace(' ', "%20")
            .replace('(', "%28")
            .replace(')', "%29")
            .replace('<', "%3C")
            .replace('>', "%3E")
    }
}

/// 把相对地址按 `SourceURL` 补成绝对地址
fn resolve_url(base: Option<&str>, url: &str) -> String {
    let url = url.trim();
    let has_scheme = url
        .split_once(':')
        .is_some_and(|(s, _)| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)));
    let Some(base) = base else {
        return url.to_string();
    };
    if url.is_empty() || has_scheme || url.starts_with('#') {
        return url.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return url.to_string();
    };
    if let Some(stripped) = url.strip_prefix("//") {
        return format!("{scheme}://{stripped}");
    }
    let host_end = rest.find('/').unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..host_end]);
    if url.starts_with('/') {
        return format!("{origin}{url}");
    }
    let path = &rest[host_end..];
    let path = path.split(['?', '#']).next().unwrap_or("");
    if url.starts_with('?') {
        return format!("{origin}{path}{url}");
    }
    let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
    format!("{origin}{dir}{url}")
}

// ============================================================================
// 块级转换
// ============================================================================

impl Converter<'_> {
    fn blocks(&mut self, nodes: &[DomNode], out: &mut Vec<Block>) {
        let mut run: Vec<&DomNode> = Vec::new();
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            let DomNode::Element(el) = node else {
                run.push(node);
                i += 1;
                continue;
            };
            if is_skipped_tag(&el.tag) || is_hidden(el) {
                i += 1;
                continue;
            }
            // Word 的列表：一串带 `mso-list` 的 <p>
            if word_list_level(el).is_some() {
                self.flush_run(&mut run, out);
                let mut items = Vec::new();
                let mut j = i;
                while j < nodes.len() {
                    match &nodes[j] {
                        DomNode::Element(e) if word_list_level(e).is_some() => items.push(e),
                        n if is_whitespace_text(n) => {}
                        _ => break,
                    }
                    j += 1;
                }
                self.word_list(&items, out);
                i = j;
                continue;
            }
            if is_block_tag(&el.tag) || has_block_descendant(&el.children) {
                self.flush_run(&mut run, out);
                self.block_element(el, out);
            } else {
                run.push(node);
            }
            i += 1;
        }
        self.flush_run(&mut run, out);
    }

    fn flush_run(&mut self, run: &mut Vec<&DomNode>, out: &mut Vec<Block>) {
        if run.is_empty() {
            return;
        }
        let mut s = String::new();
        for n in run.drain(..) {
            self.inline_node(n, InlineState::default(), &mut s);
        }
        let text = finish_inline(&s, false);
        if !text.is_empty() {
            out.push(Block { text, kind: BlockKind::Other });
        }
    }

    fn paragraph_of(&mut self, nodes: &[DomNode], st: InlineState) -> String {
        let mut s = String::new();
        for n in nodes {
            self.inline_node(n, st, &mut s);
        }
        finish_inline(&s, st.single_line)
    }

    fn block_element(&mut self, el: &DomElement, out: &mut Vec<Block>) {
        match el.tag.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = usize::from(el.tag.as_bytes()[1] - b'0');
                // 标题本身就是粗体，里面的 <strong> 不再加标记
                let text = self.paragraph_of(
                    &el.children,
                    InlineState { single_line: true, bold: true, ..Default::default() },
                );
                let text = text.replace("<br>", " ");
                if !text.is_empty() {
                    self.rich = true;
                    out.push(Block {
                        text: format!("{} {text}", "#".repeat(level)),
                        kind: BlockKind::Other,
                    });
                }
            }
            "blockquote" => {
                let mut inner = Vec::new();
                self.blocks(&el.children, &mut inner);
                if inner.is_empty() {
                    return;
                }
                self.rich = true;
                let body = join_blocks(&inner, "\n\n");
                let text = body
                    .split('\n')
                    .map(|l| if l.is_empty() { ">".to_string() } else { format!("> {l}") })
                    .collect::<Vec<_>>()
                    .join("\n");
                out.push(Block { text, kind: BlockKind::Other });
            }
            "pre" => self.code_block(el, out),
            "ul" | "ol" | "menu" | "dir" => self.list(el, el.tag == "ol", out),
            "li" => {
                // 片段里单独一个 <li>（只选中了列表里的几项）
                let wrapper = DomElement {
                    tag: "ul".to_string(),
                    attrs: Default::default(),
                    children: vec![DomNode::Element(el.clone())],
                };
                self.list(&wrapper, false, out);
            }
            "table" => self.table(el, out),
            "hr" => {
                self.rich = true;
                out.push(Block { text: "---".to_string(), kind: BlockKind::Other });
            }
            "dt" | "summary" => {
                let text = self.paragraph_of(
                    &el.children,
                    InlineState { bold: true, ..Default::default() },
                );
                if !text.is_empty() {
                    self.rich = true;
                    out.push(Block { text: format!("**{text}**"), kind: BlockKind::Other });
                }
            }
            _ => {
                let saved = self.lang_hint.clone();
                if let Some(l) = class_lang(el) {
                    self.lang_hint = Some(l);
                }
                self.blocks(&el.children, out);
                self.lang_hint = saved;
            }
        }
    }

    fn code_block(&mut self, el: &DomElement, out: &mut Vec<Block>) {
        let mut text = String::new();
        raw_text(&el.children, &mut text);
        let text = text.replace("\r\n", "\n").replace('\u{a0}', " ");
        // HTML 忽略 <pre> 开头紧跟的那个换行
        let text = text.strip_prefix('\n').unwrap_or(&text);
        let text = text.trim_end_matches(['\n', ' ', '\t']);
        if text.trim().is_empty() {
            return;
        }
        let lang = class_lang(el)
            .or_else(|| element_children(el).find(|c| c.tag == "code").and_then(class_lang))
            .or_else(|| self.lang_hint.clone())
            .unwrap_or_default();
        let fence = "`".repeat(longest_run(text, '`').max(2) + 1);
        self.rich = true;
        out.push(Block {
            text: format!("{fence}{lang}\n{text}\n{fence}"),
            kind: BlockKind::Other,
        });
    }

    fn list(&mut self, el: &DomElement, ordered: bool, out: &mut Vec<Block>) {
        let mut number: usize = attr(el, "start")
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(1);
        let mut items: Vec<String> = Vec::new();
        for child in &el.children {
            let DomNode::Element(c) = child else {
                continue;
            };
            if is_hidden(c) {
                continue;
            }
            // 不规范但常见：<ul> 直接套 <ul>，挂到上一项下面
            if matches!(c.tag.as_str(), "ul" | "ol") {
                let mut nested = Vec::new();
                self.list(c, c.tag == "ol", &mut nested);
                if let (Some(last), Some(n)) = (items.last_mut(), nested.first()) {
                    let indent = " ".repeat(if ordered { format!("{}. ", number - 1).len() } else { 2 });
                    last.push('\n');
                    last.push_str(&indent_lines(&n.text, &indent));
                } else if let Some(n) = nested.into_iter().next() {
                    items.push(n.text);
                }
                continue;
            }
            let marker = if ordered {
                format!("{number}. ")
            } else {
                "- ".to_string()
            };
            number += 1;
            let task = task_marker(c);
            let mut inner = Vec::new();
            self.blocks(&c.children, &mut inner);
            let indent = " ".repeat(marker.len());
            let mut body = String::new();
            for (k, b) in inner.iter().enumerate() {
                if k > 0 {
                    body.push_str(if b.kind == BlockKind::List { "\n" } else { "\n\n" });
                }
                body.push_str(&b.text);
            }
            let mut item = format!("{marker}{}", task.unwrap_or(""));
            let mut lines = body.split('\n');
            if let Some(first) = lines.next() {
                item.push_str(first);
            }
            for l in lines {
                item.push('\n');
                if !l.is_empty() {
                    item.push_str(&indent);
                    item.push_str(l);
                }
            }
            items.push(item.trim_end().to_string());
        }
        if items.is_empty() {
            return;
        }
        self.rich = true;
        out.push(Block { text: items.join("\n"), kind: BlockKind::List });
    }

    fn word_list(&mut self, paras: &[&DomElement], out: &mut Vec<Block>) {
        // (层级, 子项缩进宽度)
        let mut stack: Vec<(usize, usize)> = Vec::new();
        let mut counters: Vec<(usize, usize)> = Vec::new();
        let mut lines = Vec::new();
        for p in paras {
            let level = word_list_level(p).unwrap_or(1);
            let ordered = word_list_marker(p).is_some_and(|m| is_ordered_marker(&m));
            while stack.last().is_some_and(|&(l, _)| l >= level) {
                stack.pop();
            }
            counters.retain(|&(l, _)| l <= level);
            let indent: usize = stack.iter().map(|&(_, w)| w).sum();
            let marker = if ordered {
                let n = match counters.iter_mut().find(|(l, _)| *l == level) {
                    Some((_, n)) => {
                        *n += 1;
                        *n
                    }
                    None => {
                        counters.push((level, 1));
                        1
                    }
                };
                format!("{n}. ")
            } else {
                counters.retain(|&(l, _)| l != level);
                "- ".to_string()
            };
            let text = self.paragraph_of(&p.children, InlineState::default());
            let text = text.replace("\\\n", " ");
            lines.push(format!("{}{marker}{text}", " ".repeat(indent)).trim_end().to_string());
            stack.push((level, marker.len()));
        }
        if lines.is_empty() {
            return;
        }
        self.rich = true;
        out.push(Block { text: lines.join("\n"), kind: BlockKind::List });
    }

    fn table(&mut self, el: &DomElement, out: &mut Vec<Block>) {
        let mut rows: Vec<&DomElement> = Vec::new();
        let mut caption: Option<&DomElement> = None;
        let mut nested_table = false;
        collect_rows(el, &mut rows, &mut caption, &mut nested_table);
        let cell_count: usize = rows.iter().filter(|r| !is_filler_row(r)).map(|r| row_cells(r).count()).sum();
        // 排版用的表格（嵌套表格、只有一格）：当成普通容器展开
        if nested_table || cell_count <= 1 {
            self.blocks(&el.children, out);
            return;
        }
        if let Some(cap) = caption {
            let text = self.paragraph_of(&cap.children, InlineState::default());
            if !text.is_empty() {
                out.push(Block { text, kind: BlockKind::Other });
            }
        }
        let mut grid: Vec<Vec<String>> = Vec::new();
        let mut aligns: Vec<&'static str> = Vec::new();
        // 每一列还要被上面跨行的单元格占几行：占着的位置留空，后面的格子才不会串列
        let mut covered: Vec<usize> = Vec::new();
        for (ri, row) in rows.iter().enumerate() {
            let mut cells = Vec::new();
            let skip_covered = |cells: &mut Vec<String>, covered: &mut Vec<usize>| {
                while let Some(left) = covered.get_mut(cells.len()).filter(|left| **left > 0) {
                    *left -= 1;
                    cells.push(String::new());
                }
            };
            for cell in row_cells(row) {
                skip_covered(&mut cells, &mut covered);
                let text = self.cell_text(cell);
                let span_of = |name: &str| attr(cell, name).and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(1);
                let span = span_of("colspan").clamp(1, 64);
                let below = span_of("rowspan").clamp(1, rows.len() - ri) - 1;
                if below > 0 {
                    covered.resize(covered.len().max(cells.len() + span), 0);
                    covered[cells.len()..cells.len() + span].fill(below);
                }
                if ri == 0 {
                    let align = attr(cell, "align")
                        .map(str::to_ascii_lowercase)
                        .or_else(|| css(cell, "text-align"));
                    let a = match align.as_deref() {
                        Some("center") => ":---:",
                        Some("right") => "---:",
                        Some("left") => ":---",
                        _ => "---",
                    };
                    for _ in 0..span {
                        aligns.push(a);
                    }
                }
                cells.push(text);
                for _ in 1..span {
                    cells.push(String::new());
                }
            }
            skip_covered(&mut cells, &mut covered);
            if !cells.is_empty() && !is_filler_row(row) {
                grid.push(cells);
            }
        }
        let cols = grid.iter().map(Vec::len).max().unwrap_or(0);
        if grid.is_empty() || cols == 0 {
            return;
        }
        aligns.resize(cols, "---");
        let fmt_row = |cells: &[String]| {
            let mut s = String::from("|");
            for c in 0..cols {
                s.push(' ');
                s.push_str(cells.get(c).map_or("", String::as_str));
                s.push_str(" |");
            }
            s
        };
        let mut lines = vec![fmt_row(&grid[0])];
        lines.push(format!("| {} |", aligns.join(" | ")));
        for row in &grid[1..] {
            lines.push(fmt_row(row));
        }
        self.rich = true;
        out.push(Block { text: lines.join("\n"), kind: BlockKind::Other });
    }

    fn cell_text(&mut self, cell: &DomElement) -> String {
        let mut parts = Vec::new();
        if has_block_descendant(&cell.children) {
            let mut inner = Vec::new();
            self.blocks(&cell.children, &mut inner);
            for b in inner {
                parts.push(b.text.replace("\\\n", "<br>").replace('\n', "<br>"));
            }
        } else {
            let t = self.paragraph_of(
                &cell.children,
                InlineState { single_line: true, ..Default::default() },
            );
            if !t.is_empty() {
                parts.push(t);
            }
        }
        parts.join("<br>").replace('|', "\\|")
    }

    // ========================================================================
    // 行内转换
    // ========================================================================

    fn inline_children(&mut self, el: &DomElement, st: InlineState) -> String {
        let mut s = String::new();
        for n in &el.children {
            self.inline_node(n, st, &mut s);
        }
        s
    }

    fn inline_node(&mut self, node: &DomNode, st: InlineState, out: &mut String) {
        let el = match node {
            DomNode::Text(t) => {
                let mut esc = String::new();
                escape_text(&collapse_ws(t), &mut esc);
                push_collapsed(out, &esc);
                return;
            }
            DomNode::Element(el) => el,
        };
        if is_skipped_tag(&el.tag) || is_hidden(el) {
            return;
        }
        match el.tag.as_str() {
            "br" => {
                out.push(HARD);
            }
            "img" => self.image(el, out),
            "input" => {}
            "a" => {
                let href = attr(el, "href").map(|h| resolve_url(self.base_url, h));
                let inner = self.inline_children(el, InlineState { link: true, ..st });
                match href {
                    Some(h)
                        if !st.link
                            && !h.is_empty()
                            && !h.starts_with('#')
                            && !h.to_ascii_lowercase().starts_with("javascript:") =>
                    {
                        let core = inner.trim_matches(|c| c == ' ' || c == HARD);
                        if core.is_empty() {
                            push_collapsed(out, &inner);
                            return;
                        }
                        self.rich = true;
                        let url = format_link_url(&h);
                        let plain_core = core.replace('\\', "");
                        if plain_core == h && (h.starts_with("http://") || h.starts_with("https://")) {
                            wrap(out, &inner, "<", ">", |_| url.clone());
                        } else {
                            wrap(out, &inner, "[", &format!("]({url})"), str::to_string);
                        }
                    }
                    _ => push_collapsed(out, &inner),
                }
            }
            "code" | "kbd" | "samp" | "tt" => {
                let mut raw = String::new();
                raw_text(&el.children, &mut raw);
                let content = collapse_ws(&raw);
                if content.trim().is_empty() {
                    push_collapsed(out, &content);
                    return;
                }
                self.rich = true;
                let core = content.trim();
                let rendered = if el.tag == "kbd" {
                    format!("<kbd>{}</kbd>", core.replace('&', "&amp;").replace('<', "&lt;"))
                } else {
                    code_span(core)
                };
                if content.starts_with(' ') {
                    push_collapsed(out, " ");
                }
                out.push_str(&rendered);
                if content.ends_with(' ') {
                    out.push(' ');
                }
            }
            "mark" => self.format_wrap(el, st, "==", "==", out),
            "sup" => self.format_wrap(el, st, "<sup>", "</sup>", out),
            "sub" => self.format_wrap(el, st, "<sub>", "</sub>", out),
            "u" | "ins" => self.format_wrap(el, st, "<u>", "</u>", out),
            _ => {
                // b/strong/i/em/s/del 以及任何带 CSS 粗体、斜体、删除线的元素
                let tag_bold = matches!(el.tag.as_str(), "b" | "strong");
                let tag_italic = matches!(el.tag.as_str(), "i" | "em" | "cite" | "dfn" | "var");
                let tag_strike = matches!(el.tag.as_str(), "s" | "strike" | "del");
                let bold = match css_bold(el) {
                    Some(b) => b,
                    None => tag_bold,
                };
                let italic = css_italic(el).unwrap_or(tag_italic);
                let strike = tag_strike || css_strike(el);
                let mut inner_st = st;
                let add_bold = bold && !st.bold;
                let add_italic = italic && !st.italic;
                let add_strike = strike && !st.strike;
                inner_st.bold |= bold;
                inner_st.italic |= italic;
                inner_st.strike |= strike;
                // 块元素混在行内（<a><div>…</div></a>、单元格里的 <p>）：前后补空格隔开
                let block_like = is_block_tag(&el.tag);
                if block_like && !out.is_empty() && !out.ends_with([' ', HARD]) {
                    out.push(' ');
                }
                let inner = self.inline_children(el, inner_st);
                let mut open = String::new();
                let mut close = String::new();
                if add_strike {
                    open.push_str("~~");
                    close.insert_str(0, "~~");
                }
                if add_bold {
                    open.push_str("**");
                    close.insert_str(0, "**");
                }
                if add_italic {
                    open.push('*');
                    close.insert(0, '*');
                }
                if open.is_empty() {
                    push_collapsed(out, &inner);
                } else if wrap(out, &inner, &open, &close, str::to_string) {
                    self.rich = true;
                }
                if block_like && el.tag == "p" {
                    out.push(HARD);
                }
            }
        }
    }

    fn format_wrap(&mut self, el: &DomElement, st: InlineState, open: &str, close: &str, out: &mut String) {
        let inner = self.inline_children(el, st);
        if wrap(out, &inner, open, close, str::to_string) {
            self.rich = true;
        }
    }

    fn image(&mut self, el: &DomElement, out: &mut String) {
        let src = attr(el, "src").unwrap_or("");
        // 懒加载页面里 src 常是 1×1 占位图，真地址在 data-src
        let lazy = attr(el, "data-src").or_else(|| attr(el, "data-original"));
        let src = match lazy {
            Some(l) if !l.is_empty() && (src.is_empty() || src.starts_with("data:image/gif")) => l,
            _ => src,
        };
        if src.is_empty() {
            return;
        }
        let abs = resolve_url(self.base_url, src);
        let Some(target) = (self.resolve_image)(&abs) else {
            return;
        };
        let alt = collapse_ws(attr(el, "alt").unwrap_or("")).trim().replace(['[', ']'], "");
        self.rich = true;
        if !out.is_empty() && !out.ends_with([' ', '\n', HARD]) && out.ends_with(|c: char| c.is_alphanumeric()) {
            out.push(' ');
        }
        out.push_str(&format!("![{alt}]({})", format_link_url(&target)));
    }
}

/// 把 `inner` 包上标记，首尾空白挪到标记外面（`** a **` 不是合法的粗体）。返回是否真的包了。
fn wrap(out: &mut String, inner: &str, open: &str, close: &str, map: impl Fn(&str) -> String) -> bool {
    let is_edge = |c: char| c == ' ' || c == HARD;
    let core = inner.trim_matches(is_edge);
    if core.is_empty() {
        push_collapsed(out, inner);
        return false;
    }
    let lead = &inner[..inner.len() - inner.trim_start_matches(is_edge).len()];
    let trail = &inner[inner.trim_end_matches(is_edge).len()..];
    push_collapsed(out, lead);
    out.push_str(open);
    out.push_str(&map(core));
    out.push_str(close);
    push_collapsed(out, trail);
    true
}

fn task_marker(li: &DomElement) -> Option<&'static str> {
    fn first_meaningful(nodes: &[DomNode]) -> Option<&DomElement> {
        for n in nodes {
            match n {
                DomNode::Text(t) if t.trim().is_empty() => continue,
                DomNode::Text(_) => return None,
                DomNode::Element(e) if e.tag == "input" => return Some(e),
                DomNode::Element(e) => {
                    if let Some(found) = first_meaningful(&e.children) {
                        return Some(found);
                    }
                    if !e.children.iter().all(is_whitespace_text) {
                        return None;
                    }
                }
            }
        }
        None
    }
    let input = first_meaningful(&li.children)?;
    if !attr(input, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox")) {
        return None;
    }
    Some(if input.attrs.contains_key("checked") { "[x] " } else { "[ ] " })
}

fn collect_rows<'e>(
    el: &'e DomElement,
    rows: &mut Vec<&'e DomElement>,
    caption: &mut Option<&'e DomElement>,
    nested: &mut bool,
) {
    for c in element_children(el) {
        match c.tag.as_str() {
            "tr" => {
                if row_cells(c).any(|cell| contains_tag(&cell.children, "table")) {
                    *nested = true;
                }
                rows.push(c);
            }
            "thead" | "tbody" | "tfoot" | "colgroup" => collect_rows(c, rows, caption, nested),
            "caption" => *caption = Some(c),
            "table" => *nested = true,
            _ => {}
        }
    }
}

fn row_cells(row: &DomElement) -> impl Iterator<Item = &DomElement> {
    element_children(row).filter(|c| matches!(c.tag.as_str(), "td" | "th"))
}

fn contains_tag(nodes: &[DomNode], tag: &str) -> bool {
    nodes.iter().any(|n| match n {
        DomNode::Element(e) => e.tag == tag || contains_tag(&e.children, tag),
        DomNode::Text(_) => false,
    })
}

#[cfg(test)]
mod tests;
