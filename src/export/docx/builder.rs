//! 将 `markdown-rs` GFM + Math + Frontmatter AST 编译为高保真 Microsoft Word OOXML 正文。
//!
//! 覆盖全部编辑器特性：
//! - 原生 `Heading1`–`Heading6` + 书签锚点 + Word 自动目录域（`[TOC]`）
//! - 富文本行内样式（粗体/斜体/删除线/下划线/荧光高亮/上下标/按键 `<kbd>`/行内代码/Emoji 短码/超链接/硬换行）
//! - 复用 `crate::markdown::highlight` 的语法高亮代码块（浅色配色，保留缩进与语言标签）
//! - GitHub 5 种提示块与自定义 Emoji 高亮块（柔和底纹 + 左侧 3pt 主题色竖条）
//! - 精确 `w:tblGrid` + `w:tblHeader` + `w:cantSplit` + 左中右对齐的 GFM 表格
//! - 真多级列表（`numbering.xml`）与任务清单复选框
//! - 原生可编辑 OMML 公式（mathra MathML 优先 + 纯 Rust 回退 + SVG 高清图兜底）
//! - Mermaid v11 / `mermaid-svg` 双轨矢量图嵌入（`asvg:svgBlip` + 2× PNG 兜底）
//! - 原生 Word 脚注（`word/footnotes.xml`）

use std::collections::HashMap;
use std::fmt::Write as _;

use markdown::mdast::{AlignKind, Blockquote, Code, Heading, List, ListItem, Node, Table};

use crate::export::html::heading_title;
use crate::export::scope::{ExportScope, file_name_of};
use crate::markdown::highlight;
use crate::markdown::html_ast::{
    self, HtmlAlign, HtmlBlock, HtmlDim, HtmlImg, HtmlInline, HtmlTableCell, HtmlTextStyle,
};
use crate::markdown::inline::{self, Kind as InlineKind};
use crate::markdown::lang;
use crate::media::mermaid_engine;
use crate::markdown::style::AlertKind;

use super::math_omml::compile_formula_to_omml;
use super::media::MediaRegistry;
use super::ooxml_parts::{
    BULLET_NUM_ID, DocRelationship, FIRST_DYNAMIC_RID, FIRST_ORDERED_NUM_ID, FootnoteItem,
    OrderedListDef, REL_HYPERLINK,
};
use super::xml::{
    ACCENT, CJK, CONTENT_W_DXA, HAIRLINE, INK, MARK, MONO, MUTED, QUOTE_INDENT_DXA, SURFACE, write_rfonts,
    write_text_run, write_w_t, xml_escape,
};

#[derive(Clone, Copy, Default)]
struct RunStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    underline: bool,
    highlight_bg: Option<&'static str>,
    sup: bool,
    sub: bool,
    inline_code: bool,
    kbd: bool,
    color: Option<&'static str>,
    /// 字号（半磅），不写就跟随段落
    size: Option<u8>,
    custom_color: Option<[u8; 4]>,
    custom_bg: Option<[u8; 4]>,
}

impl RunStyle {
    fn to_rpr_inner(self) -> String {
        let mut s = String::new();
        if self.inline_code {
            s.push_str("<w:rStyle w:val=\"InlineCode\"/>");
        } else if self.kbd {
            write_rfonts(&mut s, MONO, CJK);
        }
        if self.bold {
            s.push_str("<w:b/><w:bCs/>");
        }
        if self.italic {
            s.push_str("<w:i/><w:iCs/>");
        }
        if self.strike {
            s.push_str("<w:strike/>");
        }
        if let Some(rgba) = self.custom_color.filter(|c| c[3] > 0) {
            let hex = html_ast::rgba_to_hex6(rgba);
            let _ = write!(s, "<w:color w:val=\"{hex}\"/>");
        } else if let Some(color) = self.color {
            let _ = write!(s, "<w:color w:val=\"{color}\"/>");
        }
        let size = if self.kbd { Some(18) } else { self.size.filter(|_| !self.inline_code) };
        if let Some(size) = size {
            let _ = write!(s, "<w:sz w:val=\"{size}\"/><w:szCs w:val=\"{size}\"/>");
        }
        if self.underline {
            s.push_str("<w:u w:val=\"single\"/>");
        }
        if self.kbd {
            let _ = write!(s, "<w:bdr w:val=\"single\" w:sz=\"6\" w:space=\"1\" w:color=\"{HAIRLINE}\"/>");
        } else if let Some(rgba) = self.custom_bg.filter(|c| c[3] > 0) {
            let hex = html_ast::rgba_to_hex6(rgba);
            let _ = write!(s, "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{hex}\"/>");
        } else if let Some(fill) = self.highlight_bg {
            let _ = write!(s, "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{fill}\"/>");
        }
        if self.sup {
            s.push_str("<w:vertAlign w:val=\"superscript\"/>");
        } else if self.sub {
            s.push_str("<w:vertAlign w:val=\"subscript\"/>");
        }
        s
    }
}

struct HeadingEntry {
    depth: u8,
    title: String,
    /// 和 HTML 导出同一套规则生成的锚点名，文内 `#锚点` 链接按它找书签
    slug: String,
    bookmark: String,
}

#[derive(Clone, Copy)]
struct ListContext {
    num_id: u32,
    level: u32,
}

impl ListContext {
    fn num_xml(self) -> String {
        format!(
            "<w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"{}\"/></w:numPr>",
            self.level.min(8),
            self.num_id
        )
    }
}

fn push_rel(rels: &mut Vec<DocRelationship>, next_id: &mut u32, mut rel: DocRelationship) -> String {
    let id = format!("rId{next_id}");
    *next_id += 1;
    rel.id = id.clone();
    rels.push(rel);
    id
}

/// 垫在表格后面的窄空行：没有它，紧挨着的两张表会并成一张；单元格以表格结尾时 Word 会说文件损坏
const TABLE_SPACER: &str =
    "<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"160\" w:line=\"120\" w:lineRule=\"exact\"/></w:pPr></w:p>\n";

pub struct DocxBuilder<'a> {
    scope: ExportScope<'a>,
    pub body_xml: String,
    pub rels: Vec<DocRelationship>,
    pub footnote_rels: Vec<DocRelationship>,
    pub media: MediaRegistry,
    pub ordered_lists: Vec<OrderedListDef>,
    pub footnotes: Vec<FootnoteItem>,
    next_rid: u32,
    next_footnote_rid: u32,
    in_footnote: bool,
    /// 当前容器里图片最多能占的宽度（px @ 96 DPI）：正文是版心宽度，表格单元格里是单元格内容宽度
    image_max_px: f32,
    /// 当前所在框（正文版心、提示块单元格、表格单元格）的宽度（dxa）
    container_w_dxa: u32,
    /// 在当前框里的左缩进（dxa）：列表项里第二段起的内容要跟着列表缩进
    block_indent_dxa: u32,
    /// 正文颜色，不写就是默认的黑色；引用里是灰色
    text_color: Option<&'static str>,
    /// 正在写提示块里的内容
    in_alert: bool,
    /// 外面套了几层引用框
    quote_boxes: u32,
    next_ordered_num_id: u32,
    next_bookmark_id: u32,
    next_footnote_id: u32,
    headings: Vec<HeadingEntry>,
    heading_cursor: usize,
    /// 标题（或含标题的 HTML 块）在源码里的位置 → 它的第一个标题是第几个。
    /// 脚注里的标题写出来的先后和源码不同，不能只靠数数
    heading_at: HashMap<usize, usize>,
    used_slugs: Vec<String>,
    link_defs: HashMap<String, String>,
    footnote_defs: HashMap<String, Vec<Node>>,
    assigned_footnotes: HashMap<String, u32>,
    /// 正在写的脚注，防止脚注互相引用时转圈
    open_footnotes: Vec<String>,
    /// 正在写链接里的文字：Word 的链接不能套链接
    in_link: bool,
}

impl<'a> DocxBuilder<'a> {
    pub fn new(scope: ExportScope<'a>) -> Self {
        Self {
            scope,
            body_xml: String::with_capacity(32 * 1024),
            rels: Vec::new(),
            footnote_rels: Vec::new(),
            media: MediaRegistry::new(),
            ordered_lists: Vec::new(),
            footnotes: Vec::new(),
            next_rid: FIRST_DYNAMIC_RID,
            next_footnote_rid: 1,
            in_footnote: false,
            image_max_px: BODY_IMAGE_MAX_PX,
            container_w_dxa: CONTENT_W_DXA,
            block_indent_dxa: 0,
            text_color: None,
            in_alert: false,
            quote_boxes: 0,
            next_ordered_num_id: FIRST_ORDERED_NUM_ID,
            next_bookmark_id: 1,
            next_footnote_id: 1,
            headings: Vec::new(),
            heading_cursor: 0,
            heading_at: HashMap::new(),
            used_slugs: Vec::new(),
            link_defs: HashMap::new(),
            footnote_defs: HashMap::new(),
            assigned_footnotes: HashMap::new(),
            open_footnotes: Vec::new(),
            in_link: false,
        }
    }

    /// 正文和脚注各有一份关系表：返回当前该用的那份，和图片登记处一起借出来
    fn rel_target(&mut self) -> (&mut MediaRegistry, &mut Vec<DocRelationship>, &mut u32) {
        if self.in_footnote {
            (&mut self.media, &mut self.footnote_rels, &mut self.next_footnote_rid)
        } else {
            (&mut self.media, &mut self.rels, &mut self.next_rid)
        }
    }

    fn add_rel(&mut self, rel: DocRelationship) -> String {
        let (_, rels, next) = self.rel_target();
        push_rel(rels, next, rel)
    }

    /// 把一张 SVG 居中放成单独一段，返回有没有放成
    fn emit_svg_paragraph(&mut self, svg: &str, alt: &str, max_px: f32, scale: f32, out: &mut String) -> bool {
        let (media, rels, next) = self.rel_target();
        let Some(drawing) = media.embed_svg(svg, alt, max_px, scale, &mut |rel| push_rel(rels, next, rel)) else {
            return false;
        };
        let ind = self.ind_xml();
        let _ = writeln!(
            out,
            "<w:p><w:pPr><w:spacing w:before=\"120\" w:after=\"120\"/>{ind}<w:jc w:val=\"center\"/></w:pPr><w:r>{drawing}</w:r></w:p>"
        );
        true
    }

