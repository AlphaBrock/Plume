//! 将 Markdown 导出为独立的 HTML 文档（供“导出 HTML”与“导出 PDF”共用同一套渲染管线）。
//!
//! 和编辑区一样用 markdown-rs 解析（GFM + 公式 + Frontmatter），并用同一套 `crate::markdown::highlight`
//! 进行代码块语法高亮：
//! - 代码块按语言做内联 `<span style="color:#...">` 语法高亮，附带语言标签；
//! - 本地图片（如 `assets/...`）自动内联为 `data:<mime>;base64,...`，单文件 HTML 与离屏 PDF 都不丢图；
//! - Mermaid 图表内嵌成矢量 SVG（优先用官方 Mermaid 缓存，否则纯 Rust 引擎出图）；
//! - 公式内嵌 mathra 现排的 SVG（颜色跟随正文），写错的公式保留源码；
//! - 编辑区额外认的 `==高亮==`、`^上标^`、`:表情:` 只在文本节点里替换（代码里不动）；
//! - `[TOC]` 生成目录，标题带锚点；附带 `@media print` 样式供 WebView2 A4 打印为 PDF。

use std::fmt::Write as _;
use std::ops::Range;
#[cfg(test)]
use std::path::Path;

use markdown::mdast::{Node, ReferenceKind};

use crate::markdown::highlight;
use crate::markdown::html_ast::{self, HtmlBlock, HtmlInline};
use crate::markdown::inline::{self, Kind};
use crate::markdown::lang;
use crate::media::mermaid_engine;
use crate::markdown::style::AlertKind;
use crate::ui::i18n::Locale;
use super::scope::{ExportScope, file_name_of, looks_like_svg_bytes};

/// 导出用统一标题大纲项（同时覆盖 Markdown 标题与 HTML 块 `<h1..h6>`，供 HTML 侧边栏目录与 PDF 书签树共用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportHeading {
    pub depth: u8,
    pub title: String,
    pub slug: String,
    pub pdf_anchor: String,
}

fn parse_options(md: &str) -> markdown::ParseOptions {
    let mut options = markdown::ParseOptions::gfm();
    options.gfm_strikethrough_single_tilde = false;
    options.constructs.math_text = true;
    options.constructs.math_flow = true;
    options.constructs.frontmatter = crate::markdown::blocks::has_frontmatter(md);
    crate::markdown::blocks::limit_quote_depth(&mut options, md);
    options
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn unescape_html(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

/// Markdown 标题：`raw` 用来算锚点，`title` 是目录里给人看的文字
struct MdHeading {
    raw: String,
    title: String,
}

/// 标题在渲染结果里的记号，`<!--plume-h3-->` 表示第 3 个 Markdown 标题
const HEADING_MARK: &str = "<!--plume-h";

/// 目录里显示的标题文字：`==重点==`、`x^2^`、`:smile:` 换成看到的样子，不露源码
pub(crate) fn heading_title(node: &Node) -> String {
    fn push(node: &Node, out: &mut String) {
        match node {
            Node::Text(t) => push_plain(&t.value, out),
            Node::InlineCode(c) => out.push_str(&c.value),
            Node::InlineMath(m) => out.push_str(&m.value),
            Node::Image(img) => out.push_str(&img.alt),
            Node::Break(_) => out.push(' '),
            _ => node.children().into_iter().flatten().for_each(|child| push(child, out)),
        }
    }
    fn push_plain(text: &str, out: &mut String) {
        let mut at = 0;
        for p in inline::find_patterns(text) {
            out.push_str(&text[at..p.open.start]);
            match p.emoji {
                Some(emoji) => out.push_str(emoji),
                None => out.push_str(&text[p.open.end..p.close.start]),
            }
            at = p.close.end;
        }
        out.push_str(&text[at..]);
    }
    let mut out = String::new();
    push(node, &mut out);
    out.replace('\n', " ").trim().to_string()
}

/// 渲染前对源码做的改动：编辑区额外认的行内写法换成 HTML、软换行换成 `<br>`、给标题做记号。
struct SourceEdits<'a> {
    md: &'a str,
    edits: Vec<(Range<usize>, String)>,
    headings: Vec<MdHeading>,
}

impl SourceEdits<'_> {
    fn visit(&mut self, node: &Node, first_in_quote: bool) {
        match node {
            Node::Heading(h) => self.mark_heading(node, &h.children),
            // 直接写出来的网址里的 `==`、`^` 是网址的一部分
            Node::Link(link) => {
                let source = link.position.as_ref().and_then(|p| self.md.get(p.start.offset..));
                if !source.is_some_and(|s| s.starts_with('[')) {
                    return;
                }
            }
            // `[文字]` 本身就是引用的名字，改了就对不上定义
            Node::LinkReference(link) if link.reference_kind != ReferenceKind::Full => return,
            _ => {}
        }
        let Some(children) = node.children() else {
            return;
        };
        for (i, child) in children.iter().enumerate() {
            if let Node::Text(text) = child {
                let marker_line = first_in_quote && i == 0 && starts_with_alert_marker(&text.value);
                let after_break = i > 0 && matches!(&children[i - 1], Node::Html(h) if inline::is_br(&h.value));
                self.text(text, marker_line || (after_break && text.value.starts_with('\n')));
            } else {
                self.visit(child, i == 0 && matches!(node, Node::Blockquote(_)));
            }
        }
    }

    fn mark_heading(&mut self, node: &Node, children: &[Node]) {
        let Some(end) = children.last().and_then(|c| c.position()).map(|p| p.end.offset) else {
            return;
        };
        // 末尾是反斜杠时隔一个空格，免得把记号的 `<` 转义掉
        let gap = if self.md[..end].ends_with('\\') { " " } else { "" };
        self.edits.push((end..end, format!("{gap}{HEADING_MARK}{}-->", self.headings.len())));
        self.headings.push(MdHeading { raw: node.to_string(), title: heading_title(node) });
    }

    /// 逐行处理，续行跳过 `>` 前缀和缩进，避免破坏引用块的结构
    fn text(&mut self, text: &markdown::mdast::Text, mut keep_newline: bool) {
        let Some(pos) = &text.position else {
            return;
        };
        let Some(raw) = self.md.get(pos.start.offset..pos.end.offset) else {
            return;
        };
        let mut at = pos.start.offset;
        for (i, line) in raw.split('\n').enumerate() {
            if i > 0 {
                // 编辑区里换行就是换行，不并成一行
                if !std::mem::take(&mut keep_newline) {
                    self.edits.push((at - 1..at - 1, "<br>".into()));
                }
            }
            let body = if i > 0 { line.trim_start_matches([' ', '\t', '>']) } else { line };
            self.patterns(at + line.len() - body.len(), body);
            at += line.len() + 1;
        }
    }

    fn patterns(&mut self, at: usize, line: &str) {
        for p in inline::find_patterns(line) {
            let open = at + p.open.start..at + p.open.end;
            let close = at + p.close.start..at + p.close.end;
            let tag = match p.kind {
                Kind::Highlight => "mark",
                Kind::Sup => "sup",
                Kind::Emoji => {
                    if let Some(emoji) = p.emoji {
                        self.edits.push((open.start..close.end, emoji.into()));
                    }
                    continue;
                }
                _ => continue,
            };
            self.edits.push((open, format!("<{tag}>")));
            self.edits.push((close, format!("</{tag}>")));
        }
    }

    fn apply(mut self) -> (String, Vec<MdHeading>) {
        self.edits.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::with_capacity(self.md.len() + self.edits.len() * 8);
        let mut at = 0;
        for (range, with) in self.edits {
            if range.start >= at {
                out.push_str(&self.md[at..range.start]);
                out.push_str(&with);
                at = range.end;
            }
        }
        out.push_str(&self.md[at..]);
        (out, self.headings)
    }
}

/// `[!NOTE]` 这样的提示块标记开头：标记后面的换行只是分隔，不算正文里的换行
fn starts_with_alert_marker(text: &str) -> bool {
    text.starts_with("[!") && text.find(']').is_some_and(|end| AlertKind::parse_tag(&text[..=end]).is_some())
}

/// 标题锚点：小写，空白变 `-`，只留字母数字（含中文）和 `-` `_`，重名加序号。
pub(crate) fn slugify(title: &str, used: &mut Vec<String>) -> String {
    let mut slug: String = title
        .trim()
        .chars()
        .filter_map(|c| {
            if c.is_whitespace() {
                Some('-')
            } else if c.is_alphanumeric() || c == '-' || c == '_' {
                Some(c.to_lowercase().next().unwrap_or(c))
            } else {
                None
            }
        })
        .collect();
    if slug.is_empty() {
        slug = "section".to_string();
    }
    let base = slug.clone();
    let mut n = 1;
    while used.contains(&slug) {
        slug = format!("{base}-{n}");
        n += 1;
    }
    used.push(slug.clone());
    slug
}

/// 把 `open … close` 包着的片段交给 `f` 换掉；`f` 返回 None 时原样保留。
fn replace_wrapped(
    html: &str,
    open: &str,
    close: &str,
    mut f: impl FnMut(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(open) {
        let body_start = at + open.len();
        let Some(rel_end) = rest[body_start..].find(close) else {
            break;
        };
        let body_end = body_start + rel_end;
        out.push_str(&rest[..at]);
        match f(&rest[body_start..body_end]) {
            Some(replacement) => out.push_str(&replacement),
            None => out.push_str(&rest[at..body_end + close.len()]),
        }
        rest = &rest[body_end + close.len()..];
    }
    out.push_str(rest);
    out
}

/// 把所有剩余带语言标识的 `<pre><code class="language-...">…</code></pre>` 用 `crate::markdown::highlight` 上色。
/// 在代码块顶部放一行浅色语言标签，再输出带内联 `style="color:#..."` 的代码。
fn highlight_code_blocks(html: &str, dark: bool) -> String {
    const PREFIX: &str = "<pre><code class=\"language-";
    const CLOSE: &str = "</code></pre>";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(PREFIX) {
        let lang_start = at + PREFIX.len();
        let Some(quote_rel) = rest[lang_start..].find("\">") else {
            break;
        };
        let lang_end = lang_start + quote_rel;
        let body_start = lang_end + 2;
        let Some(close_rel) = rest[body_start..].find(CLOSE) else {
            break;
        };
        let body_end = body_start + close_rel;
        out.push_str(&rest[..at]);

        let class_tail = &rest[lang_start..lang_end];
        let raw_lang = unescape_html(class_tail.split_whitespace().next().unwrap_or(""));
        let raw_code = unescape_html(&rest[body_start..body_end]);
        let highlighted = highlight::highlight_html(&raw_lang, &raw_code, dark);
        let display_lang = lang::lookup(&raw_lang)
            .map(|spec| spec.label.to_string())
            .unwrap_or_else(|| raw_lang.clone());
        let is_plain = display_lang.is_empty()
            || display_lang.eq_ignore_ascii_case("plain text")
            || raw_lang.eq_ignore_ascii_case("text")
            || raw_lang.eq_ignore_ascii_case("plaintext");

        out.push_str("<pre>");
        if !is_plain {
            let _ = write!(out, "<div class=\"code-lang\">{}</div>", escape_html(&display_lang));
        }
        let _ = write!(
            out,
            "<code class=\"language-{class_tail}\">{highlighted}</code></pre>"
        );
        rest = &rest[body_end + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// 属性 `name` 的值在标签里的位置（不含引号）。标签须已经过 [`sanitize_exported_html`]，带值的属性都有引号。
fn attr_value(tag: &str, name: &str) -> Option<Range<usize>> {
    let bytes = tag.as_bytes();
    let mut i = tag.find(|c: char| c.is_ascii_whitespace())?;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() || matches!(bytes[i], b'/' | b'>') {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>') {
            i += 1;
        }
        let matched = tag[start..i].eq_ignore_ascii_case(name);
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        let quote = *bytes.get(i + 1)?;
        if !matches!(quote, b'"' | b'\'') {
            i += 1;
            continue;
        }
        let end = i + 2 + tag[i + 2..].find(quote as char)?;
        if matched {
            return Some(i + 2..end);
        }
        i = end + 1;
    }
    None
}

/// 从 `<` 起的整个标签的长度，引号里的 `>` 不算结尾
fn tag_len(html: &str) -> Option<usize> {
    let mut quote = None;
    for (i, b) in html.bytes().enumerate() {
        match (quote, b) {
            (Some(q), _) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'>') => return Some(i + 1),
            _ => {}
        }
    }
    None
}

/// 逐个改写名字在 `names` 里的开始标签，标签名不分大小写；`f` 返回 None 时原样保留。
fn rewrite_tags(html: &str, names: &[&str], mut f: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(html.len());
    let mut copied = 0;
    let mut from = 0;
    while let Some(at) = html[from..].find('<').map(|rel| from + rel) {
        from = at + 1;
        let is_target = names.iter().any(|name| {
            html.as_bytes().get(from..from + name.len()).is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()))
                && html.as_bytes().get(from + name.len()).is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'))
        });
        if !is_target {
            continue;
        }
        let Some(len) = tag_len(&html[at..]) else {
            break;
        };
        from = at + len;
        if let Some(new) = f(&html[at..from]) {
            out.push_str(&html[copied..at]);
            out.push_str(&new);
            copied = from;
        }
    }
    out.push_str(&html[copied..]);
    out
}

