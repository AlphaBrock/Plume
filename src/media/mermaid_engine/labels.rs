//! Mermaid 图里的文字改由 GPUI 原生绘制：图形照旧用 `resvg` 画成位图，`<text>` 从 SVG 里抠掉，
//! 换成「位置 + 字号 + 颜色 + 字符串」交给编辑区用 DirectWrite 画，和正文一样有 hinting 与对比度增强。
//! resvg 画的字没有 hinting，12px 左右的中文笔画落在像素之间，发灰发虚；原生文字只多几十个字形，
//! 共用正文的字形图集，几乎不占内存。
//!
//! 排版位置取自 `usvg` 的文字排版结果（锚点、基线已算好），只对「横排、无旋转、单一样式」的文字这样做；
//! 一张图里只要有一处文字不满足（如 xychart 旋转的坐标轴标签），整张图都退回位图文字，免得一半清楚一半糊。

use std::ops::Range;

use gpui_kit::SharedString;
use resvg::usvg::{self, roxmltree, Node, Paint, TextAnchor, TextFlow, WritingMode};

use crate::media::image_cache::system_fontdb;
use crate::platform;

/// 文字相对锚点的对齐方式（SVG `text-anchor`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LabelAnchor {
    Start,
    Middle,
    End,
}

/// 一行要原生绘制的文字；坐标、字号都是 SVG 原始尺寸下的值，显示时再乘缩放比例。
#[derive(Clone, Debug)]
pub struct DiagramLabel {
    pub text: SharedString,
    /// 锚点横坐标（按 `anchor` 对齐）
    pub x: f32,
    /// 基线纵坐标
    pub baseline: f32,
    pub anchor: LabelAnchor,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub family: SharedString,
    /// 0xRRGGBBAA
    pub rgba: u32,
}

const TAG_PREFIX: &str = "plume-label-";

/// 不会画出来的容器：里面的 `<text>` 保持原样。
fn in_resource(node: roxmltree::Node) -> bool {
    node.ancestors().any(|a| {
        matches!(
            a.tag_name().name(),
            "defs" | "marker" | "pattern" | "clipPath" | "mask" | "symbol" | "foreignObject"
        )
    })
}

/// 拆出文字：返回去掉 `<text>` 的 SVG 与原生绘制用的文字行。任何一处文字不能原生画就返回 `None`（整张图用位图文字）。
pub(super) fn split_labels(svg: &str) -> Option<(String, Vec<DiagramLabel>)> {
    let split = split_text(svg)?;
    let mut labels = Vec::new();
    collect(split.tree.root(), &mut labels)?;
    Some((split.stripped, labels))
}

/// [`split_labels`] 的前半步：只打编号、解析，不取文字
pub(super) struct SplitText {
    /// 带着文字的整张图，每个 `<text>` 都有编号
    pub(super) tree: usvg::Tree,
    /// 去掉文字的 SVG
    pub(super) stripped: String,
}

pub(super) fn split_text(svg: &str) -> Option<SplitText> {
    let doc = roxmltree::Document::parse(svg).ok()?;
    let texts: Vec<Range<usize>> = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "text" && !in_resource(*n))
        .map(|n| n.range())
        .collect();
    if texts.is_empty() {
        return None;
    }
    // 先给每个 `<text>` 打上编号 id，usvg 解析后才能认出是哪一个
    let mut tagged = String::with_capacity(svg.len() + texts.len() * 24);
    let mut last = 0;
    for (i, range) in texts.iter().enumerate() {
        let open_end = range.start + "<text".len();
        tagged.push_str(&svg[last..open_end]);
        tagged.push_str(&format!(" id=\"{TAG_PREFIX}{i}\""));
        last = open_end;
    }
    tagged.push_str(&svg[last..]);
    // 原来带 id 的会变成两个 id 属性，XML 不合法；这类图不多，直接退回位图文字
    if doc.descendants().any(|n| n.tag_name().name() == "text" && n.attribute("id").is_some()) {
        return None;
    }

    let tree = usvg::Tree::from_str(&tagged, &text_options()).ok()?;

    let mut stripped = String::with_capacity(svg.len());
    let mut last = 0;
    for range in &texts {
        stripped.push_str(&svg[last..range.start]);
        last = range.end;
    }
    stripped.push_str(&svg[last..]);
    Some(SplitText { tree, stripped })
}

pub(super) fn text_options() -> usvg::Options<'static> {
    usvg::Options {
        fontdb: system_fontdb().clone(),
        font_family: platform::UI_FONT.to_string(),
        ..Default::default()
    }
}