    fn alloc_bookmark_id(&mut self) -> u32 {
        let id = self.next_bookmark_id;
        self.next_bookmark_id += 1;
        id
    }

    pub fn build(&mut self, root: &Node) {
        self.prescan(root);
        if let Some(children) = root.children() {
            let mut body = String::with_capacity(32 * 1024);
            self.emit_blocks(children, &mut body, None, false, None);
            self.body_xml = body;
        }
    }

    fn prescan(&mut self, node: &Node) {
        match node {
            Node::Heading(h) => {
                self.note_heading_at(node);
                let idx = self.headings.len() + 1;
                let title = heading_title(node);
                let slug = crate::export::html::slugify(&node.to_string(), &mut self.used_slugs);
                self.headings.push(HeadingEntry {
                    depth: h.depth,
                    title,
                    slug,
                    bookmark: format!("_Toc_{idx}"),
                });
            }
            Node::Html(h) => {
                self.note_heading_at(node);
                let parsed = html_ast::parse_html_block(&h.value);
                self.prescan_html_headings(&parsed);
            }
            Node::Definition(def) => {
                self.link_defs
                    .insert(def.identifier.to_ascii_lowercase(), def.url.clone());
            }
            Node::FootnoteDefinition(fdef) => {
                self.footnote_defs
                    .insert(fdef.identifier.to_ascii_lowercase(), fdef.children.clone());
            }
            _ => {}
        }
        if let Some(children) = node.children() {
            for ch in children {
                self.prescan(ch);
            }
        }
    }

    fn note_heading_at(&mut self, node: &Node) {
        if let Some(pos) = node.position() {
            self.heading_at.insert(pos.start.offset, self.headings.len());
        }
    }

    /// 写标题前对准它在 `headings` 里的位置
    fn seek_heading(&mut self, node: &Node) {
        if let Some(&index) = node.position().and_then(|pos| self.heading_at.get(&pos.start.offset)) {
            self.heading_cursor = index;
        }
    }

    fn prescan_html_headings(&mut self, blocks: &[HtmlBlock]) {
        for block in blocks {
            match block {
                HtmlBlock::Heading { level, inlines, .. } => {
                    let title = html_inlines_plain_text(inlines).trim().to_string();
                    let idx = self.headings.len() + 1;
                    let slug = crate::export::html::slugify(&title, &mut self.used_slugs);
                    self.headings.push(HeadingEntry {
                        depth: (*level).clamp(1, 6),
                        title,
                        slug,
                        bookmark: format!("_Toc_{idx}"),
                    });
                }
                HtmlBlock::Container { children, .. }
                | HtmlBlock::Blockquote { children }
                | HtmlBlock::Details { children, .. } => self.prescan_html_headings(children),
                HtmlBlock::List { items, .. } => {
                    for item in items {
                        self.prescan_html_headings(item);
                    }
                }
                HtmlBlock::DefinitionList { items } => {
                    for (_, desc) in items {
                        self.prescan_html_headings(desc);
                    }
                }
                _ => {}
            }
        }
    }

    fn emit_blocks(
        &mut self,
        nodes: &[Node],
        out: &mut String,
        list_ctx: Option<ListContext>,
        in_quote: bool,
        tight_p_after: Option<u32>,
    ) {
        for node in nodes {
            match node {
                Node::Yaml(_) | Node::Toml(_) | Node::Definition(_) | Node::FootnoteDefinition(_) => {}
                Node::Heading(h) => {
                    self.seek_heading(node);
                    self.emit_heading(h, None, out);
                }
                Node::Paragraph(p) => {
                    if list_ctx.is_none()
                        && !in_quote
                        && self.quote_boxes == 0
                        && plain_text_of(node).trim().eq_ignore_ascii_case("[TOC]")
                    {
                        self.emit_toc(out);
                    } else {
                        let mut ppr = String::new();
                        if in_quote {
                            ppr.push_str("<w:pStyle w:val=\"Quote\"/>");
                            if self.block_indent_dxa > 0 {
                                // Quote 样式自带左缩进，叠加列表缩进
                                let _ = write!(ppr, "<w:ind w:left=\"{}\"/>", QUOTE_INDENT_DXA + self.block_indent_dxa);
                            }
                        } else if let Some(ctx) = list_ctx {
                            let _ = write!(
                                ppr,
                                "<w:pStyle w:val=\"ListParagraph\"/><w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"{}\"/></w:numPr>",
                                ctx.level.min(8),
                                ctx.num_id
                            );
                        } else {
                            ppr.push_str(&self.ind_xml());
                        }
                        if let Some(after) = tight_p_after {
                            let _ = write!(
                                ppr,
                                "<w:spacing w:before=\"0\" w:after=\"{after}\"/>"
                            );
                        }
                        self.emit_paragraph(&p.children, &ppr, self.base_style(), out);
                    }
                }
                Node::Blockquote(bq) => self.emit_blockquote(bq, out),
                Node::List(list) => {
                    let next_level = list_ctx.map_or(0, |c| (c.level + 1).min(8));
                    self.emit_list(list, next_level, out);
                }
                Node::Code(code) => self.emit_code_block(code, out),
                Node::Math(math) => self.emit_display_math(&math.value, out),
                Node::Table(table) => self.emit_table(table, out),
                Node::ThematicBreak(_) => {
                    let ind = self.ind_xml();
                    let _ = writeln!(
                        out,
                        "<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"4\" w:color=\"{HAIRLINE}\"/></w:pBdr><w:spacing w:before=\"120\" w:after=\"360\"/>{ind}</w:pPr></w:p>"
                    );
                }
                Node::Html(html) => {
                    self.seek_heading(node);
                    self.emit_html_block(&html.value, out);
                }
                _ => {
                    if let Some(kids) = node.children() {
                        self.emit_blocks(kids, out, list_ctx, in_quote, tight_p_after);
                    }
                }
            }
        }
    }

    /// 正文开头的一级标题是文档标题，用更大的 `Title` 样式，和网页、PDF 一样
    fn heading_style(&self, level: u8, out: &str) -> String {
        if level == 1 && out.is_empty() && !self.in_footnote {
            "Title".to_string()
        } else {
            format!("Heading{level}")
        }
    }

    /// `item`：标题写在列表项开头（`1. ## 标题`）时，带上列表编号
    fn emit_heading(&mut self, h: &Heading, item: Option<ListContext>, out: &mut String) {
        let level = h.depth.clamp(1, 6);
        let bookmark = self
            .headings
            .get(self.heading_cursor)
            .map(|e| e.bookmark.clone())
            .unwrap_or_else(|| format!("_Toc_{}", self.heading_cursor + 1));
        self.heading_cursor += 1;
        let bm_id = self.alloc_bookmark_id();
        let num = item.map_or(String::new(), |ctx| ctx.num_xml());
        let style = self.heading_style(level, out);

        let _ = write!(
            out,
            "<w:p><w:pPr><w:pStyle w:val=\"{style}\"/>{num}</w:pPr><w:bookmarkStart w:id=\"{bm_id}\" w:name=\"{bookmark}\"/>"
        );
        self.emit_inlines(&h.children, self.base_style(), out);
        let _ = writeln!(out, "<w:bookmarkEnd w:id=\"{bm_id}\"/></w:p>");
    }

    /// 输出 Word 原生目录内容控件（`<w:sdt>` + `TOC \o "1-3" \h \z \u`），预填充可点击跳转目录项：
    /// 打开时零弹窗直接显示可点击目录，点击目录区域时 Word 自动浮现原生「更新目录」按钮。
    fn emit_toc(&mut self, out: &mut String) {
        out.push_str(
            "<w:sdt>\
             <w:sdtPr><w:docPartObj><w:docPartGallery w:val=\"Table of Contents\"/><w:docPartUnique/></w:docPartObj></w:sdtPr>\
             <w:sdtContent>\
             <w:p><w:pPr><w:pStyle w:val=\"TOC1\"/></w:pPr>\
             <w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>\
             <w:r><w:instrText xml:space=\"preserve\"> TOC \\o \"1-3\" \\h \\z \\u </w:instrText></w:r>\
             <w:r><w:fldChar w:fldCharType=\"separate\"/></w:r></w:p>\n",
        );
        let entries: Vec<(u8, String, String)> = self
            .headings
            .iter()
            .filter(|h| h.depth <= 3 && !h.title.is_empty())
            .map(|h| (h.depth, h.title.clone(), h.bookmark.clone()))
            .collect();
        for (depth, title, bookmark) in entries {
            let style = match depth {
                1 => "TOC1",
                2 => "TOC2",
                _ => "TOC3",
            };
            let _ = write!(
                out,
                "<w:p><w:pPr><w:pStyle w:val=\"{style}\"/></w:pPr><w:hyperlink w:anchor=\"{bookmark}\" w:history=\"1\"><w:r><w:rPr><w:rStyle w:val=\"Hyperlink\"/></w:rPr>"
            );
            write_w_t(out, &title);
            out.push_str("</w:r></w:hyperlink></w:p>\n");
        }
        out.push_str(
            "<w:p><w:pPr><w:spacing w:after=\"120\"/></w:pPr><w:r><w:fldChar w:fldCharType=\"end\"/></w:r></w:p>\
             </w:sdtContent></w:sdt>\n",
        );
    }

