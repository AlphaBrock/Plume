//! 把 Markdown 变成能直接粘进微信公众号编辑器的 HTML。
//!
//! 公众号编辑器粘贴时会改写内容，下面是已知的限制和这里的办法。依据是 doocs/md 的
//! `clipboard.ts`、`clipboard-dom.ts`、`wechat-svg.ts` 和它们的测试：
//!
//! | 公众号的行为 | 这里的办法 |
//! |---|---|
//! | 丢掉 `<style>`、class、id、CSS 变量、脚本 | 样式全写在标签上，只输出认识的标签和属性（[`style`]） |
//! | 首尾两段并进光标所在的段落，丢样式 | 前后各垫一个不占高度的空段落 |
//! | `<blockquote>` 自带一条灰色左边线 | 引用和提示块用 `<section>` |
//! | `li` 里再套列表会多出空项，自带的列表记号不可靠 | 子列表挪到 `li` 后面，记号直接写成文字 |
//! | 页内跳转的 `href="#…"` 会让草稿保存失败，外链点不了 | 去掉页内链接；外链改成编号，网址列在文末 |
//! | 代码里的空格和换行会被并掉 | 空格写成 `&nbsp;`，换行写成 `<br/>` |
//! | 排版检查对超宽内容报错，对故意横向滚动的除外 | 代码块、表格标 `data-ignore-width` 并可横向滚动 |
//! | `<img>` 的 `width`、`height` 属性无效 | 写进 `style` |
//! | SVG 的 `<defs>`、`<marker>`、`<use>`、`url(#…)` 被删 | 展开成普通路径（[`svg`]），展开不了的改用图片 |
//! | 读不到本机文件 | 图片以 `data:` 内嵌，粘贴时由编辑器上传（[`images`]） |

mod images;
mod svg;
mod style;

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::Locale;
use crate::markdown::html_ast::{DomElement, DomNode, parse_dom};
use crate::markdown::richtext::{is_image_extension, is_video_extension, ordered_marker};
use crate::markdown::style::AlertKind;
use crate::markdown::{emoji, highlight};
use crate::media::image_cache;
use crate::media::mermaid_engine;
use crate::media::video_player::is_audio_extension_uri;
use crate::whiteboard::WbError;
use super::html::{code_label, render_raw_html};
use super::scope::{ExportScope, file_name_of, looks_like_svg_bytes};

/// 公众号正文栏的宽度
const COLUMN: f32 = 677.0;
const QUOTE_MARK: &str = "“";

pub struct Article {
    pub html: String,
    /// 给不认 HTML 的地方粘贴用
    pub text: String,
    /// 带不进公众号、只在文中留了记号的图片、视频和音频
    pub missing: usize,
}

/// 始终按浅色渲染。要解码图片、排公式和图表，在后台线程调用
pub fn render(markdown: &str, scope: &ExportScope) -> Article {
    let nodes = parse_dom(&render_raw_html(markdown, false).body);
    let mut r = Renderer {
        out: String::with_capacity(markdown.len() * 4),
        scope,
        notes: HashMap::new(),
        refs: Vec::new(),
        pictures: HashMap::new(),
        missing: 0,
        last: Last::Nothing,
    };
    r.collect_notes(&nodes);

    // 首尾垫一段：公众号会把第一段和最后一段并进光标所在的段落，丢掉它们的样式
    const EDGE: &str = "<p style=\"margin:0;font-size:0;line-height:0;\">&nbsp;</p>";
    r.out.push_str(EDGE);
    let _ = write!(r.out, "<section style=\"{}\">", style::article());
    r.blocks(&nodes, Ctx::default());
    r.references();
    r.out.push_str("</section>");
    r.out.push_str(EDGE);

    let text = plain_text(&r.out);
    Article { html: r.out, text, missing: r.missing }
}

fn escape_into(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(ch),
        }
    }
}

/// 文末列表里的一条
#[derive(PartialEq, Eq)]
enum Reference {
    Link { title: String, url: String },
    /// Markdown 脚注，值是 `li` 的 id
    Note(String),
}

/// 当前位置的样式环境
#[derive(Clone, Copy, Default)]
struct Ctx {
    /// 引用、提示块、单元格、列表项里：段落间距小一些，最后一段下面不留白
    tight: bool,
    ink: Option<&'static str>,
    /// 灰底的提示块里
    on_surface: bool,
    /// 单元格和文末列表里：字号和颜色跟着容器
    inherit: bool,
    /// 文末列表里的链接直接写出网址，不再编号
    in_refs: bool,
    lists: u8,
    ordered: u8,
    /// 独立的块（图片、表格、代码块）该用的外边距，由 `blocks` 逐块填上
    margin: &'static str,
}

impl Ctx {
    fn tight(self) -> Self {
        Self { tight: true, ..self }
    }
}

#[derive(Clone)]
struct Resolved {
    src: String,
    display_width: Option<f32>,
}

struct Renderer<'a> {
    out: String,
    scope: &'a ExportScope<'a>,
    notes: HashMap<String, Vec<DomNode>>,
    refs: Vec<Reference>,
    /// 同一张图多处用到时只处理一次
    pictures: HashMap<String, Option<Resolved>>,
    missing: usize,
    last: Last,
}

/// 上一块是什么，决定标题上面留多少白
#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Nothing,
    Heading(u8),
    Other,
}

fn attr<'e>(el: &'e DomElement, name: &str) -> &'e str {
    el.attrs.get(name).map_or("", String::as_str)
}

fn is_blank(node: &DomNode) -> bool {
    matches!(node, DomNode::Text(t) if t.trim_matches(|c: char| c.is_ascii_whitespace()).is_empty())
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "body" | "center" | "details" | "dd" | "div" | "dl" | "dt" | "fieldset"
            | "figcaption" | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "hr" | "html"
            | "li" | "main" | "nav" | "ol" | "p" | "pre" | "section" | "summary" | "table" | "ul"
    )
}

fn is_block(node: &DomNode) -> bool {
    matches!(node, DomNode::Element(el) if is_block_tag(&el.tag))
}

