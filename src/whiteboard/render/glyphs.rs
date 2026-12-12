//! 属性面板上选项的小图标：填充、粗细、线型、线条风格、边角、箭头。
//! 每个图标画在 20×20 的格子里，按屏幕缩放比例直接画成位图，放大了也不糊。

use std::sync::Arc;

use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};
use tiny_skia::{FillRule, LineCap, LineJoin, Mask, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, StrokeDash, Transform};

use crate::whiteboard::core::model::{ArrowKind, Color, FillStyle, Head, StrokeStyle, vec2};
use crate::whiteboard::render::rough::{Mark, head_marks};

/// 图标格子的边长（逻辑像素）
pub const SIZE: f32 = 20.;
const LINE: f32 = 1.5;
/// 图标里次要的部分（边角图标里虚线的那几条边）有多淡
const FAINT: f32 = 0.4;
const CHECKER_CELL: f32 = 5.;
const CHECKER_COLOR: Color = Color(0xd5, 0xd9, 0xe0);
/// 端点图标按 48×48 的画布大小算，再缩进 20×20 的格子
const HEAD_BOX: f32 = 48.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Glyph {
    Fill(FillStyle),
    /// 第几档粗细，0 最细
    Width(u8),
    Line(StrokeStyle),
    /// 0 工整，1 手绘，2 潦草
    Rough(u8),
    /// 圆角还是直角
    Edge(bool),
    /// 连线一头的样子；后面是不是起点（起点朝左画）
    Head(Option<Head>, bool),
    /// 连线的走法：直线、曲线、折线
    Arrow(ArrowKind),
    /// 透明：灰白相间的格子
    Checker,
}

fn paint(color: Color, alpha: f32) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.0, color.1, color.2, (alpha.clamp(0., 1.) * 255.).round() as u8);
    paint.anti_alias = true;
    paint
}

fn stroke(width: f32, cap: LineCap) -> Stroke {
    Stroke {
        width,
        line_cap: cap,
        line_join: LineJoin::Round,
        ..Default::default()
    }
}

fn line(from: (f32, f32), to: (f32, f32)) -> Option<Path> {
    let mut builder = PathBuilder::new();
    builder.move_to(from.0, from.1);
    builder.line_to(to.0, to.1);
    builder.finish()
}

fn rounded_square(inset: f32, radius: f32) -> Option<Path> {
    let (low, high) = (inset, SIZE - inset);
    let mut builder = PathBuilder::new();
    builder.move_to(low + radius, low);
    builder.line_to(high - radius, low);
    builder.quad_to(high, low, high, low + radius);
    builder.line_to(high, high - radius);
    builder.quad_to(high, high, high - radius, high);
    builder.line_to(low + radius, high);
    builder.quad_to(low, high, low, high - radius);
    builder.line_to(low, low + radius);
    builder.quad_to(low, low, low + radius, low);
    builder.close();
    builder.finish()
}

/// 铺满整个格子的斜线，画的时候用形状裁掉外面的部分。
fn hatch(both: bool) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let mut offset = -SIZE;
    while offset < SIZE {
        builder.move_to(offset, SIZE);
        builder.line_to(offset + SIZE, 0.);
        if both {
            builder.move_to(offset, 0.);
            builder.line_to(offset + SIZE, SIZE);
        }
        offset += 4.;
    }
    builder.finish()
}