    fn emit_blockquote(&mut self, bq: &Blockquote, out: &mut String) {
        if let Some((kind, emoji, mut first_rest)) = detect_alert_blockquote(bq) {
            let accent_hex = alert_color(kind);
            let tbl_w = self.block_w();
            let tbl_ind = self.tbl_ind_xml();
            let title_text = match emoji {
                Some(em) => format!("{em} {}", kind.label()),
                None => kind.label().to_string(),
            };
            let _ = write!(
                out,
                "<w:tbl>\
                 <w:tblPr>\
                 <w:tblW w:w=\"{tbl_w}\" w:type=\"dxa\"/>{tbl_ind}\
                 <w:tblLayout w:type=\"fixed\"/>\
                 {CARD_MARGINS}\
                 </w:tblPr>\
                 <w:tblGrid><w:gridCol w:w=\"{tbl_w}\"/></w:tblGrid>\
                 <w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc>\
                 <w:tcPr><w:tcW w:w=\"{tbl_w}\" w:type=\"dxa\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{SURFACE}\"/></w:tcPr>"
            );
            // 提示块标题行
            let _ = write!(
                out,
                "<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"60\"/></w:pPr><w:r><w:rPr><w:b/><w:bCs/><w:color w:val=\"{accent_hex}\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/></w:rPr>"
            );
            write_w_t(out, &title_text);
            out.push_str("</w:r></w:p>");
            // 提示块首段余下内容 + 后续块：内容在单元格里，图片宽度要扣掉左右内边距和左侧色条
            let outer_max = self.shrink_image_max(ALERT_INSET_X_DXA);
            let outer_box = self.enter_box(tbl_w.saturating_sub(ALERT_INSET_X_DXA));
            let outer_alert = std::mem::replace(&mut self.in_alert, true);
            let has_more_blocks = bq.children.len() > 1;
            if !first_rest.is_empty() {
                let after = if has_more_blocks { 80 } else { 0 };
                let ppr = format!(
                    "<w:spacing w:before=\"0\" w:after=\"{after}\"/>"
                );
                let rest_nodes = std::mem::take(&mut first_rest);
                self.emit_paragraph(&rest_nodes, &ppr, self.base_style(), out);
            }
            if has_more_blocks {
                self.emit_blocks(&bq.children[1..], out, None, false, Some(60));
            }
            self.in_alert = outer_alert;
            self.image_max_px = outer_max;
            self.leave_box(outer_box);
            // 单元格最后必须是段落
            if !out.trim_end().ends_with("</w:p>") {
                out.push_str(TABLE_SPACER);
            }
            out.push_str("</w:tc></w:tr></w:tbl>\n");
            out.push_str(TABLE_SPACER);
            return;
        }
        let only_text = bq.children.iter().all(|node| matches!(node, Node::Paragraph(_)));
        self.emit_quote(only_text, out, |this, in_quote, out| this.emit_blocks(&bq.children, out, None, in_quote, None));
    }

    /// 普通引用。只有段落的用 `Quote` 样式；还有列表、代码块等内容的整个放进一个只有左边线的框里，
    /// 竖线才能一直画到底：Word 的段落边线最多离文字 31 磅，缩进深的列表够不着
    fn emit_quote(&mut self, only_text: bool, out: &mut String, body: impl FnOnce(&mut Self, bool, &mut String)) {
        let outer_max = self.shrink_image_max(QUOTE_INDENT_DXA);
        if only_text || self.quote_boxes >= MAX_QUOTE_BOXES {
            body(self, true, out);
            self.image_max_px = outer_max;
            return;
        }
        let width = self.block_w();
        // 往左让出半根竖线，和只有段落的引用对齐
        let half_bar = QUOTE_BAR_DXA / 2;
        let left = i64::from(self.block_indent_dxa) - i64::from(half_bar);
        let (box_w, padding) = (width + half_bar, QUOTE_INDENT_DXA + half_bar);
        let _ = write!(
            out,
            "<w:tbl><w:tblPr><w:tblW w:w=\"{box_w}\" w:type=\"dxa\"/><w:tblInd w:w=\"{left}\" w:type=\"dxa\"/>\
             <w:tblBorders><w:left w:val=\"single\" w:sz=\"18\" w:space=\"0\" w:color=\"{HAIRLINE}\"/></w:tblBorders>\
             <w:tblLayout w:type=\"fixed\"/>\
             <w:tblCellMar><w:left w:w=\"{padding}\" w:type=\"dxa\"/><w:right w:w=\"0\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr>\
             <w:tblGrid><w:gridCol w:w=\"{box_w}\"/></w:tblGrid>\
             <w:tr><w:tc><w:tcPr><w:tcW w:w=\"{box_w}\" w:type=\"dxa\"/></w:tcPr>"
        );
        let outer_box = self.enter_box(width.saturating_sub(QUOTE_INDENT_DXA));
        let outer_color = self.text_color.replace(MUTED);
        self.quote_boxes += 1;
        body(self, false, out);
        self.quote_boxes -= 1;
        self.text_color = outer_color;
        self.leave_box(outer_box);
        self.image_max_px = outer_max;
        // 单元格最后必须是段落
        if !out.trim_end().ends_with("</w:p>") {
            out.push_str(TABLE_SPACER);
        }
        out.push_str("</w:tc></w:tr></w:tbl>\n");
        out.push_str(TABLE_SPACER);
    }

    /// 表格单元格里的字：正文小一号，表头是灰色小字
    fn cell_style(&self, header: bool) -> RunStyle {
        RunStyle {
            bold: header,
            color: if header { Some(MUTED) } else { self.text_color },
            size: Some(if header { 18 } else { 20 }),
            ..RunStyle::default()
        }
    }

    /// 正文文字的样式
    fn base_style(&self) -> RunStyle {
        RunStyle { color: self.text_color, ..RunStyle::default() }
    }

    /// 进入有缩进的容器前，把图片最大宽度扣掉 `inset_dxa`，返回原值，出容器时还原
    fn shrink_image_max(&mut self, inset_dxa: u32) -> f32 {
        let outer = self.image_max_px;
        self.image_max_px = (outer - inset_dxa as f32 / DXA_PER_PX).max(MIN_IMAGE_PX);
        outer
    }

    /// 当前块可用的宽度（dxa）：所在框宽度减去左缩进
    fn block_w(&self) -> u32 {
        self.container_w_dxa.saturating_sub(self.block_indent_dxa).max(1440)
    }

    /// 段落的左缩进（列表项第二段起的内容），没有缩进时为空
    fn ind_xml(&self) -> String {
        if self.block_indent_dxa == 0 {
            String::new()
        } else {
            format!("<w:ind w:left=\"{}\"/>", self.block_indent_dxa)
        }
    }

    /// 表格（代码块、提示块、普通表格）的左缩进，没有缩进时为空
    fn tbl_ind_xml(&self) -> String {
        if self.block_indent_dxa == 0 {
            String::new()
        } else {
            format!("<w:tblInd w:w=\"{}\" w:type=\"dxa\"/>", self.block_indent_dxa)
        }
    }

    /// 进入一个新框（提示块、表格单元格）：框宽换成 `width_dxa`，缩进清零；返回原值给 `leave_box` 还原
    fn enter_box(&mut self, width_dxa: u32) -> (u32, u32) {
        let outer = (self.container_w_dxa, self.block_indent_dxa);
        self.container_w_dxa = width_dxa.max(1440);
        self.block_indent_dxa = 0;
        outer
    }

    fn leave_box(&mut self, outer: (u32, u32)) {
        (self.container_w_dxa, self.block_indent_dxa) = outer;
    }

    /// 列表项第二段起的内容（段落、图片、代码块、引用、表格等）跟着列表第 `level` 层的文字缩进
    fn emit_list_continuation(&mut self, node: &Node, level: u32, out: &mut String) {
        let indent = list_indent_dxa(level);
        let outer_indent = self.block_indent_dxa;
        // 图片最大宽度已经按外层缩进扣过了，这里只扣多出来的部分
        let outer_max = self.shrink_image_max(indent.saturating_sub(outer_indent));
        self.block_indent_dxa = indent;
        self.emit_blocks(std::slice::from_ref(node), out, None, false, None);
        self.block_indent_dxa = outer_indent;
        self.image_max_px = outer_max;
    }

    fn emit_list(&mut self, list: &List, level: u32, out: &mut String) {
        let num_id = if list.ordered {
            let id = self.next_ordered_num_id;
            self.next_ordered_num_id += 1;
            self.ordered_lists.push(OrderedListDef {
                num_id: id,
                ilvl: level.min(8),
                start: list.start.unwrap_or(1),
            });
            id
        } else {
            BULLET_NUM_ID
        };

        for item_node in &list.children {
            let Node::ListItem(item) = item_node else {
                continue;
            };
            self.emit_list_item(item, ListContext { num_id, level }, out);
        }
    }

    fn emit_list_item(&mut self, item: &ListItem, ctx: ListContext, out: &mut String) {
        // 任务清单项（`- [x]` / `- [ ]`）：使用清晰复选框符号 + 悬挂缩进
        if let Some(checked) = item.checked {
            let indent_left = list_indent_dxa(ctx.level);
            let mut emitted_box = false;
            for child in &item.children {
                match child {
                    Node::Paragraph(p) if !emitted_box => {
                        emitted_box = true;
                        let _ = write!(
                            out,
                            "<w:p><w:pPr><w:pStyle w:val=\"ListParagraph\"/><w:ind w:left=\"{indent_left}\" w:hanging=\"280\"/></w:pPr>"
                        );
                        let (glyph, color) = if checked {
                            ("☑ ", ACCENT)
                        } else {
                            ("☐ ", MUTED)
                        };
                        let _ = write!(out, "<w:r><w:rPr><w:color w:val=\"{color}\"/></w:rPr>");
                        write_w_t(out, glyph);
                        out.push_str("</w:r>");
                        let outer_max = self.shrink_image_max(indent_left);
                        let style = RunStyle { strike: checked, color: if checked { Some(MUTED) } else { self.text_color }, ..self.base_style() };
                        self.emit_inlines(&p.children, style, out);
                        self.image_max_px = outer_max;
                        out.push_str("</w:p>\n");
                    }
                    Node::List(sub) => {
                        self.emit_list(sub, (ctx.level + 1).min(8), out);
                    }
                    other => self.emit_list_continuation(other, ctx.level, out),
                }
            }
            return;
        }

        let ppr = format!("<w:pStyle w:val=\"ListParagraph\"/>{}", ctx.num_xml());
        // 空的列表项，或开头是代码块、表格的：编号单独占一行，不然这一项没有编号，后面的也跟着错位
        if !matches!(item.children.first(), Some(Node::Paragraph(_) | Node::Heading(_))) {
            let _ = writeln!(out, "<w:p><w:pPr>{ppr}</w:pPr></w:p>");
        }
        for (i, child) in item.children.iter().enumerate() {
            match child {
                Node::Heading(h) if i == 0 => {
                    self.seek_heading(child);
                    self.emit_heading(h, Some(ctx), out);
                }
                Node::Paragraph(p) if i == 0 => {
                    // 列表段落左缩进和编号定义一致（`list_indent_dxa`），图片宽度跟着扣掉
                    let outer_max = self.shrink_image_max(list_indent_dxa(ctx.level));
                    self.emit_paragraph(&p.children, &ppr, self.base_style(), out);
                    self.image_max_px = outer_max;
                }
                Node::List(sub) => {
                    self.emit_list(sub, (ctx.level + 1).min(8), out);
                }
                other => self.emit_list_continuation(other, ctx.level, out),
            }
        }
    }

