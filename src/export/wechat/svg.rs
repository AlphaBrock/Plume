//! 图表与公式的 SVG 改写成公众号留得住的样子。
//!
//! 公众号编辑器会删掉 SVG 里的 `<defs>`、`<style>`、`<use>`、`id`、`class` 和 `url(#…)`（doocs/md 的
//! `wechat-svg.ts` 记录了这些限制）：箭头靠 `<marker>`，公式字形靠 `<use>`，原样粘贴会丢。
//! 这里先用 `usvg` 解析，marker、use、CSS 都已展开成普通路径，再只写出 `<path>`、`<text>`、`<g opacity>`，
//! 颜色、线宽全写成属性。渐变、裁剪、蒙版、滤镜没有 `<defs>` 表达不了，返回 `None` 由调用方改用图片。

use std::fmt::Write as _;

use resvg::usvg::{self, Node, Paint, Transform, tiny_skia_path::PathSegment};

use crate::media::image_cache::parse_svg;
use crate::media::mermaid_engine::{LabelAnchor, svg_text_labels};

/// 写好的 SVG 超过这个大小就改用图片：公众号对正文总长度有限制
const MAX_SVG_BYTES: usize = 200 * 1024;
/// 填色图形小于这个边长算箭头一类的线条零件，跟着文字颜色走
const ARROW_SIDE: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    /// 公式：深色的全部跟随文字颜色，读者开深色模式时也看得见
    All,
    /// 图表：只有线条和箭头跟随，框里的字留原色，因为框的底色不变
    Lines,
}

pub struct Baked {
    /// 从 `viewBox` 之后的内容：各种路径和文字，不含根标签
    pub body: String,
    pub width: f32,
    pub height: f32,
}

pub fn bake(svg: &str, ink: Ink) -> Option<Baked> {
    let tree = parse_svg(svg.as_bytes()).ok()?;
    let size = tree.size();
    let mut out = Writer { out: String::new(), ink, digits: if size.width() < 200.0 { 3 } else { 2 } };
    out.group(tree.root(), Transform::identity())?;
    (out.out.len() <= MAX_SVG_BYTES && !out.out.is_empty())
        .then(|| Baked { body: out.out, width: size.width(), height: size.height() })
}

struct Writer {
    out: String,
    ink: Ink,
    digits: usize,
}

impl Writer {
    fn num(&mut self, v: f32) {
        let text = format!("{v:.*}", self.digits);
        let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
        self.out.push_str(if text == "-0" { "0" } else { text });
    }

    fn attr(&mut self, name: &str, v: f32) {
        let _ = write!(self.out, " {name}=\"");
        self.num(v);
        self.out.push('"');
    }

    /// 坐标变换自己从外往里乘：usvg 0.45 的 `abs_transform()` 对 `<use>` 算得不对
    fn group(&mut self, group: &usvg::Group, ts: Transform) -> Option<()> {
        let ts = ts.pre_concat(group.transform());
        if group.clip_path().is_some_and(|clip| !clips_nothing(clip, group))
            || group.mask().is_some()
            || !group.filters().is_empty()
            || group.blend_mode() != usvg::BlendMode::Normal
        {
            return None;
        }
        let opacity = group.opacity().get();
        if opacity < 1.0 {
            self.out.push_str("<g");
            self.attr("opacity", opacity);
            self.out.push('>');
        }
        for node in group.children() {
            match node {
                Node::Group(g) => self.group(g, ts)?,
                Node::Path(p) => self.path(p, ts)?,
                Node::Text(t) => self.text(t, ts)?,
                Node::Image(_) => return None,
            }
        }
        if opacity < 1.0 {
            self.out.push_str("</g>");
        }
        Some(())
    }