fn text_of(nodes: &[DomNode]) -> String {
    fn push(nodes: &[DomNode], out: &mut String) {
        for node in nodes {
            match node {
                DomNode::Text(t) => out.push_str(t),
                DomNode::Element(el) if el.tag == "br" => out.push('\n'),
                DomNode::Element(el) => push(&el.children, out),
            }
        }
    }
    let mut out = String::new();
    push(nodes, &mut out);
    out
}

/// 图片，或者只包着图片的链接（徽章）
fn as_picture(node: &DomNode) -> Option<&DomElement> {
    let DomNode::Element(el) = node else {
        return None;
    };
    match el.tag.as_str() {
        "img" | "svg" => Some(el),
        "a" | "picture" => {
            let mut inner = el.children.iter().filter(|n| !is_blank(n) && !matches!(n, DomNode::Element(e) if e.tag == "source"));
            let first = as_picture(inner.next()?)?;
            inner.next().is_none().then_some(first)
        }
        _ => None,
    }
}

/// HTML 里手写的样式只留排版用得上、公众号也认的几样
fn own_style(el: &DomElement) -> String {
    const KEEP: [&str; 9] = [
        "color", "background", "background-color", "font-size", "font-weight", "font-style", "text-align", "text-decoration", "line-height",
    ];
    let mut out = String::new();
    for declaration in attr(el, "style").split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        let plain = !value.is_empty() && !value.contains(['"', '<', '>', '\\']) && !value.to_ascii_lowercase().contains("var(") && !value.contains("url(");
        if plain && KEEP.contains(&name.as_str()) {
            let _ = write!(out, "{name}:{value};");
        }
    }
    if let align @ ("center" | "right") = attr(el, "align").to_ascii_lowercase().as_str() {
        let _ = write!(out, "text-align:{align};");
    }
    if el.tag == "center" {
        out.push_str("text-align:center;");
    }
    if el.tag == "font"
        && let Some(rgba) = crate::markdown::html_ast::parse_html_color(attr(el, "color"))
    {
        let _ = write!(out, "color:#{};", crate::markdown::html_ast::rgba_to_hex6(rgba).trim_start_matches('#'));
    }
    out
}

