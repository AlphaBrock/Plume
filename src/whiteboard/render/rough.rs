//! 把元素变成要画的路径。手绘效果是自己实现的：线条两端和中间加一点随机偏移，再描两遍。
//! 路径用元素自己的坐标（原点是元素的 x、y），位置、旋转和缩放由 render.rs 的变换负责。

use std::f32::consts::{PI, TAU};

use tiny_skia::{Path, PathBuilder};

use crate::whiteboard::core::model::{
    Color, Element, FillStyle, Head, Kind, STICKY_COLOR, StrokeStyle, Vec2, curve_segment, rounded_corners, vec2,
};
use crate::whiteboard::render::CANVAS_BACKGROUND;

/// 每一级潦草程度的最大偏移（画布单位）
const JITTER: f32 = 1.4;
/// 短线条按长度减小偏移，否则小图形会糊成一团
const FULL_JITTER_LENGTH: f32 = 60.;
const MIN_JITTER_RATIO: f32 = 0.2;
const BOW: f32 = 1.2;
const ELLIPSE_POINTS: usize = 20;
/// 椭圆描完一圈后多走一小段，接头处像手画的那样重叠
const ELLIPSE_OVERLAP: usize = 2;
const HACHURE_ANGLE: f32 = -PI / 4.;
const HACHURE_GAP: f32 = 4.;
/// 一个形状最多画多少条填充线，形状特别大时改为拉开间隔
const HACHURE_MAX_LINES: f32 = 4000.;
const ARROW_HEAD_LENGTH: f32 = 22.;
const ARROW_HEAD_ANGLE: f32 = PI / 9.;
/// 其他端点标记：三角和鸟足的长度、竖线和鸟足的半宽、圆的半径、数量标记里竖线离端点多远、各部分的间隔
const HEAD_SIZE: f32 = 16.;
const HEAD_HALF_WIDTH: f32 = 9.;
const HEAD_RADIUS: f32 = 6.;
const HEAD_BAR_OFFSET: f32 = 10.;
const HEAD_BAR_GAP: f32 = 5.;
const TRIANGLE_ANGLE: f32 = PI * 25. / 180.;
/// 笔迹比同样设置的线条粗
pub const DRAW_WIDTH_RATIO: f32 = 2.;
const DASH: (f32, f32) = (8., 8.);
const DOT: (f32, f32) = (1.5, 6.);
const FRAME_STROKE: f32 = 1.5;
/// 便签的影子：向下的偏移、向外扩的距离、不透明度
const STICKY_SHADOWS: [(f32, f32, f32); 2] = [(5., 1., 0.05), (2., 0., 0.10)];
const STICKY_FOLD: f32 = 18.;
const STICKY_FOLD_SHADE: f32 = 0.88;

/// 固定种子的随机数，同一个元素每次生成的抖动相同。
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    /// -1 到 1
    fn signed(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 23) as f32 - 1.
    }

    fn offset(&mut self, amount: f32) -> Vec2 {
        vec2(self.signed() * amount, self.signed() * amount)
    }
}

pub enum Op {
    Fill {
        path: Path,
        color: Color,
        alpha: f32,
    },
    Stroke {
        path: Path,
        color: Color,
        width: f32,
        dash: Option<(f32, f32)>,
    },
}

struct Pen {
    rng: Rng,
    roughness: f32,
    /// 虚线和点线只描一遍，描两遍间隔会被填满
    passes: usize,
}

impl Pen {
    fn new(element: &Element) -> Self {
        let solid = element.style.stroke_style == StrokeStyle::Solid;
        Self {
            rng: Rng::new(element.seed as u64),
            roughness: element.style.roughness as f32,
            passes: if element.style.roughness > 0 && solid { 2 } else { 1 },
        }
    }

    fn jitter(&self, length: f32) -> f32 {
        self.roughness * JITTER * (length / FULL_JITTER_LENGTH).clamp(MIN_JITTER_RATIO, 1.)
    }

    fn line(&mut self, builder: &mut PathBuilder, from: Vec2, to: Vec2) {
        for _ in 0..self.passes {
            self.stroke(builder, from, to);
        }
    }