    fn path(&mut self, path: &usvg::Path, ts: Transform) -> Option<()> {
        let fill = path.fill().filter(|f| f.opacity().get() > 0.0);
        let stroke = path.stroke().filter(|s| s.opacity().get() > 0.0);
        if !path.is_visible() || (fill.is_none() && stroke.is_none()) {
            return Some(());
        }
        // 坐标直接换算到画布上；歪斜或不等比缩放会改变线条粗细，带描边时保留 transform
        let scale = (ts.sx * ts.sx + ts.ky * ts.ky).sqrt();
        let even = (scale - (ts.kx * ts.kx + ts.sy * ts.sy).sqrt()).abs() < 1e-3
            && (ts.sx * ts.kx + ts.ky * ts.sy).abs() < 1e-3;
        let bake = stroke.is_none() || even;
        let moved;
        let data = if bake {
            moved = path.data().clone().transform(ts)?;
            &moved
        } else {
            path.data()
        };

        self.out.push_str("<path d=\"");
        for segment in data.segments() {
            let (name, points): (char, &[usvg::tiny_skia_path::Point]) = match &segment {
                PathSegment::MoveTo(p) => ('M', &[*p]),
                PathSegment::LineTo(p) => ('L', &[*p]),
                PathSegment::QuadTo(a, p) => ('Q', &[*a, *p]),
                PathSegment::CubicTo(a, b, p) => ('C', &[*a, *b, *p]),
                PathSegment::Close => ('Z', &[]),
            };
            self.out.push(name);
            for (i, p) in points.iter().enumerate() {
                if i > 0 {
                    self.out.push(' ');
                }
                self.num(p.x);
                self.out.push(' ');
                self.num(p.y);
            }
        }
        self.out.push('"');

        let small = path.bounding_box().transform(ts).is_some_and(|b| b.width() <= ARROW_SIDE && b.height() <= ARROW_SIDE);
        match fill {
            Some(fill) => {
                self.paint("fill", fill.paint(), fill.opacity().get(), self.ink == Ink::All || small)?;
                if fill.rule() == usvg::FillRule::EvenOdd {
                    self.out.push_str(" fill-rule=\"evenodd\"");
                }
            }
            None => self.out.push_str(" fill=\"none\""),
        }
        if let Some(stroke) = stroke {
            self.paint("stroke", stroke.paint(), stroke.opacity().get(), true)?;
            let k = if bake { scale } else { 1.0 };
            self.attr("stroke-width", stroke.width().get() * k);
            match stroke.linecap() {
                usvg::LineCap::Butt => {}
                usvg::LineCap::Round => self.out.push_str(" stroke-linecap=\"round\""),
                usvg::LineCap::Square => self.out.push_str(" stroke-linecap=\"square\""),
            }
            if stroke.linejoin() == usvg::LineJoin::Round {
                self.out.push_str(" stroke-linejoin=\"round\"");
            }
            if let Some(dashes) = stroke.dasharray() {
                self.out.push_str(" stroke-dasharray=\"");
                for (i, dash) in dashes.iter().enumerate() {
                    if i > 0 {
                        self.out.push(' ');
                    }
                    self.num(dash * k);
                }
                self.out.push('"');
            }
        }
        if !bake {
            let _ = write!(self.out, " transform=\"matrix({} {} {} {} {} {})\"", ts.sx, ts.ky, ts.kx, ts.sy, ts.tx, ts.ty);
        }
        self.out.push_str("/>");
        Some(())
    }

    fn paint(&mut self, attr: &str, paint: &Paint, opacity: f32, follows_text: bool) -> Option<()> {
        let Paint::Color(c) = paint else {
            return None;
        };
        if follows_text && is_dark_ink(*c) {
            let _ = write!(self.out, " {attr}=\"currentColor\"");
        } else {
            let _ = write!(self.out, " {attr}=\"#{:02x}{:02x}{:02x}\"", c.red, c.green, c.blue);
        }
        if opacity < 1.0 {
            self.attr(&format!("{attr}-opacity"), opacity);
        }
        Some(())
    }