impl Renderer<'_> {
    fn text(&mut self, text: &str) {
        escape_into(&mut self.out, text);
    }

    fn open(&mut self, tag: &str, style: &str) {
        let _ = write!(self.out, "<{tag} style=\"{style}\">");
    }

    fn close(&mut self, tag: &str) {
        let _ = write!(self.out, "</{tag}>");
    }

    /// 先把脚注内容收起来，引用到时再编号
    fn collect_notes(&mut self, nodes: &[DomNode]) {
        for node in nodes {
            let DomNode::Element(el) = node else {
                continue;
            };
            if el.tag == "li" && attr(el, "id").starts_with("user-content-fn-") {
                self.notes.insert(attr(el, "id").to_string(), el.children.clone());
            } else if el.tag == "section" || el.tag == "ol" {
                self.collect_notes(&el.children);
            }
        }
    }

    /// 编号从 1 开始，同一个网址、同一条脚注只编一次
    fn reference(&mut self, reference: Reference) -> usize {
        let same = |r: &Reference| match (r, &reference) {
            (Reference::Link { url: a, .. }, Reference::Link { url: b, .. }) => a == b,
            (a, b) => a == b,
        };
        if let Some(i) = self.refs.iter().position(same) {
            return i + 1;
        }
        self.refs.push(reference);
        self.refs.len()
    }

    fn reference_mark(&mut self, n: usize) {
        let _ = write!(self.out, "<sup style=\"{}\">[{n}]</sup>", style::reference_mark());
    }

    fn references(&mut self) {
        if self.refs.is_empty() {
            return;
        }
        let _ = write!(self.out, "<p style=\"{}\">", style::references_title());
        self.out.push_str(self.scope.locale.text("wechat_references"));
        self.out.push_str("</p>");
        let ctx = Ctx { in_refs: true, inherit: true, tight: true, ..Ctx::default() };
        // 脚注里还可能引用别的脚注，边写边变长
        let mut i = 0;
        while i < self.refs.len() {
            self.open("section", &style::reference());
            let _ = write!(self.out, "[{}] ", i + 1);
            match &self.refs[i] {
                Reference::Link { title, url } => {
                    let line = if title.is_empty() { url.clone() } else { format!("{title}: {url}") };
                    self.text(&line);
                }
                Reference::Note(id) => {
                    let body = self.notes.get(id).cloned().unwrap_or_default();
                    for (index, node) in body.iter().filter(|n| !is_blank(n)).enumerate() {
                        match node {
                            DomNode::Element(el) if el.tag == "p" => {
                                if index > 0 {
                                    self.out.push_str("<br/>");
                                }
                                self.inline(&el.children, ctx);
                            }
                            node if is_block(node) => self.blocks(std::slice::from_ref(node), ctx),
                            node => self.inline(std::slice::from_ref(node), ctx),
                        }
                    }
                }
            }
            self.close("section");
            i += 1;
        }
    }

    fn blocks(&mut self, nodes: &[DomNode], ctx: Ctx) {
        let last = nodes.iter().rposition(|n| !is_blank(n));
        let mut i = 0;
        while i < nodes.len() {
            if is_blank(&nodes[i]) {
                i += 1;
                continue;
            }
            if let DomNode::Element(el) = &nodes[i]
                && is_block_tag(&el.tag)
            {
                let before = self.out.len();
                let is_last = Some(i) == last;
                self.block(el, Ctx { margin: style::block_margin(ctx.tight, is_last), ..ctx }, is_last);
                if self.out.len() > before && !matches!(el.tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    self.last = Last::Other;
                }
                i += 1;
                continue;
            }
            // 没有包在段落里的文字和图片
            let end = nodes[i..].iter().position(is_block).map_or(nodes.len(), |n| i + n);
            let is_last = last.is_some_and(|last| last < end);
            self.paragraph(&nodes[i..end], "", Ctx { margin: style::block_margin(ctx.tight, is_last), ..ctx }, is_last);
            self.last = Last::Other;
            i = end;
        }
    }

    fn paragraph(&mut self, nodes: &[DomNode], own: &str, ctx: Ctx, last: bool) {
        let visible: Vec<&DomNode> = nodes.iter().filter(|n| !is_blank(n)).collect();
        if visible.is_empty() || text_of(nodes).trim() == "[TOC]" {
            // 公众号里不能跳到文内标题，目录点不了，不留
            return;
        }
        let is_br = |n: &DomNode| matches!(n, DomNode::Element(el) if el.tag == "br");
        let only_pictures = visible.iter().all(|n| is_br(n) || as_picture(n).is_some());
        if only_pictures && visible.iter().any(|n| !is_br(n)) {
            for line in visible.split(|n| is_br(n)).filter(|line| !line.is_empty()) {
                if let [one] = line {
                    self.figure(as_picture(one).expect("checked above"), own, ctx);
                } else {
                    // 一行多张小图（徽章）并排放
                    self.open("p", &format!("{}text-align:center;{own}", style::paragraph(style::PARAGRAPH, None)));
                    for node in line {
                        self.inline_picture(as_picture(node).expect("checked above"));
                        self.out.push(' ');
                    }
                    self.close("p");
                }
            }
            return;
        }
        let margin = match (ctx.tight, last) {
            (true, true) => "0",
            (true, false) => "0 0 10px",
            _ => style::PARAGRAPH,
        };
        // 单元格和文末列表有自己的字号
        let mut style = if ctx.inherit { format!("margin:{margin};") } else { style::paragraph(margin, ctx.ink) };
        style.push_str(own);
        self.open("p", &style);
        self.inline(nodes, ctx);
        self.close("p");
    }

    fn block(&mut self, el: &DomElement, ctx: Ctx, last: bool) {
        let before = self.last;
        match el.tag.as_str() {
            "p" | "dt" | "summary" | "figcaption" => {
                if el.children.iter().any(is_block) {
                    return self.blocks(&el.children, ctx);
                }
                let own = match el.tag.as_str() {
                    "p" => own_style(el),
                    "figcaption" => style::caption(),
                    _ => "font-weight:600;".to_string(),
                };
                self.paragraph(&el.children, &own, ctx, last && el.tag == "p");
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let inner: Vec<DomNode> = el.children.iter().filter(|n| !is_blank(n)).cloned().collect();
                if inner.is_empty() || attr(el, "id") == "footnote-label" {
                    return;
                }
                if let [one] = inner.as_slice()
                    && let Some(picture) = as_picture(one)
                {
                    return self.figure(picture, "", ctx);
                }
                let depth = el.tag.as_bytes()[1] - b'0';
                let top = style::heading_top(depth, before == Last::Nothing, match before {
                    Last::Heading(above) => Some(above),
                    _ => None,
                });
                self.open(&el.tag, &format!("{}{}", style::heading(depth, top), own_style(el)));
                if depth == 2 {
                    self.open("span", &style::section_title());
                    self.inline(&el.children, ctx);
                    self.close("span");
                } else {
                    self.inline(&el.children, ctx);
                }
                self.close(&el.tag);
                self.last = Last::Heading(depth);
            }
            "blockquote" => self.quote(el, ctx),
            "ul" | "ol" => self.list(el, ctx, last),
            "li" => {
                let list = DomElement { tag: "ul".into(), attrs: HashMap::new(), children: vec![DomNode::Element(el.clone())] };
                self.list(&list, ctx, last);
            }
            "pre" => self.code_block(el, ctx),
            "table" => self.table(el, ctx),
            "hr" => {
                let _ = write!(self.out, "<p style=\"{}\">···</p>", style::rule());
            }
            "dd" => {
                self.open("section", "margin:0 0 10px;padding:0 0 0 1.4em;");
                self.blocks(&el.children, ctx.tight());
                self.close("section");
            }
            "section" if el.attrs.contains_key("data-footnotes") => {}
            // 折叠块点不开，整个展开；其余容器只留对齐和颜色
            _ => {
                let own = own_style(el);
                if own.is_empty() {
                    self.blocks(&el.children, ctx);
                } else {
                    self.open("section", &own);
                    self.blocks(&el.children, ctx);
                    self.close("section");
                }
            }
        }
    }

    fn quote(&mut self, el: &DomElement, ctx: Ctx) {
        if let Some((kind, title, body)) = split_alert(el) {
            let locale = self.scope.locale;
            let (color, tint, name) = match kind {
                AlertKind::Note => ("#0066cc", "#eff5fc", locale.text("wechat_alert_note")),
                AlertKind::Tip => ("#1a7f37", "#eff7f1", locale.text("wechat_alert_tip")),
                AlertKind::Important => ("#7c3aed", "#f5f1fd", locale.text("wechat_alert_important")),
                AlertKind::Warning => ("#a85400", "#fcf4ea", locale.text("wechat_alert_warning")),
                AlertKind::Caution => ("#c9252d", "#fcf0f0", locale.text("wechat_alert_caution")),
            };
            self.open("section", &style::alert(ctx.margin, tint));
            self.open("p", &style::alert_title(color));
            if let Some(emoji) = title {
                self.text(&format!("{emoji} "));
            }
            self.out.push_str(name);
            self.close("p");
            self.blocks(&body, Ctx { on_surface: true, ink: None, ..ctx.tight() });
            self.close("section");
            return;
        }
        // 公众号给 `<blockquote>` 自带一条灰边，会和主题的叠成两条
        self.open("section", &style::quote(ctx.margin, ctx.tight));
        if !ctx.tight {
            let _ = write!(self.out, "<p style=\"{}\">{QUOTE_MARK}</p>", style::quote_mark());
        }
        self.blocks(&el.children, Ctx { ink: Some(style::QUOTE_INK), on_surface: true, ..ctx.tight() });
        self.close("section");
    }

    fn list(&mut self, el: &DomElement, ctx: Ctx, last: bool) {
        let ordered = el.tag == "ol";
        let items: Vec<&DomElement> = el
            .children
            .iter()
            .filter_map(|n| match n {
                DomNode::Element(li) if li.tag == "li" => Some(li),
                _ => None,
            })
            .collect();
        let start = attr(el, "start").parse::<u32>().unwrap_or(1);
        let marker = |i: usize| {
            if ordered {
                ordered_marker(start.saturating_add(i as u32), ctx.ordered)
            } else {
                ["•", "◦", "▪"][usize::from(ctx.lists) % 3].to_string()
            }
        };
        let longest = (0..items.len()).map(|i| marker(i).chars().count()).max().unwrap_or(1);
        let width = if ordered { 0.5 + 0.5 * longest.max(2) as f32 } else { 1.2 };
        let inner = Ctx { lists: ctx.lists + 1, ordered: ctx.ordered + u8::from(ordered), ..ctx };

        self.open(&el.tag, &style::list(ctx.lists > 0, ctx.tight, last));
        for (i, li) in items.iter().enumerate() {
            let mut children = li.children.clone();
            let mut mark = marker(i);
            let checked = take_checkbox(&mut children);
            if let Some(checked) = checked {
                // 后面跟 U+FE0E：不加的话 iPhone 会画成彩色表情
                mark = if checked { "☑\u{fe0e}" } else { "☐" }.to_string();
            }
            // 子列表挪到这一项后面，这一项被它隔开的几段各成一项，只有第一段带记号
            let mut mark = Some(mark.as_str());
            let is_list = |n: &DomNode| matches!(n, DomNode::Element(e) if e.tag == "ul" || e.tag == "ol");
            let mut at = 0;
            while at <= children.len() {
                let end = children[at..].iter().position(is_list).map_or(children.len(), |n| at + n);
                if mark.is_some() || children[at..end].iter().any(|n| !is_blank(n)) {
                    self.list_item(&children[at..end], mark.take(), checked, width.max(1.4), inner);
                }
                if let Some(DomNode::Element(nested)) = children.get(end) {
                    self.list(nested, inner, false);
                }
                at = end + 1;
            }
        }
        self.close(&el.tag);
    }

    fn list_item(&mut self, nodes: &[DomNode], mark: Option<&str>, checked: Option<bool>, width: f32, ctx: Ctx) {
        let done = checked == Some(true);
        let ctx = Ctx { ink: if done { Some(style::MUTED) } else { ctx.ink }, ..ctx };
        self.open("li", &style::list_item(width, ctx.ink));
        self.open("span", &style::list_marker(width));
        self.text(mark.unwrap_or("\u{a0}"));
        self.out.push_str("</span>");

        let first = nodes.iter().position(|n| !is_blank(n)).unwrap_or(nodes.len());
        let nodes = &nodes[first..];
        let ctx = ctx.tight();
        // 第一段和记号同一行，后面的内容各成一块
        let rest = match nodes.first() {
            Some(DomNode::Element(p)) if p.tag == "p" => {
                self.item_text(&p.children, done, ctx);
                &nodes[1..]
            }
            _ => {
                let end = nodes.iter().position(is_block).unwrap_or(nodes.len());
                self.item_text(&nodes[..end], done, ctx);
                &nodes[end..]
            }
        };
        if rest.iter().any(|n| !is_blank(n)) {
            self.open("section", "margin:6px 0 0;text-indent:0;");
            self.blocks(rest, ctx);
            self.close("section");
        }
        self.close("li");
    }

    /// 做完的任务划掉
    fn item_text(&mut self, nodes: &[DomNode], done: bool, ctx: Ctx) {
        if done {
            self.open("span", style::DONE);
            self.inline(nodes, ctx);
            self.close("span");
        } else {
            self.inline(nodes, ctx);
        }
    }

    fn table(&mut self, el: &DomElement, ctx: Ctx) {
        fn rows<'e>(nodes: &'e [DomNode], out: &mut Vec<&'e DomElement>) {
            for node in nodes {
                if let DomNode::Element(el) = node {
                    match el.tag.as_str() {
                        "tr" => out.push(el),
                        "thead" | "tbody" | "tfoot" => rows(&el.children, out),
                        _ => {}
                    }
                }
            }
        }
        let mut trs = Vec::new();
        rows(&el.children, &mut trs);
        let cells = |tr: &'_ DomElement| -> Vec<DomElement> {
            tr.children
                .iter()
                .filter_map(|n| match n {
                    DomNode::Element(c) if c.tag == "td" || c.tag == "th" => Some(c.clone()),
                    _ => None,
                })
                .collect()
        };
        // 每列按内容定一个最小宽度：短的不折行，长的最多撑到 14 个字再折；列多放不下时整张表横向滚动
        let mut widths: Vec<f32> = Vec::new();
        for tr in &trs {
            let row = cells(tr);
            if row.iter().any(|c| !attr(c, "colspan").is_empty()) {
                continue;
            }
            for (i, cell) in row.iter().enumerate() {
                let text = text_of(&cell.children);
                let longest = text.lines().map(visual_width).fold(0.0, f32::max);
                if widths.len() <= i {
                    widths.push(0.0);
                }
                widths[i] = widths[i].max(longest.clamp(2.0, 14.0));
            }
        }

        let _ = write!(
            self.out,
            "<section data-ignore-width=\"\" style=\"margin:{};max-width:100%;overflow-x:auto;-webkit-overflow-scrolling:touch;text-indent:0;\">",
            ctx.margin
        );
        let _ = write!(self.out, "<table data-ignore-width=\"\" style=\"{}\"><tbody>", style::TABLE);
        for tr in trs {
            self.out.push_str("<tr>");
            let row = cells(tr);
            for (i, cell) in row.iter().enumerate() {
                let align = match attr(cell, "align").to_ascii_lowercase().as_str() {
                    "center" => "center",
                    "right" => "right",
                    _ => "left",
                };
                let spans = !attr(cell, "colspan").is_empty();
                let width = if spans { 2.0 } else { widths.get(i).copied().unwrap_or(2.0) };
                let _ = write!(self.out, "<{}", cell.tag);
                for name in ["colspan", "rowspan"] {
                    if let Ok(n) = attr(cell, name).parse::<u16>() {
                        let _ = write!(self.out, " {name}=\"{n}\"");
                    }
                }
                let _ = write!(self.out, " style=\"{}\">", style::cell(cell.tag == "th", align, width, i == 0, i + 1 == row.len()));
                if cell.children.iter().any(is_block) {
                    self.blocks(&cell.children, Ctx { inherit: true, ..ctx.tight() });
                } else {
                    self.inline(&cell.children, ctx.tight());
                }
                self.close(&cell.tag);
            }
            self.out.push_str("</tr>");
        }
        self.out.push_str("</tbody></table></section>");
    }

    fn code_block(&mut self, el: &DomElement, ctx: Ctx) {
        let class = el
            .children
            .iter()
            .find_map(|n| match n {
                DomNode::Element(code) if code.tag == "code" => Some(attr(code, "class")),
                _ => None,
            })
            .unwrap_or("");
        let source = text_of(&el.children);
        let lang = class.split_whitespace().find_map(|c| c.strip_prefix("language-")).unwrap_or("");
        if class.contains("math-display") {
            if let Some(svg) = formula(&source, true) {
                self.open("section", &format!("margin:{};max-width:100%;overflow-x:auto;text-align:center;text-indent:0;", ctx.margin));
                self.out.push_str(&svg);
                self.close("section");
                return;
            }
        } else if lang.eq_ignore_ascii_case("mermaid") {
            if self.diagram(&source, ctx.margin) {
                return;
            }
        } else if lang.eq_ignore_ascii_case("excalidraw") || lang.eq_ignore_ascii_case("whiteboard") {
            match images::from_whiteboard(source.trim()) {
                Ok(picture) => {
                    let (src, width) = (picture.uri, picture.display_width);
                    return self.picture_block(&Resolved { src, display_width: width }, ctx.margin, "", "", None);
                }
                Err(WbError::EmptyCanvas) => return,
                Err(_) => {}
            }
        }
        let _ = write!(self.out, "<pre data-ignore-width=\"\" style=\"{}\">", style::code_block(ctx.margin, ctx.on_surface));
        let label = code_label(lang);
        if let Some(label) = &label {
            self.open("span", &style::code_lang());
            self.text(label);
            self.close("span");
        }
        let _ = write!(self.out, "<code style=\"{}\"><span style=\"display:block;\">", style::code_block_inner(label.is_some()));
        push_code(&mut self.out, &highlight::highlight_html(lang, source.trim_end_matches('\n'), false));
        self.out.push_str("</span></code></pre>");
    }

    /// 能放进正文栏的图表用矢量；更宽的缩小后看不清字，用图片，读者可以点开放大
    fn diagram(&mut self, source: &str, margin: &str) -> bool {
        let Some(raw) = mermaid_engine::mermaid_svg_for_export(source, false) else {
            return false;
        };
        if let Some(baked) = svg::bake(&raw, svg::Ink::Lines).filter(|b| b.width <= COLUMN) {
            let (w, h) = (baked.width.round(), baked.height.round());
            self.open("section", &format!("margin:{margin};text-align:center;text-indent:0;"));
            let _ = write!(
                self.out,
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{w}\" height=\"{h}\" preserveAspectRatio=\"xMidYMid meet\" style=\"display:block;margin:0 auto;width:100%;max-width:{w}px;height:auto;\">{}</svg>",
                baked.width, baked.height, baked.body
            );
            self.close("section");
            return true;
        }
        let Some(picture) = images::from_svg(raw.as_bytes()) else {
            return false;
        };
        self.picture_block(&Resolved { src: picture.uri, display_width: picture.display_width }, margin, "", "", None);
        true
    }

    /// 单独成行的图片，下面带说明
    fn figure(&mut self, el: &DomElement, own: &str, ctx: Ctx) {
        if el.tag == "svg" {
            match images::from_svg(attr(el, "__raw_svg").as_bytes()) {
                Some(p) => self.picture_block(&Resolved { src: p.uri, display_width: p.display_width }, ctx.margin, "", "", None),
                None => self.missing_block(self.scope.locale.text("wechat_missing_image"), "SVG"),
            }
            return;
        }
        let src = attr(el, "src");
        if let Some(label) = media_label(src, self.scope.locale) {
            return self.missing_block(label, &file_name_of(src));
        }
        let Some(resolved) = self.resolve(src) else {
            return self.missing_block(self.scope.locale.text("wechat_missing_image"), &file_name_of(src));
        };
        let caption = caption(el, src).filter(|_| !ctx.tight);
        self.picture_block(&resolved, ctx.margin, &size_style(el, resolved.display_width), own, Some((attr(el, "alt"), caption)));
    }

    fn picture_block(&mut self, picture: &Resolved, margin: &str, size: &str, own: &str, text: Option<(&str, Option<&str>)>) {
        let size = if size.is_empty() { width_style(picture.display_width) } else { size.to_string() };
        self.open("section", &format!("margin:{margin};text-align:center;text-indent:0;{own}"));
        self.out.push_str("<img src=\"");
        self.text(&picture.src);
        self.out.push_str("\" alt=\"");
        self.text(text.map_or("", |t| t.0));
        // 用 inline-block 而不是 block，才跟着外层的 text-align 走
        let _ = write!(self.out, "\" style=\"display:inline-block;vertical-align:middle;max-width:100%;border-radius:8px;{size}\"/>");
        if let Some(caption) = text.and_then(|t| t.1) {
            self.open("p", &style::caption());
            self.text(caption);
            self.close("p");
        }
        self.close("section");
    }

    fn inline_picture(&mut self, el: &DomElement) {
        let label = self.scope.locale.text("wechat_missing_image");
        if el.tag == "svg" {
            match images::from_svg(attr(el, "__raw_svg").as_bytes()) {
                Some(p) => self.inline_img(&Resolved { src: p.uri, display_width: p.display_width }, el),
                None => self.missing_mark(label, "SVG"),
            }
            return;
        }
        let src = attr(el, "src");
        if let Some(media) = media_label(src, self.scope.locale) {
            return self.missing_mark(media, &file_name_of(src));
        }
        match self.resolve(src) {
            Some(picture) => self.inline_img(&picture, el),
            None => self.missing_mark(label, &file_name_of(src)),
        }
    }

    fn inline_img(&mut self, picture: &Resolved, el: &DomElement) {
        self.out.push_str("<img src=\"");
        self.text(&picture.src);
        self.out.push_str("\" alt=\"");
        self.text(attr(el, "alt"));
        let size = size_style(el, picture.display_width);
        let _ = write!(self.out, "\" style=\"display:inline-block;vertical-align:middle;max-width:100%;{size}\"/>");
    }

    /// 带不过去的图片和音视频：文中留个记号，方便找到位置补上
    fn missing_mark(&mut self, label: &str, name: &str) {
        self.missing += 1;
        self.open("span", &style::missing());
        self.text(&if name.is_empty() { label.to_string() } else { format!("{label}: {name}") });
        self.out.push_str("</span>");
    }

    fn missing_block(&mut self, label: &str, name: &str) {
        self.open("p", &format!("{}text-align:center;text-indent:0;", style::paragraph(style::PARAGRAPH, None)));
        self.missing_mark(label, name);
        self.close("p");
    }

    fn resolve(&mut self, src: &str) -> Option<Resolved> {
        if let Some(hit) = self.pictures.get(src) {
            return hit.clone();
        }
        let resolved = self.load(src);
        self.pictures.insert(src.to_string(), resolved.clone());
        resolved
    }

    fn load(&self, src: &str) -> Option<Resolved> {
        let uri = image_cache::normalize_uri(src);
        let remote = image_cache::is_remote_uri(&uri);
        let bytes = if uri.starts_with("data:") {
            image_cache::data_uri_bytes(&uri).ok()?.0
        } else if remote {
            // 常见格式的公网图片留着网址，由微信去抓；微信不收的格式、抓不到的内网图片换成内嵌的
            let keep = Resolved { src: uri.clone(), display_width: None };
            let public = is_public_url(&uri);
            let bytes = match image_cache::cached_remote_bytes(&uri) {
                Some(bytes) => Some(bytes),
                None if public && !needs_conversion_by_name(&uri) => return Some(keep),
                None => image_cache::read_source_bytes(&uri, None).ok(),
            };
            let accepted = |b: &[u8]| {
                matches!(image::guess_format(b), Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::Gif))
            };
            match bytes {
                Some(bytes) if public && accepted(&bytes) => return Some(keep),
                Some(bytes) => bytes,
                None => return public.then_some(keep),
            }
        } else {
            self.scope.read_image(src)?.1
        };
        // 内嵌字体、手绘滤镜一类的 SVG 要用浏览器引擎画过的那份
        let rich_svg = looks_like_svg_bytes(&bytes)
            && image_cache::needs_browser_svg_raster(&bytes, None)
            && crate::media::whiteboard_engine::scene_from_svg(&bytes).is_none();
        if rich_svg
            && let Ok((rgba, width, height)) = image_cache::load_image_for_copy(src, self.scope.base_dir)
            && let Ok(png) = image_cache::encode_rgba_to_png_compact(&rgba, width, height)
        {
            let display_width = image_cache::parse_svg(&bytes).ok().map(|tree| tree.size().width());
            return images::from_bytes(&png).map(|p| Resolved { src: p.uri, display_width });
        }
        images::from_bytes(&bytes).map(|p| Resolved { src: p.uri, display_width: p.display_width })
    }

    fn inline(&mut self, nodes: &[DomNode], ctx: Ctx) {
        for node in nodes {
            match node {
                DomNode::Text(t) => self.text(t),
                DomNode::Element(el) => self.inline_element(el, ctx),
            }
        }
    }

    fn wrap(&mut self, tag: &str, style: &str, el: &DomElement, ctx: Ctx) {
        self.open(tag, style);
        self.inline(&el.children, ctx);
        self.close(tag);
    }

    fn inline_element(&mut self, el: &DomElement, ctx: Ctx) {
        match el.tag.as_str() {
            "br" => self.out.push_str("<br/>"),
            "strong" | "b" => self.wrap("strong", style::STRONG, el, ctx),
            "em" | "i" | "cite" | "dfn" | "var" => self.wrap("em", "font-style:italic;", el, ctx),
            "del" | "s" | "strike" => self.wrap("span", "text-decoration:line-through;", el, ctx),
            "u" | "ins" => self.wrap("span", "text-decoration:underline;", el, ctx),
            "mark" => self.wrap("span", style::MARK, el, ctx),
            "sub" => self.wrap("sub", "font-size:0.75em;line-height:1;vertical-align:sub;", el, ctx),
            "sup" => self.superscript(el, ctx),
            "small" => self.wrap("span", "font-size:0.85em;", el, ctx),
            "kbd" => self.wrap("code", &style::kbd(), el, ctx),
            "samp" | "tt" => self.wrap("code", &style::code(), el, ctx),
            "code" if attr(el, "class").contains("math-inline") => {
                let tex = text_of(&el.children);
                match formula(&tex, false) {
                    Some(svg) => self.out.push_str(&svg),
                    None => self.wrap("code", &style::code(), el, ctx),
                }
            }
            "code" => self.wrap("code", &style::code(), el, ctx),
            "a" => self.link(el, ctx),
            "img" | "svg" => self.inline_picture(el),
            "picture" => {
                if let Some(img) = as_picture(&DomNode::Element(el.clone())) {
                    self.inline_picture(img);
                }
            }
            "video" | "audio" => {
                let source = el.children.iter().find_map(|n| match n {
                    DomNode::Element(s) if s.tag == "source" => Some(attr(s, "src")),
                    _ => None,
                });
                let src = Some(attr(el, "src")).filter(|s| !s.is_empty()).or(source).unwrap_or("");
                let label = if el.tag == "audio" { self.scope.locale.text("wechat_missing_audio") } else { self.scope.locale.text("wechat_missing_video") };
                self.missing_mark(label, &file_name_of(src));
            }
            // 网页播放器一类的嵌入内容，写出地址
            "iframe" | "embed" | "object" => {
                let src = if attr(el, "src").is_empty() { attr(el, "data") } else { attr(el, "src") };
                self.missing_mark(self.scope.locale.text("wechat_missing_embed"), src);
            }
            "input" if attr(el, "type").eq_ignore_ascii_case("checkbox") => {
                self.out.push_str(if el.attrs.contains_key("checked") { "☑\u{fe0e} " } else { "☐ " });
            }
            "ruby" | "rt" | "rp" => {
                let _ = write!(self.out, "<{}>", el.tag);
                self.inline(&el.children, ctx);
                self.close(&el.tag);
            }
            "script" | "style" | "template" | "input" | "source" | "title" | "head" | "meta" | "link" => {}
            _ => {
                let own = own_style(el);
                if own.is_empty() {
                    self.inline(&el.children, ctx);
                } else {
                    self.wrap("span", &own, el, ctx);
                }
            }
        }
    }

    fn superscript(&mut self, el: &DomElement, ctx: Ctx) {
        let note = el.children.iter().find_map(|n| match n {
            DomNode::Element(a) if a.attrs.contains_key("data-footnote-ref") => attr(a, "href").strip_prefix('#'),
            _ => None,
        });
        match note {
            Some(id) => {
                // 链接里的中文名是百分号编码，脚注的 id 不一定是
                let decoded = image_cache::percent_decode_utf8(id);
                let id = if self.notes.contains_key(id) { id.to_string() } else { decoded };
                let n = self.reference(Reference::Note(id));
                self.reference_mark(n);
            }
            None => self.wrap("sup", "font-size:0.75em;line-height:1;vertical-align:super;", el, ctx),
        }
    }

    fn link(&mut self, el: &DomElement, ctx: Ctx) {
        if el.attrs.contains_key("data-footnote-backref") {
            return;
        }
        let href = attr(el, "href").trim();
        let lower = href.to_ascii_lowercase();
        let web = lower.starts_with("http://") || lower.starts_with("https://");
        let contact = lower.strip_prefix("mailto:").or_else(|| lower.strip_prefix("tel:")).is_some();
        // 页内跳转、指向本地文件的链接在公众号里没有去处，只留文字
        if (!web && !contact) || (as_picture(&DomNode::Element(el.clone())).is_some()) {
            return self.inline(&el.children, ctx);
        }
        // 只有公众号自己的文章能点
        if web && lower.split("//").nth(1).is_some_and(|rest| rest.split(['/', '?', '#']).next() == Some("mp.weixin.qq.com")) {
            self.out.push_str("<a href=\"");
            self.text(href);
            let _ = write!(self.out, "\" style=\"{}\">", style::link());
            self.inline(&el.children, ctx);
            self.close("a");
            return;
        }
        let shown = if contact { href.split_once(':').map_or(href, |(_, rest)| rest) } else { href };
        let text = text_of(&el.children);
        let bare = |s: &str| {
            let s = s.trim().to_ascii_lowercase();
            let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(&s).to_string();
            image_cache::percent_decode_utf8(s.trim_end_matches('/'))
        };
        self.wrap("span", &style::link(), el, ctx);
        if bare(&text) == bare(shown) {
            return;
        }
        if ctx.in_refs {
            self.text(&format!(" ({shown})"));
        } else {
            let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let n = self.reference(Reference::Link { title, url: shown.to_string() });
            self.reference_mark(n);
        }
    }
}