    /// 一笔：两端稍微偏一点，中间向一侧鼓出去。
    fn stroke(&mut self, builder: &mut PathBuilder, from: Vec2, to: Vec2) {
        let length = (to - from).length();
        let amount = self.jitter(length);
        if amount <= 0. || length <= 0. {
            builder.move_to(from.x, from.y);
            builder.line_to(to.x, to.y);
            return;
        }
        let normal = vec2(-(to.y - from.y), to.x - from.x) * (1. / length);
        let bow = normal * (self.rng.signed() * amount * BOW);
        let start = from + self.rng.offset(amount);
        let end = to + self.rng.offset(amount);
        let first = from.lerp(to, 1. / 3.) + bow + self.rng.offset(amount / 2.);
        let second = from.lerp(to, 2. / 3.) + bow + self.rng.offset(amount / 2.);
        builder.move_to(start.x, start.y);
        builder.cubic_to(first.x, first.y, second.x, second.y, end.x, end.y);
    }

    fn corner(&mut self, builder: &mut PathBuilder, from: Vec2, control: Vec2, to: Vec2) {
        for _ in 0..self.passes {
            let amount = self.jitter((to - from).length());
            let (start, end) = (from + self.rng.offset(amount), to + self.rng.offset(amount));
            let control = control + self.rng.offset(amount);
            builder.move_to(start.x, start.y);
            builder.quad_to(control.x, control.y, end.x, end.y);
        }
    }

    /// 矩形和菱形：每条边一笔，圆角单独一笔。
    fn polygon(&mut self, builder: &mut PathBuilder, vertices: &[Vec2], radius: f32) {
        let corners = rounded_corners(vertices, radius);
        for (index, corner) in corners.iter().enumerate() {
            let next = &corners[(index + 1) % corners.len()];
            self.line(builder, corner.leave, next.enter);
            if radius > 0. {
                self.corner(builder, next.enter, next.vertex, next.leave);
            }
        }
    }

    fn ellipse(&mut self, builder: &mut PathBuilder, width: f32, height: f32) {
        let radius = vec2(width / 2., height / 2.);
        let amount = self.jitter(width.min(height));
        for _ in 0..self.passes {
            let start = self.rng.signed() * PI;
            let points: Vec<Vec2> = (0..ELLIPSE_POINTS + ELLIPSE_OVERLAP)
                .map(|step| {
                    let angle = start + step as f32 / ELLIPSE_POINTS as f32 * TAU;
                    radius + vec2(radius.x * angle.cos(), radius.y * angle.sin()) + self.rng.offset(amount)
                })
                .collect();
            smooth_curve(builder, &points);
        }
    }
}

/// 穿过每个点的平滑曲线（Catmull-Rom 样条转成贝塞尔）。
fn smooth_curve(builder: &mut PathBuilder, points: &[Vec2]) {
    let Some(first) = points.first() else {
        return;
    };
    builder.move_to(first.x, first.y);
    let at = |index: isize| points[index.clamp(0, points.len() as isize - 1) as usize];
    for index in 0..points.len() as isize - 1 {
        let (before, from, to, after) = (at(index - 1), at(index), at(index + 1), at(index + 2));
        let first = from + (to - before) * (1. / 6.);
        let second = to - (after - from) * (1. / 6.);
        builder.cubic_to(first.x, first.y, second.x, second.y, to.x, to.y);
    }
}

fn closed_path(points: &[Vec2]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let first = points.first()?;
    builder.move_to(first.x, first.y);
    for point in &points[1..] {
        builder.line_to(point.x, point.y);
    }
    builder.close();
    builder.finish()
}

/// 平行线和多边形的交点配对后就是一条条填充线。
fn hachure_segments(polygon: &[Vec2], angle: f32, gap: f32) -> Vec<(Vec2, Vec2)> {
    // 把多边形转到填充线水平的方向，按行求交点，再转回去
    let turned: Vec<Vec2> = polygon.iter().map(|point| point.rotated(-angle)).collect();
    let (Some(top), Some(bottom)) = (
        turned.iter().map(|point| point.y).reduce(f32::min),
        turned.iter().map(|point| point.y).reduce(f32::max),
    ) else {
        return Vec::new();
    };
    let gap = gap.max((bottom - top) / HACHURE_MAX_LINES);
    let mut segments = Vec::new();
    let mut y = top + gap / 2.;
    while y < bottom {
        let mut crossings: Vec<f32> = turned
            .iter()
            .zip(turned.iter().cycle().skip(1))
            .filter(|(a, b)| (a.y > y) != (b.y > y))
            .map(|(a, b)| a.x + (y - a.y) / (b.y - a.y) * (b.x - a.x))
            .collect();
        crossings.sort_by(f32::total_cmp);
        for pair in crossings.as_chunks::<2>().0 {
            segments.push((vec2(pair[0], y).rotated(angle), vec2(pair[1], y).rotated(angle)));
        }
        y += gap;
    }
    segments
}

