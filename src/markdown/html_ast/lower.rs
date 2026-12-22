//! 把 DOM 降低为语义化渲染树：块、表格、行内样式与图片。

use std::collections::HashMap;

use super::{
    HtmlAlign, HtmlBlock, HtmlDim, HtmlImg, HtmlInline, HtmlMediaKind, HtmlTableCell, HtmlTextStyle,
    inlines_are_visible,
};
use super::color::{parse_css_color, parse_html_color};
use super::dom::{DomElement, DomNode};

// ============================================================================
// 阶段二：DOM 语义化降低（块级结构、对齐继承、`<picture>` 主题解析与空白规范化）
// ============================================================================

fn parse_align_attr(attrs: &HashMap<String, String>, fallback: HtmlAlign) -> HtmlAlign {
    if let Some(a) = attrs.get("align") {
        match a.trim().to_ascii_lowercase().as_str() {
            "center" => return HtmlAlign::Center,
            "right" => return HtmlAlign::Right,
            "left" => return HtmlAlign::Left,
            _ => {}
        }
    }
    if let Some(style) = attrs.get("style")
        && let Some(val) = extract_css_prop(style, "text-align")
    {
        match val.to_ascii_lowercase().as_str() {
            "center" => return HtmlAlign::Center,
            "right" => return HtmlAlign::Right,
            "left" => return HtmlAlign::Left,
            _ => {}
        }
    }
    fallback
}

fn extract_css_prop<'a>(style: &'a str, prop: &str) -> Option<&'a str> {
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(prop) {
            let val = v.trim();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

fn parse_dim(raw: &str) -> Option<HtmlDim> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.trim().parse::<f32>().ok()?;
        return (v.is_finite() && v > 0.0).then_some(HtmlDim::Percent(v.min(100.0)));
    }
    let num = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("PX"))
        .unwrap_or(s)
        .trim();
    let v = num.parse::<f32>().ok()?;
    (v.is_finite() && v > 0.0).then_some(HtmlDim::Px(v))
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "h1" | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "p"
            | "div"
            | "center"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "aside"
            | "address"
            | "hgroup"
            | "search"
            | "figure"
            | "figcaption"
            | "blockquote"
            | "details"
            | "ul"
            | "ol"
            | "dl"
            | "table"
            | "pre"
            | "hr"
            | "progress"
            | "meter"
            | "audio"
            | "iframe"
            | "embed"
            | "object"
    )
}

fn contains_block_element(nodes: &[DomNode]) -> bool {
    nodes.iter().any(|n| match n {
        DomNode::Element(el) => is_block_tag(&el.tag),
        DomNode::Text(_) => false,
    })
}

/// 从标签语义及 HTML 属性（`color`/`size`/`face`/`bgcolor`/`style`）叠加行内文字样式。
pub(super) fn apply_tag_semantic_style(tag: &str, attrs: &HashMap<String, String>, style: &mut HtmlTextStyle) {
    match tag {
        "b" | "strong" => style.bold = true,
        "i" | "em" | "cite" | "var" | "dfn" => style.italic = true,
        "u" | "ins" => style.underline = true,
        "s" | "del" | "strike" => style.strike = true,
        "code" | "tt" | "samp" => style.code = true,
        "kbd" => style.kbd = true,
        "mark" => style.mark = true,
        "small" => style.small = true,
        "big" => style.big = true,
        "sup" => style.sup = true,
        "sub" => style.sub = true,
        "a" => {
            if let Some(href) = attrs.get("href").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                style.link = Some(href.to_string());
            }
        }
        "abbr" => {
            style.underline = true;
            if let Some(t) = attrs.get("title").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                style.abbr_title = Some(t.to_string());
            }
        }
        "font" => {
            if let Some(c) = attrs.get("color").and_then(|v| parse_html_color(v)) {
                style.color = Some(c);
            }
            if let Some(sz) = attrs.get("size").and_then(|v| parse_html_font_size(v)) {
                style.font_size_x10 = Some(sz);
            }
            if let Some(face) = attrs.get("face")
                && face.to_ascii_lowercase().contains("mono")
            {
                style.code = true;
            }
        }
        _ => {}
    }

    if let Some(bg) = attrs.get("bgcolor").and_then(|v| parse_html_color(v)) {
        style.bg_color = Some(bg);
    }
    if let Some(css) = attrs.get("style") {
        apply_css_inline_style(css, style);
    }
}