/// 公式 → 不依赖 `<use>` 的 SVG，大小跟着字号走，颜色跟着文字走
fn formula(tex: &str, display: bool) -> Option<String> {
    let raw = mermaid_engine::math_svg_for_export(tex, display)?;
    let head = &raw[..raw.find('>')?];
    let root = |name: &str| {
        let start = head.find(&format!(" {name}=\""))? + name.len() + 3;
        head[start..].split('"').next()
    };
    let (width, height) = (root("width")?, root("height")?);
    let mut style = root("style").map(|s| format!("{};", s.trim_end_matches(';'))).unwrap_or_default();
    // 公众号把所有元素限制在栏宽以内，长公式放开限制才能横向滚动，不被压扁
    style.push_str(if display { "max-width:300% !important;" } else { "max-width:100%;" });
    // 供读屏软件选取的透明文字留不住，也省得去加载系统字体
    let visible = strip_elements(&raw, "text");
    // em 尺寸换成像素再解析，解析器才不会按默认字号把图缩得太小、丢了精度
    let baked = svg::bake(&scaled_root(&visible)?, svg::Ink::All)?;
    let mut label = String::new();
    escape_into(&mut label, tex.trim());
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" role=\"img\" aria-label=\"{label}\" viewBox=\"0 0 {} {}\" width=\"{width}\" height=\"{height}\" style=\"{style}\">{}</svg>",
        baked.width, baked.height, baked.body
    ))
}