    fn emit_code_block(&mut self, code: &Code, out: &mut String) {
        let raw_lang = code.lang.as_deref().unwrap_or("").trim();
        if raw_lang.eq_ignore_ascii_case("mermaid") {
            let max_px = self.image_max_px;
            if let Some(svg) = mermaid_engine::mermaid_svg_for_export(code.value.trim(), false)
                && self.emit_svg_paragraph(&svg, "Mermaid Diagram", max_px, 2.0, out)
            {
                return;
            }
        }
        if raw_lang.eq_ignore_ascii_case("excalidraw")
            || raw_lang.eq_ignore_ascii_case("whiteboard")
        {
            match crate::whiteboard::export_svg_for_document(code.value.trim(), true) {
                crate::whiteboard::DocumentSvgExport::Empty => return,
                crate::whiteboard::DocumentSvgExport::Svg(svg) => {
                    let max_px = self.image_max_px;
                    if self.emit_svg_paragraph(&svg, "Whiteboard", max_px, 2.0, out) {
                        return;
                    }
                }
                crate::whiteboard::DocumentSvgExport::Invalid => {}
            }
        }
        if raw_lang.eq_ignore_ascii_case("math") {
            self.emit_display_math(&code.value, out);
            return;
        }

        let display_lang = lang::lookup(raw_lang)
            .map(|spec| spec.label.to_string())
            .unwrap_or_else(|| raw_lang.to_string());
        let show_lang = !display_lang.is_empty()
            && !display_lang.eq_ignore_ascii_case("plain text")
            && !raw_lang.eq_ignore_ascii_case("text")
            && !raw_lang.eq_ignore_ascii_case("plaintext");

        let tbl_w = self.block_w();
        let tbl_ind = self.tbl_ind_xml();
        // 提示块自己是灰底，里面的代码块换成白底才分得出来
        let fill = if self.in_alert { "FFFFFF" } else { SURFACE };
        let _ = write!(
            out,
            "<w:tbl>\
             <w:tblPr>\
             <w:tblW w:w=\"{tbl_w}\" w:type=\"dxa\"/>{tbl_ind}\
             <w:tblLayout w:type=\"fixed\"/>\
             {CARD_MARGINS}\
             </w:tblPr>\
             <w:tblGrid><w:gridCol w:w=\"{tbl_w}\"/></w:tblGrid>"
        );

        if show_lang {
            let _ = write!(
                out,
                "<w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc>\
                 <w:tcPr><w:tcW w:w=\"{tbl_w}\" w:type=\"dxa\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{fill}\"/><w:tcMar><w:bottom w:w=\"0\" w:type=\"dxa\"/></w:tcMar></w:tcPr>\
                 <w:p><w:pPr><w:keepNext/><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/></w:pPr>\
                 <w:r><w:rPr><w:color w:val=\"{MUTED}\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/></w:rPr>"
            );
            write_w_t(out, &display_lang);
            out.push_str("</w:r></w:p></w:tc></w:tr>");
        }

        let gap = if show_lang { "<w:tcMar><w:top w:w=\"120\" w:type=\"dxa\"/></w:tcMar>" } else { "" };
        let text = code.value.trim_end_matches('\n');
        // 不长的代码整块放在一页，太长的允许跨页，免得前一页空一大片
        // 按折行后的行数算：9pt 的 Consolas 每个字符宽约 99 dxa，汉字算两个
        let columns = (tbl_w.saturating_sub(ALERT_INSET_X_DXA) / 99).max(1) as usize;
        let rows: usize = text
            .lines()
            .map(|line| line.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>().div_ceil(columns).max(1))
            .sum();
        let keep = if rows <= 30 { "<w:trPr><w:cantSplit/></w:trPr>" } else { "" };
        // 行高固定：雅黑比 Consolas 高，不然有中文的行会比别的行宽
        let _ = write!(
            out,
            "<w:tr>{keep}<w:tc><w:tcPr><w:tcW w:w=\"{tbl_w}\" w:type=\"dxa\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{fill}\"/>{gap}</w:tcPr>\
             <w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"290\" w:lineRule=\"exact\"/></w:pPr>"
        );

        let spans = highlight::spans(raw_lang, text, false);
        let mut base_rpr = String::new();
        write_rfonts(&mut base_rpr, MONO, CJK);
        let plain = highlight::palette(false).text;
        let _ = write!(base_rpr, "<w:color w:val=\"{plain:06X}\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/>");

        let mut cursor = 0usize;
        for (range, hex, italic) in spans {
            if range.start > cursor {
                write_text_run(out, &base_rpr, &text[cursor..range.start]);
            }
            if range.end > range.start {
                let mut rpr = String::new();
                write_rfonts(&mut rpr, MONO, CJK);
                if italic {
                    rpr.push_str("<w:i/><w:iCs/>");
                }
                let _ = write!(
                    rpr,
                    "<w:color w:val=\"{hex:06X}\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/>"
                );
                write_text_run(out, &rpr, &text[range.start..range.end]);
                cursor = range.end;
            }
        }
        if cursor < text.len() {
            write_text_run(out, &base_rpr, &text[cursor..]);
        }
        out.push_str("</w:p></w:tc></w:tr></w:tbl>\n");
        out.push_str(TABLE_SPACER);
    }

    fn emit_display_math(&mut self, tex: &str, out: &mut String) {
        let trimmed = tex.trim();
        let mml = mermaid_engine::math_mathml_for_export(trimmed, true);
        if let Some(omml) = compile_formula_to_omml(trimmed, mml.as_deref(), true) {
            let ind = self.ind_xml();
            let _ = writeln!(
                out,
                "<w:p><w:pPr><w:spacing w:before=\"120\" w:after=\"120\"/>{ind}<w:jc w:val=\"center\"/></w:pPr>{omml}</w:p>"
            );
            return;
        }
        // 第三级兜底：公式 SVG 光栅化 3× 高清图嵌入
        if let Some(svg) = mermaid_engine::math_svg_for_export(trimmed, true) {
            let colored = svg.replace("currentColor", &format!("#{INK}"));
            let max_px = self.image_max_px.min(540.0);
            if self.emit_svg_paragraph(&colored, trimmed, max_px, 3.0, out) {
                return;
            }
        }
        let mut rpr = String::new();
        write_rfonts(&mut rpr, "Cambria Math", CJK);
        rpr.push_str("<w:i/>");
        let ind = self.ind_xml();
        let _ = write!(out, "<w:p><w:pPr><w:spacing w:before=\"100\" w:after=\"100\"/>{ind}<w:jc w:val=\"center\"/></w:pPr>");
        write_text_run(out, &rpr, trimmed);
        out.push_str("</w:p>\n");
    }

    fn emit_inline_math(&mut self, tex: &str, out: &mut String) {
        let trimmed = tex.trim();
        let mml = mermaid_engine::math_mathml_for_export(trimmed, false);
        if let Some(omml) = compile_formula_to_omml(trimmed, mml.as_deref(), false) {
            out.push_str(&omml);
            return;
        }
        let mut rpr = String::new();
        write_rfonts(&mut rpr, "Cambria Math", CJK);
        rpr.push_str("<w:i/>");
        write_text_run(out, &rpr, trimmed);
    }

    /// 输出严格对齐 `w:tblGrid` + `w:tcW`、表头跨页重复（`w:tblHeader`）与防跨页腰斩（`w:cantSplit`）的 GFM 表格。
    fn emit_table(&mut self, table: &Table, out: &mut String) {
        let rows: Vec<&Vec<Node>> = table
            .children
            .iter()
            .filter_map(|r| match r {
                Node::TableRow(tr) => Some(&tr.children),
                _ => None,
            })
            .collect();
        let col_count = rows
            .iter()
            .map(|r| r.len())
            .max()
            .unwrap_or(table.align.len())
            .max(1);
        let tbl_w = self.block_w();
        let tbl_ind = self.tbl_ind_xml();
        let col_widths = compute_table_col_widths(&rows, col_count, tbl_w);

        let _ = write!(
            out,
            "<w:tbl>\
             <w:tblPr>\
             <w:tblW w:w=\"{tbl_w}\" w:type=\"dxa\"/>{tbl_ind}\
             {ROW_LINES}\
             <w:tblLayout w:type=\"fixed\"/>\
             {CELL_MARGINS}\
             </w:tblPr><w:tblGrid>"
        );
        for &w in &col_widths {
            let _ = write!(out, "<w:gridCol w:w=\"{w}\"/>");
        }
        out.push_str("</w:tblGrid>");

        for (r_idx, row_cells) in rows.iter().enumerate() {
            let is_header = r_idx == 0;
            out.push_str("<w:tr><w:trPr>");
            if is_header {
                out.push_str("<w:tblHeader/>");
            }
            out.push_str("<w:cantSplit/></w:trPr>");

            for (col, &w) in col_widths.iter().enumerate().take(col_count) {
                let jc = match table.align.get(col).copied().unwrap_or(AlignKind::None) {
                    AlignKind::Center => "center",
                    AlignKind::Right => "right",
                    AlignKind::Left | AlignKind::None => "left",
                };
                let _ = write!(
                    out,
                    "<w:tc><w:tcPr><w:tcW w:w=\"{w}\" w:type=\"dxa\"/>"
                );
                out.push_str(&edge_margins(is_header, col == 0, col + 1 == col_count));
                out.push_str("<w:vAlign w:val=\"center\"/></w:tcPr>");
                let ppr = format!(
                    "<w:spacing w:before=\"0\" w:after=\"0\" w:line=\"300\" w:lineRule=\"atLeast\"/><w:jc w:val=\"{jc}\"/>"
                );
                let style = self.cell_style(is_header);
                if let Some(Node::TableCell(cell)) = row_cells.get(col) {
                    // 表格是固定列宽，图片要缩到单元格内容宽度以内，否则会撑出单元格被裁掉
                    let body_max = std::mem::replace(&mut self.image_max_px, cell_image_max_px(w));
                    let outer_box = self.enter_box(w.saturating_sub(CELL_MARGIN_X_DXA));
                    self.emit_paragraph(&cell.children, &ppr, style, out);
                    self.leave_box(outer_box);
                    self.image_max_px = body_max;
                } else {
                    let _ = write!(out, "<w:p><w:pPr>{ppr}</w:pPr></w:p>");
                }
                out.push_str("</w:tc>");
            }
            out.push_str("</w:tr>");
        }
        out.push_str("</w:tbl>\n");
        out.push_str(TABLE_SPACER);
    }

