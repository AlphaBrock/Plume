//! 折线上手动调整过的线段。
//!
//! 选中折线后每一段中间有个圆点，拖它把这一段平移到别处，两边相邻的段跟着伸缩。拖的是第一段或
//! 最后一段时，先在那一头加一个拐弯：连着形状的一头从形状边上伸出一小截再拐，线还是垂直离开形状；
//! 没连形状的一头直接从端点拐。拖过的段固定下来，之后两端怎么动它都留在原处，只有两端到它之间的
//! 几段重新接上；双击圆点取消固定。交互和存进文件的 fixedSegments 都跟 Excalidraw 的折线箭头一样。
//!
//! 横平竖直的折线由起点、终点和每一段所在的直线（横段是 y，竖段是 x）完全确定，这里都在这种表示上
//! 算：挪一段就是改一个数，相邻的段自然跟着伸缩，不会冒出斜线。

use crate::whiteboard::core::model::{Rect, Vec2, distance_to_segment, vec2};
use crate::whiteboard::core::route::{End, outward};

/// 短于这个长度的段当作没有
const TINY: f32 = 0.5;
/// 从形状边上伸出来的那一小截有多长，和自动走线离形状的距离一样
const STUB: f32 = 32.;
/// 第一段至少朝外走这么远才算离开了形状
const LEAVE: f32 = 1.;

/// 拆成一段一段的折线。段横竖交替，第一段是横的还是竖的看 first_horizontal；
/// lines[i] 是第 i 段所在的直线，横段是 y，竖段是 x。fixed[i] 是第 i 段固定了没有，首尾两段不会固定。
#[derive(Clone, Debug, PartialEq)]
struct Path {
    start: Vec2,
    end: Vec2,
    first_horizontal: bool,
    lines: Vec<f32>,
    fixed: Vec<bool>,
}

impl Path {
    /// 从点拆出来，fixed 是固定的段（第 i 段是第 i 个点到第 i+1 个点）。不是横平竖直的返回 None。
    fn new(points: &[Vec2], fixed: &[usize]) -> Option<Self> {
        let (&start, &end) = (points.first()?, points.last()?);
        let mut path = Self {
            start,
            end,
            first_horizontal: true,
            lines: Vec::new(),
            fixed: Vec::new(),
        };
        for (index, pair) in points.windows(2).enumerate() {
            let (dx, dy) = ((pair[1].x - pair[0].x).abs(), (pair[1].y - pair[0].y).abs());
            if dx < TINY && dy < TINY {
                continue;
            }
            if dx >= TINY && dy >= TINY {
                return None;
            }
            let horizontal = dy < TINY;
            let line = if horizontal { (pair[0].y + pair[1].y) / 2. } else { (pair[0].x + pair[1].x) / 2. };
            let pinned = fixed.contains(&index);
            if path.lines.is_empty() {
                path.first_horizontal = horizontal;
            } else if path.horizontal(path.last()) == horizontal {
                // 同一方向接着走（中间夹着的段没有了）：合成一段，固定的那段说了算
                let last = path.last();
                if pinned && !path.fixed[last] {
                    path.lines[last] = line;
                }
                path.fixed[last] |= pinned;
                continue;
            }
            path.lines.push(line);
            path.fixed.push(pinned);
        }
        if path.lines.is_empty() {
            path.lines.push(start.y);
            path.fixed.push(false);
        }
        path.settle_ends();
        Some(path)
    }

    fn horizontal(&self, index: usize) -> bool {
        self.first_horizontal == (index % 2 == 0)
    }

    fn last(&self) -> usize {
        self.lines.len() - 1
    }

    /// 首尾两段所在的线跟着两端走；首尾两段连着端点，不固定。
    fn settle_ends(&mut self) {
        let last = self.last();
        self.lines[last] = if self.horizontal(last) { self.end.y } else { self.end.x };
        self.lines[0] = if self.horizontal(0) { self.start.y } else { self.start.x };
        self.fixed[0] = false;
        self.fixed[last] = false;
    }

    /// 第 index 段和下一段的交点。
    fn corner(&self, index: usize) -> Vec2 {
        let (line, next) = (self.lines[index], self.lines[index + 1]);
        if self.horizontal(index) { vec2(next, line) } else { vec2(line, next) }
    }

    /// 第 index 段的两头。
    fn ends_of(&self, index: usize) -> (Vec2, Vec2) {
        let from = if index == 0 { self.start } else { self.corner(index - 1) };
        let to = if index == self.last() { self.end } else { self.corner(index) };
        (from, to)
    }