fn fill_ops(element: &Element, pen: &mut Pen, ops: &mut Vec<Op>) {
    let Some(color) = element.style.background else {
        return;
    };
    let outline = element.outline();
    if element.style.fill == FillStyle::Solid {
        if let Some(path) = closed_path(&outline) {
            ops.push(Op::Fill { path, color, alpha: 1. });
        }
        return;
    }
    let gap = element.style.stroke_width.max(1.) * HACHURE_GAP;
    let mut angles = vec![HACHURE_ANGLE];
    if element.style.fill == FillStyle::CrossHatch {
        angles.push(HACHURE_ANGLE + PI / 2.);
    }
    let mut builder = PathBuilder::new();
    for angle in angles {
        for (from, to) in hachure_segments(&outline, angle, gap) {
            pen.stroke(&mut builder, from, to);
        }
    }
    if let Some(path) = builder.finish() {
        ops.push(Op::Stroke {
            path,
            color,
            width: (element.style.stroke_width / 2.).max(0.5),
            dash: None,
        });
    }
}

/// 连线一头的标记由哪些部分组成。
#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    Lines(Vec<(Vec2, Vec2)>),
    /// 多边形：true 是用线条的颜色填满，false 是填画布的底色（空心）
    Polygon(Vec<Vec2>, bool),
    /// 圆心、半径、是不是实心
    Circle(Vec2, f32, bool),
}

/// 标记往线里伸进去多远（画布单位），线太短时整体缩小
fn head_reach(head: Head) -> f32 {
    match head {
        Head::Arrow | Head::Diamond | Head::DiamondOutline => ARROW_HEAD_LENGTH,
        Head::Bar => 1.,
        Head::Triangle | Head::TriangleOutline | Head::Many | Head::ExactlyOne => HEAD_SIZE,
        Head::Circle | Head::CircleOutline => HEAD_RADIUS * 2.,
        Head::One => HEAD_BAR_OFFSET,
        Head::OneOrMany => HEAD_SIZE + HEAD_BAR_GAP,
        Head::ZeroOrOne => HEAD_BAR_OFFSET + HEAD_BAR_GAP + HEAD_RADIUS * 2.,
        Head::ZeroOrMany => HEAD_SIZE + HEAD_BAR_GAP + HEAD_RADIUS * 2.,
    }
}

/// head 这种标记的样子。tip 是线的端点，toward 是线走到端点时的方向，room 是标记最多能占多长。
pub fn head_marks(head: Head, tip: Vec2, toward: Vec2, room: f32) -> Vec<Mark> {
    let length = toward.length();
    if length <= 0. {
        return Vec::new();
    }
    let back = toward * (-1. / length);
    let side = vec2(-back.y, back.x);
    let k = (room / head_reach(head)).min(1.);
    let at = |distance: f32| tip + back * (distance * k);
    let bar = |distance: f32| {
        let center = at(distance);
        (center + side * (HEAD_HALF_WIDTH * k), center - side * (HEAD_HALF_WIDTH * k))
    };
    let feet = || {
        let base = at(HEAD_SIZE);
        vec![(base, tip + side * (HEAD_HALF_WIDTH * k)), (base, tip - side * (HEAD_HALF_WIDTH * k))]
    };
    let circle = |distance: f32, filled: bool| Mark::Circle(at(distance + HEAD_RADIUS), HEAD_RADIUS * k, filled);
    match head {
        Head::Arrow => {
            let arm = back * (ARROW_HEAD_LENGTH * k);
            vec![Mark::Lines(vec![(tip + arm.rotated(ARROW_HEAD_ANGLE), tip), (tip + arm.rotated(-ARROW_HEAD_ANGLE), tip)])]
        }
        Head::Bar => vec![Mark::Lines(vec![bar(0.)])],
        Head::Triangle | Head::TriangleOutline => {
            let arm = back * (HEAD_SIZE * k);
            vec![Mark::Polygon(vec![tip, tip + arm.rotated(TRIANGLE_ANGLE), tip + arm.rotated(-TRIANGLE_ANGLE)], head == Head::Triangle)]
        }
        Head::Circle | Head::CircleOutline => vec![circle(0., head == Head::Circle)],
        Head::Diamond | Head::DiamondOutline => {
            let middle = at(ARROW_HEAD_LENGTH / 2.);
            let wide = side * (HEAD_HALF_WIDTH * 0.8 * k);
            vec![Mark::Polygon(vec![tip, middle + wide, at(ARROW_HEAD_LENGTH), middle - wide], head == Head::Diamond)]
        }
        Head::One => vec![Mark::Lines(vec![bar(HEAD_BAR_OFFSET)])],
        Head::Many => vec![Mark::Lines(feet())],
        Head::OneOrMany => {
            let mut lines = feet();
            lines.push(bar(HEAD_SIZE + HEAD_BAR_GAP));
            vec![Mark::Lines(lines)]
        }
        Head::ExactlyOne => vec![Mark::Lines(vec![bar(HEAD_BAR_OFFSET), bar(HEAD_SIZE)])],
        Head::ZeroOrOne => vec![Mark::Lines(vec![bar(HEAD_BAR_OFFSET)]), circle(HEAD_BAR_OFFSET + HEAD_BAR_GAP, false)],
        Head::ZeroOrMany => vec![Mark::Lines(feet()), circle(HEAD_SIZE + HEAD_BAR_GAP, false)],
    }
}