/// 一组里的文字行；有不能原生画的返回 `None`
pub(super) fn collect(group: &usvg::Group, out: &mut Vec<DiagramLabel>) -> Option<()> {
    for node in group.children() {
        match node {
            Node::Group(g) => {
                let plain = g.opacity().get() >= 1.0 && g.clip_path().is_none() && g.mask().is_none() && g.filters().is_empty();
                // 半透明、裁剪、滤镜下的文字原生画不出同样效果
                if !plain && has_text(g) {
                    return None;
                }
                collect(g, out)?;
            }
            Node::Text(t) => {
                if t.id().starts_with(TAG_PREFIX) {
                    text_labels(t, out)?;
                } else {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(())
}

/// 单独一处文字；不能原生画的跳过（调用前已经整张检查过）
pub(super) fn push_text(text: &usvg::Text, out: &mut Vec<DiagramLabel>) {
    let _ = text_labels(text, out);
}

fn has_text(group: &usvg::Group) -> bool {
    group.children().iter().any(|n| match n {
        Node::Text(_) => true,
        Node::Group(g) => has_text(g),
        _ => false,
    })
}

fn text_labels(text: &usvg::Text, out: &mut Vec<DiagramLabel>) -> Option<()> {
    let ts = text.abs_transform();
    // 只接受平移 + 等比缩放
    if ts.kx != 0.0 || ts.ky != 0.0 || ts.sx <= 0.0 || (ts.sx - ts.sy).abs() > 1e-4 {
        return None;
    }
    if text.writing_mode() != WritingMode::LeftToRight
        || text.rotate().iter().any(|r| *r != 0.0)
        || text.dx().iter().any(|d| *d != 0.0)
    {
        return None;
    }
    // 排好的字形按基线分行：每个文字块（chunk，即一行 tspan）对应一行
    let mut baselines: Vec<f32> = Vec::new();
    for span in text.layouted() {
        for g in &span.positioned_glyphs {
            let y = g.transform().ty;
            if baselines.last().is_none_or(|b| (b - y).abs() > 0.01) {
                baselines.push(y);
            }
        }
    }
    let chunks: Vec<_> = text.chunks().iter().filter(|c| !c.text().trim().is_empty()).collect();
    if chunks.len() != baselines.len() {
        return None;
    }
    for (chunk, baseline) in chunks.into_iter().zip(baselines) {
        if !matches!(chunk.text_flow(), TextFlow::Linear) {
            return None;
        }
        let first = chunk.spans().first()?;
        let same_style = chunk.spans().iter().all(|s| {
            s.font_size() == first.font_size()
                && s.font().weight() == first.font().weight()
                && s.font().style() == first.font().style()
                && fill_rgba(s) == fill_rgba(first)
        });
        let decorated = chunk.spans().iter().any(|s| {
            s.stroke().is_some()
                || !s.is_visible()
                || s.decoration().underline().is_some()
                || s.decoration().overline().is_some()
                || s.decoration().line_through().is_some()
                || !s.baseline_shift().is_empty()
                || s.letter_spacing() != 0.0
                || s.word_spacing() != 0.0
                || s.text_length().is_some()
                || s.small_caps()
        });
        if !same_style || decorated {
            return None;
        }
        let rgba = fill_rgba(first)?;
        let anchor = match chunk.anchor() {
            TextAnchor::Start => LabelAnchor::Start,
            TextAnchor::Middle => LabelAnchor::Middle,
            TextAnchor::End => LabelAnchor::End,
        };
        let x = chunk.x()?;
        let family = first
            .font()
            .families()
            .iter()
            .find_map(|f| match f {
                usvg::FontFamily::Named(name) => Some(SharedString::from(name.clone())),
                usvg::FontFamily::Monospace => Some(SharedString::new_static("Consolas")),
                _ => None,
            })
            .unwrap_or_else(|| SharedString::new_static(platform::UI_FONT));
        out.push(DiagramLabel {
            text: SharedString::from(chunk.text().trim().to_string()),
            x: ts.sx * x + ts.tx,
            baseline: ts.sy * baseline + ts.ty,
            anchor,
            size: first.font_size().get() * ts.sx,
            weight: first.font().weight(),
            italic: !matches!(first.font().style(), usvg::FontStyle::Normal),
            family,
            rgba,
        });
    }
    Some(())
}

fn fill_rgba(span: &usvg::TextSpan) -> Option<u32> {
    let fill = span.fill()?;
    let Paint::Color(c) = fill.paint() else {
        return None;
    };
    let alpha = (fill.opacity().get() * 255.0).round() as u32;
    Some((u32::from(c.red) << 24) | (u32::from(c.green) << 16) | (u32::from(c.blue) << 8) | alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_come_out_of_the_svg_with_anchor_and_baseline() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" font-family="Microsoft YaHei UI" font-size="14"><defs><marker id="m"><text>x</text></marker></defs><rect x="10" y="10" width="100" height="40" fill="#eee"/><text x="60" y="35" text-anchor="middle" fill="#333">用户</text><g transform="translate(5 50)"><text x="10" y="20" font-size="12" font-weight="bold" fill="#ff0000">A<tspan x="10" dy="16">B</tspan></text></g></svg>"##;
        let (stripped, labels) = split_labels(svg).expect("plain labels split");
        assert!(stripped.contains("<rect") && stripped.contains("<marker"));
        assert_eq!(stripped.matches("<text").count(), 1, "only the marker text stays");
        assert_eq!(labels.len(), 3);
        assert_eq!((labels[0].text.as_ref(), labels[0].anchor, labels[0].x, labels[0].baseline), ("用户", LabelAnchor::Middle, 60.0, 35.0));
        assert_eq!(labels[0].rgba, 0x333333ff);
        assert_eq!((labels[1].text.as_ref(), labels[1].x, labels[1].baseline, labels[1].size), ("A", 15.0, 70.0, 12.0));
        assert_eq!((labels[1].weight, labels[1].rgba), (700, 0xff0000ff));
        assert_eq!((labels[2].text.as_ref(), labels[2].baseline), ("B", 86.0));
    }

    #[test]
    fn rotated_or_styled_text_keeps_the_whole_diagram_raster() {
        let rotated = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><text x="10" y="20">ok</text><text x="50" y="50" transform="rotate(-90 50 50)">axis</text></svg>"#;
        assert!(split_labels(rotated).is_none());
        let mixed = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><text x="10" y="20">a<tspan font-weight="bold">b</tspan></text></svg>"#;
        assert!(split_labels(mixed).is_none());
        let faded = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><g opacity="0.5"><text x="10" y="20">a</text></g></svg>"#;
        assert!(split_labels(faded).is_none());
    }
}