    /// 拼回点和固定的段：长度为 0 的段去掉，同一直线上的段合成一段。
    fn points(&self) -> (Vec<Vec2>, Vec<usize>) {
        let mut path = self.clone();
        loop {
            path.settle_ends();
            let mut points = vec![path.start];
            points.extend((0..path.last()).map(|index| path.corner(index)));
            points.push(path.end);
            let fixed: Vec<usize> = (0..path.lines.len()).filter(|index| path.fixed[*index]).collect();
            // 去掉一段可能让两边的段连成一条线，再整理一遍，直到段数不再变
            match Path::new(&points, &fixed) {
                Some(tidy) if tidy.lines.len() < path.lines.len() => path = tidy,
                _ => return (points, fixed),
            }
        }
    }

    fn reversed(&self) -> Self {
        let mut lines = self.lines.clone();
        let mut fixed = self.fixed.clone();
        lines.reverse();
        fixed.reverse();
        Self {
            start: self.end,
            end: self.start,
            first_horizontal: self.horizontal(self.last()),
            lines,
            fixed,
        }
    }

    /// points 里的第 index 段在这里是第几段（拆的时候可能合并过段）。
    fn find(&self, points: &[Vec2], index: usize) -> Option<usize> {
        let middle = points.get(index)?.lerp(*points.get(index + 1)?, 0.5);
        (0..self.lines.len()).find(|segment| {
            let (from, to) = self.ends_of(*segment);
            distance_to_segment(middle, from, to) < 1.
        })
    }

    /// 第一段是不是从 shape 的边上朝外走出去的。
    fn leaves(&self, shape: Rect) -> bool {
        let out = outward(self.start, shape);
        let (from, to) = self.ends_of(0);
        let travel = to - from;
        self.horizontal(0) == (out.y == 0.) && travel.x * out.x + travel.y * out.y >= LEAVE
    }

    /// 第一段前面加一小截和一个拐弯，原来的第一段成了第三段。bound 时那一小截从形状边上伸出来。
    fn split_start(&mut self, bound: bool) {
        let horizontal = self.horizontal(0);
        let (from, to) = self.ends_of(0);
        let length = if horizontal { to.x - from.x } else { to.y - from.y };
        let stub = if bound { STUB.min(length.abs() / 2.).copysign(length) } else { 0. };
        let along = if horizontal { from.x } else { from.y };
        let line = self.lines[0];
        self.lines.splice(0..0, [line, along + stub]);
        self.fixed.splice(0..0, [false, false]);
    }

    /// 起点到第 target 段之间重新接：前面的段都不要了，换成最简单的接法。shape 是起点连着的形状，
    /// 线要从它的边上朝外出去，target 在形状身后时绕到形状外面再回头接上。
    fn rejoin_start(&mut self, target: usize, shape: Option<Rect>) {
        let target_horizontal = self.horizontal(target);
        // 接上 target 之前的几段各在哪条线上；第一段的线由起点定，这里先占个位
        let (first_horizontal, head) = match shape {
            None => (!target_horizontal, vec![0.]),
            Some(shape) => {
                let out = outward(self.start, shape);
                let out_horizontal = out.y == 0.;
                let sign = out.x + out.y;
                let along = if out_horizontal { self.start.x } else { self.start.y };
                let stub = along + sign * STUB;
                if out_horizontal == target_horizontal {
                    // 出去的方向和 target 平行：伸出一截，拐过去接上
                    (out_horizontal, vec![0., stub])
                } else if (self.lines[target] - along) * sign >= LEAVE {
                    // target 就在前面：直接过去
                    (out_horizontal, vec![0.])
                } else {
                    // target 在形状身后：伸出一截，绕到形状外面，再回头接上
                    let (low, high) = if out_horizontal {
                        (shape.y - STUB, shape.bottom() + STUB)
                    } else {
                        (shape.x - STUB, shape.right() + STUB)
                    };
                    let toward = self.lines[target + 1];
                    let side = if (toward - low).abs() <= (toward - high).abs() { low } else { high };
                    (out_horizontal, vec![0., stub, side])
                }
            }
        };
        let count = head.len();
        self.first_horizontal = first_horizontal;
        self.lines.splice(..target, head);
        self.fixed.splice(..target, vec![false; count]);
    }

    fn rejoin_end(&mut self, target: usize, shape: Option<Rect>) {
        let mut reversed = self.reversed();
        reversed.rejoin_start(self.last() - target, shape);
        *self = reversed.reversed();
    }

    /// 固定的 before 段和 after 段之间重新接：两段垂直就直接拐过去，平行的中间留一段。
    fn rejoin_between(&mut self, before: usize, after: usize) {
        let keep = if self.horizontal(before) == self.horizontal(after) { before + 2 } else { before + 1 };
        self.lines.drain(keep..after);
        self.fixed.drain(keep..after);
    }