/// 把标记变成要画的东西：先铺底色，再描边。标记总是实线，不跟着线变成虚线。
fn mark_ops(marks: Vec<Mark>, pen: &mut Pen, color: Color, width: f32, ops: &mut Vec<Op>) {
    let mut lines = PathBuilder::new();
    let mut outlines = PathBuilder::new();
    for mark in marks {
        match mark {
            Mark::Lines(pairs) => {
                for (from, to) in pairs {
                    pen.line(&mut lines, from, to);
                }
            }
            Mark::Polygon(points, filled) => {
                if let Some(path) = closed_path(&points) {
                    ops.push(Op::Fill { path, color: if filled { color } else { CANVAS_BACKGROUND }, alpha: 1. });
                }
                if let Some(path) = closed_path(&points) {
                    ops.push(Op::Stroke { path, color, width, dash: None });
                }
            }
            Mark::Circle(center, radius, filled) => {
                let mut circle = PathBuilder::new();
                circle.push_circle(center.x, center.y, radius);
                if let Some(path) = circle.finish() {
                    ops.push(Op::Fill { path, color: if filled { color } else { CANVAS_BACKGROUND }, alpha: 1. });
                }
                outlines.push_circle(center.x, center.y, radius);
            }
        }
    }
    for builder in [lines, outlines] {
        if let Some(path) = builder.finish() {
            ops.push(Op::Stroke { path, color, width, dash: None });
        }
    }
}

/// 多点连线拐角的圆角半径
const ELBOW_RADIUS: f32 = 12.;
/// 曲线的控制点按这么长的线来抖
const CURVE_JITTER_LENGTH: f32 = 120.;

/// 线和两头的标记分开给：线是虚线时标记还是实的，不然会断成几截。标记要画在线上面（空心的要盖住线）。
fn linear_path(element: &Element, pen: &mut Pen) -> (Option<Path>, Vec<Op>) {
    let points = &element.points;
    let mut builder = PathBuilder::new();
    // 箭头顺着线的末尾指过去，曲线要看最后那一小段的方向
    let trace = element.trace();
    if element.is_curve() {
        for _ in 0..pen.passes {
            let amount = pen.jitter(CURVE_JITTER_LENGTH);
            let wobbly: Vec<Vec2> = points.iter().map(|point| *point + pen.rng.offset(amount)).collect();
            builder.move_to(wobbly[0].x, wobbly[0].y);
            for index in 0..wobbly.len() - 1 {
                let [_, first, second, to] = curve_segment(&wobbly, index);
                builder.cubic_to(first.x, first.y, second.x, second.y, to.x, to.y);
            }
        }
    } else if (element.style.round || element.is_elbow()) && points.len() > 2 {
        // 折线的拐角画成圆角
        let mut from = points[0];
        for corner in points.windows(3) {
            let toward = |other: Vec2| {
                let edge = other - corner[1];
                let length = edge.length();
                if length <= 0. { corner[1] } else { corner[1] + edge * (ELBOW_RADIUS.min(length / 2.) / length) }
            };
            let (enter, leave) = (toward(corner[0]), toward(corner[2]));
            pen.line(&mut builder, from, enter);
            pen.corner(&mut builder, enter, corner[1], leave);
            from = leave;
        }
        pen.line(&mut builder, from, points[points.len() - 1]);
    } else {
        for pair in points.windows(2) {
            pen.line(&mut builder, pair[0], pair[1]);
        }
    }
    let mut heads = Vec::new();
    if points.len() >= 2 {
        let total: f32 = points.windows(2).map(|pair| (pair[1] - pair[0]).length()).sum();
        let last = trace.len() - 1;
        let mut marks = Vec::new();
        if let Some(head) = element.end_head {
            marks.extend(head_marks(head, trace[last], trace[last] - trace[last - 1], total / 2.));
        }
        if let Some(head) = element.start_head {
            marks.extend(head_marks(head, trace[0], trace[0] - trace[1], total / 2.));
        }
        mark_ops(marks, pen, element.style.stroke, element.style.stroke_width, &mut heads);
    }
    (builder.finish(), heads)
}

