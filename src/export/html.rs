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
use std::fs;
use std::ops::Range;
use std::path::Path;

use markdown::mdast::Node;

use crate::markdown::highlight;
use crate::markdown::html_ast::{self, HtmlBlock, HtmlInline};
use crate::media::image_cache;
use crate::markdown::inline::{self, Kind};
use crate::markdown::lang;
use crate::media::mermaid_engine;
use crate::markdown::style::AlertKind;

/// 导出用统一标题大纲项（同时覆盖 Markdown 标题与 HTML 块 `<h1..h6>`，供 HTML 侧边栏目录与 PDF 书签树共用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportHeading {
    pub depth: u8,
    pub title: String,
    pub slug: String,
    pub pdf_anchor: String,
}

const MAX_INLINE_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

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

fn walk<'a>(node: &'a Node, visit: &mut impl FnMut(&'a Node)) {
    visit(node);
    if let Some(children) = node.children() {
        for child in children {
            walk(child, visit);
        }
    }
}

/// 编辑区额外认的行内写法（高亮、上标、表情短码）换成 HTML；
/// 同时支持单行文本节点与多行/引用续行文本节点（逐行跳过 `>` 前缀避免破坏 Markdown 结构）。
fn apply_text_extras(md: &str, tree: &Node) -> String {
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    walk(tree, &mut |node| {
        let Node::Text(text) = node else {
            return;
        };
        let Some(pos) = &text.position else {
            return;
        };
        let start = pos.start.offset;
        let end = pos.end.offset;
        let Some(raw_slice) = md.get(start..end) else {
            return;
        };
        let mut push_segment = |seg_start: usize, seg: &str| {
            for p in inline::find_patterns(seg) {
                let open = seg_start + p.open.start..seg_start + p.open.end;
                let close = seg_start + p.close.start..seg_start + p.close.end;
                match p.kind {
                    Kind::Highlight => {
                        edits.push((open, "<mark>".into()));
                        edits.push((close, "</mark>".into()));
                    }
                    Kind::Sup => {
                        edits.push((open, "<sup>".into()));
                        edits.push((close, "</sup>".into()));
                    }
                    Kind::Emoji => {
                        if let Some(emoji) = p.emoji {
                            edits.push((open.start..close.end, emoji.into()));
                        }
                    }
                    _ => {}
                }
            }
        };
        if raw_slice == text.value.as_str() {
            push_segment(start, raw_slice);
        } else {
            // 引用块/多行续行中 `raw_slice` 可能包含 `\n> ` 前缀，按行切分并在续行剥离前导 `>` 与空白后安全替换
            let mut offset = 0usize;
            for (line_idx, line) in raw_slice.split('\n').enumerate() {
                let mut seg = line;
                let mut lead = 0usize;
                if line_idx > 0 {
                    while let Some(b) = seg.as_bytes().first().copied() {
                        if b == b' ' || b == b'\t' || b == b'>' {
                            seg = &seg[1..];
                            lead += 1;
                        } else {
                            break;
                        }
                    }
                }
                if !seg.is_empty() {
                    push_segment(start + offset + lead, seg);
                }
                offset += line.len() + 1;
            }
        }
    });
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = md.to_string();
    let mut last_start = usize::MAX;
    for (range, with) in edits {
        if range.end <= last_start {
            last_start = range.start;
            out.replace_range(range, &with);
        }
    }
    out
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

pub(in crate::export) fn path_within_allowed_roots(path: &Path, base_dir: Option<&Path>) -> bool {
    let Ok(canon) = fs::canonicalize(path) else {
        return false;
    };
    if let Some(base) = base_dir.and_then(|d| fs::canonicalize(d).ok())
        && canon.starts_with(&base)
    {
        return true;
    }
    if let Some(data_dir) = crate::storage::data_dir().and_then(|d| fs::canonicalize(d).ok())
        && canon.starts_with(&data_dir)
    {
        return true;
    }
    false
}

pub(in crate::export) fn looks_like_svg_bytes(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(4096)];
    let s = String::from_utf8_lossy(prefix);
    let trimmed = s.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("<svg") || lower.starts_with("<?xml") || lower.starts_with("<!doctype svg"))
        && lower.contains("<svg")
}