/// 根标签的宽高换成固定倍数的像素
fn scaled_root(svg: &str) -> Option<String> {
    const PX_PER_EM: f32 = 100.0;
    let end = svg.find('>')?;
    let mut head = svg[..end].to_string();
    for name in ["width", "height"] {
        let start = head.find(&format!(" {name}=\""))? + name.len() + 3;
        let len = head[start..].find('"')?;
        let em: f32 = head[start..start + len].trim_end_matches("em").parse().ok()?;
        head.replace_range(start..start + len, &format!("{}", em * PX_PER_EM));
    }
    Some(head + &svg[end..])
}

fn strip_elements(svg: &str, tag: &str) -> String {
    let (open, close) = (format!("<{tag} "), format!("</{tag}>"));
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    while let Some(at) = rest.find(&open) {
        let Some(len) = rest[at..].find(&close) else {
            break;
        };
        out.push_str(&rest[..at]);
        rest = &rest[at + len + close.len()..];
    }
    out + rest
}

/// 高亮好的代码写进正文：标签原样，文字里的空白换成公众号不会并掉的写法
fn push_code(out: &mut String, html: &str) {
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push('>');
                continue;
            }
            _ => {}
        }
        match ch {
            ' ' if !in_tag => out.push_str("&nbsp;"),
            '\t' if !in_tag => out.push_str("&nbsp;&nbsp;&nbsp;&nbsp;"),
            '\n' if !in_tag => out.push_str("<br/>"),
            '\r' if !in_tag => {}
            _ => out.push(ch),
        }
    }
}