    fn emit_html_block(&mut self, html: &str, out: &mut String) {
        let lower = html.to_ascii_lowercase();
        if lower.contains("<video")
            && let Some(src) = extract_html_attr(html, "src")
        {
            let label = format!("🎬 [Video: {src}]");
            let ind = self.ind_xml();
            let _ = write!(
                out,
                "<w:p><w:pPr><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{SURFACE}\"/>{ind}</w:pPr>"
            );
            write_text_run(out, &format!("<w:color w:val=\"{MUTED}\"/>"), &label);
            out.push_str("</w:p>\n");
            return;
        }
        let parsed = html_ast::parse_html_block(html);
        if !html_ast::has_visible_content(&parsed) {
            return;
        }
        self.emit_html_blocks(&parsed, false, out);
    }

    fn emit_html_blocks(&mut self, blocks: &[HtmlBlock], in_quote: bool, out: &mut String) {
        for block in blocks {
            match block {
                HtmlBlock::Heading {
                    level,
                    align,
                    inlines,
                } => {
                    let lv = (*level).clamp(1, 6);
                    let bookmark = self
                        .headings
                        .get(self.heading_cursor)
                        .map(|e| e.bookmark.clone())
                        .unwrap_or_else(|| format!("_Toc_{}", self.heading_cursor + 1));
                    self.heading_cursor += 1;
                    let bm_id = self.alloc_bookmark_id();
                    let jc = html_align_jc(*align);
                    let style = self.heading_style(lv, out);
                    let _ = write!(
                        out,
                        "<w:p><w:pPr><w:pStyle w:val=\"{style}\"/>{jc}</w:pPr><w:bookmarkStart w:id=\"{bm_id}\" w:name=\"{bookmark}\"/>"
                    );
                    self.emit_html_inlines(inlines, self.base_style(), out);
                    let _ = writeln!(out, "<w:bookmarkEnd w:id=\"{bm_id}\"/></w:p>");
                }
                HtmlBlock::Paragraph { align, inlines } => {
                    let ind = self.ind_xml();
                    let jc = html_align_jc(*align);
                    let ppr = if in_quote {
                        format!("<w:pStyle w:val=\"Quote\"/>{jc}")
                    } else {
                        format!("{ind}{jc}")
                    };
                    let _ = write!(out, "<w:p><w:pPr>{ppr}</w:pPr>");
                    self.emit_html_inlines(inlines, self.base_style(), out);
                    out.push_str("</w:p>\n");
                }
                HtmlBlock::Container { children, .. } => {
                    self.emit_html_blocks(children, in_quote, out);
                }
                HtmlBlock::Blockquote { children } => {
                    let only_text = children.iter().all(|block| matches!(block, HtmlBlock::Paragraph { .. }));
                    self.emit_quote(only_text, out, |this, in_quote, out| this.emit_html_blocks(children, in_quote, out));
                }
                HtmlBlock::Details {
                    summary, children, ..
                } => {
                    if !summary.is_empty() {
                        let ind = self.ind_xml();
                        let _ = write!(
                            out,
                            "<w:p><w:pPr><w:spacing w:before=\"80\" w:after=\"60\"/>{ind}</w:pPr>"
                        );
                        write_text_run(out, &format!("<w:b/><w:bCs/><w:color w:val=\"{MUTED}\"/>"), "▸ ");
                        self.emit_html_inlines(
                            summary,
                            RunStyle {
                                bold: true,
                                ..self.base_style()
                            },
                            out,
                        );
                        out.push_str("</w:p>\n");
                    }
                    if !children.is_empty() {
                        let prev_ind = self.block_indent_dxa;
                        self.block_indent_dxa += 360;
                        self.emit_html_blocks(children, in_quote, out);
                        self.block_indent_dxa = prev_ind;
                    }
                }
                HtmlBlock::List { ordered, items } => {
                    for (ix, item_blocks) in items.iter().enumerate() {
                        let prefix = if *ordered {
                            format!("{}. ", ix + 1)
                        } else {
                            "• ".to_string()
                        };
                        let prev_ind = self.block_indent_dxa;
                        self.block_indent_dxa += 360;
                        let ind = self.ind_xml();
                        if let Some(HtmlBlock::Paragraph { align, inlines }) = item_blocks.first() {
                            let jc = html_align_jc(*align);
                            let _ = write!(
                                out,
                                "<w:p><w:pPr><w:spacing w:before=\"20\" w:after=\"40\"/>{ind}{jc}</w:pPr>"
                            );
                            write_text_run(out, &format!("<w:color w:val=\"{MUTED}\"/>"), &prefix);
                            self.emit_html_inlines(inlines, self.base_style(), out);
                            out.push_str("</w:p>\n");
                            if item_blocks.len() > 1 {
                                self.emit_html_blocks(&item_blocks[1..], in_quote, out);
                            }
                        } else {
                            self.emit_html_blocks(item_blocks, in_quote, out);
                        }
                        self.block_indent_dxa = prev_ind;
                    }
                }
                HtmlBlock::DefinitionList { items } => {
                    for (term, desc) in items {
                        if !term.is_empty() {
                            let ind = self.ind_xml();
                            let _ = write!(
                                out,
                                "<w:p><w:pPr><w:spacing w:before=\"80\" w:after=\"40\"/>{ind}</w:pPr>"
                            );
                            self.emit_html_inlines(
                                term,
                                RunStyle {
                                    bold: true,
                                    ..self.base_style()
                                },
                                out,
                            );
                            out.push_str("</w:p>\n");
                        }
                        if !desc.is_empty() {
                            let prev_ind = self.block_indent_dxa;
                            self.block_indent_dxa += 360;
                            self.emit_html_blocks(desc, in_quote, out);
                            self.block_indent_dxa = prev_ind;
                        }
                    }
                }
                HtmlBlock::Table { caption, rows } => {
                    if let Some(cap) = caption {
                        let ind = self.ind_xml();
                        let _ = write!(
                            out,
                            "<w:p><w:pPr><w:spacing w:before=\"80\" w:after=\"40\"/>{ind}<w:jc w:val=\"center\"/></w:pPr>"
                        );
                        self.emit_html_inlines(
                            cap,
                            RunStyle {
                                bold: true,
                                ..self.base_style()
                            },
                            out,
                        );
                        out.push_str("</w:p>\n");
                    }
                    self.emit_html_table(rows, out);
                }
                HtmlBlock::Pre { code } => {
                    let ind = self.ind_xml();
                    let _ = write!(
                        out,
                        "<w:p><w:pPr><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{SURFACE}\"/><w:spacing w:before=\"80\" w:after=\"210\"/>{ind}</w:pPr>"
                    );
                    let mut rpr = String::new();
                    write_rfonts(&mut rpr, MONO, CJK);
                    rpr.push_str("<w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/>");
                    for (li, line) in code.lines().enumerate() {
                        if li > 0 {
                            out.push_str("<w:r><w:br/></w:r>");
                        }
                        write_text_run(out, &rpr, line);
                    }
                    out.push_str("</w:p>\n");
                }
                HtmlBlock::Progress { value, max, label } => {
                    let pct = ((value / max.max(0.001)).clamp(0.0, 1.0) * 100.0).round() as u32;
                    let text = if label.is_empty() {
                        format!("[{pct}%]")
                    } else {
                        format!("{label} ({pct}%)")
                    };
                    let ind = self.ind_xml();
                    let _ = write!(
                        out,
                        "<w:p><w:pPr><w:spacing w:before=\"40\" w:after=\"60\"/>{ind}</w:pPr>"
                    );
                    write_text_run(out, &format!("<w:color w:val=\"{MUTED}\"/>"), &text);
                    out.push_str("</w:p>\n");
                }
                HtmlBlock::MediaLink { src, title, .. } => {
                    let label = if title.is_empty() { src } else { title };
                    let ind = self.ind_xml();
                    let _ = write!(
                        out,
                        "<w:p><w:pPr><w:spacing w:before=\"40\" w:after=\"60\"/>{ind}</w:pPr>"
                    );
                    self.emit_html_linked_run(
                        src,
                        RunStyle {
                            color: Some(ACCENT),
                            ..self.base_style()
                        },
                        out,
                        |out, st| write_text_run(out, &st.to_rpr_inner(), label),
                    );
                    out.push_str("</w:p>\n");
                }
                HtmlBlock::HorizontalRule => {
                    let ind = self.ind_xml();
                    let _ = writeln!(
                        out,
                        "<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"4\" w:color=\"{HAIRLINE}\"/></w:pBdr><w:spacing w:before=\"120\" w:after=\"360\"/>{ind}</w:pPr></w:p>"
                    );
                }
            }
        }
    }

    fn emit_html_inlines(&mut self, inlines: &[HtmlInline], base: RunStyle, out: &mut String) {
        let img_count = inlines
            .iter()
            .filter(|it| matches!(it, HtmlInline::Image { .. }))
            .count();
        // A4 版心约 602px（约编辑区 704px 的 0.855×）：多图并排（如 6 枚徽章或 3 枚下载按钮）按 0.85 轻缩，避免末项折到孤立第二行
        let multi_img_scale = if img_count >= 2 { 0.85f32 } else { 1.0f32 };

        let mut prev_was_img = false;
        for item in inlines {
            match item {
                HtmlInline::Break => {
                    out.push_str("<w:r><w:br/></w:r>");
                    prev_was_img = false;
                }
                HtmlInline::Text { text, style } => {
                    if text.is_empty() {
                        continue;
                    }
                    // 多图行里的空白分隔保留柔和空格，让并排徽章/按钮在 Word 里间隔美观不贴死
                    if img_count >= 2 && text.chars().all(|c| c == ' ' || c == '\u{00A0}') {
                        let spaces = if text.contains('\u{00A0}') { "  " } else { " " };
                        write_text_run(out, "", spaces);
                        prev_was_img = false;
                        continue;
                    }
                    let run_style = merge_html_run_style(base, style);
                    if let Some(href) = style.link.as_deref() {
                        self.emit_html_linked_run(href, run_style, out, |out, st| {
                            write_text_run(out, &st.to_rpr_inner(), text);
                        });
                    } else {
                        write_text_run(out, &run_style.to_rpr_inner(), text);
                    }
                    prev_was_img = false;
                }
                HtmlInline::Image { img, link } => {
                    if prev_was_img {
                        write_text_run(out, "", " ");
                    }
                    let src = img.effective_src(false).to_string();
                    let (want_w, want_h) = html_img_target_dims(img, self.image_max_px, multi_img_scale);
                    if let Some(href) = link.as_deref() {
                        let alt = img.alt.clone();
                        self.emit_html_linked_image(href, &src, &alt, want_w, want_h, out);
                    } else {
                        self.emit_inline_image_sized(&src, &img.alt, want_w, want_h, out);
                    }
                    prev_was_img = true;
                }
            }
        }
    }