/// 线条风格：同一条波浪线，越潦草起伏越大，最潦草的再叠一笔。
fn squiggle(roughness: u8) -> Option<Path> {
    let mut builder = PathBuilder::new();
    match roughness {
        0 => {
            builder.move_to(3., 13.);
            builder.cubic_to(7., 5., 13., 5., 17., 9.);
        }
        1 => {
            builder.move_to(3., 12.);
            builder.cubic_to(4.5, 6., 7., 5.5, 8.5, 9.5);
            builder.cubic_to(10., 13.5, 12., 14., 13., 10.);
            builder.cubic_to(14., 6.5, 15.5, 6.5, 17., 9.);
        }
        _ => {
            builder.move_to(3., 13.);
            builder.cubic_to(3.5, 5.5, 6.5, 4.5, 8., 9.);
            builder.cubic_to(9.5, 14.5, 11.5, 15., 12.5, 10.);
            builder.cubic_to(13.5, 5., 16., 5.5, 17., 10.);
            builder.move_to(3.5, 10.5);
            builder.cubic_to(5., 4., 7.5, 6.5, 9., 11.);
            builder.cubic_to(10., 14., 12.5, 12.5, 13.5, 8.);
            builder.cubic_to(14.5, 4.5, 16.5, 7., 17., 12.5);
        }
    }
    builder.finish()
}