fn local_image_data_uri(raw_src: &str, scope: &ExportScope) -> Option<String> {
    let (_, bytes) = scope.read_image(raw_src)?;
    let mime = match image::guess_format(&bytes) {
        Ok(fmt) => fmt.to_mime_type(),
        Err(_) if looks_like_svg_bytes(&bytes) => "image/svg+xml",
        Err(_) => return None,
    };
    Some(format!("data:{mime};base64,{}", base64_encode(&bytes)))
}

/// 导出后还能用的图片地址：网络图片、内嵌图片，和相对文档的路径。
/// 本机绝对路径换台电脑就失效，还会带出用户名；`//主机/…` 会让浏览器去连网络共享。
fn is_portable_image_src(src: &str) -> bool {
    let src = src.trim();
    let lower = src.to_ascii_lowercase();
    if ["http:", "https:", "data:"].iter().any(|scheme| lower.starts_with(scheme)) {
        return true;
    }
    let scheme_end = src.find(':').filter(|&i| !src[..i].contains(['/', '\\', '?', '#']));
    !src.starts_with(['/', '\\']) && scheme_end.is_none()
}

/// 本地图片换成 `data:` URI，单文件 HTML 移到别处、离屏打印 PDF 时都不丢图；
/// 放不进去的用说明文字或文件名占位。
fn inline_local_images(html: &str, scope: &ExportScope) -> String {
    rewrite_tags(html, &["img", "source"], |tag| {
        // `<picture>` 里的 `<source srcset>` 会顶替 `<img>`，也要内嵌
        let is_img = tag.as_bytes()[1].eq_ignore_ascii_case(&b'i');
        let value = attr_value(tag, if is_img { "src" } else { "srcset" })?;
        let src = unescape_html(&tag[value.clone()]);
        if let Some(uri) = local_image_data_uri(&src, scope) {
            return Some(format!("{}{uri}{}", &tag[..value.start], &tag[value.end..]));
        }
        if !is_img || src.to_ascii_lowercase().starts_with("http") || src.starts_with("data:") {
            return None;
        }
        let kept = if is_portable_image_src(&src) { value.clone() } else { value.start..value.start };
        let mut new = format!("{}{}{}", &tag[..value.start], &tag[kept], &tag[value.end..]);
        let name = escape_html(&file_name_of(&src));
        match attr_value(&new, "alt") {
            Some(alt) if alt.is_empty() => new.insert_str(alt.start, &name),
            None => new.insert_str("<img".len(), &format!(" alt=\"{name}\"")),
            Some(_) => {}
        }
        Some(new)
    })
}

/// PDF 里只留得住网址、邮箱、电话和文内跳转；指向其他文档的相对链接会被浏览器补成本机临时目录的
/// `file:///C:/Users/…`，点不开还带出用户名，所以去掉链接只留文字。
fn drop_unreachable_links(html: &str) -> String {
    let mut ids = std::collections::HashSet::new();
    let mut from = 0;
    while let Some(at) = html[from..].find(" id=").map(|rel| from + rel + 4) {
        from = at;
        if let Some(quote @ (b'"' | b'\'')) = html.as_bytes().get(at)
            && let Some(len) = html[at + 1..].find(*quote as char)
        {
            ids.insert(unescape_html(&html[at + 1..at + 1 + len]));
        }
    }
    rewrite_tags(html, &["a", "area"], |tag| {
        let value = attr_value(tag, "href")?;
        let href = unescape_html(&tag[value.clone()]);
        let lower = href.trim().to_ascii_lowercase();
        let reachable = match href.trim().strip_prefix('#') {
            Some(id) => ids.contains(id) || ids.contains(&crate::media::image_cache::percent_decode_utf8(id)),
            None => ["http://", "https://", "mailto:", "tel:"].iter().any(|scheme| lower.starts_with(scheme)),
        };
        // `href="` 前面连同空格一起去掉
        (!reachable).then(|| format!("{}{}", tag[..value.start - "href=\"".len()].trim_end(), &tag[value.end + 1..]))
    })
}

/// 把 GitHub 提示块（含可选自定义 Emoji，如 `> [!TIP] 🚀`，大小写不敏感）转换成带语义 class 的 callout HTML。
fn transform_alerts(html: &str) -> String {
    const PREFIX: &str = "<blockquote>\n<p>[!";
    let mut rebuilt = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(PREFIX) {
        rebuilt.push_str(&rest[..at]);
        let after_prefix = &rest[at + PREFIX.len()..];
        let matched = AlertKind::ALL.iter().copied().find_map(|kind| {
            let label = kind.label();
            let marker_len = label.len() + 1; // `{LABEL}]`
            let head = after_prefix.get(..marker_len)?;
            if head[..label.len()].eq_ignore_ascii_case(label) && head.as_bytes()[label.len()] == b']' {
                Some((kind, &after_prefix[marker_len..]))
            } else {
                None
            }
        });
        let Some((kind, after)) = matched else {
            rebuilt.push_str(PREFIX);
            rest = after_prefix;
            continue;
        };
        let label = kind.label();
        let cls = format!("alert-{}", label.to_ascii_lowercase());
        // 仅匹配完整的标记（后接空白、换行或 `</p>`）
        let next_ch = after.chars().next();
        if !matches!(next_ch, Some(' ' | '\t' | '\n' | '<') | None) {
            rebuilt.push_str(&rest[at..at + PREFIX.len() + label.len() + 1]);
            rest = after;
            continue;
        }
        // 提取可选自定义 Emoji（如 `[!TIP] 🚀\n正文`）
        let trimmed_inline = after.trim_start_matches([' ', '\t']);
        let first_line_end = trimmed_inline
            .find(['\n', '<'])
            .unwrap_or(trimmed_inline.len());
        let first_token = trimmed_inline[..first_line_end].trim();
        let (title_html, body_rest) = if !first_token.is_empty()
            && crate::markdown::emoji::is_single_emoji(first_token)
        {
            let consumed = &trimmed_inline[first_line_end..];
            let consumed = consumed.strip_prefix('\n').unwrap_or(consumed);
            (format!("{} {label}", escape_html(first_token)), consumed)
        } else {
            let consumed = after.strip_prefix('\n').unwrap_or(after);
            (label.to_string(), consumed)
        };
        let _ = write!(
            rebuilt,
            "<blockquote class=\"alert {cls}\">\n<p class=\"alert-title\">{title_html}</p><p>"
        );
        rest = body_rest;
    }
    rebuilt.push_str(rest);
    rebuilt
}

/// HTML 标题 `<h2>…</h2>` 的文字
fn html_heading_title(html: &str) -> String {
    let mut title = String::new();
    if let Some(HtmlBlock::Heading { inlines, .. }) = html_ast::parse_html_block(html).first() {
        for it in inlines {
            match it {
                HtmlInline::Text { text, .. } => title.push_str(text),
                HtmlInline::Image { img, .. } => title.push_str(&img.alt),
                HtmlInline::Break => title.push(' '),
            }
        }
    }
    title.trim().to_string()
}

fn heading_depth(html: &str) -> Option<u8> {
    match html.as_bytes() {
        [b'<', b'h' | b'H', depth @ b'1'..=b'6', next, ..] if *next == b'>' || next.is_ascii_whitespace() => Some(depth - b'0'),
        _ => None,
    }
}

/// 按标题在页面里实际出现的顺序加上锚点，并收集成目录：Markdown 标题靠记号认，其余的是 HTML 标题。
fn anchor_headings(body: &str, md_headings: &[MdHeading], for_pdf: bool) -> (String, Vec<ExportHeading>) {
    let mut out = String::with_capacity(body.len() + md_headings.len() * 64);
    let mut headings: Vec<ExportHeading> = Vec::new();
    let mut used = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(rest.len(), |end| end + 3);
            if !rest.starts_with(HEADING_MARK) {
                out.push_str(&rest[..end]);
            }
            rest = &rest[end..];
            continue;
        }
        let parsed = heading_depth(rest).and_then(|depth| {
            let open_len = tag_len(rest)?;
            let len = rest[open_len..].bytes().zip(open_len..).find_map(|(b, i)| {
                (b == b'<' && rest.as_bytes().get(i + 1..i + 3).is_some_and(|n| n.eq_ignore_ascii_case(b"/h"))).then_some(i)
            })?;
            let inner = &rest[open_len..len];
            // 没闭合的 `<h2>` 会一直连到下一个标题，不算
            let nested = inner.match_indices('<').any(|(i, _)| heading_depth(&inner[i..]).is_some());
            (!nested).then_some((depth, &rest[1..open_len - 1], inner))
        });
        let Some((depth, open_tag, inner)) = parsed else {
            out.push('<');
            rest = &rest[1..];
            continue;
        };
        let consumed = open_tag.len() + 2 + inner.len();
        let marked = inner.find(HEADING_MARK).and_then(|start| {
            let digits = &inner[start + HEADING_MARK.len()..];
            let len = digits.find("-->")?;
            let heading = md_headings.get(digits[..len].parse::<usize>().ok()?)?;
            Some((heading, start..start + HEADING_MARK.len() + len + 3))
        });
        let own_id = extract_html_id_attr(open_tag);
        let (raw, title, inner) = match marked {
            Some((heading, mark)) => (
                heading.raw.clone(),
                heading.title.clone(),
                format!("{}{}", inner[..mark.start].trim_end(), &inner[mark.end..]),
            ),
            None => {
                let title = html_heading_title(&format!("{}</h{depth}>", &rest[..consumed]));
                (title.clone(), title, inner.to_string())
            }
        };
        rest = &rest[consumed..];
        // 空标题没有可显示的目录项；脚注区自带的标题是给读屏软件的
        if title.is_empty() || own_id.as_deref() == Some("footnote-label") {
            let _ = write!(out, "<{open_tag}>{inner}");
            continue;
        }
        let slug = slugify(&raw, &mut used);
        let pdf_anchor = format!("plume-pdf-h{}", headings.len());
        let _ = write!(out, "<{open_tag}");
        // 标题自带 id 时目录跟着用它，否则跳不过去
        let slug = own_id.unwrap_or_else(|| {
            let _ = write!(out, " id=\"{}\"", escape_html(&slug));
            slug
        });
        out.push('>');
        if for_pdf {
            let _ = write!(out, "<span id=\"{pdf_anchor}\"></span>");
        }
        out.push_str(&inner);
        headings.push(ExportHeading { depth, title, slug, pdf_anchor });
    }
    out.push_str(rest);
    (out, headings)
}

fn toc_html(headings: &[ExportHeading]) -> String {
    let mut toc = String::from("<nav class=\"toc\"><ul>");
    for h in headings {
        let _ = write!(
            toc,
            "<li class=\"toc-h{}\"><a href=\"#{}\">{}</a></li>",
            h.depth,
            escape_html(&h.slug),
            escape_html(&h.title)
        );
    }
    toc.push_str("</ul></nav>");
    toc
}

/// 换掉语言是 `langs` 之一的代码块，语言名不分大小写（和编辑区一致）；`f` 返回 None 时原样保留。
fn replace_code_blocks(html: &str, langs: &[&str], mut f: impl FnMut(&str) -> Option<String>) -> String {
    const OPEN: &str = "<pre><code class=\"language-";
    const CLOSE: &str = "</code></pre>";
    let mut out = String::with_capacity(html.len());
    let mut copied = 0;
    let mut from = 0;
    while let Some(at) = html[from..].find(OPEN).map(|rel| from + rel) {
        from = at + OPEN.len();
        let Some(lang_end) = html[from..].find("\">").map(|rel| from + rel) else {
            break;
        };
        if !langs.iter().any(|lang| html[from..lang_end].eq_ignore_ascii_case(lang)) {
            continue;
        }
        let Some(end) = html[lang_end..].find(CLOSE).map(|rel| lang_end + rel) else {
            break;
        };
        from = end + CLOSE.len();
        if let Some(new) = f(&unescape_html(&html[lang_end + 2..end])) {
            out.push_str(&html[copied..at]);
            out.push_str(&new);
            copied = from;
        }
    }
    out.push_str(&html[copied..]);
    out
}