fn local_image_data_uri(raw_src: &str, base_dir: Option<&Path>) -> Option<String> {
    let path = image_cache::resolve_local_image_path(raw_src, base_dir)?;
    // 限制本地图片内联范围：仅允许当前文档目录或 Plume 媒体数据目录内的真实图片文件，禁止借 `<img src>` 泄露任意本地敏感文件
    if !path_within_allowed_roots(&path, base_dir) {
        return None;
    }
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INLINE_IMAGE_BYTES {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    let mime = match image::guess_format(&bytes) {
        Ok(fmt) => fmt.to_mime_type(),
        Err(_) if looks_like_svg_bytes(&bytes) => "image/svg+xml",
        Err(_) => return None,
    };
    Some(format!("data:{mime};base64,{}", base64_encode(&bytes)))
}

/// 将 `<img ... src="本地路径" ...>` 替换为内联 `data:` URI，
/// 保证单文件 HTML 移动位置不丢图，且离屏 WebView2 打印 PDF 能正确加载相对路径资源。
fn inline_local_images(html: &str, base_dir: Option<&Path>) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(img_at) = rest.find("<img ") {
        let Some(tag_end_rel) = rest[img_at..].find('>') else {
            break;
        };
        let tag_end = img_at + tag_end_rel + 1;
        out.push_str(&rest[..img_at]);
        let tag = &rest[img_at..tag_end];
        if let Some(src_at) = tag.find("src=\"") {
            let val_start = src_at + 5;
            if let Some(val_end_rel) = tag[val_start..].find('"') {
                let val_end = val_start + val_end_rel;
                let raw_src = unescape_html(&tag[val_start..val_end]);
                if let Some(uri) = local_image_data_uri(&raw_src, base_dir) {
                    out.push_str(&tag[..val_start]);
                    out.push_str(&uri);
                    out.push_str(&tag[val_end..]);
                    rest = &rest[tag_end..];
                    continue;
                }
            }
        }
        out.push_str(tag);
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    out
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

fn collect_html_headings_into(
    blocks: &[HtmlBlock],
    used: &mut Vec<String>,
    out: &mut Vec<ExportHeading>,
) {
    for block in blocks {
        match block {
            HtmlBlock::Heading { level, inlines, .. } => {
                let mut title = String::new();
                for it in inlines {
                    match it {
                        HtmlInline::Text { text, .. } => title.push_str(text),
                        HtmlInline::Image { img, .. } => title.push_str(&img.alt),
                        HtmlInline::Break => title.push(' '),
                    }
                }
                let title = title.trim().to_string();
                let slug = slugify(&title, used);
                let pdf_anchor = format!("plume-pdf-h{}", out.len());
                out.push(ExportHeading {
                    depth: (*level).clamp(1, 6),
                    title,
                    slug,
                    pdf_anchor,
                });
            }
            HtmlBlock::Container { children, .. }
            | HtmlBlock::Blockquote { children }
            | HtmlBlock::Details { children, .. } => collect_html_headings_into(children, used, out),
            HtmlBlock::List { items, .. } => {
                for item in items {
                    collect_html_headings_into(item, used, out);
                }
            }
            _ => {}
        }
    }
}

/// 在 HTML 片段中自 `from` 起查找下一个 `<h{depth}>` 或 `<h{depth} ...>` 开启标签的字节区间 `(start, gt_pos)`，
/// 自动跳过 `<!-- ... -->` HTML 注释，避免把被注释掉的标题误当正文标题注入 `id`。
fn find_next_heading_open(html: &str, from: usize, depth: u8) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let d_byte = b'0' + depth;
    let mut i = from;
    while i + 3 < bytes.len() {
        if html.get(i..i + 4) == Some("<!--") {
            if let Some(end_rel) = html[i + 4..].find("-->") {
                i += 4 + end_rel + 3;
                continue;
            }
            return None;
        }
        if bytes[i] == b'<'
            && (bytes[i + 1] == b'h' || bytes[i + 1] == b'H')
            && bytes[i + 2] == d_byte
            && (bytes[i + 3] == b'>' || bytes[i + 3].is_ascii_whitespace())
        {
            if let Some(rel_gt) = html[i + 3..].find('>') {
                return Some((i, i + 3 + rel_gt));
            }
            return None;
        }
        i += 1;
    }
    None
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
    base_dir: Option<&Path>,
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
    let parse = parse_options(md);
    let tree = markdown::to_mdast(md, &parse).ok();
    let source = match &tree {
        Some(tree) => apply_text_extras(md, tree),
        None => md.to_string(),
    };
    let options = markdown::Options {
        parse,
        compile: markdown::CompileOptions {
            allow_dangerous_html: true,
            gfm_tagfilter: true,
            ..markdown::CompileOptions::gfm()
        },
    };
    let mut body = markdown::to_html_with_options(&source, &options)
        .unwrap_or_else(|_| format!("<pre>{}</pre>", escape_html(md)));
    // 清除原生 HTML 中的事件处理器（on*）、危险协议（javascript:/vbscript:/data:text/html）与高危嵌入标签，防御导出 HTML 存储型 XSS
    body = sanitize_exported_html(&body);

    // 标题锚点 + [TOC] 目录（按文档顺序同时收集 Markdown 标题与 HTML 块 <h1..h6>）
    let mut headings: Vec<ExportHeading> = Vec::new();
    let mut used = Vec::new();
    if let Some(tree) = &tree {
        walk(tree, &mut |node| match node {
            Node::Heading(h) => {
                let title = node.to_string();
                let slug = slugify(&title, &mut used);
                let pdf_anchor = format!("plume-pdf-h{}", headings.len());
                headings.push(ExportHeading {
                    depth: h.depth.clamp(1, 6),
                    title,
                    slug,
                    pdf_anchor,
                });
            }
            Node::Html(h) => {
                let parsed = html_ast::parse_html_block(&h.value);
                collect_html_headings_into(&parsed, &mut used, &mut headings);
            }
            _ => {}
        });
    }

    let mut toc = String::from("<nav class=\"toc\"><ul>");
    let mut cursor = 0usize;
    for h in &mut headings {
        if let Some((open_start, gt_pos)) = find_next_heading_open(&body, cursor, h.depth) {
            let open_tag = &body[open_start..gt_pos];
            let existing_id = extract_html_id_attr(open_tag);
            let mut replacement = String::with_capacity(open_tag.len() + 64);
            replacement.push_str(open_tag);
            if let Some(custom_id) = existing_id {
                // 标题自带 id="..." 时同步到 slug，保证 [TOC] 与侧栏目录跳转不失效
                h.slug = custom_id;
            } else {
                let _ = write!(replacement, " id=\"{}\"", escape_html(&h.slug));
            }
            replacement.push('>');
            if for_pdf {
                let _ = write!(replacement, "<span id=\"{}\"></span>", h.pdf_anchor);
            }
            body.replace_range(open_start..=gt_pos, &replacement);
            cursor = open_start + replacement.len();
        }
        let _ = write!(
            toc,
            "<li class=\"toc-h{}\"><a href=\"#{}\">{}</a></li>",
            h.depth,
            escape_html(&h.slug),
            escape_html(&h.title)
        );
    }
    toc.push_str("</ul></nav>");
    body = body.replace("<p>[TOC]</p>", &toc);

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
    body = replace_wrapped(
        &body,
        "<pre><code class=\"language-mermaid\">",
        "</code></pre>",
        |src| {
            let svg = mermaid_engine::mermaid_svg_for_export(&unescape_html(src), dark)?;
            diagram += 1;
            Some(format!(
                "<figure class=\"mermaid\">{}</figure>",
                unique_svg_ids(&svg, diagram)
            ))
        },
    );
    // 白板（Excalidraw）：导出为内嵌矢量 SVG，独立 HTML / PDF 离线清晰可读；有效空白板静默吞掉不泄露 JSON
    for lang_cls in ["language-excalidraw", "language-whiteboard"] {
        let open = format!("<pre><code class=\"{lang_cls}\">");
        body = replace_wrapped(&body, &open, "</code></pre>", |src| {
            match crate::whiteboard::export_svg_for_document(&unescape_html(src), true) {
                crate::whiteboard::DocumentSvgExport::Svg(svg) => {
                    diagram += 1;
                    Some(format!(
                        "<figure class=\"mermaid\">{}</figure>",
                        unique_svg_ids(&svg, diagram)
                    ))
                }
                crate::whiteboard::DocumentSvgExport::Empty => Some(String::new()),
                crate::whiteboard::DocumentSvgExport::Invalid => None,
            }
        });
    }

    // 其余带语言标识的代码块：用与编辑器同一套语法高亮着色
    body = highlight_code_blocks(&body, dark);
    // 本地图片自动转 data URI（导出 HTML 独立便携，WebView2 打印 PDF 也能正常出图）
    body = inline_local_images(&body, base_dir);
    // 将 GitHub 提示块（含可选自定义 Emoji）转换成带语义 class 的 callout 样式
    body = transform_alerts(&body);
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
    render_body_and_headings(markdown, dark, base_dir, false).0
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
        return true;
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

fn sanitize_exported_html(html: &str) -> String {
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

fn build_html_sidebar(headings: &[ExportHeading]) -> (String, String) {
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
    let sidebar_html = format!(
        r#"<button class="plume-sidebar-open" id="plume-sidebar-open" type="button" aria-label="展开目录" title="展开目录">☰ 目录</button>
<div class="plume-sidebar-backdrop" id="plume-sidebar-backdrop"></div>
<aside class="plume-sidebar" id="plume-sidebar" aria-label="文档目录">
  <div class="plume-sidebar-head">
    <span class="plume-sidebar-title">目录</span>
    <button class="plume-sidebar-close" id="plume-sidebar-close" type="button" aria-label="收起目录" title="收起目录">«</button>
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

fn render_html_document(
    title: &str,
    body: &str,
    headings: &[ExportHeading],
    dark: bool,
    for_pdf: bool,
) -> String {
    let escaped_title = escape_html(title);
    let (bg, fg, muted, border, code_bg, link, mark_bg, side_bg, active_bg) = if dark {
        (
            "#191a1c", "#e4e6eb", "#9ca3af", "#33363d", "#222428", "#60a5fa",
            "#5b4a12", "#141518", "rgba(96, 165, 250, 0.14)",
        )
    } else {
        (
            "#ffffff", "#1f2328", "#64748b", "#e4e4e7", "#f8f9fa", "#006cca",
            "#fff1a8", "#f7f8fa", "rgba(0, 108, 202, 0.09)",
        )
    };
    // 代码块与编辑器同一套暖色代码底 / 正文色，语法高亮色才有正确对比；行内代码、表头仍用中性 code_bg
    let pre_bg = format!(
        "#{:06x}",
        if dark { highlight::DARK_CODE_BG } else { highlight::LIGHT_CODE_BG }
    );
    let pre_fg = format!("#{:06x}", highlight::palette(dark).text);
    let (sidebar_html, sidebar_js) = if for_pdf {
        (String::new(), String::new())
    } else {
        build_html_sidebar(headings)
    };
    let pdf_anchors = if for_pdf {
        build_pdf_anchor_strip(headings)
    } else {
        String::new()
    };
    let body_class = if !for_pdf && !headings.is_empty() {
        " class=\"has-sidebar\""
    } else {
        ""
    };
    // CSP 纵深防御：仅放行 Plume 自身精确哈希匹配的目录脚本，彻底阻断任何残余内联脚本或事件属性执行
    let script_src = sidebar_js
        .strip_prefix("<script>")
        .and_then(|s| s.strip_suffix("</script>"))
        .map(|inner| {
            let hash = crate::platform::updater::sha256_bytes(inner.as_bytes());
            format!("'sha256-{}'", base64_encode(&hash))
        })
        .unwrap_or_else(|| "'none'".to_string());
    let csp = format!(
        "default-src 'self' data: https: http:; style-src 'unsafe-inline'; script-src {script_src}; object-src 'none'; base-uri 'none';"
    );
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta http-equiv="Content-Security-Policy" content="{csp}" />
<title>{escaped_title}</title>
<style>
  * {{ box-sizing: border-box; }}
  html {{ -webkit-print-color-adjust: exact; print-color-adjust: exact; scroll-behavior: smooth; }}
  body {{
    margin: 0;
    padding: 0;
    background: {bg};
    color: {fg};
    font-family: "Microsoft YaHei UI", -apple-system, BlinkMacSystemFont, sans-serif;
    font-size: 15.5px;
    line-height: 1.7;
  }}
  .plume-page {{
    padding: 40px 28px 80px;
    transition: margin-left 0.2s ease;
  }}
  body.has-sidebar:not(.sidebar-collapsed) .plume-page {{
    margin-left: 268px;
  }}
  main {{
    max-width: 820px;
    margin: 0 auto;
    word-wrap: break-word;
  }}
  .plume-sidebar {{
    position: fixed;
    top: 0;
    left: 0;
    bottom: 0;
    width: 268px;
    background: {side_bg};
    border-right: 1px solid {border};
    display: flex;
    flex-direction: column;
    z-index: 40;
    transition: transform 0.2s ease;
  }}
  body.sidebar-collapsed .plume-sidebar {{
    transform: translateX(-100%);
  }}
  .plume-sidebar-head {{
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 14px 10px 16px;
    border-bottom: 1px solid {border};
    flex-shrink: 0;
  }}
  .plume-sidebar-title {{
    font-size: 13px;
    font-weight: 600;
    color: {muted};
    letter-spacing: 0.02em;
  }}
  .plume-sidebar-close {{
    border: none;
    background: transparent;
    color: {muted};
    cursor: pointer;
    width: 26px;
    height: 26px;
    border-radius: 6px;
    font-size: 15px;
    line-height: 1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }}
  .plume-sidebar-close:hover {{ background: {active_bg}; color: {fg}; }}
  .plume-sidebar-open {{
    position: fixed;
    top: 14px;
    left: 14px;
    z-index: 35;
    display: none;
    align-items: center;
    gap: 5px;
    padding: 6px 11px;
    border-radius: 8px;
    border: 1px solid {border};
    background: {side_bg};
    color: {fg};
    font-size: 12.5px;
    font-family: inherit;
    cursor: pointer;
    box-shadow: 0 2px 8px rgba(0, 0, 0, 0.08);
  }}
  .plume-sidebar-open:hover {{ border-color: {link}; color: {link}; }}
  body.sidebar-collapsed .plume-sidebar-open {{ display: inline-flex; }}
  .plume-sidebar-backdrop {{
    display: none;
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.35);
    z-index: 38;
  }}
  .plume-outline {{
    flex: 1;
    overflow-y: auto;
    padding: 10px 10px 24px;
  }}
  .plume-outline ul {{ list-style: none; margin: 0; padding: 0; }}
  .plume-outline li {{ margin: 1px 0; }}
  .plume-outline a {{
    display: block;
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 13px;
    line-height: 1.45;
    color: {muted};
    text-decoration: none;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    border-left: 2px solid transparent;
  }}
  .plume-outline a:hover {{ background: {active_bg}; color: {fg}; text-decoration: none; }}
  .plume-outline a.active {{
    background: {active_bg};
    color: {link};
    font-weight: 600;
    border-left-color: {link};
  }}
  .plume-outline .outline-lv-0 a {{ font-weight: 500; color: {fg}; }}
  .plume-outline .outline-lv-1 a {{ padding-left: 20px; }}
  .plume-outline .outline-lv-2 a {{ padding-left: 32px; font-size: 12.5px; }}
  .plume-outline .outline-lv-3 a {{ padding-left: 44px; font-size: 12.5px; }}
  .plume-outline .outline-lv-4 a, .plume-outline .outline-lv-5 a {{ padding-left: 54px; font-size: 12px; }}
  @media (max-width: 1079px) {{
    body.has-sidebar:not(.sidebar-collapsed) .plume-page {{ margin-left: 0; padding-top: 56px; }}
    .plume-sidebar {{ transform: translateX(-100%); box-shadow: 4px 0 20px rgba(0, 0, 0, 0.16); }}
    .plume-sidebar-open {{ display: inline-flex; }}
    body.sidebar-mobile-open .plume-sidebar {{ transform: translateX(0); }}
    body.sidebar-mobile-open .plume-sidebar-backdrop {{ display: block; }}
  }}
  h1, h2, h3, h4, h5, h6 {{
    margin-top: 1.55em;
    margin-bottom: 0.55em;
    font-weight: 600;
    line-height: 1.3;
    scroll-margin-top: 20px;
  }}
  h1 {{ font-size: 1.85em; padding-bottom: 0.3em; border-bottom: 1px solid {border}; }}
  h2 {{ font-size: 1.45em; padding-bottom: 0.25em; border-bottom: 1px solid {border}; }}
  h3 {{ font-size: 1.2em; }}
  a {{ color: {link}; text-decoration: none; }}
  a:hover {{ text-decoration: underline; }}
  mark {{ background: {mark_bg}; color: inherit; padding: 0 0.2em; border-radius: 3px; }}
  blockquote {{
    margin: 1em 0;
    padding: 0.55em 1em;
    border-left: 4px solid {border};
    color: {muted};
    background: {code_bg};
    border-radius: 0 8px 8px 0;
  }}
  blockquote > :first-child {{ margin-top: 0; }}
  blockquote > :last-child {{ margin-bottom: 0; }}
  blockquote.alert .alert-title {{ font-weight: 700; margin: 0 0 0.35em 0; }}
  blockquote.alert-note {{ border-left-color: #2563eb; }}
  blockquote.alert-note .alert-title {{ color: #2563eb; }}
  blockquote.alert-tip {{ border-left-color: #16a34a; }}
  blockquote.alert-tip .alert-title {{ color: #16a34a; }}
  blockquote.alert-important {{ border-left-color: #7c3aed; }}
  blockquote.alert-important .alert-title {{ color: #7c3aed; }}
  blockquote.alert-warning {{ border-left-color: #d97706; }}
  blockquote.alert-warning .alert-title {{ color: #d97706; }}
  blockquote.alert-caution {{ border-left-color: #dc2626; }}
  blockquote.alert-caution .alert-title {{ color: #dc2626; }}
  code {{
    font-family: Consolas, "SF Mono", Menlo, "Microsoft YaHei UI", monospace;
    font-size: 0.88em;
    background: {code_bg};
    padding: 0.14em 0.38em;
    border-radius: 4px;
  }}
  pre {{
    background: {pre_bg};
    color: {pre_fg};
    border: 1px solid {border};
    border-radius: 8px;
    padding: 12px 16px;
    overflow-x: auto;
    line-height: 1.55;
  }}
  pre .code-lang {{
    font-family: "Microsoft YaHei UI", -apple-system, sans-serif;
    font-size: 12px;
    line-height: 1.4;
    color: {muted};
    margin-bottom: 6px;
    user-select: none;
  }}
  pre code {{ background: none; padding: 0; font-size: 13.5px; color: inherit; }}
  table {{
    border-collapse: collapse;
    width: 100%;
    margin: 1.2em 0;
  }}
  th, td {{
    border: 1px solid {border};
    padding: 8px 12px;
  }}
  th:not([align]), td:not([align]) {{ text-align: left; }}
  th {{ background: {code_bg}; font-weight: 600; }}
  kbd {{
    font-family: Consolas, "Microsoft YaHei UI", monospace;
    font-size: 0.85em;
    padding: 0.1em 0.45em;
    border: 1px solid {border};
    border-bottom-width: 2px;
    border-radius: 4px;
    background: {code_bg};
  }}
  hr {{ border: none; border-top: 1px solid {border}; margin: 2em 0; }}
  img {{ max-width: 100%; border-radius: 6px; }}
  img:not([height]) {{ height: auto; }}
  video {{ max-width: 100%; border-radius: 10px; background: #000; display: block; margin: 12px 0; }}
  li:has(> input[type="checkbox"]:checked) {{ text-decoration: line-through; color: {muted}; }}
  figure.mermaid {{ margin: 1.2em 0; text-align: center; overflow-x: auto; }}
  figure.mermaid svg {{ max-width: 100%; height: auto; }}
  .math-display {{ margin: 1em 0; text-align: center; overflow-x: auto; }}
  :is(ol, ul) ol {{ list-style-type: lower-alpha; }}
  :is(ol, ul) :is(ol, ul) ol {{ list-style-type: lower-roman; }}
  :is(ol, ul) :is(ol, ul) :is(ol, ul) ol {{ list-style-type: decimal; }}
  :is(ol, ul) :is(ol, ul) :is(ol, ul) :is(ol, ul) ol {{ list-style-type: lower-alpha; }}
  :is(ol, ul) :is(ol, ul) :is(ol, ul) :is(ol, ul) :is(ol, ul) ol {{ list-style-type: lower-roman; }}
  nav.toc ul {{ list-style: none; padding-left: 0; }}
  nav.toc .toc-h2 {{ padding-left: 1.2em; }}
  nav.toc .toc-h3 {{ padding-left: 2.4em; }}
  nav.toc .toc-h4, nav.toc .toc-h5, nav.toc .toc-h6 {{ padding-left: 3.6em; }}
  li:has(> input[type="checkbox"]) {{ list-style: none; margin-left: -1.4em; }}
  li > input[type="checkbox"] {{ margin: 0 0.45em 0 0; vertical-align: -0.1em; }}
  section.footnotes {{ margin-top: 2.5em; padding-top: 0.5em; border-top: 1px solid {border}; color: {muted}; font-size: 0.92em; }}
  .sr-only {{ position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; }}
  @media print {{
    body {{ padding: 0; background: #ffffff; }}
    .plume-sidebar, .plume-sidebar-open, .plume-sidebar-backdrop {{ display: none !important; }}
    .plume-page {{ margin-left: 0 !important; padding: 0 !important; }}
    main {{ max-width: none; }}
    pre {{ white-space: pre-wrap; word-break: break-word; overflow-x: visible; }}
    pre, blockquote, table, figure.mermaid, .math-display, img {{ break-inside: avoid; }}
    h1, h2, h3, h4 {{ break-after: avoid; }}
  }}
</style>
</head>
<body{body_class}>
{sidebar_html}<div class="plume-page">
<main>
{pdf_anchors}{body}
</main>
</div>
{sidebar_js}
</body>
</html>
"#
    )
}

pub fn render_standalone_html(
    title: &str,
    markdown: &str,
    dark: bool,
    base_dir: Option<&Path>,
) -> String {
    let (body, headings) = render_body_and_headings(markdown, dark, base_dir, false);
    render_html_document(title, &body, &headings, dark, false)
}

/// 生成供离屏 WebView2 打印 A4 PDF 使用的浅色 HTML，同时返回完整 H1–H6 标题列表以注入原生 PDF `/Outlines` 书签。
pub fn render_pdf_html(
    title: &str,
    markdown: &str,
    base_dir: Option<&Path>,
) -> (String, Vec<ExportHeading>) {
    let (body, headings) = render_body_and_headings(markdown, false, base_dir, true);
    let html = render_html_document(title, &body, &headings, false, true);
    (html, headings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_export_renders_gfm_and_alerts() {
        let html = render_standalone_html(
            "Demo",
            "# Hi\n\n> [!TIP]\n> Great tip\n\n| A | B |\n| - | - |\n| 1 | 2 |\n",
            false,
            None,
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
        let html = render_standalone_html("Quiet", md, false, None);
        assert!(html.contains("<h1 align=\"center\" id=\"quiet\">Quiet</h1>"));
        assert!(html.contains("class=\"plume-sidebar\""));
        assert!(html.contains("href=\"#quiet\""));
        assert!(html.contains("href=\"#功能\""));
        assert!(html.contains("href=\"#性能\""));

        let (pdf_html, headings) = render_pdf_html("Quiet", md, None);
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
            let html = render_standalone_html("Guide", md, false, None);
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
        let html = render_standalone_html("Sec", md, false, None);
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
        let html = render_standalone_html("Sec", md, false, None);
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
}