/// 画成位图（RGBA）。ink 是图标的颜色，跟着界面的浅色深色走。
pub fn render(glyph: Glyph, scale: f32, ink: Color) -> Option<Pixmap> {
    let pixels = (SIZE * scale).round().max(1.) as u32;
    let mut pixmap = Pixmap::new(pixels, pixels)?;
    let transform = Transform::from_scale(scale, scale);
    let solid = paint(ink, 1.);
    let round = stroke(LINE, LineCap::Round);
    match glyph {
        Glyph::Fill(fill) => {
            let shape = rounded_square(3., 3.)?;
            match fill {
                FillStyle::Solid => pixmap.fill_path(&shape, &solid, FillRule::Winding, transform, None),
                FillStyle::Hachure | FillStyle::CrossHatch => {
                    let mut mask = Mask::new(pixels, pixels)?;
                    mask.fill_path(&shape, FillRule::Winding, true, transform);
                    let lines = hatch(fill == FillStyle::CrossHatch)?;
                    pixmap.stroke_path(&lines, &solid, &stroke(1., LineCap::Butt), transform, Some(&mask));
                }
            }
            pixmap.stroke_path(&shape, &solid, &round, transform, None);
        }
        Glyph::Width(level) => {
            let width = [1.25, 2.5, 4.][level.min(2) as usize];
            pixmap.stroke_path(&line((4., 10.), (16., 10.))?, &solid, &stroke(width, LineCap::Round), transform, None);
        }
        Glyph::Line(style) => {
            let path = line((3.5, 10.), (16.5, 10.))?;
            let mut pen = stroke(2., LineCap::Round);
            match style {
                StrokeStyle::Solid => {}
                StrokeStyle::Dashed => {
                    pen.line_cap = LineCap::Butt;
                    pen.dash = StrokeDash::new(vec![3.4, 1.4], 0.);
                }
                // 长度接近零的线段配圆头就是一个个圆点
                StrokeStyle::Dotted => pen.dash = StrokeDash::new(vec![0.01, 4.32], 0.),
            }
            pixmap.stroke_path(&path, &solid, &pen, transform, None);
        }
        Glyph::Rough(roughness) => {
            pixmap.stroke_path(&squiggle(roughness)?, &solid, &round, transform, None);
        }
        Glyph::Edge(rounded) => {
            // 左下三条边是虚线，右上角是要看的地方
            let mut rest = PathBuilder::new();
            rest.move_to(16., 11.);
            rest.line_to(16., 16.);
            rest.line_to(4., 16.);
            rest.line_to(4., 4.);
            rest.line_to(9., 4.);
            let mut dashed = stroke(LINE, LineCap::Butt);
            dashed.dash = StrokeDash::new(vec![2., 2.], 0.);
            pixmap.stroke_path(&rest.finish()?, &paint(ink, FAINT), &dashed, transform, None);
            let mut corner = PathBuilder::new();
            corner.move_to(9., 4.);
            if rounded {
                corner.line_to(11., 4.);
                corner.cubic_to(13.8, 4., 16., 6.2, 16., 9.);
            } else {
                corner.line_to(16., 4.);
            }
            corner.line_to(16., 11.);
            pixmap.stroke_path(&corner.finish()?, &solid, &stroke(2., LineCap::Round), transform, None);
        }
        Glyph::Head(head, start) => {
            // 按画布上的大小算标记，再整体缩进格子：线从 4 到 44，端点在 44（起点时左右翻过来）
            let shrink = SIZE / HEAD_BOX;
            let flip = if start { Transform::from_row(-1., 0., 0., 1., HEAD_BOX, 0.) } else { Transform::identity() };
            let transform = flip.post_scale(shrink, shrink).post_concat(transform);
            let width = LINE / shrink;
            let mut shaft = PathBuilder::new();
            shaft.move_to(4., HEAD_BOX / 2.);
            shaft.line_to(44., HEAD_BOX / 2.);
            pixmap.stroke_path(&shaft.finish()?, &solid, &stroke(width, LineCap::Round), transform, None);
            let marks = head.map_or(Vec::new(), |head| head_marks(head, vec2(44., HEAD_BOX / 2.), vec2(1., 0.), 40.));
            let clear = Paint {
                blend_mode: tiny_skia::BlendMode::Clear,
                ..Default::default()
            };
            let outline = stroke(width, LineCap::Round);
            for mark in marks {
                let (path, filled) = match mark {
                    Mark::Lines(pairs) => {
                        let mut builder = PathBuilder::new();
                        for (from, to) in pairs {
                            builder.move_to(from.x, from.y);
                            builder.line_to(to.x, to.y);
                        }
                        (builder.finish()?, None)
                    }
                    Mark::Polygon(points, filled) => {
                        let mut builder = PathBuilder::new();
                        builder.move_to(points[0].x, points[0].y);
                        for point in &points[1..] {
                            builder.line_to(point.x, point.y);
                        }
                        builder.close();
                        (builder.finish()?, Some(filled))
                    }
                    Mark::Circle(center, radius, filled) => (PathBuilder::from_circle(center.x, center.y, radius)?, Some(filled)),
                };
                // 空心的把里面的线擦掉，露出按钮的底色
                match filled {
                    Some(true) => pixmap.fill_path(&path, &solid, FillRule::Winding, transform, None),
                    Some(false) => pixmap.fill_path(&path, &clear, FillRule::Winding, transform, None),
                    None => {}
                }
                pixmap.stroke_path(&path, &solid, &outline, transform, None);
            }
        }
        Glyph::Arrow(kind) => {
            let mut builder = PathBuilder::new();
            match kind {
                ArrowKind::Straight => {
                    builder.move_to(4.5, 15.5);
                    builder.line_to(15.5, 4.5);
                    builder.move_to(9.5, 4.5);
                    builder.line_to(15.5, 4.5);
                    builder.line_to(15.5, 10.5);
                }
                ArrowKind::Curve => {
                    builder.move_to(4.5, 16.);
                    builder.cubic_to(4.5, 10., 8.5, 7.5, 15.5, 7.5);
                    builder.move_to(12., 4.);
                    builder.line_to(15.5, 7.5);
                    builder.line_to(12., 11.);
                }
                ArrowKind::Elbow => {
                    builder.move_to(3.5, 15.5);
                    builder.line_to(7., 15.5);
                    builder.quad_to(9., 15.5, 9., 13.5);
                    builder.line_to(9., 9.5);
                    builder.quad_to(9., 7.5, 11., 7.5);
                    builder.line_to(16., 7.5);
                    builder.move_to(12.5, 4.);
                    builder.line_to(16., 7.5);
                    builder.line_to(12.5, 11.);
                }
            }
            pixmap.stroke_path(&builder.finish()?, &solid, &round, transform, None);
        }
        Glyph::Checker => {
            pixmap.fill(tiny_skia::Color::WHITE);
            let cells = (SIZE / CHECKER_CELL) as usize;
            let mut builder = PathBuilder::new();
            for row in 0..cells {
                for column in (row % 2..cells).step_by(2) {
                    let (x, y) = (column as f32 * CHECKER_CELL, row as f32 * CHECKER_CELL);
                    builder.push_rect(Rect::from_xywh(x, y, CHECKER_CELL, CHECKER_CELL)?);
                }
            }
            let mut flat = paint(CHECKER_COLOR, 1.);
            flat.anti_alias = false;
            pixmap.fill_path(&builder.finish()?, &flat, FillRule::Winding, transform, None);
        }
    }
    Some(pixmap)
}