    fn emit_html_linked_run(
        &mut self,
        url: &str,
        style: RunStyle,
        out: &mut String,
        emit_inner: impl FnOnce(&mut String, RunStyle),
    ) {
        let trimmed = url.trim();
        let link_style = RunStyle {
            color: Some(ACCENT),
            ..style
        };
        if let Some(anchor) = trimmed.strip_prefix('#') {
            if let Some(bookmark) = self.heading_bookmark_for(anchor) {
                let safe_anchor = xml_escape(&bookmark);
                let _ = write!(out, "<w:hyperlink w:anchor=\"{safe_anchor}\" w:history=\"1\">");
                emit_inner(out, link_style);
                out.push_str("</w:hyperlink>");
            } else {
                emit_inner(out, link_style);
            }
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        let is_external = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:");
        if !is_external {
            // 相对路径（如 README.md / CONTRIBUTING.md）在独立 Word 中无法直接跳文件，保留链接视觉样式且不产生无效损坏关系
            emit_inner(out, link_style);
            return;
        }
        let rid = self.add_rel(DocRelationship {
            id: String::new(),
            rel_type: REL_HYPERLINK,
            target: trimmed.to_string(),
            external: true,
        });
        let _ = write!(out, "<w:hyperlink r:id=\"{rid}\" w:history=\"1\">");
        emit_inner(out, link_style);
        out.push_str("</w:hyperlink>");
    }

    fn emit_html_linked_image(
        &mut self,
        url: &str,
        src: &str,
        alt: &str,
        want_w: Option<f32>,
        want_h: Option<f32>,
        out: &mut String,
    ) {
        let trimmed = url.trim();
        if let Some(anchor) = trimmed.strip_prefix('#')
            && let Some(bookmark) = self.heading_bookmark_for(anchor)
        {
            let safe_anchor = xml_escape(&bookmark);
            let _ = write!(out, "<w:hyperlink w:anchor=\"{safe_anchor}\" w:history=\"1\">");
            self.emit_inline_image_sized(src, alt, want_w, want_h, out);
            out.push_str("</w:hyperlink>");
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            let rid = self.add_rel(DocRelationship {
                id: String::new(),
                rel_type: REL_HYPERLINK,
                target: trimmed.to_string(),
                external: true,
            });
            let _ = write!(out, "<w:hyperlink r:id=\"{rid}\" w:history=\"1\">");
            self.emit_inline_image_sized(src, alt, want_w, want_h, out);
            out.push_str("</w:hyperlink>");
            return;
        }
        self.emit_inline_image_sized(src, alt, want_w, want_h, out);
    }

    fn emit_html_table(&mut self, rows: &[Vec<HtmlTableCell>], out: &mut String) {
        let span_of = |cell: &HtmlTableCell| cell.colspan.max(1);
        let col_count = rows.iter().map(|row| row.iter().map(span_of).sum::<usize>()).max().unwrap_or(0);
        if col_count == 0 {
            return;
        }
        let tbl_w = self.block_w();
        let col_w = (tbl_w / col_count as u32).max(600);
        let tbl_ind = self.tbl_ind_xml();
        let _ = write!(
            out,
            "<w:tbl><w:tblPr><w:tblW w:w=\"{tbl_w}\" w:type=\"dxa\"/>{tbl_ind}\
             {ROW_LINES}{CELL_MARGINS}\
             </w:tblPr><w:tblGrid>"
        );
        for _ in 0..col_count {
            let _ = write!(out, "<w:gridCol w:w=\"{col_w}\"/>");
        }
        out.push_str("</w:tblGrid>");

        // 有底色的单元格两侧要留边，文字不能贴着色块的边
        let filled = rows.iter().flatten().any(|cell| cell.bg_color.is_some_and(|c| c[3] > 0));
        let prev_max_px = self.image_max_px;
        for row in rows {
            let is_header = row.iter().all(|c| c.header);
            out.push_str("<w:tr><w:trPr><w:cantSplit/>");
            if is_header {
                out.push_str("<w:tblHeader/>");
            }
            out.push_str("</w:trPr>");
            let mut free = col_count;
            for cell in row {
                let span = span_of(cell).min(free);
                let first = free == col_count;
                free -= span;
                let width = col_w * span as u32;
                let grid_span = if span > 1 { format!("<w:gridSpan w:val=\"{span}\"/>") } else { String::new() };
                let shd = cell.bg_color.filter(|c| c[3] > 0).map_or(String::new(), |color| {
                    format!("<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{}\"/>", html_ast::rgba_to_hex6(color))
                });
                let margins = if filled { String::new() } else { edge_margins(is_header, first, free == 0) };
                let jc = html_align_jc(cell.align);
                let _ = write!(
                    out,
                    "<w:tc><w:tcPr><w:tcW w:w=\"{width}\" w:type=\"dxa\"/>{grid_span}{shd}{margins}</w:tcPr><w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"300\" w:lineRule=\"atLeast\"/>{jc}</w:pPr>"
                );
                self.image_max_px = (width.saturating_sub(CELL_MARGIN_X_DXA) as f32 / DXA_PER_PX).max(48.0);
                let style = self.cell_style(cell.header);
                self.emit_html_inlines(&cell.inlines, style, out);
                out.push_str("</w:p></w:tc>");
            }
            for _ in 0..free {
                let _ = write!(out, "<w:tc><w:tcPr><w:tcW w:w=\"{col_w}\" w:type=\"dxa\"/></w:tcPr><w:p/></w:tc>");
            }
            out.push_str("</w:tr>");
        }
        self.image_max_px = prev_max_px;
        out.push_str("</w:tbl>\n");
        out.push_str(TABLE_SPACER);
    }

    fn emit_paragraph(
        &mut self,
        children: &[Node],
        ppr_inner: &str,
        base_style: RunStyle,
        out: &mut String,
    ) {
        out.push_str("<w:p>");
        if !ppr_inner.is_empty() {
            out.push_str("<w:pPr>");
            out.push_str(ppr_inner);
            out.push_str("</w:pPr>");
        }
        self.emit_inlines(children, base_style, out);
        out.push_str("</w:p>\n");
    }

    fn emit_inlines(&mut self, nodes: &[Node], style: RunStyle, out: &mut String) {
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            // `<b>…</b>`、`<a href>…</a>` 这类成对的标签：中间的内容带上它的样式，出来就还原
            if let Node::Html(open) = node
                && let Some((tag, end)) = inline::html_pair_end(nodes, i)
            {
                let parsed = html_ast::parse_inline_open_tag_style(&tag, &open.value);
                let inner_style = merge_html_run_style(style, &parsed);
                let inner = &nodes[i + 1..end];
                match &parsed.link {
                    Some(url) => self.emit_hyperlink(url, inner, inner_style, out),
                    None => self.emit_inlines(inner, inner_style, out),
                }
                i = end + 1;
                continue;
            }
            i += 1;
            match node {
                Node::Text(t) => self.emit_styled_text_with_extras(&t.value, style, out),
                Node::Strong(s) => {
                    let next = RunStyle { bold: true, ..style };
                    self.emit_inlines(&s.children, next, out);
                }
                Node::Emphasis(e) => {
                    let next = RunStyle { italic: true, ..style };
                    self.emit_inlines(&e.children, next, out);
                }
                Node::Delete(d) => {
                    let next = RunStyle { strike: true, ..style };
                    self.emit_inlines(&d.children, next, out);
                }
                Node::InlineCode(c) => {
                    let next = RunStyle { inline_code: true, ..style };
                    write_text_run(out, &next.to_rpr_inner(), &c.value);
                }
                Node::InlineMath(m) => self.emit_inline_math(&m.value, out),
                Node::Break(_) => out.push_str("<w:r><w:br/></w:r>"),
                Node::Link(link) => self.emit_hyperlink(&link.url, &link.children, style, out),
                Node::LinkReference(lref) => {
                    if let Some(url) = self.link_defs.get(&lref.identifier.to_ascii_lowercase()).cloned() {
                        self.emit_hyperlink(&url, &lref.children, style, out);
                    } else {
                        self.emit_inlines(&lref.children, style, out);
                    }
                }
                Node::Image(img) => self.emit_inline_image(&img.url, &img.alt, None, out),
                Node::ImageReference(iref) => {
                    if let Some(url) = self.link_defs.get(&iref.identifier.to_ascii_lowercase()).cloned() {
                        self.emit_inline_image(&url, &iref.alt, None, out);
                    }
                }
                Node::FootnoteReference(fref) => {
                    self.emit_footnote_ref(&fref.identifier, out);
                }
                Node::Html(html) => {
                    self.emit_single_html_tag(&html.value, out);
                }
                _ => {
                    if let Some(kids) = node.children() {
                        self.emit_inlines(kids, style, out);
                    }
                }
            }
        }
    }