fn apply_css_inline_style(css: &str, style: &mut HtmlTextStyle) {
    if let Some(v) = extract_css_prop(css, "color")
        && let Some(c) = parse_css_color(v)
    {
        style.color = Some(c);
    }
    if let Some(v) = extract_css_prop(css, "background-color")
        .or_else(|| extract_css_prop(css, "background"))
        && let Some(c) = parse_css_background_color(v)
    {
        style.bg_color = Some(c);
    }
    if let Some(w) = extract_css_prop(css, "font-weight") {
        let lw = w.to_ascii_lowercase();
        if lw == "bold" || lw == "bolder" || lw.parse::<u16>().is_ok_and(|n| n >= 600) {
            style.bold = true;
        } else if lw == "normal" || lw.parse::<u16>().is_ok_and(|n| n <= 400) {
            style.bold = false;
        }
    }
    if let Some(fs) = extract_css_prop(css, "font-style") {
        let lfs = fs.to_ascii_lowercase();
        if lfs == "italic" || lfs == "oblique" {
            style.italic = true;
        } else if lfs == "normal" {
            style.italic = false;
        }
    }
    if let Some(td) = extract_css_prop(css, "text-decoration")
        .or_else(|| extract_css_prop(css, "text-decoration-line"))
    {
        let ltd = td.to_ascii_lowercase();
        if ltd.contains("underline") {
            style.underline = true;
        }
        if ltd.contains("line-through") {
            style.strike = true;
        }
    }
    if let Some(sz) = extract_css_prop(css, "font-size").and_then(parse_css_font_size) {
        style.font_size_x10 = Some(sz);
    }
    if let Some(ff) = extract_css_prop(css, "font-family")
        && ff.to_ascii_lowercase().contains("mono")
    {
        style.code = true;
    }
}

fn parse_css_background_color(raw: &str) -> Option<[u8; 4]> {
    if let Some(c) = parse_css_color(raw) {
        return Some(c);
    }
    for token in raw.split_whitespace() {
        if let Some(c) = parse_css_color(token) {
            return Some(c);
        }
    }
    None
}

fn parse_css_border_color(css: &str) -> Option<[u8; 4]> {
    if let Some(v) = extract_css_prop(css, "border-color")
        && let Some(c) = parse_css_color(v)
    {
        return Some(c);
    }
    if let Some(v) = extract_css_prop(css, "border")
        .or_else(|| extract_css_prop(css, "border-left"))
    {
        for tok in v.split_whitespace() {
            if let Some(c) = parse_css_color(tok) {
                return Some(c);
            }
        }
    }
    None
}

/// HTML `<font size="1..7" | "+1" | "-1">` 映射到标准像素字号（×10）。
fn parse_html_font_size(raw: &str) -> Option<u16> {
    let s = raw.trim();
    let px: f32 = match s {
        "1" | "-2" => 11.0,
        "2" | "-1" => 13.0,
        "3" | "+0" => 15.5,
        "4" | "+1" => 18.0,
        "5" | "+2" => 22.0,
        "6" | "+3" => 28.0,
        "7" | "+4" => 36.0,
        _ => return parse_css_font_size(s),
    };
    Some((px * 10.0).round() as u16)
}

fn parse_css_font_size(raw: &str) -> Option<u16> {
    let s = raw.trim().to_ascii_lowercase();
    let px = match s.as_str() {
        "xx-small" => 10.0,
        "x-small" => 11.5,
        "small" | "smaller" => 13.0,
        "medium" => 15.5,
        "large" | "larger" => 18.5,
        "x-large" => 23.0,
        "xx-large" => 30.0,
        _ if s.ends_with("px") => s.strip_suffix("px")?.trim().parse::<f32>().ok()?,
        _ if s.ends_with("pt") => s.strip_suffix("pt")?.trim().parse::<f32>().ok()? * 1.333,
        _ if s.ends_with("rem") => s.strip_suffix("rem")?.trim().parse::<f32>().ok()? * 15.5,
        _ if s.ends_with("em") => s.strip_suffix("em")?.trim().parse::<f32>().ok()? * 15.5,
        _ if s.ends_with('%') => s.strip_suffix('%')?.trim().parse::<f32>().ok()? * 0.155,
        _ => return None,
    };
    (px.is_finite() && px >= 8.0).then_some((px.clamp(9.0, 64.0) * 10.0).round() as u16)
}