/// 渲染为 GPUI 可直接显示的非预乘 BGRA `RenderImage`（供属性面板图标缓存复用）。
pub fn render_image(glyph: Glyph, scale: f32, ink: Color) -> Option<Arc<RenderImage>> {
    let pixmap = render(glyph, scale, ink)?;
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        bgra.extend_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
    }
    let buf = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buf)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Color = Color(0x1e, 0x1e, 0x1e);

    fn inked(pixmap: &Pixmap) -> usize {
        pixmap.pixels().iter().filter(|pixel| pixel.alpha() > 128).count()
    }

    fn alpha(pixmap: &Pixmap, x: u32, y: u32) -> u8 {
        pixmap.pixel(x, y).unwrap().alpha()
    }

    #[test]
    fn every_glyph_draws_something_at_the_requested_size() {
        let glyphs = [
            Glyph::Fill(FillStyle::Hachure),
            Glyph::Fill(FillStyle::CrossHatch),
            Glyph::Fill(FillStyle::Solid),
            Glyph::Width(0),
            Glyph::Line(StrokeStyle::Dashed),
            Glyph::Line(StrokeStyle::Dotted),
            Glyph::Rough(0),
            Glyph::Rough(2),
            Glyph::Edge(true),
            Glyph::Edge(false),
            Glyph::Head(Some(Head::Arrow), true),
            Glyph::Head(Some(Head::ZeroOrMany), false),
            Glyph::Head(Some(Head::CircleOutline), false),
            Glyph::Head(None, false),
            Glyph::Checker,
        ];
        for glyph in glyphs {
            let pixmap = render(glyph, 2., INK).unwrap();
            assert_eq!((pixmap.width(), pixmap.height()), (40, 40), "{glyph:?}");
            assert!(inked(&pixmap) > 20, "{glyph:?}");
        }
    }

    #[test]
    fn fills_get_denser_from_hachure_to_solid() {
        let amount = |fill| inked(&render(Glyph::Fill(fill), 2., INK).unwrap());
        let (hachure, cross, solid) = (amount(FillStyle::Hachure), amount(FillStyle::CrossHatch), amount(FillStyle::Solid));
        assert!(hachure < cross && cross < solid, "{hachure} {cross} {solid}");
        // 斜线不会画到圆角方块外面
        assert_eq!(alpha(&render(Glyph::Fill(FillStyle::CrossHatch), 2., INK).unwrap(), 1, 1), 0);
    }

    #[test]
    fn strokes_get_thicker_and_dashes_leave_gaps() {
        let amount = |glyph| inked(&render(glyph, 2., INK).unwrap());
        assert!(amount(Glyph::Width(0)) < amount(Glyph::Width(1)) && amount(Glyph::Width(1)) < amount(Glyph::Width(2)));
        assert!(amount(Glyph::Line(StrokeStyle::Dotted)) < amount(Glyph::Line(StrokeStyle::Dashed)));
        assert!(amount(Glyph::Line(StrokeStyle::Dashed)) < amount(Glyph::Line(StrokeStyle::Solid)));
        assert!(amount(Glyph::Rough(0)) < amount(Glyph::Rough(2)));
    }

    #[test]
    fn round_corner_cuts_the_tip_off() {
        // 右上角的尖：直角时有墨，圆角时没有
        let sharp = render(Glyph::Edge(false), 2., INK).unwrap();
        let round = render(Glyph::Edge(true), 2., INK).unwrap();
        assert!(alpha(&sharp, 32, 8) > 128);
        assert_eq!(alpha(&round, 32, 8), 0);
    }
}