    /// 识别并渲染编辑器扩展行内语法：`==荧光高亮==`、`^上标^`、`:emoji:`。
    fn emit_styled_text_with_extras(&self, text: &str, style: RunStyle, out: &mut String) {
        let patterns = inline::find_patterns(text);
        if patterns.is_empty() {
            write_text_run(out, &style.to_rpr_inner(), text);
            return;
        }
        let mut cursor = 0usize;
        for pat in patterns {
            let full_start = pat.open.start;
            let full_end = pat.close.end;
            if full_start < cursor || full_end > text.len() {
                continue;
            }
            if full_start > cursor {
                write_text_run(out, &style.to_rpr_inner(), &text[cursor..full_start]);
            }
            match pat.kind {
                InlineKind::Highlight => {
                    let inner = &text[pat.open.end..pat.close.start];
                    let next = RunStyle {
                        highlight_bg: Some(MARK),
                        ..style
                    };
                    write_text_run(out, &next.to_rpr_inner(), inner);
                }
                InlineKind::Sup => {
                    let inner = &text[pat.open.end..pat.close.start];
                    let next = RunStyle { sup: true, ..style };
                    write_text_run(out, &next.to_rpr_inner(), inner);
                }
                InlineKind::Emoji => {
                    if let Some(em) = pat.emoji {
                        write_text_run(out, &style.to_rpr_inner(), em);
                    } else {
                        write_text_run(out, &style.to_rpr_inner(), &text[full_start..full_end]);
                    }
                }
                _ => {
                    write_text_run(out, &style.to_rpr_inner(), &text[full_start..full_end]);
                }
            }
            cursor = full_end;
        }
        if cursor < text.len() {
            write_text_run(out, &style.to_rpr_inner(), &text[cursor..]);
        }
    }

    /// 行内单个的标签：换行和图片；没配上对的标签忽略
    fn emit_single_html_tag(&mut self, raw: &str, out: &mut String) {
        let trimmed = raw.trim();
        match parse_inline_html_tag(trimmed) {
            Some((false, tag)) if tag == "br" => out.push_str("<w:r><w:br/></w:r>"),
            Some((false, tag)) if tag == "img" => {
                if let Some(src) = extract_html_attr(trimmed, "src") {
                    let alt = extract_html_attr(trimmed, "alt").unwrap_or_default();
                    let want_px = html_img_width(trimmed, self.image_max_px);
                    self.emit_inline_image(&src, &alt, want_px, out);
                }
            }
            _ => {}
        }
    }

    /// 文内锚点对应的标题书签：先按 slug 精确匹配（含 URL 解码后），再按标题文字或 slug 忽略大小写匹配。
    fn heading_bookmark_for(&self, anchor: &str) -> Option<String> {
        let decoded = crate::media::image_cache::percent_decode_utf8(anchor);
        let candidates = [anchor.trim(), decoded.trim()];
        self.headings
            .iter()
            .find(|h| candidates.iter().any(|a| h.slug == *a))
            .or_else(|| {
                self.headings.iter().find(|h| {
                    candidates.iter().any(|a| {
                        !a.is_empty() && (h.slug.eq_ignore_ascii_case(a) || h.title.eq_ignore_ascii_case(a))
                    })
                })
            })
            .map(|h| h.bookmark.clone())
    }

    fn emit_hyperlink(&mut self, url: &str, children: &[Node], style: RunStyle, out: &mut String) {
        let trimmed = url.trim();
        let anchor = trimmed.strip_prefix('#');
        // 书签名是 `_Toc_N`，要先把锚点对到标题上
        let bookmark = anchor.and_then(|anchor| self.heading_bookmark_for(anchor));
        let lower = trimmed.to_ascii_lowercase();
        let runs_script = ["javascript:", "vbscript:", "data:"].iter().any(|scheme| lower.starts_with(scheme));
        // 对不上标题的锚点在 Word 里点了没反应，和空地址一样当普通文字
        if self.in_link || trimmed.is_empty() || runs_script || (anchor.is_some() && bookmark.is_none()) {
            self.emit_inlines(children, style, out);
            return;
        }
        let link_style = RunStyle {
            color: Some(ACCENT),
            ..style
        };
        let target = match bookmark {
            Some(bookmark) => format!("w:anchor=\"{}\"", xml_escape(&bookmark)),
            None => {
                let rid = self.add_rel(DocRelationship {
                    id: String::new(),
                    rel_type: REL_HYPERLINK,
                    target: trimmed.to_string(),
                    external: true,
                });
                format!("r:id=\"{rid}\"")
            }
        };
        let _ = write!(out, "<w:hyperlink {target} w:history=\"1\">");
        self.in_link = true;
        match children {
            // 直接写出来的网址里的 `==`、`^` 是网址的一部分，不当高亮、上标
            [Node::Text(text)] if trimmed.ends_with(&text.value) => {
                write_text_run(out, &link_style.to_rpr_inner(), &text.value);
            }
            _ => self.emit_inlines(children, link_style, out),
        }
        self.in_link = false;
        out.push_str("</w:hyperlink>");
    }

    fn emit_inline_image(&mut self, src: &str, alt: &str, want_px: Option<f32>, out: &mut String) {
        self.emit_inline_image_sized(src, alt, want_px, None, out);
    }

    fn emit_inline_image_sized(
        &mut self,
        src: &str,
        alt: &str,
        want_px_w: Option<f32>,
        want_px_h: Option<f32>,
        out: &mut String,
    ) {
        let max_px = self.image_max_px;
        let scope = self.scope;
        let (media, rels, next) = self.rel_target();
        let drawing = media.embed_image_src_sized(src, alt, &scope, max_px, want_px_w, want_px_h, &mut |rel| {
            push_rel(rels, next, rel)
        });
        if let Some(drawing) = drawing {
            let _ = write!(out, "<w:r>{drawing}</w:r>");
            return;
        }
        // 放不进去的图留下说明文字或文件名，看得出这里缺了一张
        let label = match alt {
            "" if src.trim_start().starts_with("data:") => String::new(),
            "" => file_name_of(src),
            _ => alt.to_string(),
        };
        if !label.is_empty() {
            write_text_run(out, &format!("<w:i/><w:color w:val=\"{MUTED}\"/>"), &format!("[{label}]"));
        }
    }

    /// 脚注里又引用脚注：Word 的脚注里不能再有脚注，把那条的文字接在括号里
    fn emit_nested_footnote(&mut self, key: String, out: &mut String) {
        let Some(def) = self.footnote_defs.get(&key).cloned() else {
            return;
        };
        if self.open_footnotes.contains(&key) {
            return;
        }
        self.open_footnotes.push(key);
        write_text_run(out, "", " (");
        for (i, node) in def.iter().enumerate() {
            if i > 0 {
                write_text_run(out, "", " ");
            }
            match node {
                Node::Paragraph(p) => self.emit_inlines(&p.children, RunStyle::default(), out),
                other => write_text_run(out, "", &plain_text_of(other)),
            }
        }
        write_text_run(out, "", ")");
        self.open_footnotes.pop();
    }

    fn emit_footnote_ref(&mut self, ident: &str, out: &mut String) {
        let key = ident.to_ascii_lowercase();
        if self.in_footnote {
            self.emit_nested_footnote(key, out);
            return;
        }
        let id = if let Some(&existing) = self.assigned_footnotes.get(&key) {
            existing
        } else {
            let id = self.next_footnote_id;
            self.next_footnote_id += 1;
            self.assigned_footnotes.insert(key.clone(), id);
            let def_nodes = self.footnote_defs.get(&key).cloned().unwrap_or_default();
            let mut fn_xml = String::new();
            self.in_footnote = true;
            self.open_footnotes.push(key);
            let outer_link = std::mem::take(&mut self.in_link);
            // 脚注写在页面底部，不跟着正文所在的框变窄、变色
            let outer_box = self.enter_box(CONTENT_W_DXA);
            let outer_look = (self.text_color.take(), std::mem::take(&mut self.in_alert), std::mem::take(&mut self.quote_boxes));
            if def_nodes.is_empty() {
                fn_xml.push_str(
                    "<w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr><w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteRef/></w:r></w:p>",
                );
            } else {
                let mut first = true;
                for n in &def_nodes {
                    if let Node::Paragraph(p) = n {
                        fn_xml.push_str("<w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr>");
                        if first {
                            first = false;
                            fn_xml.push_str(
                                "<w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteRef/></w:r><w:r><w:t xml:space=\"preserve\"> </w:t></w:r>",
                            );
                        }
                        self.emit_inlines(&p.children, RunStyle::default(), &mut fn_xml);
                        fn_xml.push_str("</w:p>");
                    } else {
                        if first {
                            first = false;
                            fn_xml.push_str(
                                "<w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr><w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteRef/></w:r></w:p>",
                            );
                        }
                        self.emit_blocks(std::slice::from_ref(n), &mut fn_xml, None, false, None);
                    }
                }
                if fn_xml.is_empty() {
                    fn_xml.push_str(
                        "<w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr><w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteRef/></w:r></w:p>",
                    );
                }
            }
            self.in_footnote = false;
            self.open_footnotes.pop();
            self.in_link = outer_link;
            self.leave_box(outer_box);
            (self.text_color, self.in_alert, self.quote_boxes) = outer_look;
            self.footnotes.push(FootnoteItem {
                id,
                paragraphs_xml: fn_xml,
            });
            id
        };
        let _ = write!(
            out,
            "<w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr><w:footnoteReference w:id=\"{id}\"/></w:r>"
        );
    }
}

fn parse_inline_html_tag(raw: &str) -> Option<(bool, String)> {
    let rest = raw.strip_prefix('<')?;
    let (is_close, after) = match rest.strip_prefix('/') {
        Some(r) => (true, r.trim_start()),
        None => (false, rest.trim_start()),
    };
    let name_len = after
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    if name_len == 0 {
        return None;
    }
    let next = after.as_bytes().get(name_len).copied();
    if !matches!(next, None | Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
        return None;
    }
    Some((is_close, after[..name_len].to_ascii_lowercase()))
}

/// 表格首尾两列贴齐正文左右边缘，表头上方不留空
fn edge_margins(header: bool, first: bool, last: bool) -> String {
    let side = |on: bool, name: &str| if on { format!("<w:{name} w:w=\"0\" w:type=\"dxa\"/>") } else { String::new() };
    if !(header || first || last) {
        return String::new();
    }
    format!("<w:tcMar>{}{}{}</w:tcMar>", side(header, "top"), side(first, "left"), side(last, "right"))
}

fn html_align_jc(align: HtmlAlign) -> &'static str {
    match align {
        HtmlAlign::Left => "",
        HtmlAlign::Center => "<w:jc w:val=\"center\"/>",
        HtmlAlign::Right => "<w:jc w:val=\"right\"/>",
    }
}