fn extract_html_id_attr(open_tag: &str) -> Option<String> {
    let bytes = open_tag.as_bytes();
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if bytes[i].is_ascii_whitespace()
            && (bytes[i + 1] == b'i' || bytes[i + 1] == b'I')
            && (bytes[i + 2] == b'd' || bytes[i + 2] == b'D')
        {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'=') {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some(&q @ (b'"' | b'\'')) = bytes.get(j) {
                    let val_start = j + 1;
                    if let Some(rel_end) = open_tag[val_start..].find(q as char) {
                        let val = unescape_html(&open_tag[val_start..val_start + rel_end]);
                        if !val.is_empty() {
                            return Some(val);
                        }
                    }
                } else if j < bytes.len() {
                    let val_start = j;
                    while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                        j += 1;
                    }
                    let val = unescape_html(&open_tag[val_start..j]);
                    if !val.is_empty() {
                        return Some(val);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn render_body_and_headings(
    markdown: &str,
    dark: bool,
    scope: &ExportScope,
    for_pdf: bool,
) -> (String, Vec<ExportHeading>) {
    // 统一 CRLF -> LF，确保 Windows 文档的文本节点切片与 mdast 偏移精确对齐
    let normalized_md;
    let md = if markdown.contains('\r') {
        normalized_md = markdown.replace("\r\n", "\n").replace('\r', "\n");
        normalized_md.as_str()
    } else {
        markdown
    };
    // 轮播图没法在纸上翻页：各页按顺序排开
    let expanded = crate::markdown::carousel::expand_for_export(md, &parse_options(md));
    let md = expanded.as_ref();
    let parse = parse_options(md);
    let tree = markdown::to_mdast(md, &parse).ok();
    let mut edits = SourceEdits { md, edits: Vec::new(), headings: Vec::new() };
    if let Some(tree) = &tree {
        edits.visit(tree, false);
    }
    let (source, md_headings) = edits.apply();
    let options = markdown::Options {
        parse,
        compile: markdown::CompileOptions {
            allow_dangerous_html: true,
            gfm_tagfilter: true,
            // 图片地址全放行，由下面的清理和内嵌两步把关；默认会把 `C:/…`、`file:`、`data:` 清空
            allow_any_img_src: true,
            ..markdown::CompileOptions::gfm()
        },
    };
    let mut body = markdown::to_html_with_options(&source, &options)
        .unwrap_or_else(|_| format!("<pre>{}</pre>", escape_html(md)));
    // 清除原生 HTML 中的事件处理器（on*）、危险协议（javascript:/vbscript:/data:text/html）与高危嵌入标签，防御导出 HTML 存储型 XSS
    body = sanitize_exported_html(&body, for_pdf);

    let headings;
    (body, headings) = anchor_headings(&body, &md_headings, for_pdf);
    body = body.replace("<p>[TOC]</p>", &toc_html(&headings));

    // 公式：现排成 SVG，写错的保留源码
    body = replace_wrapped(
        &body,
        "<pre><code class=\"language-math math-display\">",
        "</code></pre>",
        |tex| {
            let svg = mermaid_engine::math_svg_for_export(&unescape_html(tex), true)?;
            Some(format!("<div class=\"math-display\">{svg}</div>"))
        },
    );
    body = replace_wrapped(
        &body,
        "<code class=\"language-math math-inline\">",
        "</code>",
        |tex| mermaid_engine::math_svg_for_export(&unescape_html(tex), false),
    );
    // Mermaid：内嵌矢量图；每张图的 id 换成唯一的，免得样式串到别的图上
    let mut diagram = 0;
    body = replace_code_blocks(&body, &["mermaid"], |src| {
        if !for_pdf && let Some(figure) = playable_figure(src, dark, diagram + 1, scope.locale) {
            diagram += 1;
            return Some(figure);
        }
        let svg = mermaid_engine::mermaid_svg_for_export(src, dark)?;
        diagram += 1;
        Some(format!("<figure class=\"mermaid\">{}</figure>", unique_svg_ids(&svg, diagram)))
    });
    // 白板（Excalidraw）：导出为内嵌矢量 SVG，独立 HTML / PDF 离线清晰可读；有效空白板静默吞掉不泄露 JSON
    body = replace_code_blocks(&body, &["excalidraw", "whiteboard"], |src| {
        match crate::whiteboard::export_svg_for_document(src, true) {
            crate::whiteboard::DocumentSvgExport::Svg(svg) => {
                diagram += 1;
                Some(format!("<figure class=\"mermaid\">{}</figure>", unique_svg_ids(&svg, diagram)))
            }
            crate::whiteboard::DocumentSvgExport::Empty => Some(String::new()),
            crate::whiteboard::DocumentSvgExport::Invalid => None,
        }
    });

    // 其余带语言标识的代码块：用与编辑器同一套语法高亮着色
    body = highlight_code_blocks(&body, dark);
    // 本地图片自动转 data URI（导出 HTML 独立便携，WebView2 打印 PDF 也能正常出图）
    body = inline_local_images(&body, scope);
    // 将 GitHub 提示块（含可选自定义 Emoji）转换成带语义 class 的 callout 样式
    body = transform_alerts(&body);
    if for_pdf {
        body = drop_unreachable_links(&body);
    }
    (body, headings)
}

#[cfg(test)]
pub fn markdown_to_html_body(markdown: &str, dark: bool) -> String {
    markdown_to_html_body_with_base(markdown, dark, None)
}

#[cfg(test)]
pub fn markdown_to_html_body_with_base(
    markdown: &str,
    dark: bool,
    base_dir: Option<&Path>,
) -> String {
    render_body_and_headings(markdown, dark, &ExportScope::new(base_dir), false).0
}

/// 解码常见 HTML 实体（含十进制/十六进制数字字符引用），用于检测 `java&#x09;script:` 等混淆协议。
fn decode_html_attr_entities(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(semi_rel) = raw[i + 1..].find(';')
            && semi_rel <= 12
        {
            let entity = &raw[i + 1..i + 1 + semi_rel];
            let decoded = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else if entity.eq_ignore_ascii_case("colon") {
                Some(':')
            } else if entity.eq_ignore_ascii_case("tab") {
                Some('\t')
            } else if entity.eq_ignore_ascii_case("newline") {
                Some('\n')
            } else if entity.eq_ignore_ascii_case("amp") {
                Some('&')
            } else if entity.eq_ignore_ascii_case("quot") {
                Some('"')
            } else if entity.eq_ignore_ascii_case("apos") {
                Some('\'')
            } else {
                None
            };
            if let Some(ch) = decoded {
                out.push(ch);
                i += semi_rel + 2;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_safe_export_url(tag: &str, attr: &str, raw_val: &str) -> bool {
    let decoded = decode_html_attr_entities(raw_val);
    let compact: String = decoded
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_whitespace())
        .collect();
    if compact.is_empty() {
        // 空的 `href` 点了会跳回页面自己
        return attr != "href";
    }
    let Some(colon) = compact.find(':') else {
        return true;
    };
    // 冒号之前出现 `/`, `?`, `#` 说明是相对路径/查询/锚点，不是 URI scheme
    if compact[..colon].contains(['/', '?', '#']) {
        return true;
    }
    let scheme = compact[..colon].to_ascii_lowercase();
    if matches!(scheme.as_str(), "http" | "https" | "mailto" | "tel") {
        return true;
    }
    // 允许媒体 `src` 使用本地盘符路径（`C:/...`）与 `file:`（后续由 `inline_local_images` 按允许目录校验内联）
    let is_media_src = attr == "src" && matches!(tag, "img" | "video" | "audio" | "source");
    if is_media_src && (scheme == "file" || (scheme.len() == 1 && scheme.as_bytes()[0].is_ascii_alphabetic())) {
        return true;
    }
    if scheme == "data" {
        let lower = compact.to_ascii_lowercase();
        // `<img>` 里的 SVG 不会执行脚本，别处（如链接）的会
        if tag == "img" && attr == "src" && lower.starts_with("data:image/svg+xml") {
            return true;
        }
        return matches!(
            lower.as_str(),
            s if s.starts_with("data:image/png;")
                || s.starts_with("data:image/jpeg;")
                || s.starts_with("data:image/jpg;")
                || s.starts_with("data:image/gif;")
                || s.starts_with("data:image/webp;")
                || s.starts_with("data:image/bmp;")
                || s.starts_with("data:image/x-icon;")
                || s.starts_with("data:image/ico;")
        );
    }
    false
}

fn is_dangerous_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "base"
            | "meta"
            | "link"
            | "style"
            | "template"
            | "foreignobject"
    )
}

/// `open_details`：把折叠块都展开（PDF 里点不开，不展开正文就没了）
fn sanitize_exported_html(html: &str, open_details: bool) -> String {
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map_or(bytes.len(), |rel| i + rel);
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }
        // HTML 注释原样保留
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |rel| i + 4 + rel + 3);
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        // 找到当前标签结束的 `>`（跳过引号内字符）
        let mut j = i + 1;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() {
            out.push_str(&html[i..]);
            break;
        }
        let inner = &html[i + 1..j];
        let trimmed = inner.trim_start();
        let is_close = trimmed.starts_with('/');
        let after_slash = if is_close { trimmed[1..].trim_start() } else { trimmed };
        let name_len = after_slash
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'_'))
            .count();
        if name_len == 0 {
            out.push_str(&html[i..=j]);
            i = j + 1;
            continue;
        }
        let tag_raw = &after_slash[..name_len];
        let tag_lower = tag_raw.to_ascii_lowercase();
        if is_dangerous_html_tag(&tag_lower) {
            out.push_str("&lt;");
            out.push_str(&html[i + 1..=j]);
            i = j + 1;
            continue;
        }
        if is_close {
            out.push_str(&html[i..=j]);
            i = j + 1;
            continue;
        }
        let mut rest = &after_slash[name_len..];
        let self_close = rest.trim_end().ends_with('/');
        if self_close {
            rest = rest.trim_end().strip_suffix('/').unwrap_or(rest);
        }
        out.push('<');
        out.push_str(tag_raw);
        // 逐个解析属性，过滤事件处理器与危险 URI
        let mut pos = 0;
        let rb = rest.as_bytes();
        while pos < rb.len() {
            while pos < rb.len() && rb[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= rb.len() {
                break;
            }
            let attr_start = pos;
            while pos < rb.len()
                && !rb[pos].is_ascii_whitespace()
                && !matches!(rb[pos], b'=' | b'/' | b'>')
            {
                pos += 1;
            }
            let attr_raw = &rest[attr_start..pos];
            if attr_raw.is_empty() {
                pos += 1;
                continue;
            }
            let mut ws = pos;
            while ws < rb.len() && rb[ws].is_ascii_whitespace() {
                ws += 1;
            }
            let (has_val, val_raw, quote_char) = if ws < rb.len() && rb[ws] == b'=' {
                pos = ws + 1;
                while pos < rb.len() && rb[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < rb.len() && (rb[pos] == b'"' || rb[pos] == b'\'') {
                    let q = rb[pos];
                    pos += 1;
                    let vstart = pos;
                    while pos < rb.len() && rb[pos] != q {
                        pos += 1;
                    }
                    let v = &rest[vstart..pos];
                    if pos < rb.len() {
                        pos += 1;
                    }
                    (true, v, Some(q as char))
                } else {
                    let vstart = pos;
                    while pos < rb.len() && !rb[pos].is_ascii_whitespace() {
                        pos += 1;
                    }
                    (true, &rest[vstart..pos], None)
                }
            } else {
                (false, "", None)
            };
            let attr_lower = attr_raw.to_ascii_lowercase();
            if open_details && tag_lower == "details" && attr_lower == "open" {
                continue;
            }
            if attr_lower.starts_with("on") || matches!(attr_lower.as_str(), "srcdoc" | "formaction") {
                continue;
            }
            let is_url_attr = matches!(
                attr_lower.as_str(),
                "href" | "src" | "xlink:href" | "action" | "poster" | "data" | "background"
            );
            if is_url_attr && has_val && !is_safe_export_url(&tag_lower, &attr_lower, val_raw) {
                continue;
            }
            out.push(' ');
            out.push_str(attr_raw);
            if has_val {
                out.push('=');
                match quote_char {
                    Some(q) => {
                        out.push(q);
                        out.push_str(val_raw);
                        out.push(q);
                    }
                    None => {
                        out.push('"');
                        out.push_str(&escape_html(val_raw));
                        out.push('"');
                    }
                }
            }
        }
        if open_details && tag_lower == "details" {
            out.push_str(" open");
        }
        if self_close {
            out.push_str(" /");
        }
        out.push('>');
        i = j + 1;
    }
    out
}