    /// 普通横排文字写成 `<text>`，基线已经算好，不用公众号不认的 `dominant-baseline`；
    /// 旋转、混排一类的写成字形轮廓。
    fn text(&mut self, text: &usvg::Text, ts: Transform) -> Option<()> {
        let Some(labels) = svg_text_labels(text) else {
            return self.group(text.flattened(), ts);
        };
        for label in labels {
            self.out.push_str("<text");
            self.attr("x", label.x);
            self.attr("y", label.baseline);
            self.attr("font-size", label.size);
            let [r, g, b, a] = label.rgba.to_be_bytes();
            let _ = write!(self.out, " fill=\"#{r:02x}{g:02x}{b:02x}\"");
            if a < 255 {
                self.attr("fill-opacity", f32::from(a) / 255.0);
            }
            match label.anchor {
                LabelAnchor::Start => {}
                LabelAnchor::Middle => self.out.push_str(" text-anchor=\"middle\""),
                LabelAnchor::End => self.out.push_str(" text-anchor=\"end\""),
            }
            if label.weight != 400 {
                let _ = write!(self.out, " font-weight=\"{}\"", label.weight);
            }
            if label.italic {
                self.out.push_str(" font-style=\"italic\"");
            }
            if label.family.eq_ignore_ascii_case("consolas") || label.family.to_ascii_lowercase().contains("mono") {
                self.out.push_str(" font-family=\"monospace\"");
            }
            // 正文的字间距会继承进来，把标签撑出框
            self.out.push_str(" letter-spacing=\"0\">");
            super::escape_into(&mut self.out, &label.text);
            self.out.push_str("</text>");
        }
        Some(())
    }
}

/// `<marker>` 自带一个和自己一样大的裁剪框，箭头没有伸出去就等于没裁
fn clips_nothing(clip: &usvg::ClipPath, group: &usvg::Group) -> bool {
    let [Node::Path(frame)] = clip.root().children() else {
        return false;
    };
    let is_rect = frame.data().segments().filter(|s| matches!(s, PathSegment::LineTo(_))).count() == 3
        && !frame.data().segments().any(|s| matches!(s, PathSegment::QuadTo(..) | PathSegment::CubicTo(..)));
    let Some(frame) = frame.bounding_box().transform(clip.transform()) else {
        return false;
    };
    let (inner, slack) = (group.bounding_box(), 0.1 * frame.width().max(frame.height()));
    is_rect
        && clip.clip_path().is_none()
        && inner.left() >= frame.left() - slack
        && inner.top() >= frame.top() - slack
        && inner.right() <= frame.right() + slack
        && inner.bottom() <= frame.bottom() + slack
}

/// 接近灰阶的深色，在深色页面上会看不见；彩色的边框不算
fn is_dark_ink(c: usvg::Color) -> bool {
    let (max, min) = (c.red.max(c.green).max(c.blue), c.red.min(c.green).min(c.blue));
    let linear = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    max - min <= 24 && 0.2126 * linear(c.red) + 0.7152 * linear(c.green) + 0.0722 * linear(c.blue) < 0.35
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_use_and_styles_become_plain_paths() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="100"><defs><marker id="a" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto"><path d="M0 0L10 5L0 10z" fill="#333"/></marker><path id="g" d="M0 0H5V5z"/></defs><style>.edge{stroke:#333;fill:none}</style><path class="edge" id="e" d="M10 50H200" marker-end="url(#a)"/><use href="#g" x="300" y="20" fill="#cc0000"/><rect x="220" y="10" width="60" height="40" fill="#ececff" stroke="#9370db"/></svg>"##;
        let baked = bake(svg, Ink::Lines).unwrap();
        for banned in ["defs", "marker", "<use", "<style", "class=", "id=", "url(", "href"] {
            assert!(!baked.body.contains(banned), "{banned} left in {}", baked.body);
        }
        assert_eq!(baked.body.matches("currentColor").count(), 2, "edge and arrow head follow the text: {}", baked.body);
        assert!(baked.body.contains("#cc0000"));
        assert!(baked.body.contains("fill=\"#ececff\" stroke=\"#9370db\""));
        assert_eq!((baked.width, baked.height), (400.0, 100.0));
    }

    #[test]
    fn effects_that_need_defs_are_refused() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="40" height="40" fill="url(#g)"/></svg>"##;
        assert!(bake(svg, Ink::Lines).is_none());
    }

    #[test]
    fn labels_stay_text_with_a_plain_baseline() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="100" font-family="Microsoft YaHei UI"><text x="50" y="50" font-size="14" text-anchor="middle" dominant-baseline="central" fill="#333">用户 &lt;a&gt;</text></svg>"##;
        let baked = bake(svg, Ink::Lines).unwrap();
        assert!(baked.body.contains("用户 &lt;a&gt;</text>"), "{}", baked.body);
        assert!(baked.body.contains("fill=\"#333333\" text-anchor=\"middle\""));
        assert!(!baked.body.contains("dominant-baseline"));
    }
}