fn html_inlines_plain_text(inlines: &[HtmlInline]) -> String {
    let mut out = String::new();
    for it in inlines {
        match it {
            HtmlInline::Text { text, .. } => out.push_str(text),
            HtmlInline::Image { img, .. } => out.push_str(&img.alt),
            HtmlInline::Break => out.push(' '),
        }
    }
    out
}

fn merge_html_run_style(base: RunStyle, st: &HtmlTextStyle) -> RunStyle {
    RunStyle {
        bold: base.bold || st.bold,
        italic: base.italic || st.italic,
        strike: base.strike || st.strike,
        underline: base.underline || st.underline,
        highlight_bg: if st.mark { Some(MARK) } else { base.highlight_bg },
        sup: base.sup || st.sup,
        sub: base.sub || st.sub,
        inline_code: base.inline_code || st.code,
        kbd: base.kbd || st.kbd,
        color: base.color,
        size: base.size,
        custom_color: st.color.or(base.custom_color),
        custom_bg: st.bg_color.or(base.custom_bg),
    }
}

fn html_img_target_dims(
    img: &HtmlImg,
    max_px: f32,
    multi_img_scale: f32,
) -> (Option<f32>, Option<f32>) {
    let w = img.width.map(|d| match d {
        HtmlDim::Px(v) => v * multi_img_scale,
        HtmlDim::Percent(p) => max_px * (p / 100.0),
    });
    let h = img.height.map(|d| match d {
        HtmlDim::Px(v) => v * multi_img_scale,
        HtmlDim::Percent(p) => max_px * (p / 100.0),
    });
    (w, h)
}

fn alert_color(kind: AlertKind) -> &'static str {
    match kind {
        AlertKind::Note => ACCENT,
        AlertKind::Tip => "1A7F37",
        AlertKind::Important => "7C3AED",
        AlertKind::Warning => "A85400",
        AlertKind::Caution => "C9252D",
    }
}

/// 识别 GitHub 提示块（如 `> [!TIP]\n> 正文` 或带自定义表情 `> [!TIP] 🚀\n> 正文`），
/// 返回 `(提示块类型, 可选自定义 Emoji, 首段剥离标记后剩余的行内节点)`。
fn detect_alert_blockquote(bq: &Blockquote) -> Option<(AlertKind, Option<String>, Vec<Node>)> {
    let Node::Paragraph(first_p) = bq.children.first()? else {
        return None;
    };
    let Node::Text(first_t) = first_p.children.first()? else {
        return None;
    };
    let text = &first_t.value;
    if !text.starts_with("[!") {
        return None;
    }
    let close_bracket = text.find(']')?;
    let kind = AlertKind::parse_tag(&text[..=close_bracket])?;
    let after = &text[close_bracket + 1..];
    if !matches!(after.chars().next(), Some(' ' | '\t' | '\n' | '\r') | None) {
        return None;
    }
    let trimmed_inline = after.trim_start_matches([' ', '\t']);
    let line_end = trimmed_inline.find('\n').unwrap_or(trimmed_inline.len());
    let first_line_rest = trimmed_inline[..line_end].trim();
    let (emoji, body_tail) = if !first_line_rest.is_empty() && crate::markdown::emoji::is_single_emoji(first_line_rest) {
        let tail = trimmed_inline[line_end..]
            .strip_prefix('\n')
            .unwrap_or(&trimmed_inline[line_end..]);
        (Some(first_line_rest.to_string()), tail)
    } else {
        let tail = after.strip_prefix('\n').unwrap_or(after.trim_start_matches([' ', '\t']));
        (None, tail)
    };

    let mut remaining = Vec::new();
    if !body_tail.is_empty() {
        remaining.push(Node::Text(markdown::mdast::Text {
            value: body_tail.to_string(),
            position: None,
        }));
    }
    // 若紧跟着是 Soft/Hard Break（例如 `[!TIP] 🚀  \n正文`），吞掉第一条紧接换行
    let mut rest_iter = first_p.children[1..].iter().peekable();
    if remaining.is_empty() && matches!(rest_iter.peek(), Some(Node::Break(_))) {
        rest_iter.next();
    }
    remaining.extend(rest_iter.cloned());
    Some((kind, emoji, remaining))
}

/// 按各列视觉字符权重分配列宽，确保总和严格等于表格宽度 `total_w`（`w:tblGrid` 与 `w:tcW` 零偏差）。
fn compute_table_col_widths(rows: &[&Vec<Node>], col_count: usize, total_w: u32) -> Vec<u32> {
    let mut weights = vec![4usize; col_count];
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(col_count) {
            let len: usize = plain_text_of(cell)
                .chars()
                .map(|ch| if ch.is_ascii() { 1 } else { 2 })
                .sum();
            weights[c] = weights[c].max(len.clamp(4, 48)).max(image_weight_of(cell));
        }
    }
    let total_weight: usize = weights.iter().sum::<usize>().max(1);
    let min_col = (total_w / (col_count as u32 * 2)).clamp(720, 1440);
    let mut widths: Vec<u32> = weights
        .iter()
        .map(|&w| {
            let share = ((total_w as u64) * (w as u64) / (total_weight as u64)) as u32;
            share.max(min_col)
        })
        .collect();
    // 归一化使列宽之和严格等于 total_w
    let sum: u32 = widths.iter().sum();
    if sum != total_w && sum > 0 {
        let mut adjusted: Vec<u32> = widths
            .iter()
            .map(|&w| ((w as u64) * (total_w as u64) / (sum as u64)) as u32)
            .collect();
        let rem = total_w.saturating_sub(adjusted.iter().sum());
        if let Some(last) = adjusted.last_mut() {
            *last += rem;
        }
        widths = adjusted;
    }
    widths
}

/// 正文里图片的最大宽度（px）：版心宽度约 601px
const BODY_IMAGE_MAX_PX: f32 = 600.0;
/// 96 DPI 下 1px = 15 dxa
const DXA_PER_PX: f32 = 15.0;
/// 图片缩得再小也保留的宽度（px），避免层层缩进后变成 0
const MIN_IMAGE_PX: f32 = 16.0;
/// 表格单元格左右内边距之和（dxa），和 `CELL_MARGINS` 一致
const CELL_MARGIN_X_DXA: u32 = 120 * 2;
/// 引用竖线的粗细（dxa），即 `w:sz="18"`
const QUOTE_BAR_DXA: u32 = 45;
/// 引用框最多套这么多层，再深的按普通引用段落写，免得表格套得太深 Word 打不开
const MAX_QUOTE_BOXES: u32 = 8;
/// 提示块、代码块左右内边距之和（dxa），和 `CARD_MARGINS` 一致
const ALERT_INSET_X_DXA: u32 = 270 * 2;
/// 提示块和代码块：灰底，四周留白
const CARD_MARGINS: &str = "<w:tblCellMar><w:top w:w=\"210\" w:type=\"dxa\"/><w:left w:w=\"270\" w:type=\"dxa\"/><w:bottom w:w=\"210\" w:type=\"dxa\"/><w:right w:w=\"270\" w:type=\"dxa\"/></w:tblCellMar>";
const CELL_MARGINS: &str = "<w:tblCellMar><w:top w:w=\"135\" w:type=\"dxa\"/><w:left w:w=\"120\" w:type=\"dxa\"/><w:bottom w:w=\"135\" w:type=\"dxa\"/><w:right w:w=\"120\" w:type=\"dxa\"/></w:tblCellMar>";
/// 普通表格只有横线。颜色是 `HAIRLINE`
const ROW_LINES: &str = "<w:tblBorders><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"E0E0E0\"/><w:insideH w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"E0E0E0\"/></w:tblBorders>";

/// 列表第 `level` 层段落的左缩进（dxa）：编号定义（`ooxml_parts`）和图片限宽共用
pub(super) fn list_indent_dxa(level: u32) -> u32 {
    420 + level.min(8) * 360
}

/// 单元格里图片的最大宽度（px）：列宽减去左右内边距
fn cell_image_max_px(col_w_dxa: u32) -> f32 {
    (col_w_dxa.saturating_sub(CELL_MARGIN_X_DXA) as f32 / DXA_PER_PX).max(MIN_IMAGE_PX)
}

/// 单元格里有图片时，这一列分列宽时的权重：只看文字长度的话，只放图片的列会被分得最窄。
/// 写了 `width` 的按宽度折算（约 10px 一份），没写的按中等宽度算
fn image_weight_of(node: &Node) -> usize {
    match node {
        Node::Image(_) | Node::ImageReference(_) => 32,
        Node::Html(h) if h.value.to_ascii_lowercase().contains("<img") => {
            html_img_width(&h.value, BODY_IMAGE_MAX_PX)
                .map_or(32, |w| ((w / 10.0) as usize).clamp(8, 48))
        }
        _ => node
            .children()
            .map(|kids| kids.iter().map(image_weight_of).max().unwrap_or(0))
            .unwrap_or(0),
    }
}

/// `<img width="320">` / `width="320px"` / `width="50%"` 解析成显示宽度（px）；百分比按容器宽度算
fn html_img_width(tag: &str, container_px: f32) -> Option<f32> {
    let raw = extract_html_attr(tag, "width")?;
    let raw = raw.trim();
    let px = if let Some(pct) = raw.strip_suffix('%') {
        pct.trim().parse::<f32>().ok()? / 100.0 * container_px
    } else {
        raw.trim_end_matches("px").trim().parse::<f32>().ok()?
    };
    (px.is_finite() && px > 0.0).then_some(px)
}

fn plain_text_of(node: &Node) -> String {
    match node {
        Node::Text(t) => t.value.clone(),
        Node::InlineCode(c) => c.value.clone(),
        Node::InlineMath(m) => m.value.clone(),
        Node::Math(m) => m.value.clone(),
        Node::Code(c) => c.value.clone(),
        _ => node
            .children()
            .map(|kids| kids.iter().map(plain_text_of).collect::<String>())
            .unwrap_or_default(),
    }
}

fn extract_html_attr(tag: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        let lower_tag = tag.to_ascii_lowercase();
        if let Some(at) = lower_tag.find(&needle) {
            let val_start = at + needle.len();
            if let Some(end_rel) = tag[val_start..].find(quote) {
                return Some(tag[val_start..val_start + end_rel].to_string());
            }
        }
    }
    None
}