/// 给内嵌 SVG 里的全部 `id="..."` 加上按文档唯一的 `plume-svg-{n}-` 前缀，并同步重写
/// `url(#...)`、`href="#..."`、`xlink:href="#..."` 及 `<style>` 里的 `#id` 选择器，
/// 避免同一导出文档中多张 Mermaid（固定 `<marker id="cls-triangle">` 等）或多张白板（`<mask id="label-edge-0">` 等）串图。
fn unique_svg_ids(svg: &str, n: usize) -> String {
    use std::collections::HashMap;

    let mut ids: HashMap<String, String> = HashMap::new();
    let bytes = svg.as_bytes();
    let mut i = 0;
    while i + 5 < bytes.len() {
        if bytes[i].is_ascii_whitespace() && svg[i + 1..].starts_with("id=\"") {
            let start = i + 5;
            if let Some(end_rel) = svg[start..].find('"') {
                let id = &svg[start..start + end_rel];
                if !id.is_empty() && !ids.contains_key(id) {
                    ids.insert(id.to_string(), format!("plume-svg-{n}-{id}"));
                }
                i = start + end_rel + 1;
                continue;
            }
        }
        i += 1;
    }
    if ids.is_empty() {
        return svg.to_string();
    }

    let is_css_id_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    let mut out = String::with_capacity(svg.len() + ids.len() * 32);
    let mut pos = 0;
    let mut in_style = false;
    while pos < bytes.len() {
        if !in_style && svg[pos..].starts_with("<style") {
            if let Some(gt) = svg[pos..].find('>') {
                out.push_str(&svg[pos..pos + gt + 1]);
                pos += gt + 1;
                in_style = true;
                continue;
            }
        } else if in_style && svg[pos..].starts_with("</style>") {
            out.push_str("</style>");
            pos += 8;
            in_style = false;
            continue;
        }

        if in_style {
            if bytes[pos] == b'#' {
                let id_start = pos + 1;
                let mut id_end = id_start;
                while id_end < bytes.len() && is_css_id_char(bytes[id_end]) {
                    id_end += 1;
                }
                if id_end > id_start
                    && let Some(mapped) = ids.get(&svg[id_start..id_end])
                {
                    out.push('#');
                    out.push_str(mapped);
                    pos = id_end;
                    continue;
                }
            }
            let ch = svg[pos..].chars().next().unwrap();
            out.push(ch);
            pos += ch.len_utf8();
            continue;
        }

        // 1. 属性定义 ` id="..."`
        if bytes[pos].is_ascii_whitespace()
            && svg[pos + 1..].starts_with("id=\"")
            && let Some(end_rel) = svg[pos + 5..].find('"')
        {
            let id = &svg[pos + 5..pos + 5 + end_rel];
            if let Some(mapped) = ids.get(id) {
                out.push(bytes[pos] as char);
                out.push_str("id=\"");
                out.push_str(mapped);
                out.push('"');
                pos += 5 + end_rel + 1;
                continue;
            }
        }

        // 2. `url(#...)` / `url('#...')` / `url("#...")`
        if svg[pos..].starts_with("url(") {
            let mut k = pos + 4;
            let quote = if k < bytes.len() && (bytes[k] == b'\'' || bytes[k] == b'"') {
                let q = bytes[k];
                k += 1;
                Some(q)
            } else {
                None
            };
            if k < bytes.len() && bytes[k] == b'#' {
                let id_start = k + 1;
                let end_char = quote.unwrap_or(b')');
                if let Some(end_rel) = svg[id_start..].find(end_char as char) {
                    let id = &svg[id_start..id_start + end_rel];
                    let after_id = id_start + end_rel;
                    let close_pos = if quote.is_some() {
                        (after_id + 1 < bytes.len() && bytes[after_id + 1] == b')').then_some(after_id + 2)
                    } else {
                        Some(after_id + 1)
                    };
                    if let (Some(mapped), Some(next_pos)) = (ids.get(id), close_pos) {
                        out.push_str("url(");
                        if let Some(q) = quote {
                            out.push(q as char);
                        }
                        out.push('#');
                        out.push_str(mapped);
                        if let Some(q) = quote {
                            out.push(q as char);
                        }
                        out.push(')');
                        pos = next_pos;
                        continue;
                    }
                }
            }
        }

        // 3. `href="#..."`（同时覆盖 `xlink:href="#..."`）
        if svg[pos..].starts_with("href=\"#")
            && let Some(end_rel) = svg[pos + 7..].find('"')
        {
            let id = &svg[pos + 7..pos + 7 + end_rel];
            if let Some(mapped) = ids.get(id) {
                out.push_str("href=\"#");
                out.push_str(mapped);
                out.push('"');
                pos += 7 + end_rel + 1;
                continue;
            }
        }

        let ch = svg[pos..].chars().next().unwrap();
        out.push(ch);
        pos += ch.len_utf8();
    }
    out
}

const PAGE_CSS: &str = include_str!("page.css");
/// 时序图逐步播放，文档里有这种图才写进网页
const PLAYBACK_CSS: &str = include_str!("playback.css");
const PLAYBACK_JS: &str = include_str!("playback.js");

fn build_html_sidebar(headings: &[ExportHeading], locale: Locale) -> (String, String) {
    if headings.is_empty() {
        return (String::new(), String::new());
    }
    let min_depth = headings.iter().map(|h| h.depth).min().unwrap_or(1);
    let mut items = String::with_capacity(headings.len() * 96);
    for h in headings {
        let rel = h.depth.saturating_sub(min_depth).min(5);
        let slug = escape_html(&h.slug);
        let title = escape_html(&h.title);
        let _ = writeln!(
            items,
            "      <li class=\"outline-lv-{rel}\"><a href=\"#{slug}\" data-target=\"{slug}\" title=\"{title}\">{title}</a></li>"
        );
    }
    let outline = locale.text("sidebar_outline");
    let (open, close) = (locale.text("export_outline_open"), locale.text("export_outline_close"));
    let sidebar_html = format!(
        r#"<button class="plume-sidebar-open" id="plume-sidebar-open" type="button" aria-label="{open}" title="{open}"><svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2 4h12M2 8h8M2 12h10"/></svg>{outline}</button>
<div class="plume-sidebar-backdrop" id="plume-sidebar-backdrop"></div>
<aside class="plume-sidebar" id="plume-sidebar" aria-label="{outline}">
  <div class="plume-sidebar-head">
    <span class="plume-sidebar-title">{outline}</span>
    <button class="plume-sidebar-close" id="plume-sidebar-close" type="button" aria-label="{close}" title="{close}"><svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9.5 3.5L5 8l4.5 4.5"/></svg></button>
  </div>
  <nav class="plume-outline">
    <ul>
{items}    </ul>
  </nav>
</aside>
"#
    );
    let sidebar_js = r#"<script>
(function () {
  const body = document.body;
  const openBtn = document.getElementById('plume-sidebar-open');
  const closeBtn = document.getElementById('plume-sidebar-close');
  const backdrop = document.getElementById('plume-sidebar-backdrop');
  const links = Array.from(document.querySelectorAll('.plume-outline a[data-target]'));
  const isNarrow = () => window.innerWidth < 1080;

  if (openBtn) {
    openBtn.addEventListener('click', () => {
      if (isNarrow()) body.classList.add('sidebar-mobile-open');
      else body.classList.remove('sidebar-collapsed');
    });
  }
  const closeSidebar = () => {
    if (isNarrow()) body.classList.remove('sidebar-mobile-open');
    else body.classList.add('sidebar-collapsed');
  };
  if (closeBtn) closeBtn.addEventListener('click', closeSidebar);
  if (backdrop) backdrop.addEventListener('click', () => body.classList.remove('sidebar-mobile-open'));

  const targets = links
    .map((a) => ({ a, el: document.getElementById(a.getAttribute('data-target') || '') }))
    .filter((x) => x.el);

  links.forEach((a) => {
    a.addEventListener('click', () => {
      if (isNarrow()) body.classList.remove('sidebar-mobile-open');
    });
  });

  let raf = 0;
  const syncActive = () => {
    raf = 0;
    if (!targets.length) return;
    let active = targets[0];
    const threshold = 96;
    for (const item of targets) {
      if (item.el.getBoundingClientRect().top <= threshold) active = item;
      else break;
    }
    for (const item of targets) {
      const on = item === active;
      item.a.classList.toggle('active', on);
      if (on && item.a.scrollIntoView) {
        const nav = item.a.closest('.plume-outline');
        if (nav) {
          const r = item.a.getBoundingClientRect();
          const nr = nav.getBoundingClientRect();
          if (r.top < nr.top + 12 || r.bottom > nr.bottom - 12) {
            item.a.scrollIntoView({ block: 'nearest' });
          }
        }
      }
    }
  };
  window.addEventListener('scroll', () => { if (!raf) raf = requestAnimationFrame(syncActive); }, { passive: true });
  syncActive();
})();
</script>"#
        .to_string();
    (sidebar_html, sidebar_js)
}

fn build_pdf_anchor_strip(headings: &[ExportHeading]) -> String {
    if headings.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "<div class=\"plume-pdf-anchors\" aria-hidden=\"true\" style=\"position:absolute;top:0;left:0;font-size:1px;line-height:1px;color:transparent;opacity:0\">",
    );
    for h in headings {
        let _ = write!(out, "<a href=\"#{}\">.</a>", h.pdf_anchor);
    }
    out.push_str("</div>\n");
    out
}

/// 能逐步播放的时序图：图里每一步带编号，播放步骤写在 `data-play` 里
fn playable_figure(src: &str, dark: bool, n: usize, locale: Locale) -> Option<String> {
    let (svg, playback) = mermaid_engine::mermaid_svg_with_steps(src, dark)?;
    let data = escape_html(&playback.to_json(locale).to_string());
    Some(format!("<figure class=\"mermaid\" data-play=\"{data}\">{}</figure>", unique_svg_ids(&svg, n)))
}

/// 播放界面。`solo`：整个网页就是这一张图，打开就播放，不能关
fn build_html_player(locale: Locale, solo: bool) -> String {
    let t = |key| escape_html(locale.text(key));
    let words: String = [
        ("play", t("playback_play")),
        ("pause", t("playback_pause")),
        ("replay", t("playback_replay")),
        ("speed", t("playback_speed")),
        ("slow", t("playback_slow")),
        ("normal", t("playback_speed_normal")),
        ("fast", t("playback_fast")),
        ("count", t("playback_count")),
        ("go-to", t("playback_go_to")),
        ("cases", t("playback_cases")),
        ("open", t("playback_open")),
    ]
    .map(|(name, text)| format!(" data-{name}=\"{text}\""))
    .concat();
    let (solo, close) = if solo {
        (" data-solo", String::new())
    } else {
        ("", format!("\n    <button class=\"plume-play-close\" type=\"button\">{}</button>", t("playback_close")))
    };
    let (cases, controls, prev, next) =
        (t("playback_cases"), t("playback_controls"), t("playback_prev"), t("playback_next"));
    format!(
        r#"<dialog class="plume-play" id="plume-play" tabindex="-1" aria-labelledby="plume-play-title"{words}{solo}>
  <header>
    <h2 class="plume-play-title" id="plume-play-title"></h2>
    <div class="plume-play-cases" role="group" aria-label="{cases}"></div>{close}
  </header>
  <div class="plume-play-stage" tabindex="0"><div class="plume-play-heads" aria-hidden="true"></div></div>
  <footer>
    <div class="plume-play-say"><div aria-live="polite"><p class="plume-play-who"></p><p class="plume-play-what"></p></div><div class="plume-play-data"></div></div>
    <div class="plume-play-bar"></div>
    <div class="plume-play-controls" role="group" aria-label="{controls}">
      <button class="plume-play-prev" type="button">{prev}</button>
      <button class="plume-play-toggle" type="button"></button>
      <button class="plume-play-next" type="button">{next}</button>
      <button class="plume-play-speed" type="button"></button>
      <span class="plume-play-count"></span>
    </div>
  </footer>
</dialog>
"#
    )
}

fn body_has_zoomable_media(body: &str) -> bool {
    if body.contains("<figure class=\"mermaid\"") {
        return true;
    }
    body.as_bytes().windows(4).any(|w| {
        w[0] == b'<'
            && w[1].eq_ignore_ascii_case(&b'i')
            && w[2].eq_ignore_ascii_case(&b'm')
            && w[3].eq_ignore_ascii_case(&b'g')
    })
}

