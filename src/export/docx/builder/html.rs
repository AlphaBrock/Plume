//! Markdown 里的 HTML 块：段落、表格、折叠块、图片和行内样式写成 OOXML。

use std::fmt::Write as _;

use crate::markdown::html_ast::{
    self, HtmlAlign, HtmlBlock, HtmlDim, HtmlImg, HtmlInline, HtmlTableCell, HtmlTextStyle,
};

use crate::export::docx::ooxml_parts::{DocRelationship, REL_HYPERLINK};
use crate::export::docx::xml::{
    ACCENT, CJK, HAIRLINE, MARK, MONO, MUTED, SURFACE, write_rfonts, write_text_run, xml_escape,
};

use super::{
    CELL_MARGINS, CELL_MARGIN_X_DXA, DXA_PER_PX, DocxBuilder, HeadingEntry, ROW_LINES, RunStyle,
    TABLE_SPACER, edge_margins,
};
use super::runs::extract_html_attr;

impl<'a> DocxBuilder<'a> {
    pub(super) fn prescan_html_headings(&mut self, blocks: &[HtmlBlock]) {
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

    pub(super) fn emit_html_block(&mut self, html: &str, out: &mut String) {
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

pub(super) fn merge_html_run_style(base: RunStyle, st: &HtmlTextStyle) -> RunStyle {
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

/// `<img width="320">` / `width="320px"` / `width="50%"` 解析成显示宽度（px）；百分比按容器宽度算
pub(super) fn html_img_width(tag: &str, container_px: f32) -> Option<f32> {
    let raw = extract_html_attr(tag, "width")?;
    let raw = raw.trim();
    let px = if let Some(pct) = raw.strip_suffix('%') {
        pct.trim().parse::<f32>().ok()? / 100.0 * container_px
    } else {
        raw.trim_end_matches("px").trim().parse::<f32>().ok()?
    };
    (px.is_finite() && px > 0.0).then_some(px)
}