/// 一行文字大约几个字宽，中日韩文字算 1，其余算 0.55
fn visual_width(line: &str) -> f32 {
    line.trim().chars().map(|c| if c >= '\u{1100}' { 1.0 } else { 0.55 }).sum()
}

/// `> [!TIP] 🚀` → 类型、自定义表情、去掉标记后的内容
fn split_alert(el: &DomElement) -> Option<(AlertKind, Option<String>, Vec<DomNode>)> {
    let first = el.children.iter().position(|n| !is_blank(n))?;
    let DomNode::Element(p) = &el.children[first] else {
        return None;
    };
    let Some(DomNode::Text(text)) = p.children.first().filter(|_| p.tag == "p") else {
        return None;
    };
    let text = text.trim_start();
    let end = text.find(']')? + 1;
    let kind = AlertKind::parse_tag(&text[..end])?;
    let after = &text[end..];
    if !after.is_empty() && !after.starts_with([' ', '\t', '\n']) {
        return None;
    }
    let (line, below) = after.split_once('\n').unwrap_or((after, ""));
    let custom = emoji::is_single_emoji(line).then(|| line.trim().to_string());
    let mut p = p.clone();
    p.children[0] = DomNode::Text(if custom.is_some() { below } else { after }.trim_start().to_string());
    if custom.is_none() && after.trim().is_empty() && matches!(p.children.get(1), Some(DomNode::Element(br)) if br.tag == "br") {
        p.children.remove(1);
    }
    let mut body = el.children.clone();
    body[first] = DomNode::Element(p);
    Some((kind, custom, body))
}