pub(super) fn lower_blocks(
    nodes: &[DomNode],
    inherited_align: HtmlAlign,
    inherited_style: &HtmlTextStyle,
) -> Vec<HtmlBlock> {
    let mut out = Vec::new();
    let mut pending_inlines: Vec<DomNode> = Vec::new();

    let flush_inlines = |pending: &mut Vec<DomNode>, out: &mut Vec<HtmlBlock>| {
        if pending.is_empty() {
            return;
        }
        let mut inlines = Vec::new();
        collect_inlines(pending, inherited_style, &mut inlines);
        let inlines = normalize_inlines(inlines);
        if inlines_are_visible(&inlines) {
            out.push(HtmlBlock::Paragraph {
                align: inherited_align,
                inlines,
            });
        }
        pending.clear();
    };

    for node in nodes {
        match node {
            DomNode::Element(el) if is_block_tag(&el.tag) => {
                flush_inlines(&mut pending_inlines, &mut out);
                if let Some(blk) = lower_block_element(el, inherited_align, inherited_style) {
                    out.push(blk);
                }
            }
            _ => pending_inlines.push(node.clone()),
        }
    }
    flush_inlines(&mut pending_inlines, &mut out);
    out
}

fn lower_block_element(
    el: &DomElement,
    inherited_align: HtmlAlign,
    inherited_style: &HtmlTextStyle,
) -> Option<HtmlBlock> {
    let align = if el.tag == "center" {
        HtmlAlign::Center
    } else {
        parse_align_attr(&el.attrs, inherited_align)
    };
    let mut block_style = inherited_style.clone();
    apply_tag_semantic_style(&el.tag, &el.attrs, &mut block_style);
    // 容器自身的背景色/边框留给容器卡片，不把容器大背景误传成每个内联文字的背景高亮
    let container_bg = el
        .attrs
        .get("bgcolor")
        .and_then(|v| parse_html_color(v))
        .or_else(|| {
            el.attrs
                .get("style")
                .and_then(|css| {
                    extract_css_prop(css, "background-color")
                        .or_else(|| extract_css_prop(css, "background"))
                })
                .and_then(parse_css_background_color)
        });
    let container_border = el
        .attrs
        .get("style")
        .and_then(|css| parse_css_border_color(css));

    match el.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = el.tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            let mut inlines = Vec::new();
            collect_inlines(&el.children, &block_style, &mut inlines);
            let inlines = normalize_inlines(inlines);
            Some(HtmlBlock::Heading {
                level,
                align,
                inlines,
            })
        }
        "p" | "figcaption" | "address" => {
            if el.tag == "figcaption" {
                block_style.small = true;
            } else if el.tag == "address" {
                block_style.italic = true;
            }
            let mut inlines = Vec::new();
            collect_inlines(&el.children, &block_style, &mut inlines);
            let inlines = normalize_inlines(inlines);
            Some(HtmlBlock::Paragraph { align, inlines })
        }
        "div" | "center" | "section" | "article" | "header" | "footer" | "main" | "nav"
        | "aside" | "hgroup" | "search" | "figure" => {
            let mut child_text_style = block_style.clone();
            if container_bg.is_some() {
                child_text_style.bg_color = inherited_style.bg_color;
            }
            if contains_block_element(&el.children) || container_bg.is_some() || container_border.is_some() {
                let children = lower_blocks(&el.children, align, &child_text_style);
                Some(HtmlBlock::Container {
                    align,
                    bg_color: container_bg,
                    border_color: container_border,
                    children,
                })
            } else {
                let mut inlines = Vec::new();
                collect_inlines(&el.children, &child_text_style, &mut inlines);
                let inlines = normalize_inlines(inlines);
                Some(HtmlBlock::Paragraph { align, inlines })
            }
        }
        "blockquote" => {
            let children = lower_blocks(&el.children, align, &block_style);
            Some(HtmlBlock::Blockquote { children })
        }
        "details" => {
            let open = el.attrs.contains_key("open");
            let mut summary = Vec::new();
            let mut rest = Vec::new();
            for child in &el.children {
                if let DomNode::Element(sub) = child
                    && sub.tag == "summary"
                    && summary.is_empty()
                {
                    let mut sum_st = block_style.clone();
                    apply_tag_semantic_style("summary", &sub.attrs, &mut sum_st);
                    collect_inlines(&sub.children, &sum_st, &mut summary);
                    summary = normalize_inlines(summary);
                } else {
                    rest.push(child.clone());
                }
            }
            let children = lower_blocks(&rest, HtmlAlign::Left, &block_style);
            Some(HtmlBlock::Details {
                open,
                summary,
                children,
            })
        }
        "ul" | "ol" => {
            let ordered = el.tag == "ol";
            let mut items = Vec::new();
            for child in &el.children {
                if let DomNode::Element(li) = child
                    && li.tag == "li"
                {
                    let mut li_st = block_style.clone();
                    apply_tag_semantic_style("li", &li.attrs, &mut li_st);
                    let sub_blocks = lower_blocks(&li.children, HtmlAlign::Left, &li_st);
                    if !sub_blocks.is_empty() {
                        items.push(sub_blocks);
                    }
                }
            }
            Some(HtmlBlock::List { ordered, items })
        }
        "dl" => {
            let mut items: Vec<(Vec<HtmlInline>, Vec<HtmlBlock>)> = Vec::new();
            for child in &el.children {
                let DomNode::Element(sub) = child else { continue };
                match sub.tag.as_str() {
                    "dt" => {
                        let mut term = Vec::new();
                        let mut dt_st = block_style.clone();
                        dt_st.bold = true;
                        apply_tag_semantic_style("dt", &sub.attrs, &mut dt_st);
                        collect_inlines(&sub.children, &dt_st, &mut term);
                        items.push((normalize_inlines(term), Vec::new()));
                    }
                    "dd" => {
                        let mut dd_st = block_style.clone();
                        apply_tag_semantic_style("dd", &sub.attrs, &mut dd_st);
                        let desc = lower_blocks(&sub.children, HtmlAlign::Left, &dd_st);
                        if let Some(last) = items.last_mut() {
                            last.1.extend(desc);
                        } else {
                            items.push((Vec::new(), desc));
                        }
                    }
                    _ => {}
                }
            }
            Some(HtmlBlock::DefinitionList { items })
        }
        "table" => {
            let mut caption: Option<Vec<HtmlInline>> = None;
            let mut rows = Vec::new();
            collect_table_parts(&el.children, &block_style, &mut caption, &mut rows);
            Some(HtmlBlock::Table { caption, rows })
        }
        "pre" => {
            let mut code = String::new();
            collect_plain_text(&el.children, &mut code);
            let trimmed = code.trim_matches('\n').to_string();
            Some(HtmlBlock::Pre { code: trimmed })
        }
        "progress" | "meter" => {
            let max = el
                .attrs
                .get("max")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(1.0);
            let min = el
                .attrs
                .get("min")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let value = el
                .attrs
                .get("value")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let span = (max - min).max(0.001);
            let norm_val = (value - min).clamp(0.0, span);
            let mut label = String::new();
            collect_plain_text(&el.children, &mut label);
            let label = label.trim().to_string();
            Some(HtmlBlock::Progress {
                value: norm_val,
                max: span,
                label,
            })
        }
        "audio" | "iframe" | "embed" | "object" => {
            let src = el
                .attrs
                .get("src")
                .or_else(|| el.attrs.get("data"))
                .cloned()
                .or_else(|| {
                    el.children.iter().find_map(|c| match c {
                        DomNode::Element(s) if s.tag == "source" => s.attrs.get("src").cloned(),
                        _ => None,
                    })
                })
                .unwrap_or_default();
            let title = el
                .attrs
                .get("title")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| src.clone());
            if src.is_empty() && title.is_empty() {
                return None;
            }
            let kind = match el.tag.as_str() {
                "audio" => HtmlMediaKind::Audio,
                "iframe" => HtmlMediaKind::Iframe,
                _ => HtmlMediaKind::Embed,
            };
            Some(HtmlBlock::MediaLink { kind, src, title })
        }
        "hr" => Some(HtmlBlock::HorizontalRule),
        _ => None,
    }
}

