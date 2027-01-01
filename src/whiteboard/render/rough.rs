//! 把元素变成要画的路径。手绘效果是自己实现的：线条两端和中间加一点随机偏移，再描两遍。
//! 路径用元素自己的坐标（原点是元素的 x、y），位置、旋转和缩放由 render.rs 的变换负责。

use std::f32::consts::{PI, TAU};

use tiny_skia::{Path, PathBuilder};

use crate::whiteboard::core::model::{
    Color, Corner, Element, FillStyle, Form, Head, Kind, STICKY_COLOR, StrokeStyle, Vec2, curve_segment, rounded_corners, vec2,
};
use crate::whiteboard::render::CANVAS_BACKGROUND;

/// 每一级潦草程度的最大偏移（画布单位）
const JITTER: f32 = 1.4;
/// 短线条按长度减小偏移，否则小图形会糊成一团
const FULL_JITTER_LENGTH: f32 = 60.;
const MIN_JITTER_RATIO: f32 = 0.2;
const BOW: f32 = 1.2;
/// 点少一些，轮廓是长长的弧线；点多了会一鼓一鼓的
const ELLIPSE_POINTS: usize = 9;
/// 连成一笔的轮廓，每个角按这么长的线来抖；手绘这一档再收一点
const VERTEX_JITTER_LENGTH: f32 = 40.;
const NEAT_VERTEX_RATIO: f32 = 0.8;
/// 潦草程度到了这一档，直角的每条边单独画，在角上稍微出头
const LOOSE: f32 = 2.;
const HACHURE_ANGLE: f32 = -PI * 49. / 180.;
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
/// 顶着形状的横杠（⊣）和边框之间空出多少，另外再加上线的粗细
const BAR_CLEARANCE: f32 = 4.;
/// 线几乎贴着边框过来时，最多按这个角度（余弦）来退，不会退得太远
const BAR_MIN_FACING: f32 = 0.35;
const TRIANGLE_ANGLE: f32 = PI * 25. / 180.;
/// 笔迹比同样设置的线条粗
pub const DRAW_WIDTH_RATIO: f32 = 2.;
const DASH: (f32, f32) = (8., 8.);
const DOT: (f32, f32) = (1.5, 6.);
const FRAME_STROKE: f32 = 2.;
/// 便签底边两角翘起的高度，和纸边向外撇的距离；短边不到 STICKY_FULL_CURL 时按比例缩小
const STICKY_CURL: f32 = 5.;
const STICKY_FLARE: f32 = 1.5;
const STICKY_FULL_CURL: f32 = 120.;
/// 便签的影子分几层，和最里面、最外面两层向外扩的距离、向下的偏移、不透明度
const STICKY_SHADOW_LAYERS: usize = 7;
/// 影子从便签的这个高度开始，再往上被纸挡住了，不用画
const STICKY_SHADOW_TOP: f32 = 0.7;
const STICKY_SHADOW_GROW: (f32, f32) = (-4., 3.);
const STICKY_SHADOW_DROP: (f32, f32) = (2., 13.);
const STICKY_SHADOW_ALPHA: (f32, f32) = (0.06, 0.025);
/// 便签上边胶条的高度：最多这么高，矮的便签占这个比例
const STICKY_STRIP: (f32, f32) = (34., 0.17);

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
    /// 影子，深色模式下也是黑的
    Shadow { path: Path, alpha: f32 },
    /// 一张纸：从上到下明暗有变化。light 是从上到下的位置（0 到 1）和明暗（负的变暗，正的变亮）
    Paper {
        path: Path,
        color: Color,
        height: f32,
        light: [(f32, f32); 6],
    },
}