/// 笔迹不加抖动，只把采样点连成平滑的线。
fn draw_path(points: &[Vec2]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let first = points.first()?;
    builder.move_to(first.x, first.y);
    if points.len() < 3 {
        // 只点了一下时画一个点：零长度的线配圆头
        let last = points.last()?;
        builder.line_to(last.x + 0.01, last.y);
        return builder.finish();
    }
    for pair in points[1..].windows(2) {
        let middle = pair[0].lerp(pair[1], 0.5);
        builder.quad_to(pair[0].x, pair[0].y, middle.x, middle.y);
    }
    let last = points.last()?;
    builder.line_to(last.x, last.y);
    builder.finish()
}

/// 便签是一张纯色的纸：下面两层影子，右下角折起一点。不加手绘抖动。
fn sticky_ops(element: &Element, ops: &mut Vec<Op>) {
    let outline = element.outline();
    let (w, h) = (element.width, element.height);
    for (drop, grow, alpha) in STICKY_SHADOWS {
        let scale = vec2((w + grow * 2.) / w.max(1.), (h + grow * 2.) / h.max(1.));
        let shadow: Vec<Vec2> = outline
            .iter()
            .map(|point| vec2(point.x * scale.x - grow, point.y * scale.y - grow + drop))
            .collect();
        if let Some(path) = closed_path(&shadow) {
            ops.push(Op::Fill { path, color: Color(0, 0, 0), alpha });
        }
    }
    let color = element.style.background.unwrap_or(STICKY_COLOR);
    if let Some(path) = closed_path(&outline) {
        ops.push(Op::Fill { path, color, alpha: 1. });
    }
    let fold = STICKY_FOLD.min(w / 3.).min(h / 3.);
    let shade = |value: u8| (value as f32 * STICKY_FOLD_SHADE) as u8;
    if let Some(path) = closed_path(&[vec2(w - fold, h), vec2(w, h - fold), vec2(w - fold, h - fold)]) {
        ops.push(Op::Fill {
            path,
            color: Color(shade(color.0), shade(color.1), shade(color.2)),
            alpha: 1.,
        });
    }
}