fn collect_table_parts(
    nodes: &[DomNode],
    inherited: &HtmlTextStyle,
    caption: &mut Option<Vec<HtmlInline>>,
    rows: &mut Vec<Vec<HtmlTableCell>>,
) {
    for node in nodes {
        let DomNode::Element(el) = node else { continue };
        match el.tag.as_str() {
            "caption" if caption.is_none() => {
                let mut cap = Vec::new();
                collect_inlines(&el.children, inherited, &mut cap);
                let cap = normalize_inlines(cap);
                if inlines_are_visible(&cap) {
                    *caption = Some(cap);
                }
            }
            "thead" | "tbody" | "tfoot" => {
                collect_table_parts(&el.children, inherited, caption, rows);
            }
            "tr" => {
                let row_bg = el
                    .attrs
                    .get("bgcolor")
                    .and_then(|v| parse_html_color(v))
                    .or_else(|| {
                        el.attrs
                            .get("style")
                            .and_then(|css| extract_css_prop(css, "background-color"))
                            .and_then(parse_css_color)
                    });
                let mut cells = Vec::new();
                for cell_node in &el.children {
                    if let DomNode::Element(cell) = cell_node
                        && matches!(cell.tag.as_str(), "th" | "td")
                    {
                        let header = cell.tag == "th";
                        let align = parse_align_attr(&cell.attrs, HtmlAlign::Left);
                        let colspan = cell
                            .attrs
                            .get("colspan")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, 16);
                        let bg_color = cell
                            .attrs
                            .get("bgcolor")
                            .and_then(|v| parse_html_color(v))
                            .or_else(|| {
                                cell.attrs
                                    .get("style")
                                    .and_then(|css| {
                                        extract_css_prop(css, "background-color")
                                            .or_else(|| extract_css_prop(css, "background"))
                                    })
                                    .and_then(parse_css_background_color)
                            })
                            .or(row_bg);
                        let mut inlines = Vec::new();
                        let mut st = inherited.clone();
                        if header {
                            st.bold = true;
                        }
                        apply_tag_semantic_style(&cell.tag, &cell.attrs, &mut st);
                        // 单元格背景已交给 cell 容器绘制，不再重复涂在文字背景上
                        if bg_color.is_some() {
                            st.bg_color = inherited.bg_color;
                        }
                        collect_inlines(&cell.children, &st, &mut inlines);
                        cells.push(HtmlTableCell {
                            header,
                            align,
                            colspan,
                            bg_color,
                            inlines: normalize_inlines(inlines),
                        });
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            _ => {}
        }
    }
}

fn collect_plain_text(nodes: &[DomNode], out: &mut String) {
    for node in nodes {
        match node {
            DomNode::Text(t) => out.push_str(t),
            DomNode::Element(el) => {
                if el.tag == "br" {
                    out.push('\n');
                } else {
                    collect_plain_text(&el.children, out);
                }
            }
        }
    }
}

fn collect_inlines(nodes: &[DomNode], style: &HtmlTextStyle, out: &mut Vec<HtmlInline>) {
    for node in nodes {
        match node {
            DomNode::Text(t) => {
                if !t.is_empty() {
                    out.push(HtmlInline::Text {
                        text: collapse_ascii_ws(t),
                        style: style.clone(),
                    });
                }
            }
            DomNode::Element(el) => match el.tag.as_str() {
                "br" => out.push(HtmlInline::Break),
                "wbr" => {}
                "img" => {
                    if let Some(img) = parse_img_element(el) {
                        out.push(HtmlInline::Image {
                            img,
                            link: style.link.clone(),
                        });
                    }
                }
                "picture" => {
                    if let Some(img) = parse_picture_element(el) {
                        out.push(HtmlInline::Image {
                            img,
                            link: style.link.clone(),
                        });
                    }
                }
                "svg" => {
                    if let Some(raw_svg) = el.attrs.get("__raw_svg")
                        && !raw_svg.is_empty()
                    {
                        let b64 = crate::media::image_cache::encode_base64(raw_svg.as_bytes());
                        let style_str = el.attrs.get("style").map(String::as_str).unwrap_or("");
                        let width = el
                            .attrs
                            .get("width")
                            .and_then(|v| parse_dim(v))
                            .or_else(|| extract_css_prop(style_str, "width").and_then(parse_dim));
                        let height = el
                            .attrs
                            .get("height")
                            .and_then(|v| parse_dim(v))
                            .or_else(|| extract_css_prop(style_str, "height").and_then(parse_dim));
                        out.push(HtmlInline::Image {
                            img: HtmlImg {
                                src: format!("data:image/svg+xml;base64,{b64}"),
                                alt: "SVG".to_string(),
                                width,
                                height,
                                dark_src: None,
                                light_src: None,
                            },
                            link: style.link.clone(),
                        });
                    }
                }
                "input" => {
                    let kind = el
                        .attrs
                        .get("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if kind == "checkbox" {
                        let checked = el.attrs.contains_key("checked");
                        out.push(HtmlInline::Text {
                            text: if checked { "☑ ".into() } else { "☐ ".into() },
                            style: style.clone(),
                        });
                    }
                }
                "q" => {
                    let mut next = style.clone();
                    apply_tag_semantic_style("q", &el.attrs, &mut next);
                    out.push(HtmlInline::Text {
                        text: "“".to_string(),
                        style: next.clone(),
                    });
                    collect_inlines(&el.children, &next, out);
                    out.push(HtmlInline::Text {
                        text: "”".to_string(),
                        style: next,
                    });
                }
                "ruby" => {
                    let mut next = style.clone();
                    apply_tag_semantic_style("ruby", &el.attrs, &mut next);
                    for ch in &el.children {
                        match ch {
                            DomNode::Element(sub) if sub.tag == "rp" => {}
                            DomNode::Element(sub) if sub.tag == "rt" => {
                                let mut rt_st = next.clone();
                                rt_st.small = true;
                                out.push(HtmlInline::Text {
                                    text: " (".to_string(),
                                    style: rt_st.clone(),
                                });
                                collect_inlines(&sub.children, &rt_st, out);
                                out.push(HtmlInline::Text {
                                    text: ")".to_string(),
                                    style: rt_st,
                                });
                            }
                            other => collect_inlines(std::slice::from_ref(other), &next, out),
                        }
                    }
                }
                "rp" => {}
                "rt" => {
                    let mut rt_st = style.clone();
                    rt_st.small = true;
                    collect_inlines(&el.children, &rt_st, out);
                }
                tag => {
                    let mut next = style.clone();
                    apply_tag_semantic_style(tag, &el.attrs, &mut next);
                    collect_inlines(&el.children, &next, out);
                }
            },
        }
    }
}

fn parse_img_element(el: &DomElement) -> Option<HtmlImg> {
    let src = el.attrs.get("src").map(|s| s.trim()).unwrap_or("").to_string();
    let alt = el.attrs.get("alt").cloned().unwrap_or_default();
    let style = el.attrs.get("style").map(String::as_str).unwrap_or("");
    let width = el
        .attrs
        .get("width")
        .and_then(|v| parse_dim(v))
        .or_else(|| extract_css_prop(style, "width").and_then(parse_dim));
    let height = el
        .attrs
        .get("height")
        .and_then(|v| parse_dim(v))
        .or_else(|| extract_css_prop(style, "height").and_then(parse_dim));
    if src.is_empty() && alt.is_empty() {
        return None;
    }
    Some(HtmlImg {
        src,
        alt,
        width,
        height,
        dark_src: None,
        light_src: None,
    })
}

fn parse_picture_element(el: &DomElement) -> Option<HtmlImg> {
    let mut dark_src: Option<String> = None;
    let mut light_src: Option<String> = None;
    let mut fallback_img: Option<HtmlImg> = None;

    for child in &el.children {
        let DomNode::Element(sub) = child else {
            continue;
        };
        match sub.tag.as_str() {
            "source" => {
                let media = sub
                    .attrs
                    .get("media")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let srcset = sub
                    .attrs
                    .get("srcset")
                    .and_then(|s| first_srcset_url(s))
                    .map(str::to_string);
                if let Some(url) = srcset {
                    if media.contains("prefers-color-scheme") && media.contains("dark") {
                        dark_src.get_or_insert(url);
                    } else if media.contains("prefers-color-scheme") && media.contains("light") {
                        light_src.get_or_insert(url);
                    }
                }
            }
            "img" if fallback_img.is_none() => {
                fallback_img = parse_img_element(sub);
            }
            _ => {}
        }
    }

    let mut img = fallback_img.or_else(|| {
        let primary = light_src.clone().or_else(|| dark_src.clone())?;
        Some(HtmlImg {
            src: primary,
            alt: String::new(),
            width: None,
            height: None,
            dark_src: None,
            light_src: None,
        })
    })?;
    img.dark_src = dark_src;
    img.light_src = light_src;
    Some(img)
}

pub(super) fn first_srcset_url(srcset: &str) -> Option<&str> {
    let first = srcset.split(',').next()?.trim();
    let url = first.split_whitespace().next()?.trim();
    (!url.is_empty()).then_some(url)
}

/// 折叠 HTML 源码中的 ASCII 空白（空格/制表/换行）为单个空格，同时完整保留 `&nbsp;` (`\u{00A0}`)。
fn collapse_ascii_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

/// 按 `<br>` 分行裁剪每行首尾冗余 ASCII 空格并合并相邻同样式文本，贴近浏览器行内空白排版规则。
fn normalize_inlines(raw: Vec<HtmlInline>) -> Vec<HtmlInline> {
    let mut lines: Vec<Vec<HtmlInline>> = vec![Vec::new()];
    for item in raw {
        match item {
            HtmlInline::Break => lines.push(Vec::new()),
            other => lines.last_mut().unwrap().push(other),
        }
    }

    let mut result = Vec::new();
    for (line_idx, mut line) in lines.into_iter().enumerate() {
        // 去掉行首 ASCII 空格
        while let Some(first) = line.first_mut() {
            if let HtmlInline::Text { text, .. } = first {
                let trimmed = text.trim_start_matches(' ');
                if trimmed.is_empty() {
                    line.remove(0);
                    continue;
                }
                if trimmed.len() != text.len() {
                    *text = trimmed.to_string();
                }
            }
            break;
        }
        // 去掉行尾 ASCII 空格
        while let Some(last) = line.last_mut() {
            if let HtmlInline::Text { text, .. } = last {
                let trimmed = text.trim_end_matches(' ');
                if trimmed.is_empty() {
                    line.pop();
                    continue;
                }
                if trimmed.len() != text.len() {
                    *text = trimmed.to_string();
                }
            }
            break;
        }

        // 消除相邻文本之间重复的边界空格，并合并相邻完全同样式的文本
        let mut compacted: Vec<HtmlInline> = Vec::with_capacity(line.len());
        for item in line {
            match item {
                HtmlInline::Text { mut text, style } => {
                    if text.is_empty() {
                        continue;
                    }
                    if let Some(HtmlInline::Text {
                        text: prev_text,
                        style: prev_style,
                    }) = compacted.last_mut()
                    {
                        if prev_text.ends_with(' ') && text.starts_with(' ') {
                            text = text.trim_start_matches(' ').to_string();
                            if text.is_empty() {
                                continue;
                            }
                        }
                        if *prev_style == style {
                            prev_text.push_str(&text);
                            continue;
                        }
                    }
                    compacted.push(HtmlInline::Text { text, style });
                }
                other => compacted.push(other),
            }
        }

        if line_idx > 0 {
            result.push(HtmlInline::Break);
        }
        result.extend(compacted);
    }

    // 移除首尾悬空的 Break
    while matches!(result.first(), Some(HtmlInline::Break)) {
        result.remove(0);
    }
    while matches!(result.last(), Some(HtmlInline::Break)) {
        result.pop();
    }
    result
}