fn build_html_lightbox(locale: Locale) -> (String, &'static str) {
    let zoom_tip = escape_html(locale.text("image_zoom"));
    let zoom_in = escape_html(locale.text("image_zoom_in"));
    let zoom_out = escape_html(locale.text("image_zoom_out"));
    let zoom_fit = escape_html(locale.text("image_zoom_fit"));
    let zoom_actual = escape_html(locale.text("image_zoom_actual"));
    let zoom_reset = escape_html(locale.text("image_zoom_reset"));
    let copy_tip = escape_html(locale.text("copy_image"));
    let copied = escape_html(locale.text("image_copied_notice"));
    let copy_err = match locale {
        Locale::Chinese => "无法导出图片（可能受浏览器跨域或安全策略限制）",
        Locale::English => "Unable to export image (blocked by browser security policy)",
    };
    let dl_tip = escape_html(locale.text("export_download_png"));
    let fs_tip = escape_html(locale.text("image_fullscreen"));
    let exit_fs_tip = escape_html(locale.text("image_exit_fullscreen"));
    let close_tip = escape_html(locale.text("tab_close"));
    let html = format!(
        r#"<div class="plume-lb" id="plume-lb" role="dialog" aria-modal="true" aria-hidden="true" tabindex="-1" data-zoom="{zoom_tip}" data-fs="{fs_tip}" data-exit-fs="{exit_fs_tip}" data-copied="{copied}" data-copy-err="{copy_err}">
  <div class="plume-lb-stage" id="plume-lb-stage"></div>
  <div class="plume-lb-head">
    <div class="plume-lb-meta">
      <span class="plume-lb-title" id="plume-lb-title"></span>
      <span class="plume-lb-dims" id="plume-lb-dims"></span>
    </div>
    <div class="plume-lb-actions">
      <button class="plume-lb-btn" id="plume-lb-copy" type="button" aria-label="{copy_tip}" title="{copy_tip}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg></button>
      <button class="plume-lb-btn" id="plume-lb-dl" type="button" aria-label="{dl_tip}" title="{dl_tip}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg></button>
      <button class="plume-lb-btn" id="plume-lb-fs" type="button" aria-label="{fs_tip}" title="{fs_tip}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="15 3 21 3 21 9"/><polyline points="9 21 3 21 3 15"/><line x1="21" y1="3" x2="14" y2="10"/><line x1="3" y1="21" x2="10" y2="14"/></svg></button>
      <button class="plume-lb-btn" id="plume-lb-close" type="button" aria-label="{close_tip}" title="{close_tip}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg></button>
    </div>
  </div>
  <div class="plume-lb-bar">
    <button class="plume-lb-btn" id="plume-lb-out" type="button" aria-label="{zoom_out}" title="{zoom_out}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/><line x1="8" y1="11" x2="14" y2="11"/></svg></button>
    <button class="plume-lb-btn plume-lb-pct" id="plume-lb-pct" type="button" aria-label="{zoom_reset}" title="{zoom_reset}">100%</button>
    <button class="plume-lb-btn" id="plume-lb-in" type="button" aria-label="{zoom_in}" title="{zoom_in}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/><line x1="11" y1="8" x2="11" y2="14"/><line x1="8" y1="11" x2="14" y2="11"/></svg></button>
    <span class="plume-lb-div" aria-hidden="true"></span>
    <button class="plume-lb-btn" id="plume-lb-fit" type="button" aria-label="{zoom_fit}" title="{zoom_fit}"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3m0 18h3a2 2 0 0 0 2-2v-3M3 16v3a2 2 0 0 0 2 2h3"/></svg></button>
    <button class="plume-lb-btn" id="plume-lb-actual" type="button" aria-label="{zoom_actual}" title="{zoom_actual}">1:1</button>
  </div>
  <div class="plume-lb-toast" id="plume-lb-toast" role="status" aria-live="polite"></div>
</div>
"#
    );
    let js = r#"(function () {
  const lb = document.getElementById('plume-lb');
  const stage = document.getElementById('plume-lb-stage');
  if (!lb || !stage) return;
  const titleEl = document.getElementById('plume-lb-title');
  const dimsEl = document.getElementById('plume-lb-dims');
  const pctEl = document.getElementById('plume-lb-pct');
  const fsBtn = document.getElementById('plume-lb-fs');
  const closeBtn = document.getElementById('plume-lb-close');
  const toastEl = document.getElementById('plume-lb-toast');
  const ZOOM_STEP = 1.25;
  const MAX_ZOOM = 8;
  const PAD_X = 48;
  const PAD_Y = 68;
  const COPY_SCALE = 3;
  const COPY_MAX_SIDE = 16384;
  const COPY_MAX_PIXELS = 28 * 1024 * 1024;

  let activeEl = null;
  let sourceSvg = null;
  let sourceImg = null;
  let natW = 1;
  let natH = 1;
  let zoom = 1;
  let manual = false;
  let panX = 0;
  let panY = 0;
  let drag = null;
  let pinch = null;
  let toastTimer = 0;
  let prevOverflow = '';
  let prevFocus = null;

  const showToast = (msg) => {
    if (!toastEl) return;
    toastEl.textContent = msg;
    toastEl.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => toastEl.classList.remove('show'), 1800);
  };

  const stageSize = () => ({ w: Math.max(1, stage.clientWidth), h: Math.max(1, stage.clientHeight) });
  const fitScale = () => {
    const s = stageSize();
    return Math.min((s.w - PAD_X * 2) / natW, (s.h - PAD_Y * 2) / natH, 1);
  };
  const minZoom = () => Math.min(0.1, fitScale() * 0.5);

  const clampPan = () => {
    const s = stageSize();
    const dw = natW * zoom;
    const dh = natH * zoom;
    const lim = (imgLen, stLen) => {
      const keep = Math.min(imgLen, Math.max(stLen * 0.25, 120));
      return Math.max(0, (imgLen + stLen) / 2 - keep);
    };
    const mx = lim(dw, s.w);
    const my = lim(dh, s.h);
    panX = Math.max(-mx, Math.min(mx, panX));
    panY = Math.max(-my, Math.min(my, panY));
  };

  const layout = () => {
    if (!activeEl) return;
    const s = stageSize();
    if (!manual) zoom = Math.max(minZoom(), Math.min(MAX_ZOOM, fitScale()));
    clampPan();
    const dw = Math.max(1, natW * zoom);
    const dh = Math.max(1, natH * zoom);
    const left = (s.w - dw) / 2 + panX;
    const top = (s.h - dh) / 2 + panY;
    // 用布局宽高而非 CSS scale()，浏览器会在每个缩放倍率下重新矢量光栅化 SVG，放大 800% 也不糊
    activeEl.style.width = dw + 'px';
    activeEl.style.height = dh + 'px';
    activeEl.style.transform = 'translate3d(' + left + 'px,' + top + 'px,0)';
    if (pctEl) pctEl.textContent = Math.max(1, Math.round(zoom * 100)) + '%';
  };

  const zoomTo = (next, anchorX, anchorY) => {
    const clamped = Math.max(minZoom(), Math.min(MAX_ZOOM, next));
    if (Math.abs(clamped - zoom) < 1e-4) {
      manual = true;
      layout();
      return;
    }
    const s = stageSize();
    const ax = anchorX == null ? 0 : anchorX - s.w / 2;
    const ay = anchorY == null ? 0 : anchorY - s.h / 2;
    const k = clamped / zoom;
    panX = ax - (ax - panX) * k;
    panY = ay - (ay - panY) * k;
    zoom = clamped;
    manual = true;
    layout();
  };

  const resetFit = () => {
    manual = false;
    panX = 0;
    panY = 0;
    layout();
  };

  const prefixSvgIds = (svg, prefix) => {
    const map = new Map();
    svg.querySelectorAll('[id]').forEach((node) => {
      const oldId = node.getAttribute('id');
      if (oldId && !map.has(oldId)) {
        const nextId = prefix + oldId;
        map.set(oldId, nextId);
        node.setAttribute('id', nextId);
      }
    });
    if (!map.size) return;
    const rewriteUrl = (val) => val.replace(/url\(\s*(['"]?)#([^)'"]+)\1\s*\)/g, (m, q, id) => {
      const mapped = map.get(id);
      return mapped ? 'url(' + q + '#' + mapped + q + ')' : m;
    });
    svg.querySelectorAll('*').forEach((node) => {
      for (const attr of Array.from(node.attributes)) {
        if (/url\(\s*['"]?#/.test(attr.value)) node.setAttribute(attr.name, rewriteUrl(attr.value));
        else if ((attr.name === 'href' || attr.name === 'xlink:href') && attr.value.startsWith('#')) {
          const mapped = map.get(attr.value.slice(1));
          if (mapped) node.setAttribute(attr.name, '#' + mapped);
        }
      }
    });
    svg.querySelectorAll('style').forEach((st) => {
      st.textContent = st.textContent.replace(/#([A-Za-z0-9_-]+)/g, (m, id) => (map.has(id) ? '#' + map.get(id) : m));
    });
  };

  const svgDims = (svg) => {
    const vb = (svg.getAttribute('viewBox') || '').trim().split(/[\s,]+/).map(Number);
    if (vb.length >= 4 && vb[2] > 0 && vb[3] > 0) return { w: vb[2], h: vb[3] };
    const w = parseFloat(svg.getAttribute('width') || '');
    const h = parseFloat(svg.getAttribute('height') || '');
    if (w > 0 && h > 0) return { w, h };
    const r = svg.getBoundingClientRect();
    return { w: Math.max(1, r.width), h: Math.max(1, r.height) };
  };

  const openMedia = (kind, el) => {
    stage.innerHTML = '';
    sourceSvg = null;
    sourceImg = null;
    let label = '';
    if (kind === 'svg') {
      sourceSvg = el;
      const d = svgDims(el);
      natW = d.w;
      natH = d.h;
      const clone = el.cloneNode(true);
      prefixSvgIds(clone, 'plume-lb-');
      clone.removeAttribute('width');
      clone.removeAttribute('height');
      if (!clone.getAttribute('viewBox')) clone.setAttribute('viewBox', '0 0 ' + natW + ' ' + natH);
      clone.setAttribute('preserveAspectRatio', 'xMidYMid meet');
      clone.classList.add('plume-lb-item');
      stage.appendChild(clone);
      activeEl = clone;
      label = el.getAttribute('data-title') || 'Mermaid';
    } else {
      sourceImg = el;
      natW = el.naturalWidth || el.width || el.getBoundingClientRect().width || 800;
      natH = el.naturalHeight || el.height || el.getBoundingClientRect().height || 600;
      const clone = document.createElement('img');
      clone.src = el.currentSrc || el.src;
      clone.alt = el.alt || '';
      const isSvgSrc = /^data:image\/svg\+xml|\.svg(?:[?#]|$)/i.test(clone.src);
      clone.className = isSvgSrc ? 'plume-lb-item' : 'plume-lb-item is-raster';
      clone.draggable = false;
      stage.appendChild(clone);
      activeEl = clone;
      label = (el.alt || '').trim() || 'Image';
    }
    if (titleEl) titleEl.textContent = label;
    if (dimsEl) dimsEl.textContent = Math.round(natW) + ' × ' + Math.round(natH);
    prevOverflow = document.body.style.overflow;
    prevFocus = document.activeElement;
    document.body.style.overflow = 'hidden';
    lb.classList.add('open');
    lb.setAttribute('aria-hidden', 'false');
    resetFit();
    const focusTarget = closeBtn || lb;
    if (focusTarget && focusTarget.focus) focusTarget.focus({ preventScroll: true });
  };

  const closeLb = () => {
    if (!lb.classList.contains('open')) return;
    if (document.fullscreenElement === lb && document.exitFullscreen) document.exitFullscreen().catch(() => {});
    lb.classList.remove('open');
    lb.setAttribute('aria-hidden', 'true');
    document.body.style.overflow = prevOverflow;
    stage.innerHTML = '';
    activeEl = null;
    sourceSvg = null;
    sourceImg = null;
    drag = null;
    pinch = null;
    if (prevFocus && prevFocus.focus) prevFocus.focus({ preventScroll: true });
    prevFocus = null;
  };

  const renderHdPngBlob = () => new Promise((resolve, reject) => {
    const isDark = document.documentElement.classList.contains('dark');
    const drawToBlob = (img, pxW, pxH, fillBg) => {
      const canvas = document.createElement('canvas');
      canvas.width = pxW;
      canvas.height = pxH;
      const ctx = canvas.getContext('2d');
      if (!ctx) return reject(new Error('canvas unavailable'));
      if (fillBg) {
        ctx.fillStyle = getComputedStyle(document.documentElement).getPropertyValue('--canvas').trim() || (isDark ? '#1d1d1f' : '#ffffff');
        ctx.fillRect(0, 0, pxW, pxH);
      }
      ctx.drawImage(img, 0, 0, pxW, pxH);
      canvas.toBlob((blob) => (blob ? resolve(blob) : reject(new Error('encode failed'))), 'image/png');
    };
    if (sourceSvg) {
      const scale = Math.min(COPY_SCALE, COPY_MAX_SIDE / Math.max(natW, natH), Math.sqrt(COPY_MAX_PIXELS / (natW * natH)));
      const pxW = Math.max(1, Math.min(COPY_MAX_SIDE, Math.ceil(natW * scale)));
      const pxH = Math.max(1, Math.min(COPY_MAX_SIDE, Math.ceil(natH * scale)));
      const clone = sourceSvg.cloneNode(true);
      clone.setAttribute('xmlns', 'http://www.w3.org/2000/svg');
      clone.setAttribute('width', String(pxW));
      clone.setAttribute('height', String(pxH));
      if (!clone.getAttribute('viewBox')) clone.setAttribute('viewBox', '0 0 ' + natW + ' ' + natH);
      const xml = new XMLSerializer().serializeToString(clone);
      const bytes = new TextEncoder().encode(xml);
      let bin = '';
      for (let i = 0; i < bytes.length; i += 8192) bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
      const img = new Image();
      img.addEventListener('load', () => drawToBlob(img, pxW, pxH, isDark));
      img.addEventListener('error', () => reject(new Error('svg rasterize failed')));
      img.src = 'data:image/svg+xml;base64,' + btoa(bin);
    } else if (sourceImg) {
      const src = sourceImg.currentSrc || sourceImg.src;
      const isSvg = /^data:image\/svg\+xml|\.svg(?:[?#]|$)/i.test(src);
      const scale = isSvg
        ? Math.min(COPY_SCALE, COPY_MAX_SIDE / Math.max(natW, natH), Math.sqrt(COPY_MAX_PIXELS / (natW * natH)))
        : 1;
      const pxW = Math.max(1, Math.round(natW * scale));
      const pxH = Math.max(1, Math.round(natH * scale));
      drawToBlob(sourceImg, pxW, pxH, false);
    } else {
      reject(new Error('no media'));
    }
  });

  const downloadBlob = (blob) => {
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    const base = ((titleEl && titleEl.textContent) || 'diagram').replace(/[\\/:*?"<>|]+/g, '_').trim() || 'diagram';
    a.href = url;
    a.download = base.toLowerCase().endsWith('.png') ? base : base + '.png';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10000);
  };

  const copyHd = async () => {
    let blob = null;
    try {
      if (navigator.clipboard && window.ClipboardItem) {
        const blobPromise = renderHdPngBlob().then((b) => { blob = b; return b; });
        try {
          await navigator.clipboard.write([new ClipboardItem({ 'image/png': blobPromise })]);
          showToast(lb.dataset.copied || 'Copied');
          return;
        } catch (_) {
          if (!blob) blob = await blobPromise;
        }
      } else {
        blob = await renderHdPngBlob();
      }
      downloadBlob(blob);
    } catch (_) {
      showToast(lb.dataset.copyErr || 'Export failed');
    }
  };

  const downloadHd = async () => {
    try {
      downloadBlob(await renderHdPngBlob());
    } catch (_) {
      showToast(lb.dataset.copyErr || 'Export failed');
    }
  };

  const toggleFullscreen = () => {
    if (document.fullscreenElement === lb) {
      if (document.exitFullscreen) document.exitFullscreen().catch(() => {});
    } else if (lb.requestFullscreen) {
      lb.requestFullscreen().catch(() => {});
    }
  };
  document.addEventListener('fullscreenchange', () => {
    if (!fsBtn) return;
    const tip = document.fullscreenElement === lb ? (lb.dataset.exitFs || '') : (lb.dataset.fs || '');
    fsBtn.title = tip;
    fsBtn.setAttribute('aria-label', tip);
    if (lb.classList.contains('open')) layout();
  });

  const bindBtn = (id, fn) => {
    const btn = document.getElementById(id);
    if (btn) btn.addEventListener('click', (e) => { e.stopPropagation(); fn(); });
  };
  bindBtn('plume-lb-close', closeLb);
  bindBtn('plume-lb-in', () => zoomTo(zoom * ZOOM_STEP));
  bindBtn('plume-lb-out', () => zoomTo(zoom / ZOOM_STEP));
  bindBtn('plume-lb-fit', resetFit);
  bindBtn('plume-lb-pct', resetFit);
  bindBtn('plume-lb-actual', () => zoomTo(1));
  bindBtn('plume-lb-fs', toggleFullscreen);
  bindBtn('plume-lb-copy', copyHd);
  bindBtn('plume-lb-dl', downloadHd);

  stage.addEventListener('wheel', (e) => {
    e.preventDefault();
    const factor = e.ctrlKey
      ? Math.exp(-e.deltaY * 0.01)
      : Math.pow(ZOOM_STEP, e.deltaY < 0 ? 1 : -1);
    const r = stage.getBoundingClientRect();
    zoomTo(zoom * factor, e.clientX - r.left, e.clientY - r.top);
  }, { passive: false });

  stage.addEventListener('dblclick', (e) => {
    const r = stage.getBoundingClientRect();
    if (!manual || Math.abs(zoom - 1) > 0.05) zoomTo(1, e.clientX - r.left, e.clientY - r.top);
    else resetFit();
  });

  stage.addEventListener('mousedown', (e) => {
    if (e.button !== 0) return;
    const onItem = activeEl && activeEl.contains(e.target);
    drag = { x: e.clientX, y: e.clientY, px: panX, py: panY, onItem, moved: false };
    stage.classList.add('dragging');
  });
  window.addEventListener('mousemove', (e) => {
    if (!drag) return;
    const dx = e.clientX - drag.x;
    const dy = e.clientY - drag.y;
    if (!drag.moved && Math.hypot(dx, dy) > 4) drag.moved = true;
    if (drag.moved) {
      panX = drag.px + dx;
      panY = drag.py + dy;
      layout();
    }
  });
  window.addEventListener('mouseup', () => {
    if (!drag) return;
    const wasBlankClick = !drag.moved && !drag.onItem;
    drag = null;
    stage.classList.remove('dragging');
    if (wasBlankClick) closeLb();
  });

  stage.addEventListener('touchstart', (e) => {
    if (e.touches.length === 1) {
      const t = e.touches[0];
      drag = { x: t.clientX, y: t.clientY, px: panX, py: panY, onItem: true, moved: false };
      pinch = null;
    } else if (e.touches.length === 2) {
      const [a, b] = e.touches;
      pinch = { dist: Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY), zoom };
      drag = null;
    }
  }, { passive: true });
  stage.addEventListener('touchmove', (e) => {
    if (e.touches.length === 1 && drag) {
      const t = e.touches[0];
      panX = drag.px + (t.clientX - drag.x);
      panY = drag.py + (t.clientY - drag.y);
      layout();
    } else if (e.touches.length === 2 && pinch) {
      e.preventDefault();
      const [a, b] = e.touches;
      const dist = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
      const r = stage.getBoundingClientRect();
      zoomTo(pinch.zoom * (dist / Math.max(1, pinch.dist)), (a.clientX + b.clientX) / 2 - r.left, (a.clientY + b.clientY) / 2 - r.top);
    }
  }, { passive: false });
  stage.addEventListener('touchend', () => { drag = null; pinch = null; });

  window.addEventListener('resize', () => { if (lb.classList.contains('open')) layout(); });
  window.addEventListener('keydown', (e) => {
    if (!lb.classList.contains('open')) return;
    if (e.key === 'Escape') { e.preventDefault(); closeLb(); }
    else if (e.key === '+' || e.key === '=') { e.preventDefault(); zoomTo(zoom * ZOOM_STEP); }
    else if (e.key === '-' || e.key === '_') { e.preventDefault(); zoomTo(zoom / ZOOM_STEP); }
    else if (e.key === '0') { e.preventDefault(); resetFit(); }
    else if (e.key === '1') { e.preventDefault(); zoomTo(1); }
    else if ((e.key === 'f' || e.key === 'F') && !e.ctrlKey && !e.metaKey) { e.preventDefault(); toggleFullscreen(); }
    else if ((e.key === 'c' || e.key === 'C') && (e.ctrlKey || e.metaKey)) { e.preventDefault(); copyHd(); }
    else if (e.key === 'ArrowLeft') { e.preventDefault(); panX += 80; layout(); }
    else if (e.key === 'ArrowRight') { e.preventDefault(); panX -= 80; layout(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); panY += 80; layout(); }
    else if (e.key === 'ArrowDown') { e.preventDefault(); panY -= 80; layout(); }
  });

  const zoomTip = lb.dataset.zoom || 'View Larger';
  document.querySelectorAll('main figure.mermaid').forEach((fig) => {
    const svg = fig.querySelector('svg');
    if (!svg) return;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'plume-zoom-btn';
    btn.title = zoomTip;
    btn.setAttribute('aria-label', zoomTip);
    btn.innerHTML = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="15 3 21 3 21 9"/><polyline points="9 21 3 21 3 15"/><line x1="21" y1="3" x2="14" y2="10"/><line x1="3" y1="21" x2="10" y2="14"/></svg>';
    btn.addEventListener('click', (e) => { e.stopPropagation(); openMedia('svg', svg); });
    fig.appendChild(btn);
    fig.addEventListener('click', () => {
      const sel = window.getSelection && window.getSelection().toString();
      if (sel) return;
      openMedia('svg', svg);
    });
  });

  document.querySelectorAll('main img').forEach((img) => {
    if (img.closest('a[href]')) return;
    img.addEventListener('click', () => openMedia('img', img));
  });
})();"#;
    (html, js)
}

#[derive(Clone, Copy, PartialEq)]
enum PageKind {
    /// 导出的整篇文档
    Document,
    /// 交给 WebView2 打印的
    Pdf,
    /// 只有一张图的演示网页
    Playback,
}

fn render_html_document(
    title: &str,
    body: &str,
    headings: &[ExportHeading],
    dark: bool,
    kind: PageKind,
    locale: Locale,
) -> String {
    let for_pdf = kind == PageKind::Pdf;
    let escaped_title = escape_html(title);
    let lang = match locale {
        Locale::Chinese => "zh-CN",
        Locale::English => "en",
    };
    let class = if dark { " class=\"dark\"" } else { "" };
    // 代码里没上色的字与编辑器同一个颜色，语法高亮色才有正确对比
    let code = highlight::palette(dark).text;
    let (sidebar_html, sidebar_js) = if for_pdf {
        (String::new(), String::new())
    } else {
        build_html_sidebar(headings, locale)
    };
    let has_lightbox = kind == PageKind::Document && body_has_zoomable_media(body);
    let (lightbox_html, lightbox_js) = if has_lightbox {
        build_html_lightbox(locale)
    } else {
        (String::new(), "")
    };
    let has_player = !for_pdf && body.contains("<figure class=\"mermaid\" data-play=\"");
    let (player_html, player_css) = if has_player {
        (build_html_player(locale, kind == PageKind::Playback), PLAYBACK_CSS)
    } else {
        (String::new(), "")
    };
    let pdf_anchors = if for_pdf {
        build_pdf_anchor_strip(headings)
    } else {
        String::new()
    };
    let mut body_classes = Vec::new();
    if !for_pdf && !headings.is_empty() {
        body_classes.push("has-sidebar");
    }
    if has_lightbox {
        body_classes.push("has-lightbox");
    }
    let body_class = if body_classes.is_empty() {
        String::new()
    } else {
        format!(" class=\"{}\"", body_classes.join(" "))
    };

    // 合并 Plume 自身脚本为一个 `<script>` 块并计算精确 SHA-256 写入 CSP，彻底阻断残余内联脚本或事件属性
    let mut script_parts = Vec::new();
    if let Some(inner) = sidebar_js
        .strip_prefix("<script>")
        .and_then(|s| s.strip_suffix("</script>"))
    {
        script_parts.push(inner.trim());
    }
    if !lightbox_js.is_empty() {
        script_parts.push(lightbox_js);
    }
    if has_player {
        script_parts.push(PLAYBACK_JS);
    }
    let (page_js, script_src) = if script_parts.is_empty() {
        (String::new(), "'none'".to_string())
    } else {
        // 浏览器读网页时把 CRLF 换成 LF 再算哈希；Windows 上检出的 .js 可能带 CRLF
        let inner = format!("\n{}\n", script_parts.join("\n")).replace("\r\n", "\n");
        let hash = crate::platform::updater::sha256_bytes(inner.as_bytes());
        (
            format!("<script>{inner}</script>"),
            format!("'sha256-{}'", base64_encode(&hash)),
        )
    };
    let csp = format!(
        "default-src 'self' data: blob: https: http:; style-src 'unsafe-inline'; script-src {script_src}; object-src 'none'; base-uri 'none';"
    );
    format!(
        r#"<!DOCTYPE html>
<html lang="{lang}"{class}>
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta http-equiv="Content-Security-Policy" content="{csp}" />
<title>{escaped_title}</title>
<style>
:root {{ --code: #{code:06x}; }}
{PAGE_CSS}{player_css}</style>
</head>
<body{body_class}>
{sidebar_html}{pdf_anchors}<div class="plume-page">
<main>
{body}
</main>
</div>
{lightbox_html}{player_html}{page_js}
</body>
</html>
"#
    )
}

pub fn render_standalone_html(title: &str, markdown: &str, dark: bool, scope: &ExportScope) -> String {
    let (body, headings) = render_body_and_headings(markdown, dark, scope, false);
    render_html_document(title, &body, &headings, dark, PageKind::Document, scope.locale)
}

/// 只含一张时序图的演示网页，打开就是播放界面；不能逐步播放的图返回 `None`
pub fn render_playback_html(title: &str, source: &str, dark: bool, locale: Locale) -> Option<String> {
    let body = playable_figure(source, dark, 1, locale)?;
    Some(render_html_document(title, &body, &[], dark, PageKind::Playback, locale))
}

/// 生成供离屏 WebView2 打印 A4 PDF 使用的浅色 HTML，同时返回完整 H1–H6 标题列表以注入原生 PDF `/Outlines` 书签。
pub fn render_pdf_html(title: &str, markdown: &str, scope: &ExportScope) -> (String, Vec<ExportHeading>) {
    let (body, headings) = render_body_and_headings(markdown, false, scope, true);
    let html = render_html_document(title, &body, &headings, false, PageKind::Pdf, scope.locale);
    (html, headings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_carousel_is_exported_page_by_page() {
        let md = "````carousel\n![图注 (1×2) *星*](https://e.com/a.png)\n<!-- slide -->\n**二**\n\n```rust\nfn a() {}\n```\n<!-- slide -->\n```mermaid\nflowchart LR\nA-->B\n```\n````\n";
        let html = markdown_to_html_body(md, false);
        let at = |s: &str| html.find(s).unwrap_or_else(|| panic!("少了 {s}：{html}"));
        assert!(at("src=\"https://e.com/a.png\"") < at("<sub>图注 (1×2) 星</sub>"));
        assert!(at("<sub>") < at("<strong>二</strong>") && at("<strong>二</strong>") < at("<figure class=\"mermaid\"><svg"));
        assert!(!html.contains("language-carousel"));
    }

    #[test]
    fn html_export_renders_gfm_and_alerts() {
        let html = render_standalone_html(
            "Demo",
            "# Hi\n\n> [!TIP]\n> Great tip\n\n| A | B |\n| - | - |\n| 1 | 2 |\n",
            false,
            &ExportScope::new(None),
        );
        assert!(html.contains("<h1 id=\"hi\">Hi</h1>"));
        assert!(html.contains("class=\"plume-sidebar\""));
        assert!(html.contains("data-target=\"hi\""));
        assert!(html.contains("alert-tip"));
        assert!(html.contains("<table>"));
        assert!(html.contains("<title>Demo</title>"));
    }

    #[test]
    fn html_and_pdf_exports_include_outline_for_both_markdown_and_html_headings() {
        let md = "<h1 align=\"center\">Quiet</h1>\n\n## 功能\n\n### 性能\n";
        let html = render_standalone_html("Quiet", md, false, &ExportScope::new(None));
        assert!(html.contains("<h1 align=\"center\" id=\"quiet\">Quiet</h1>"));
        assert!(html.contains("class=\"plume-sidebar\""));
        assert!(html.contains("href=\"#quiet\""));
        assert!(html.contains("href=\"#功能\""));
        assert!(html.contains("href=\"#性能\""));

        let (pdf_html, headings) = render_pdf_html("Quiet", md, &ExportScope::new(None));
        assert_eq!(headings.len(), 3);
        assert_eq!(headings[0].title, "Quiet");
        assert_eq!(headings[1].title, "功能");
        assert_eq!(headings[2].title, "性能");
        assert!(pdf_html.contains("<span id=\"plume-pdf-h0\"></span>"));
        assert!(pdf_html.contains("<a href=\"#plume-pdf-h2\">.</a>"));
        assert!(!pdf_html.contains("class=\"plume-sidebar\""));
    }

    #[test]
    fn html_export_matches_editor_syntax() {
        let md = "---\ntitle: x\n---\n\n# 标题 一\n\n[TOC]\n\n## 第二节\n\n==高亮== x^2^ :smile: ~~删~~ 同城（~1 ms）放大 20~60 倍 脚注[^1]\n\n`==不动==`\n\n```\n==代码里也不动==\n```\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\n[^1]: 说明\n";
        let body = markdown_to_html_body(md, false);
        assert!(!body.contains("title: x"), "frontmatter is not rendered");
        assert!(body.contains("<h1 id=\"标题-一\">"));
        assert!(body.contains("<nav class=\"toc\">") && body.contains("href=\"#第二节\""));
        assert!(body.contains("<mark>高亮</mark>"));
        assert!(body.contains("x<sup>2</sup>"));
        assert!(body.contains("😄"));
        assert!(body.contains("<del>删</del>"));
        assert!(body.contains("同城（~1 ms）放大 20~60 倍"));
        assert!(body.contains("<code>==不动==</code>"));
        assert!(body.contains("==代码里也不动=="));
        assert!(body.contains("<figure class=\"mermaid\"><svg"));
        assert!(!body.contains("language-mermaid"));
        assert!(body.contains("footnote") || body.contains("fn-1"));
    }

    #[test]
    fn html_export_highlights_code_blocks_with_palette() {
        let md = "```rust\nfn main() {\n    let s = \"hi\"; // comment\n}\n```\n\n```bash\nread -r agent_ip\nss -tin \"dst $agent_ip\"\n```\n";
        let body = markdown_to_html_body(md, false);
        assert!(body.contains("<div class=\"code-lang\">rust</div>"));
        let p = highlight::LIGHT_PALETTE;
        let span = |hex: u32, italic: bool, text: &str| {
            format!(
                "<span style=\"color:#{hex:06x}{}\">{text}</span>",
                if italic { ";font-style:italic" } else { "" }
            )
        };
        // 声明词斜体、函数、字符串、注释斜体
        assert!(body.contains(&span(p.storage, true, "fn")), "{body}");
        assert!(body.contains(&span(p.function, false, "main")), "{body}");
        assert!(body.contains(&span(p.string, false, "&quot;hi&quot;")), "{body}");
        assert!(body.contains(&span(p.comment, true, "// comment")), "{body}");
        assert!(body.contains("<div class=\"code-lang\">bash</div>"));
        assert!(body.contains(&span(p.function, false, "read")), "{body}");
        assert!(body.contains(&span(p.parameter, false, "$agent_ip")), "{body}");

        // LogEase SPL 与 Splunk SPL 导出同样带完整高亮与友好语言标签
        let spl_md = "```spl\nappname:nginx | stats count() as cnt\n```\n\n~~~~splunk\nindex=main ``` note ``` | stats dc(host) AS uv\n~~~~\n";
        let spl_body = markdown_to_html_body(spl_md, false);
        assert!(spl_body.contains("<div class=\"code-lang\">logease spl</div>"), "{spl_body}");
        assert!(spl_body.contains("<div class=\"code-lang\">splunk spl</div>"), "{spl_body}");
        assert!(spl_body.contains(&span(p.ty, false, "stats")), "{spl_body}");
        assert!(spl_body.contains(&span(p.function, false, "dc")), "{spl_body}");
        assert!(spl_body.contains(&span(p.comment, true, "``` note ```")), "{spl_body}");
    }

    #[test]
    fn html_export_inlines_local_images_as_data_uri() {
        let dir = std::env::temp_dir().join(format!("plume-export-img-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let svg_path = dir.join("tiny.svg");
        fs::write(&svg_path, "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>").unwrap();

        let body = markdown_to_html_body_with_base("![pic](tiny.svg)\n", false, Some(&dir));
        let _ = fs::remove_dir_all(&dir);
        assert!(body.contains("src=\"data:image/svg+xml;base64,"));
    }

    /// 动图原样放进去，导出后还是动图
    #[test]
    fn animated_images_keep_all_their_frames() {
        let dir = std::env::temp_dir().join(format!("plume-export-gif-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            for shade in [0u8, 120, 240] {
                encoder.encode_frame(image::Frame::new(image::RgbaImage::from_pixel(3, 3, image::Rgba([shade, 0, 0, 255])))).unwrap();
            }
        }
        fs::write(dir.join("a.gif"), &gif).unwrap();
        let body = markdown_to_html_body_with_base("![pic](a.gif)\n", false, Some(&dir));
        fs::remove_dir_all(&dir).unwrap();
        assert!(body.contains(&format!("src=\"data:image/gif;base64,{}\"", base64_encode(&gif))));
    }

    #[test]
    fn formulas_export_as_svg_and_broken_ones_keep_their_source() {
        // 公式现排成 SVG，不再依赖编辑器里是否出过图；写错的保留源码
        let body = markdown_to_html_body("行内 $x^2$ 和 $\\frac{1}{$\n", false);
        assert!(body.contains("<svg") && body.contains("vertical-align:-"));
        assert!(body.contains("\\frac{1}{"));
    }

    #[test]
    fn built_in_sample_documents_render_cleanly_in_editor_and_html() {
        for locale in [crate::ui::i18n::Locale::Chinese, crate::ui::i18n::Locale::English] {
            let md = locale.text("home_sample_md");
            let doc = crate::markdown::richtext::RichDoc::from_markdown(md, None);
            assert!(doc.blocks.len() > 25, "sample guide should cover rich syntax blocks");
            let html = render_standalone_html("Guide", md, false, &ExportScope::new(None));
            assert!(html.contains("<nav class=\"toc\">"));
            assert!(html.contains("alert-note"));
            assert!(html.contains("alert-tip"));
            assert!(html.contains("alert-important"));
            assert!(html.contains("alert-warning"));
            assert!(html.contains("alert-caution"));
            assert!(html.contains("<div class=\"code-lang\">rust</div>"));
            assert!(html.contains(&format!("color:#{:06x}", highlight::LIGHT_PALETTE.keyword)));
            assert!(html.contains("<figure class=\"mermaid\"><svg"));
            assert!(html.contains("@media print"));
        }
    }

    #[test]
    fn html_export_rejects_non_image_files_handles_ci_alerts_comments_custom_id_and_crlf() {
        let dir = std::env::temp_dir().join(format!("plume-html-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("secret.txt");
        fs::write(&secret, "TOP_SECRET_TOKEN").unwrap();

        // 非图片文件绝不能被伪装为 image/png base64 内联；越界路径同样拒绝
        let body = markdown_to_html_body_with_base(
            "<img src=\"secret.txt\"><img src=\"../nonexistent.png\">\n",
            false,
            Some(&dir),
        );
        assert!(!body.contains("data:image/"), "non-image file must not be inlined: {body}");
        assert!(!body.contains("VE9QX1NFQ1JFVF9UT0tFTg"), "secret content must not leak");
        let _ = fs::remove_dir_all(&dir);

        // 大小写不敏感提示块、注释内假标题不抢占 id、自带 id 同步目录、CRLF + 引用块内 ==高亮==
        let md = "<!-- <h1>Commented</h1> -->\r\n\r\n[TOC]\r\n\r\n# Real Title\r\n\r\n<h2 id=\"custom-sec\">Custom</h2>\r\n\r\n> [!note]\r\n> ==重点== 与 x^2^\r\n";
        let html = render_standalone_html("Sec", md, false, &ExportScope::new(None));
        assert!(html.contains("<h1 id=\"real-title\">Real Title</h1>"), "{html}");
        assert!(html.contains("href=\"#custom-sec\""), "custom id must sync to TOC/sidebar: {html}");
        assert!(html.contains("alert-note"), "lowercase [!note] must render alert-note: {html}");
        assert!(html.contains("<mark>重点</mark>"), "CRLF blockquote highlight must work: {html}");
        assert!(html.contains("x<sup>2</sup>"), "CRLF blockquote sup must work: {html}");
    }

    #[test]
    fn html_export_sanitizes_xss_vectors_emits_csp_and_isolates_svg_ids() {
        let md = r#"# XSS Check

<img src="x" onerror="alert(1)">
<details open ontoggle="alert(2)"><summary>s</summary>hi</details>
<a href="java&#x09;script:alert(3)">click</a>
<object data="https://evil.example/a.swf"></object>

```mermaid
classDiagram
  A <|-- B
```

```mermaid
classDiagram
  C <|-- D
```
"#;
        let html = render_standalone_html("Sec", md, false, &ExportScope::new(None));
        assert!(!html.contains("onerror"), "inline event handler must be stripped: {html}");
        assert!(!html.contains("ontoggle"), "ontoggle handler must be stripped: {html}");
        assert!(!html.contains("java&#x09;script:"), "obfuscated javascript: URI must be stripped: {html}");
        assert!(!html.contains("<object "), "dangerous <object> tag must be neutralized: {html}");
        assert!(html.contains("http-equiv=\"Content-Security-Policy\""), "CSP header must be present");
        assert!(html.contains("'sha256-"), "sidebar script must be pinned by sha256 hash");

        // 多张 Mermaid 图的内部 marker id 必须带不同前缀互不冲突
        assert!(html.contains("plume-svg-1-"), "first svg ids must be prefixed");
        assert!(html.contains("plume-svg-2-"), "second svg ids must be prefixed");

        // 多张白板同名 mask id 也必须带不同前缀
        let wb_svg = r##"<svg><mask id="label-edge-0"><rect/></mask><g mask="url(#label-edge-0)"/></svg>"##;
        let s1 = unique_svg_ids(wb_svg, 1);
        let s2 = unique_svg_ids(wb_svg, 2);
        assert!(s1.contains("id=\"plume-svg-1-label-edge-0\"") && s1.contains("url(#plume-svg-1-label-edge-0)"));
        assert!(s2.contains("id=\"plume-svg-2-label-edge-0\"") && s2.contains("url(#plume-svg-2-label-edge-0)"));
    }

    const ORDER: &str = "```mermaid\nsequenceDiagram\nA->>B: <i>下单</i> \"x\" & y\nalt 有货\nB-->>A: 好\nelse 缺货\nB--xA: 没有\nend\n```\n";

    #[test]
    fn sequence_diagrams_can_be_played_in_the_exported_page() {
        let html = render_standalone_html("T", &format!("# 一\n\n{ORDER}"), false, &ExportScope::new(None));
        let at = html.find("data-play=\"").expect("play data") + "data-play=\"".len();
        let raw = &html[at..at + html[at..].find('"').unwrap()];
        let data: serde_json::Value = serde_json::from_str(&unescape_html(raw)).unwrap();
        assert_eq!(data["steps"][0]["text"], "下单 \"x\" & y");
        assert_eq!(data["cases"][1]["route"], serde_json::json!([0, 2]));
        assert!(html.contains("id=\"plume-svg-1-plume-step-2\"") && html.contains("id=\"plume-svg-1-plume-actor-1\""));
        assert!(html.contains("<dialog class=\"plume-play\"") && html.contains(".plume-play-stage"));
        // 脚本仍然只有一段，哈希和内容对得上
        let open = html.find("<script>").unwrap() + "<script>".len();
        let script = &html[open..html.find("</script>").unwrap()];
        assert_eq!(html.matches("<script").count(), 1);
        assert!(!script.contains('\r') && script.contains("plume-play") && script.contains("plume-lb"));
        let hash = base64_encode(&crate::platform::updater::sha256_bytes(script.as_bytes()));
        assert!(html.contains(&format!("script-src 'sha256-{hash}'")));
    }

    #[test]
    fn only_pages_with_a_playable_diagram_get_the_player() {
        let flow = "```mermaid\nflowchart LR\nA-->B\n```\n\n```mermaid\nsequenceDiagram\nA->>B: 只有一步\n```\n";
        let html = render_standalone_html("T", flow, false, &ExportScope::new(None));
        assert!(!html.contains("plume-play") && !html.contains("plume-step"));
        // PDF 是静态的整张图
        let (pdf, _) = render_pdf_html("T", ORDER, &ExportScope::new(None));
        assert!(pdf.contains("<figure class=\"mermaid\"><svg") && !pdf.contains("plume-play") && !pdf.contains("plume-step"));
    }

    #[test]
    fn one_diagram_can_be_exported_as_its_own_playback_page() {
        let source = ORDER.trim().trim_start_matches("```mermaid").trim_end_matches("```");
        let html = render_playback_html("下单 <演示>", source, true, Locale::English).unwrap();
        assert!(html.contains("<title>下单 &lt;演示&gt;</title>") && html.contains("<html lang=\"en\" class=\"dark\">"));
        assert!(html.contains(" data-solo>") && !html.contains("class=\"plume-play-close\"") && !html.contains("plume-lb-stage\""));
        assert!(render_playback_html("x", "flowchart LR\nA-->B", false, Locale::Chinese).is_none());
    }

    fn pdf_body(md: &str) -> String {
        render_body_and_headings(md, false, &ExportScope::new(None), true).0
    }

    #[test]
    fn single_line_breaks_stay_breaks() {
        let body = markdown_to_html_body("第一行\n第二行 **粗**\n第三行\n\n> 引用一\n> 引用二\n\n甲<br>\n乙\n\n> [!NOTE]\n> 说明\n> 续\n", false);
        assert!(body.contains("第一行<br>\n第二行 <strong>粗</strong><br>\n第三行"), "{body}");
        assert!(body.contains("引用一<br>\n引用二"), "{body}");
        assert!(body.contains("甲<br>\n乙"), "an explicit <br> is not doubled: {body}");
        assert!(body.contains("alert-title\">NOTE</p><p>说明<br>\n续</p>"), "{body}");
    }

    #[test]
    fn headings_link_to_themselves_wherever_they_are_rendered() {
        let md = "# 一 ==重点== :smile:\n\n<h2></h2>\n\n[^1]\n\n<table><tr><td><h2>格内</h2></td></tr></table>\n\n## 二\n\nSetext\n===\n\n[^1]: 脚注\n\n    ## 脚注标题\n\n## 三\n\n[TOC]\n";
        let (body, headings) = render_body_and_headings(md, false, &ExportScope::new(None), false);
        let titles: Vec<&str> = headings.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles, ["一 重点 😄", "格内", "二", "Setext", "三", "脚注标题"]);
        for heading in &headings {
            let id = format!(" id=\"{}\">", heading.slug);
            let at = body.find(&id).unwrap_or_else(|| panic!("no anchor for {}: {body}", heading.title));
            let text = &body[at + id.len()..][..body[at + id.len()..].find("</h").unwrap()];
            assert!(text.contains(heading.title.as_str()) || text.contains("<mark>"), "{text}");
            assert!(body.contains(&format!("href=\"#{}\"", heading.slug)), "{body}");
        }
        assert_eq!(headings[0].slug, "一-重点-smile", "existing links to headings keep working");
        assert!(!body.contains("plume-h"), "{body}");
    }

    #[test]
    fn addresses_and_reference_names_are_not_treated_as_formatting() {
        let body = markdown_to_html_body("https://e.com/?a=1==&b=2== 与 [a ==b==]\n\n[a ==b==]: https://e.com/r\n", false);
        assert!(body.contains("href=\"https://e.com/?a=1==&amp;b=2==\""), "{body}");
        assert!(body.contains("href=\"https://e.com/r\""), "{body}");
    }

    #[test]
    fn images_are_embedded_however_they_are_written() {
        let dir = std::env::temp_dir().join(format!("plume-export-forms-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let png = crate::media::image_cache::encode_rgba_to_png(&[255, 0, 0, 255], 1, 1).unwrap();
        fs::write(dir.join("a.png"), png).unwrap();
        let abs = dir.join("a.png").to_string_lossy().replace('\\', "/");
        let md = format!(
            "![x]({abs})\n\n![x](file:///{abs})\n\n<img alt=\"a>b\" src='a.png'>\n\n<IMG SRC=\"a.png\">\n\n<picture><source srcset=\"a.png\"><img src=\"a.png\"></picture>\n"
        );
        let body = markdown_to_html_body_with_base(&md, false, Some(&dir));
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(body.matches("data:image/png;base64,").count(), 6, "{body}");
    }

    #[test]
    fn unusable_image_addresses_leave_a_label_but_no_local_path() {
        let body = markdown_to_html_body(
            "![](C:/Users/me/a.png)\n\n![](file://evil/share/b.png)\n\n![](//evil/c.png)\n\n![x](javascript:alert(1))\n\n[x](data:image/svg+xml;base64,AAAA) ![s](data:image/svg+xml;base64,AAAA)\n\n![](pics/d.png)\n",
            false,
        );
        for leaked in ["C:/Users", "evil/", "javascript:", "href=\"data:"] {
            assert!(!body.contains(leaked), "{leaked}: {body}");
        }
        for kept in ["alt=\"a.png\"", "alt=\"b.png\"", "src=\"data:image/svg+xml;base64,AAAA\"", "src=\"pics/d.png\" alt=\"d.png\""] {
            assert!(body.contains(kept), "{kept}: {body}");
        }
    }

    #[test]
    fn pdf_shows_folded_text_and_keeps_only_links_that_work() {
        let body = pdf_body("# 甲 乙\n\n[a](other.md) [b](https://e.com) [c](#甲-乙) [d](#nope) [e](mailto:a@b.c) <a class='k' href='x.md'>f</a>\n\n<details>\n<summary>s</summary>\n\n正文\n\n</details>\n\n脚注[^1]\n\n[^1]: t\n");
        assert!(body.contains("<details open>"), "{body}");
        assert!(body.contains("<a>a</a> <a href=\"https://e.com\">b</a>"), "{body}");
        assert!(body.contains("\">c</a> <a>d</a> <a href=\"mailto:a@b.c\">e</a> <a class='k'>f</a>"), "{body}");
        assert!(body.contains("href=\"#%E7%94%B2-%E4%B9%99\"") && body.contains("href=\"#user-content-fn-1\""), "{body}");
        assert!(markdown_to_html_body("[a](other.md)", false).contains("href=\"other.md\""));
    }

    #[test]
    fn diagram_names_ignore_case_and_dark_pages_print_dark_text() {
        assert!(markdown_to_html_body("```Mermaid\nflowchart LR\nA-->B\n```\n", false).contains("<figure class=\"mermaid\"><svg"));
        let page = |dark, locale| render_standalone_html("t", "# a\n", dark, &ExportScope { locale, ..ExportScope::new(None) });
        let dark = page(true, Locale::Chinese);
        assert!(dark.contains("<html lang=\"zh-CN\" class=\"dark\">") && !page(false, Locale::Chinese).contains("class=\"dark\""));
        assert!(dark[dark.rfind("@media print").unwrap()..].contains("--ink: #1d1d1f"));
        let english = page(false, Locale::English);
        assert!(english.contains("<html lang=\"en\">") && english.contains("Outline") && !english.contains("目录"));
    }

    #[test]
    fn html_export_adds_vector_lightbox_with_csp_hash_and_omits_it_for_pdf() {
        let md = "```mermaid\nflowchart LR\n  A[Start] --> B[End]\n```\n";
        // 无标题文档里含 Mermaid 时也必须注入看图器与精确 CSP 脚本哈希
        let html = render_standalone_html("Diagram", md, false, &ExportScope::new(None));
        assert!(html.contains("class=\"has-lightbox\""), "body should mark lightbox active");
        assert!(html.contains("id=\"plume-lb\""), "lightbox container must be emitted");
        assert!(html.contains("id=\"plume-lb-dl\""), "HD PNG download button must be present");
        assert!(html.contains("id=\"plume-lb-actual\""), "1:1 actual size button must be present");
        assert!(html.contains("data-copy-err="), "cross-origin/export failure notice must be present");
        assert!(html.contains("tabindex=\"-1\""), "lightbox dialog should be focusable");
        assert!(html.contains("/url\\(\\s*['\"]?#/"), "prefixSvgIds must match quoted/spaced url(#id)");
        assert!(html.contains("'sha256-"), "lightbox script must be pinned in CSP");
        assert!(!html.contains("script-src 'none'"), "CSP must allow the hashed lightbox script");

        // 验证 CSP 里的 sha256 哈希与实际 <script> 内容逐字节匹配
        let script_open = html.find("<script>").unwrap() + "<script>".len();
        let script_close = html[script_open..].find("</script>").unwrap() + script_open;
        let expected_hash = base64_encode(&crate::platform::updater::sha256_bytes(
            html[script_open..script_close].as_bytes(),
        ));
        assert!(
            html.contains(&format!("script-src 'sha256-{expected_hash}'")),
            "CSP hash must match exact inline script bytes"
        );

        // PDF 导出绝不注入看图器脚本
        let (pdf_html, _) = render_pdf_html("Diagram", md, &ExportScope::new(None));
        assert!(!pdf_html.contains("id=\"plume-lb\""));
        assert!(pdf_html.contains("script-src 'none'"));

        // 纯文字无图文档不注入看图器
        let plain = render_standalone_html("Plain", "Just text.\n", false, &ExportScope::new(None));
        assert!(!plain.contains("id=\"plume-lb\""));
        assert!(plain.contains("script-src 'none'"));
    }

    #[test]
    fn html_export_supports_cjk_friendly_emphasis_and_strikethrough() {
        let md = "中文**“100% 原生组件、零外部脚本、异步重试”**示例，并支持~~“旧写法”~~与`a`和 a*\"foo\"*。\n";
        let body = markdown_to_html_body(md, false);
        assert!(
            body.contains("中文<strong>“100% 原生组件、零外部脚本、异步重试”</strong>示例"),
            "{body}"
        );
        assert!(body.contains("支持<del>“旧写法”</del>与"), "{body}");
        assert!(body.contains("a*&quot;foo&quot;*"), "CommonMark non-CJK rule stays intact: {body}");
    }
}
