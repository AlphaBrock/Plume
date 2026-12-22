//! 段落里的行内内容：样式文字、行内 HTML 标签、超链接、图片、脚注引用。

use std::fmt::Write as _;

use markdown::mdast::Node;

use crate::export::scope::file_name_of;
use crate::markdown::html_ast;
use crate::markdown::inline::{self, Kind as InlineKind};

use crate::export::docx::ooxml_parts::{DocRelationship, FootnoteItem, REL_HYPERLINK};
use crate::export::docx::xml::{ACCENT, CONTENT_W_DXA, MARK, MUTED, write_text_run, xml_escape};

use super::{DocxBuilder, RunStyle, plain_text_of, push_rel};
use super::html::{html_img_width, merge_html_run_style};

impl<'a> DocxBuilder<'a> {
    pub(super) fn emit_paragraph(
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

    pub(super) fn emit_inlines(&mut self, nodes: &[Node], style: RunStyle, out: &mut String) {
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
    pub(super) fn heading_bookmark_for(&self, anchor: &str) -> Option<String> {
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

    pub(super) fn emit_inline_image_sized(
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

pub(super) fn extract_html_attr(tag: &str, attr: &str) -> Option<String> {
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