/// 文字和图片不在这里，它们需要系统字体和解码，由 render.rs 处理。
pub fn ops(element: &Element) -> Vec<Op> {
    let style = &element.style;
    let mut pen = Pen::new(element);
    let mut ops = Vec::new();
    let mut builder = PathBuilder::new();
    let mut width = style.stroke_width;
    // 画在主线条上面的：连线两头的标记
    let mut after = Vec::new();
    let outline = match element.kind {
        // 评论的标记浮在画布上面，是窗口画的
        Kind::Text | Kind::Image | Kind::Comment => return ops,
        Kind::Sticky => {
            sticky_ops(element, &mut ops);
            return ops;
        }
        Kind::Frame => {
            // 背景和形状一样可以是斜线、网格或实心
            fill_ops(element, &mut pen, &mut ops);
            if let Some(path) = closed_path(&element.outline()) {
                ops.push(Op::Stroke {
                    path,
                    color: element.frame_color(),
                    width: FRAME_STROKE,
                    dash: None,
                });
            }
            return ops;
        }
        Kind::Rectangle | Kind::Diamond => {
            fill_ops(element, &mut pen, &mut ops);
            pen.polygon(&mut builder, &element.vertices(), element.corner_radius());
            builder.finish()
        }
        Kind::Ellipse => {
            fill_ops(element, &mut pen, &mut ops);
            if style.roughness == 0 {
                builder.push_oval(tiny_skia::Rect::from_xywh(0., 0., element.width, element.height).unwrap_or_else(
                    || tiny_skia::Rect::from_xywh(0., 0., 1., 1.).expect("unit rectangle is valid"),
                ));
            } else {
                pen.ellipse(&mut builder, element.width, element.height);
            }
            builder.finish()
        }
        Kind::Line | Kind::Arrow => {
            let (line, heads) = linear_path(element, &mut pen);
            after = heads;
            line
        }
        Kind::Draw => {
            width *= DRAW_WIDTH_RATIO;
            draw_path(&element.points)
        }
    };
    let dash = match style.stroke_style {
        StrokeStyle::Solid => None,
        StrokeStyle::Dashed => Some((DASH.0, DASH.1 + width)),
        StrokeStyle::Dotted => Some((DOT.0, DOT.1 + width)),
    };
    if let Some(path) = outline {
        ops.push(Op::Stroke {
            path,
            color: style.stroke,
            width,
            dash,
        });
    }
    ops.extend(after);
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::tests::element;

    fn stroke_bounds(ops: &[Op]) -> tiny_skia::Rect {
        match ops.last().unwrap() {
            Op::Stroke { path, .. } => path.bounds(),
            Op::Fill { .. } => panic!("the outline comes last"),
        }
    }

    #[test]
    fn same_seed_gives_the_same_path() {
        let rect = element(Kind::Rectangle, 0., 0., 120., 80.);
        let (first, second) = (ops(&rect), ops(&rect));
        assert_eq!(stroke_bounds(&first), stroke_bounds(&second));
        let mut other = rect.clone();
        other.seed += 1;
        assert_ne!(stroke_bounds(&first), stroke_bounds(&ops(&other)));
    }

    #[test]
    fn rough_outline_stays_close_to_the_shape() {
        for kind in [Kind::Rectangle, Kind::Diamond, Kind::Ellipse] {
            let mut shape = element(kind, 0., 0., 200., 100.);
            shape.style.roughness = 2;
            let bounds = stroke_bounds(&ops(&shape));
            let limit = 2. * JITTER * (1. + BOW) + 1.;
            assert!(bounds.left() > -limit && bounds.right() < 200. + limit, "{kind:?}");
            assert!(bounds.top() > -limit && bounds.bottom() < 100. + limit, "{kind:?}");
            assert!(bounds.width() > 190. && bounds.height() > 90., "{kind:?}");
        }
    }

    #[test]
    fn clean_shapes_are_exact() {
        let mut rect = element(Kind::Rectangle, 0., 0., 200., 100.);
        rect.style.roughness = 0;
        rect.style.round = false;
        let bounds = stroke_bounds(&ops(&rect));
        assert_eq!((bounds.left(), bounds.top(), bounds.right(), bounds.bottom()), (0., 0., 200., 100.));
    }

    #[test]
    fn background_adds_a_fill_under_the_outline() {
        let mut rect = element(Kind::Rectangle, 0., 0., 200., 100.);
        assert_eq!(ops(&rect).len(), 1);
        rect.style.background = Some(Color::WHITE);
        rect.style.fill = FillStyle::Solid;
        assert!(matches!(ops(&rect)[0], Op::Fill { .. }));
        rect.style.fill = FillStyle::Hachure;
        assert!(matches!(ops(&rect)[0], Op::Stroke { color: Color::WHITE, .. }));
        assert_eq!(ops(&rect).len(), 2);
    }

    #[test]
    fn frames_take_the_same_fill_styles_as_shapes() {
        let mut frame = element(Kind::Frame, 0., 0., 300., 200.);
        assert_eq!(ops(&frame).len(), 1);
        frame.style.background = Some(Color::WHITE);
        frame.style.fill = FillStyle::Solid;
        assert!(matches!(ops(&frame)[0], Op::Fill { .. }));
        frame.style.fill = FillStyle::CrossHatch;
        assert!(matches!(ops(&frame)[0], Op::Stroke { color: Color::WHITE, .. }));
        // 边框还是画框自己的细线
        assert!(matches!(ops(&frame)[1], Op::Stroke { width: FRAME_STROKE, .. }));
    }

    #[test]
    fn hachure_lines_stay_inside_the_polygon() {
        let square = [vec2(0., 0.), vec2(100., 0.), vec2(100., 100.), vec2(0., 100.)];
        let segments = hachure_segments(&square, HACHURE_ANGLE, 8.);
        assert!(segments.len() > 10);
        for (from, to) in segments {
            for point in [from, to] {
                assert!((-0.01..=100.01).contains(&point.x) && (-0.01..=100.01).contains(&point.y));
            }
        }
    }

    #[test]
    fn cross_hatch_has_more_lines_than_hachure() {
        let length = |fill| {
            let mut rect = element(Kind::Rectangle, 0., 0., 200., 100.);
            rect.style.background = Some(Color::WHITE);
            rect.style.fill = fill;
            match &ops(&rect)[0] {
                Op::Stroke { path, .. } => path.len(),
                Op::Fill { .. } => 0,
            }
        };
        assert!(length(FillStyle::CrossHatch) > length(FillStyle::Hachure));
    }

    #[test]
    fn arrow_head_makes_the_path_wider_than_the_line() {
        let mut line = element(Kind::Line, 0., 0., 200., 0.);
        line.style.roughness = 0;
        let mut arrow = element(Kind::Arrow, 0., 0., 200., 0.);
        arrow.style.roughness = 0;
        assert_eq!(stroke_bounds(&ops(&line)).height(), 0.);
        // 箭头是单独的一笔，画在线上面，线是虚线时它还是实的
        arrow.style.stroke_style = StrokeStyle::Dashed;
        let drawn = ops(&arrow);
        assert_eq!(drawn.len(), 2);
        assert!(stroke_bounds(&drawn[1..]).height() > 10.);
        assert!(matches!(drawn[0], Op::Stroke { dash: Some(_), .. }));
        assert!(matches!(drawn[1], Op::Stroke { dash: None, .. }));
    }

    #[test]
    fn every_head_draws_something_at_its_end_and_hollow_ones_cover_the_line() {
        for head in Head::ALL {
            let marks = head_marks(head, vec2(100., 0.), vec2(1., 0.), 100.);
            assert!(!marks.is_empty(), "{head:?}");
            let mut arrow = element(Kind::Arrow, 0., 0., 100., 0.);
            arrow.style.roughness = 0;
            arrow.end_head = Some(head);
            let drawn = ops(&arrow);
            // 线在最前面，标记都在后面
            assert!(matches!(drawn[0], Op::Stroke { .. }), "{head:?}");
            let (left, right) = drawn[1..].iter().fold((f32::MAX, f32::MIN), |(left, right), op| {
                let (Op::Stroke { path, .. } | Op::Fill { path, .. }) = op;
                (left.min(path.bounds().left()), right.max(path.bounds().right()))
            });
            assert!(right > 85. && left > 50., "{head:?} {left} {right}");
        }
        let hollow = |head| head_marks(head, vec2(100., 0.), vec2(1., 0.), 100.).into_iter().any(|mark| matches!(mark, Mark::Polygon(_, false) | Mark::Circle(_, _, false)));
        assert!(hollow(Head::TriangleOutline) && hollow(Head::CircleOutline) && hollow(Head::DiamondOutline) && hollow(Head::ZeroOrMany));
        assert!(!hollow(Head::Triangle) && !hollow(Head::Many));
        // 线短时标记跟着缩小
        let short = head_marks(Head::Diamond, vec2(10., 0.), vec2(1., 0.), 5.);
        let Mark::Polygon(points, _) = &short[0] else { panic!() };
        assert!(points.iter().all(|point| point.x >= 4.9), "{points:?}");
    }

    #[test]
    fn dashes_grow_with_the_stroke_width() {
        let mut line = element(Kind::Line, 0., 0., 200., 0.);
        line.style.stroke_style = StrokeStyle::Dashed;
        line.style.stroke_width = 4.;
        assert!(matches!(ops(&line)[0], Op::Stroke { dash: Some((8., 12.)), .. }));
    }

    #[test]
    fn single_click_draws_a_dot_and_text_draws_nothing() {
        let mut dot = element(Kind::Draw, 5., 5., 0., 0.);
        dot.points.truncate(1);
        assert_eq!(ops(&dot).len(), 1);
        assert!(ops(&element(Kind::Text, 0., 0., 50., 20.)).is_empty());
    }
}