    /// 连着形状的一头要从形状边上朝外出去，出不去时从离它最近的固定段重新接过去。
    fn keep_leaving(&mut self, start: Option<Rect>, end: Option<Rect>) {
        self.settle_ends();
        if let Some(shape) = start.filter(|shape| !self.leaves(*shape)) {
            if let Some(first) = self.fixed.iter().position(|pinned| *pinned) {
                self.rejoin_start(first, Some(shape));
                self.settle_ends();
            }
        }
        if let Some(shape) = end.filter(|shape| !self.reversed().leaves(*shape)) {
            if let Some(last) = self.fixed.iter().rposition(|pinned| *pinned) {
                self.rejoin_end(last, Some(shape));
                self.settle_ends();
            }
        }
    }
}

/// 两端挪到 start、end 以后的折线，固定的段留在原处。连着形状的一头还能从边上朝外出去时只伸缩
/// 第一段（最后一段），出不去了才从最近的固定段重新接。拆不开或者没有固定的段时返回 None。
pub fn follow(points: &[Vec2], fixed: &[usize], start: End, end: End) -> Option<(Vec<Vec2>, Vec<usize>)> {
    let mut path = Path::new(points, fixed)?;
    if !path.fixed.contains(&true) {
        return None;
    }
    (path.start, path.end) = (start.point, end.point);
    path.keep_leaving(start.shape, end.shape);
    Some(path.points())
}

/// 整理文件里读出来的折线：去掉多余的点，固定的段跟着重新编号。不是横平竖直的就不固定。
pub fn tidy(points: &[Vec2], fixed: &[usize]) -> (Vec<Vec2>, Vec<usize>) {
    match Path::new(points, fixed) {
        Some(path) => path.points(),
        None => (points.to_vec(), Vec::new()),
    }
}

/// 取消第 index 段（points 里的序号）的固定，它两边重新接到相邻的固定段或两端上。
/// 这段本来没固定时返回 None；一个固定的段也不剩时返回的 fixed 是空的，由调用的地方整条重新走线。
pub fn release(points: &[Vec2], fixed: &[usize], index: usize, start: End, end: End) -> Option<(Vec<Vec2>, Vec<usize>)> {
    let mut path = Path::new(points, fixed)?;
    let index = path.find(points, index)?;
    if !path.fixed[index] {
        return None;
    }
    path.fixed[index] = false;
    let before = path.fixed[..index].iter().rposition(|pinned| *pinned);
    let after = path.fixed[index + 1..].iter().position(|pinned| *pinned).map(|offset| index + 1 + offset);
    match (before, after) {
        (None, None) => return Some((points.to_vec(), Vec::new())),
        (None, Some(after)) => path.rejoin_start(after, start.shape),
        (Some(before), None) => path.rejoin_end(before, end.shape),
        (Some(before), Some(after)) => path.rejoin_between(before, after),
    }
    Some(path.points())
}

/// 正在拖的一段。
#[derive(Clone, Debug, PartialEq)]
pub struct Grab {
    path: Path,
    index: usize,
    start: Option<Rect>,
    end: Option<Rect>,
}

/// 按住第 index 段（points 里的序号）准备拖。拖的是第一段或最后一段时，那一头先加一个拐弯，
/// 让它成为中间的段：连着形状的一头留一小截从形状边上出来（段太短时取一半），没连的一头从端点直接拐。
pub fn grab(points: &[Vec2], fixed: &[usize], index: usize, start: End, end: End) -> Option<Grab> {
    let mut path = Path::new(points, fixed)?;
    let mut index = path.find(points, index)?;
    if index == 0 {
        path.split_start(start.shape.is_some());
        index = 2;
    }
    if index == path.last() {
        let mut reversed = path.reversed();
        reversed.split_start(end.shape.is_some());
        path = reversed.reversed();
    }
    Some(Grab {
        path,
        index,
        start: start.shape,
        end: end.shape,
    })
}

impl Grab {
    /// 拖的这段是横的：上下拖。
    pub fn horizontal(&self) -> bool {
        self.path.horizontal(self.index)
    }

    /// 拖的时候可以吸附上去的线：隔一段的那两段所在的线，对齐了中间那个拐弯就没了。
    pub fn guides(&self) -> Vec<f32> {
        let mut path = self.path.clone();
        path.settle_ends();
        [self.index.checked_sub(2), Some(self.index + 2)]
            .into_iter()
            .flatten()
            .filter_map(|index| path.lines.get(index).copied())
            .collect()
    }