/// 颜色往黑（amount 是负的）或者往白（正的）靠一点。越深的颜色提亮得越少，不然像在反光。
pub fn shaded(color: Color, amount: f32) -> Color {
    let brightness = color.0.max(color.1).max(color.2) as f32 / 255.;
    let (end, amount) = if amount < 0. { (0., -amount) } else { (255., amount * brightness) };
    let mix = |value: u8| (value as f32 + (end - value as f32) * amount).round() as u8;
    Color(mix(color.0), mix(color.1), mix(color.2))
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

    /// 接着上一笔画到 to，中间稍微鼓出去，两端不动。
    fn join(&mut self, builder: &mut PathBuilder, from: Vec2, to: Vec2) {
        let length = (to - from).length();
        let amount = self.jitter(length);
        if amount <= 0. || length <= 0. {
            builder.line_to(to.x, to.y);
            return;
        }
        let normal = vec2(-(to.y - from.y), to.x - from.x) * (1. / length);
        let bow = normal * (self.rng.signed() * amount * BOW);
        let first = from.lerp(to, 1. / 3.) + bow + self.rng.offset(amount / 2.);
        let second = from.lerp(to, 2. / 3.) + bow + self.rng.offset(amount / 2.);
        builder.cubic_to(first.x, first.y, second.x, second.y, to.x, to.y);
    }

    /// 一遍是一条连续的线：每个角整个挪一点，边和圆角首尾相接，接头处没有断口。
    /// closed 时回到起点；pointed 见 [`Corner`]。
    fn track(&mut self, builder: &mut PathBuilder, corners: &[Corner], closed: bool, pointed: bool) {
        let ratio = if self.roughness < LOOSE { NEAT_VERTEX_RATIO } else { 1. };
        let amount = self.jitter(VERTEX_JITTER_LENGTH) * ratio;
        for _ in 0..self.passes {
            let corners: Vec<Corner> = corners.iter().map(|corner| corner.moved(self.rng.offset(amount))).collect();
            let start = corners[0].leave;
            builder.move_to(start.x, start.y);
            let count = corners.len();
            for index in 1..count + closed as usize {
                let (from, corner) = (corners[index - 1].leave, corners[index % count]);
                self.join(builder, from, corner.enter);
                if corner.enter == corner.leave {
                    continue;
                }
                let (control, end) = (corner.vertex, corner.leave);
                if pointed {
                    builder.cubic_to(control.x, control.y, control.x, control.y, end.x, end.y);
                } else {
                    builder.quad_to(control.x, control.y, end.x, end.y);
                }
            }
            if closed {
                builder.close();
            }
        }
    }

    /// 矩形和菱形。
    fn polygon(&mut self, builder: &mut PathBuilder, vertices: &[Vec2], radius: f32, pointed: bool) {
        if radius > 0. || self.roughness < LOOSE {
            self.track(builder, &rounded_corners(vertices, radius), true, pointed);
            return;
        }
        for (index, vertex) in vertices.iter().enumerate() {
            self.line(builder, *vertex, vertices[(index + 1) % vertices.len()]);
        }
    }

    /// 一段扁扁的半圆弧：从 `from` 到 `to`（两头一样高），鼓出去 `rise`（负的往上鼓）。
    fn bow(&mut self, builder: &mut PathBuilder, from: Vec2, to: Vec2, rise: f32) {
        let amount = self.jitter((to - from).length().min(VERTEX_JITTER_LENGTH));
        for _ in 0..self.passes {
            let offset = self.rng.offset(amount);
            // 两个控制点抬高 4/3，中间正好到 rise
            let lift = vec2(0., rise * 4. / 3.) + offset;
            let (first, second) = (from + lift, to + lift);
            builder.move_to(from.x, from.y);
            builder.cubic_to(first.x, first.y, second.x, second.y, to.x, to.y);
        }
    }

    fn ellipse(&mut self, builder: &mut PathBuilder, width: f32, height: f32) {
        let radius = vec2(width / 2., height / 2.);
        let amount = self.jitter(width.min(height));
        for _ in 0..self.passes {
            let start = self.rng.signed() * PI;
            let points: Vec<Vec2> = (0..=ELLIPSE_POINTS)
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
            // 每条来回描一遍，两笔部分错开，线有浓有淡
            if pen.roughness > 0. {
                pen.stroke(&mut builder, from, to);
            }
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

/// 横杠顶着形状时，线短一截，横杠和边框之间留一条缝。只影响画出来的样子，端点还是贴着边的。
fn short_of_shapes(element: &Element) -> Option<Element> {
    let [start, end] = element.bars_at_shapes();
    let last = element.points.len().checked_sub(1).filter(|last| *last > 0 && (start.is_some() || end.is_some()))?;
    let trace = element.trace();
    let mut short = element.clone();
    let mut pull = |tip: usize, next: usize, back: Vec2, side: Vec2| {
        let (points, length) = (&element.points, back.length());
        if length <= 0. {
            return;
        }
        let back = back * (1. / length);
        // 线斜着过来时横杠也是斜的，要多退一些，靠边框近的那一头才不会戳进去
        let facing = (back.x * side.x + back.y * side.y).clamp(BAR_MIN_FACING, 1.);
        let slant = (1. - facing * facing).sqrt();
        let gap = (BAR_CLEARANCE + element.style.stroke_width + HEAD_HALF_WIDTH * slant) / facing;
        // 最后一段很短时少退一点，不会退过头
        let room = (points[next] - points[tip]).length() / 3.;
        short.points[tip] = points[tip] + back * gap.min(room);
    };
    if let Some(side) = start {
        pull(0, 1, trace[1] - trace[0], side);
    }
    if let Some(side) = end {
        pull(last, last - 1, trace[trace.len() - 2] - trace[trace.len() - 1], side);
    }
    Some(short)
}

/// 线和两头的标记分开给：线是虚线时标记还是实的，不然会断成几截。标记要画在线上面（空心的要盖住线）。
fn linear_path(element: &Element, pen: &mut Pen) -> (Option<Path>, Vec<Op>) {
    let short = short_of_shapes(element);
    let element = short.as_ref().unwrap_or(element);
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
    } else if points.len() > 2 && (element.is_elbow() || pen.roughness < LOOSE) {
        // 折线的拐角画成圆角，直线的拐点是尖的
        let radius = if element.is_elbow() { ELBOW_RADIUS } else { 0. };
        let mut corners = rounded_corners(points, radius);
        let last = points.len() - 1;
        let closed = points[0] == points[last];
        if closed {
            corners = rounded_corners(&points[..last], radius);
        } else {
            (corners[0], corners[last]) = (Corner::sharp(points[0]), Corner::sharp(points[last]));
        }
        pen.track(&mut builder, &corners, closed, false);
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

/// 有膜的区室里外两层边线隔多远，小形状按短边的比例
const WALL: (f32, f32) = (6., 0.15);
/// 磷脂双分子层：头的半径占高度的比例和上限，相邻两个头的间隔，一段膜最多画多少个头
const LIPID_HEAD: (f32, f32) = (0.17, 8.);
const LIPID_GAP: f32 = 1.5;
const LIPID_LIMIT: f32 = 400.;
/// 两条尾离头的中心线多远（占头半径的比例），上下两层的尾之间留多大的缝
const LIPID_TAIL: f32 = 0.4;
const LIPID_SPLIT: f32 = 2.;

/// 圆柱：两条边、底下一道弧、顶上一圈。
fn cylinder(builder: &mut PathBuilder, element: &Element, pen: &mut Pen) {
    let (w, h, cap) = (element.width, element.height, element.form_inset());
    pen.line(builder, vec2(0., cap), vec2(0., h - cap));
    pen.line(builder, vec2(w, cap), vec2(w, h - cap));
    pen.bow(builder, vec2(0., h - cap), vec2(w, h - cap), cap);
    pen.bow(builder, vec2(0., cap), vec2(w, cap), cap);
    pen.bow(builder, vec2(0., cap), vec2(w, cap), -cap);
}

/// 有膜的区室里面那层边线：形状往里收一圈。
fn inner_wall(element: &Element, pen: &mut Pen) -> Option<Path> {
    let gap = WALL.0.min(element.width.min(element.height) * WALL.1);
    let mut inner = element.clone();
    (inner.width, inner.height) = (element.width - gap * 2., element.height - gap * 2.);
    let mut builder = PathBuilder::new();
    if inner.kind == Kind::Ellipse {
        ellipse_outline(&mut builder, &inner, pen);
    } else {
        // 外面的圆角减掉间距，两层边线平行
        let radius = (element.corner_radius() - gap).max(0.);
        pen.polygon(&mut builder, &inner.vertices(), radius, false);
    }
    builder.finish()?.transform(tiny_skia::Transform::from_translate(gap, gap))
}

/// 一段磷脂双分子层：上下两排头，每个头带两条尾，尾朝中间。头用背景色，没有背景色时是画布的底色。
fn membrane_ops(element: &Element, pen: &mut Pen, ops: &mut Vec<Op>) {
    let (w, h, style) = (element.width, element.height, &element.style);
    let radius = (h * LIPID_HEAD.0).clamp(0.5, LIPID_HEAD.1);
    let pitch = (radius * 2. + LIPID_GAP).max(w / LIPID_LIMIT);
    let count = (w / pitch).floor().max(1.);
    let step = w / count;
    let (mut heads, mut tails) = (PathBuilder::new(), PathBuilder::new());
    for index in 0..count as usize {
        let x = (index as f32 + 0.5) * step;
        for (middle, toward) in [(radius, 1.), (h - radius, -1.)] {
            heads.push_circle(x, middle, radius);
            let (start, end) = (middle + toward * radius, h / 2. - toward * LIPID_SPLIT / 2.);
            for side in [-LIPID_TAIL, LIPID_TAIL] {
                pen.stroke(&mut tails, vec2(x + side * radius, start), vec2(x + side * radius, end));
            }
        }
    }
    let (color, width) = (style.stroke, (style.stroke_width * 0.75).max(0.5));
    if let Some(path) = tails.finish() {
        ops.push(Op::Stroke { path, color, width, dash: None });
    }
    if let Some(path) = heads.finish() {
        ops.push(Op::Fill { path: path.clone(), color: style.background.unwrap_or(CANVAS_BACKGROUND), alpha: 1. });
        ops.push(Op::Stroke { path, color, width, dash: None });
    }
}

fn ellipse_outline(builder: &mut PathBuilder, element: &Element, pen: &mut Pen) {
    if element.style.roughness == 0 {
        builder.push_oval(
            tiny_skia::Rect::from_xywh(0., 0., element.width, element.height)
                .unwrap_or_else(|| tiny_skia::Rect::from_xywh(0., 0., 1., 1.).expect("unit rectangle is valid")),
        );
    } else {
        pen.ellipse(builder, element.width, element.height);
    }
}

/// 便签是贴在墙上的一张纸：上边的胶条贴得紧，下边微微翘起，底边因此是一条弧线，
/// 影子从翘起来的两个角下面露出来。不加手绘抖动。
fn sticky_ops(element: &Element, ops: &mut Vec<Op>) {
    let (w, h) = (element.width, element.height);
    // 小便签翘得少，影子也小
    let size = (w.min(h) / STICKY_FULL_CURL).clamp(0., 1.);
    let (curl, flare) = (STICKY_CURL * size, STICKY_FLARE * size);
    for layer in 0..STICKY_SHADOW_LAYERS {
        // 一层比一层大、一层比一层淡，叠起来就是柔和的影子，不用真的模糊
        let far = layer as f32 / (STICKY_SHADOW_LAYERS - 1) as f32;
        let lerp = |(near, end): (f32, f32)| near + (end - near) * far;
        let (grow, drop) = (lerp(STICKY_SHADOW_GROW) * size, lerp(STICKY_SHADOW_DROP) * size);
        let bottom = h - curl + drop;
        let mut builder = PathBuilder::new();
        builder.move_to(flare, h * STICKY_SHADOW_TOP);
        builder.line_to(w - flare, h * STICKY_SHADOW_TOP);
        builder.line_to(w + grow, bottom);
        builder.quad_to(w / 2., h + (drop - curl) * 0.4, -grow, bottom);
        builder.close();
        if let Some(path) = builder.finish() {
            ops.push(Op::Shadow { path, alpha: lerp(STICKY_SHADOW_ALPHA) });
        }
    }
    let mut builder = PathBuilder::new();
    builder.move_to(0., 0.);
    builder.line_to(w, 0.);
    builder.quad_to(w - flare, h * 0.6, w + flare, h - curl);
    builder.quad_to(w / 2., h + curl, -flare, h - curl);
    builder.quad_to(flare, h * 0.6, 0., 0.);
    builder.close();
    if let Some(path) = builder.finish() {
        let strip = STICKY_STRIP.0.min(h * STICKY_STRIP.1) / h.max(1.);
        ops.push(Op::Paper {
            path,
            color: element.style.background.unwrap_or(STICKY_COLOR),
            height: h,
            light: [(0., -0.06), (strip * 0.8, -0.035), (strip, 0.), (0.62, 0.), (0.9, 0.3), (1., 0.1)],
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
        Kind::Rectangle if element.form() == Some(Form::Membrane) => {
            membrane_ops(element, &mut pen, &mut ops);
            return ops;
        }
        Kind::Rectangle if element.form() == Some(Form::Cylinder) => {
            fill_ops(element, &mut pen, &mut ops);
            cylinder(&mut builder, element, &mut pen);
            builder.finish()
        }
        Kind::Rectangle | Kind::Diamond => {
            fill_ops(element, &mut pen, &mut ops);
            pen.polygon(&mut builder, &element.vertices(), element.corner_radius(), element.kind == Kind::Diamond);
            builder.finish()
        }
        Kind::Ellipse => {
            fill_ops(element, &mut pen, &mut ops);
            ellipse_outline(&mut builder, element, &mut pen);
            builder.finish()
        }
        Kind::Line | Kind::Arrow => {
            if element.is_loop() {
                fill_ops(element, &mut pen, &mut ops);
            }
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
    let wall = if element.form() == Some(Form::Walled) { inner_wall(element, &mut pen) } else { None };
    for path in outline.into_iter().chain(wall) {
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
            _ => panic!("the outline comes last"),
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
                _ => 0,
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
                let (Op::Stroke { path, .. } | Op::Fill { path, .. }) = op else {
                    panic!("arrow heads are lines and fills");
                };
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
    fn a_bar_against_a_shape_leaves_a_gap() {
        use crate::whiteboard::core::model::{ArrowKind, Bind};
        let right = |element: &Element| {
            ops(element).iter().map(|op| match op {
                Op::Stroke { path, .. } => path.bounds().right(),
                _ => f32::MIN,
            }).fold(f32::MIN, f32::max)
        };
        let mut line = element(Kind::Arrow, 0., 0., 100., 0.);
        line.style.roughness = 0;
        line.style.stroke_width = 2.;
        line.end_head = Some(Head::Bar);
        // 没连着东西时画在端点上
        assert_eq!(right(&line), 100.);
        let free = line.clone();
        line.end_bind = Some(Bind { id: "box".into(), ratio: vec2(0., 0.5) });
        // 线和横杠一起退开，端点本身不动
        assert_eq!(right(&line), 94.);
        assert_eq!(line.points[1], vec2(100., 0.));
        // 连上以后画面要重画
        let hash = |element: &Element| {
            let mut state = std::hash::DefaultHasher::new();
            element.hash_shape(&mut state);
            std::hash::Hasher::finish(&state)
        };
        assert_ne!(hash(&free), hash(&line));

        line.end_head = Some(Head::Arrow);
        assert_eq!(right(&line), 100.);

        // 斜着过来时整条横杠都在边框外面
        line.end_head = Some(Head::Bar);
        for rise in [40., -90., 150.] {
            line.points = vec![vec2(0., -rise), vec2(100., 0.)];
            let end = right(&line);
            assert!((90. ..96.).contains(&end), "{rise} {end}");
        }

        // 折线和曲线也一样，只动最后一段
        line.points = vec![vec2(0., 0.), vec2(50., 0.), vec2(50., 40.), vec2(100., 40.)];
        for arrow in [ArrowKind::Elbow, ArrowKind::Curve] {
            line.style.arrow = arrow;
            let end = right(&line);
            assert!((90. ..96.).contains(&end), "{arrow:?} {end}");
        }

        // 很短的线不会退过头
        line.style.arrow = ArrowKind::Straight;
        line.points = vec![vec2(0., 0.), vec2(6., 0.)];
        assert_eq!(right(&line), 4.);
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