/// 取走任务列表开头的复选框，返回是否勾上
fn take_checkbox(children: &mut Vec<DomNode>) -> Option<bool> {
    let first = children.iter().position(|n| !is_blank(n))?;
    let DomNode::Element(el) = &mut children[first] else {
        return None;
    };
    if el.tag == "p" {
        return take_checkbox(&mut el.children);
    }
    if el.tag != "input" || !attr(el, "type").eq_ignore_ascii_case("checkbox") {
        return None;
    }
    let checked = el.attrs.contains_key("checked");
    children.remove(first);
    if let Some(DomNode::Text(text)) = children.get_mut(first) {
        *text = text.trim_start().to_string();
    }
    Some(checked)
}

/// 写成图片语法的视频、音频对应的提示文案
fn media_label(src: &str, locale: Locale) -> Option<&'static str> {
    if is_audio_extension_uri(src) {
        return Some(locale.text("wechat_missing_audio"));
    }
    let ext = src.split(['?', '#']).next()?.rsplit('.').next()?;
    is_video_extension(ext).then(|| locale.text("wechat_missing_video"))
}

/// 图片下面的说明：优先用标题；替代文字只是文件名或「图片」一类的占位词时不显示
fn caption<'e>(el: &'e DomElement, src: &str) -> Option<&'e str> {
    let title = attr(el, "title").trim();
    if !title.is_empty() {
        return Some(title);
    }
    let alt = attr(el, "alt").trim();
    let generic = ["image", "img", "picture", "screenshot", "alt", "图片", "图像", "截图"];
    let name = file_name_of(src);
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
    let is_name = alt.rsplit_once('.').is_some_and(|(_, ext)| is_image_extension(ext)) || alt == stem;
    (!alt.is_empty() && !is_name && !generic.iter().any(|g| alt.eq_ignore_ascii_case(g))).then_some(alt)
}