    /// moved 拼出来的点里，拖的这段是第几段：固定的、方向一样、在 line 上的那段。
    pub fn locate(&self, points: &[Vec2], fixed: &[usize], line: f32) -> Option<usize> {
        let horizontal = self.horizontal();
        fixed.iter().copied().find(|index| {
            let (Some(from), Some(to)) = (points.get(*index), points.get(index + 1)) else {
                return false;
            };
            let along = if horizontal { (from.y, to.y) } else { (from.x, to.x) };
            (along.0 - line).abs() < TINY && (along.1 - line).abs() < TINY
        })
    }

    /// 拖的这段挪到 line 上（横段是 y，竖段是 x）以后的点和固定的段。
    pub fn moved(&self, line: f32) -> (Vec<Vec2>, Vec<usize>) {
        let mut path = self.path.clone();
        path.lines[self.index] = line;
        path.fixed[self.index] = true;
        path.keep_leaving(self.start, self.end);
        path.points()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::route::orthogonal;

    fn points(list: &[(f32, f32)]) -> Vec<Vec2> {
        list.iter().map(|(x, y)| vec2(*x, *y)).collect()
    }

    fn free(x: f32, y: f32) -> End {
        End { point: vec2(x, y), shape: None }
    }

    fn bound(x: f32, y: f32, shape: Rect) -> End {
        End { point: vec2(x, y), shape: Some(shape) }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    /// 每次操作之后都要成立：横平竖直，首尾两段不固定，固定的段都在。
    fn check(result: &(Vec<Vec2>, Vec<usize>)) {
        let (points, fixed) = result;
        assert!(orthogonal(points), "{points:?}");
        let last = points.len() - 2;
        assert!(fixed.iter().all(|index| *index > 0 && *index < last), "{fixed:?} in {points:?}");
    }

    /// 左边一个形状，右下一个形状，Z 字连起来：出去、往下、进去。
    fn zigzag() -> (Vec<Vec2>, Rect, Rect) {
        let left = rect(-100., -30., 100., 60.);
        let right = rect(200., 70., 100., 60.);
        (points(&[(0., 0.), (100., 0.), (100., 100.), (200., 100.)]), left, right)
    }

    #[test]
    fn splitting_and_joining_gives_the_same_points() {
        let (zigzag, _, _) = zigzag();
        assert_eq!(tidy(&zigzag, &[1]), (zigzag.clone(), vec![1]));
        // 多余的点去掉，固定的段跟着改序号
        let messy = points(&[(0., 0.), (50., 0.), (100., 0.), (100., 100.), (100., 100.), (200., 100.)]);
        assert_eq!(tidy(&messy, &[2]), (zigzag, vec![1]));
        assert_eq!(tidy(&points(&[(0., 0.), (5., 9.)]), &[]).1, Vec::<usize>::new());
    }

    #[test]
    fn dragging_a_middle_segment_stretches_its_neighbours() {
        let (zigzag, left, right) = zigzag();
        let grab = grab(&zigzag, &[], 1, bound(0., 0., left), bound(200., 100., right)).unwrap();
        assert!(!grab.horizontal());
        let moved = grab.moved(150.);
        check(&moved);
        assert_eq!(moved, (points(&[(0., 0.), (150., 0.), (150., 100.), (200., 100.)]), vec![1]));
    }

    #[test]
    fn dragging_the_first_segment_adds_a_bend_that_leaves_the_shape_first() {
        let shape = rect(-100., -30., 100., 60.);
        let line = points(&[(0., 0.), (200., 0.), (200., 100.)]);
        let grab = grab(&line, &[], 0, bound(0., 0., shape), free(200., 100.)).unwrap();
        assert!(grab.horizontal());
        let moved = grab.moved(-50.);
        check(&moved);
        assert_eq!(moved, (points(&[(0., 0.), (32., 0.), (32., -50.), (200., -50.), (200., 100.)]), vec![2]));
        // 拖回原来的高度：加的拐弯又没了，也不再固定
        assert_eq!(grab.guides(), vec![0.]);
        assert_eq!(grab.moved(0.), (line, vec![]));
    }

    #[test]
    fn a_free_end_bends_right_at_the_endpoint() {
        let line = points(&[(0., 0.), (200., 0.), (200., 100.)]);
        let moved = grab(&line, &[], 0, free(0., 0.), free(200., 100.)).unwrap().moved(-50.);
        check(&moved);
        assert_eq!(moved, (points(&[(0., 0.), (0., -50.), (200., -50.), (200., 100.)]), vec![1]));
        // 最后一段也一样
        let moved = grab(&line, &[], 1, free(0., 0.), free(200., 100.)).unwrap().moved(260.);
        check(&moved);
        assert_eq!(moved, (points(&[(0., 0.), (260., 0.), (260., 100.), (200., 100.)]), vec![1]));
    }

    #[test]
    fn a_straight_line_between_two_shapes_bends_out_of_both() {
        let (left, right) = (rect(-100., -30., 100., 60.), rect(200., -30., 100., 60.));
        let line = points(&[(0., 0.), (200., 0.)]);
        let moved = grab(&line, &[], 0, bound(0., 0., left), bound(200., 0., right)).unwrap().moved(80.);
        check(&moved);
        assert_eq!(moved, (points(&[(0., 0.), (32., 0.), (32., 80.), (168., 80.), (168., 0.), (200., 0.)]), vec![2]));
    }

    #[test]
    fn short_first_segments_leave_half_of_their_length() {
        let shape = rect(-100., -30., 100., 60.);
        let line = points(&[(0., 0.), (20., 0.), (20., 100.)]);
        let moved = grab(&line, &[], 0, bound(0., 0., shape), free(20., 100.)).unwrap().moved(-40.);
        assert_eq!(moved.0[1], vec2(10., 0.));
    }

    #[test]
    fn a_fixed_segment_stays_while_the_shape_moves_a_little() {
        let (zigzag, left, right) = zigzag();
        // 左边的形状往下挪 20：第一段跟着往下，固定的竖段还在 x = 100
        let moved = follow(&zigzag, &[1], bound(0., 20., rect(-100., -10., 100., 60.)), bound(200., 100., right)).unwrap();
        check(&moved);
        assert_eq!(moved, (points(&[(0., 20.), (100., 20.), (100., 100.), (200., 100.)]), vec![1]));
        // 没有固定的段不归这里管
        assert_eq!(follow(&zigzag, &[], bound(0., 0., left), bound(200., 100., right)), None);
    }

    #[test]
    fn when_the_fixed_segment_ends_up_behind_the_shape_the_line_goes_around() {
        let (zigzag, _, right) = zigzag();
        // 左边的形状挪到了固定的竖段右边，线不能往回从形状里穿过去
        let shape = rect(60., -30., 100., 60.);
        let moved = follow(&zigzag, &[1], bound(160., 0., shape), bound(200., 100., right)).unwrap();
        check(&moved);
        let (line, fixed) = &moved;
        assert_eq!(line[1], vec2(192., 0.), "{line:?}");
        // 绕到形状下面（终点在下面），再回到 x = 100 往下
        assert_eq!(line[2], vec2(192., 62.), "{line:?}");
        assert_eq!(line[3], vec2(100., 62.), "{line:?}");
        let pinned = fixed[0];
        assert_eq!((line[pinned].x, line[pinned + 1].x), (100., 100.), "{line:?}");
    }

    #[test]
    fn when_the_exit_turns_the_line_steps_out_before_crossing_over() {
        let (zigzag, _, right) = zigzag();
        // 起点挪到了形状的底边：先往下伸一截，再横过去接上固定的竖段
        let shape = rect(-100., -60., 100., 60.);
        let moved = follow(&zigzag, &[1], bound(-50., 0., shape), bound(200., 100., right)).unwrap();
        check(&moved);
        assert_eq!(moved.0, points(&[(-50., 0.), (-50., 32.), (100., 32.), (100., 100.), (200., 100.)]));
        assert_eq!(moved.1, vec![2]);
    }

    #[test]
    fn releasing_the_only_fixed_segment_hands_the_line_back() {
        let (zigzag, left, right) = zigzag();
        let released = release(&zigzag, &[1], 1, bound(0., 0., left), bound(200., 100., right)).unwrap();
        assert!(released.1.is_empty());
        // 没固定的段双击没有反应
        assert_eq!(release(&zigzag, &[], 1, bound(0., 0., left), bound(200., 100., right)), None);
    }

    #[test]
    fn releasing_one_of_two_fixed_segments_rejoins_around_it() {
        // 出去、上、右、下、进去：固定了中间的横段和后面的竖段
        let start = rect(-100., -30., 100., 60.);
        let line = points(&[(0., 0.), (40., 0.), (40., -80.), (160., -80.), (160., 100.), (200., 100.)]);
        let released = release(&line, &[2, 3], 2, bound(0., 0., start), free(200., 100.)).unwrap();
        check(&released);
        // 横段不再固定：起点直接横着接到固定的竖段
        assert_eq!(released, (points(&[(0., 0.), (160., 0.), (160., 100.), (200., 100.)]), vec![1]));
    }
}