fn width_style(width: Option<f32>) -> String {
    width.map(|w| format!("width:{}px;height:auto;", w.round())).unwrap_or_default()
}

/// HTML 图片标签上写的宽高，没写时用图片自己的显示宽度
fn size_style(el: &DomElement, natural: Option<f32>) -> String {
    let mut out = String::new();
    for name in ["width", "height"] {
        let value = attr(el, name).trim();
        let number = value.trim_end_matches("px").trim_end_matches('%');
        if number.parse::<f32>().is_ok_and(|n| n > 0.0) {
            let unit = if value.ends_with('%') { "%" } else { "px" };
            let _ = write!(out, "{name}:{number}{unit};");
        }
    }
    if out.is_empty() {
        return width_style(natural);
    }
    if !out.contains("height:") {
        out.push_str("height:auto;");
    }
    out
}

fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    if let Some(v6) = host.strip_prefix('[') { v6.split(']').next().unwrap_or("") } else { host.split(':').next().unwrap_or("") }
}

/// 微信的服务器能访问到的地址；本机、局域网和没有域名后缀的内网主机不行
fn is_public_url(url: &str) -> bool {
    let host = url_host(url).to_ascii_lowercase();
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified()),
        Ok(std::net::IpAddr::V6(ip)) => !(ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()),
        Err(_) => host.contains('.') && ![".local", ".lan", ".internal", ".localhost"].iter().any(|s| host.ends_with(s)),
    }
}

/// 从网址后缀就能看出微信不收的格式
fn needs_conversion_by_name(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let ext = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map_or("", |(_, ext)| ext);
    matches!(ext.to_ascii_lowercase().as_str(), "svg" | "webp" | "ico" | "avif") || url_host(url).eq_ignore_ascii_case("img.shields.io")
}

/// 从写好的 HTML 里取纯文本
fn plain_text(html: &str) -> String {
    fn push(nodes: &[DomNode], out: &mut String) {
        for node in nodes {
            match node {
                DomNode::Text(t) => out.push_str(&t.replace('\u{a0}', " ")),
                // 引用上的大引号、代码块上的语言名不算正文
                DomNode::Element(el) if matches!(el.children.as_slice(), [DomNode::Text(t)] if t == QUOTE_MARK) => {}
                DomNode::Element(el) if el.tag == "pre" => {
                    let code: Vec<DomNode> = el.children.iter().filter(|n| matches!(n, DomNode::Element(c) if c.tag == "code")).cloned().collect();
                    push(&code, out);
                    out.push('\n');
                }
                // 公式写回 TeX 源码
                DomNode::Element(el) if el.tag == "svg" => out.push_str(attr(el, "aria-label")),
                DomNode::Element(el) => {
                    if is_block_tag(&el.tag) && !out.is_empty() && !out.ends_with(['\n', '\t']) {
                        out.push('\n');
                    }
                    if let ("li", [DomNode::Element(mark), rest @ ..]) = (el.tag.as_str(), el.children.as_slice()) {
                        push(&mark.children, out);
                        out.push(' ');
                        push(rest, out);
                    } else {
                        push(&el.children, out);
                    }
                    match el.tag.as_str() {
                        "br" => out.push('\n'),
                        "td" | "th" => out.push('\t'),
                        "p" | "li" | "tr" | "pre" | "section" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !out.ends_with('\n') => {
                            out.push('\n');
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    let mut out = String::new();
    push(&parse_dom(html), &mut out);
    let lines: Vec<&str> = out.lines().map(|l| l.trim_end_matches(['\t', ' '])).collect();
    lines.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests;
