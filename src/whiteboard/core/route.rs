//! 折线连线的走法：只走横平竖直的线段，从形状的边上垂直出去，绕开挡在路上的形状，拐弯尽量少。
//!
//! 做法是把所有障碍的边（外扩一圈留出间距）和两个端点的坐标拉成一张稀疏的网格，在网格上找
//! “长度 + 拐弯代价”最小的路。

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::whiteboard::core::model::{Rect, Vec2, vec2};

/// 连线和形状之间留的间距，地方不够时依次换小的再试
const CLEARANCES: [f32; 3] = [32., 16., 6.];
/// 拐一个弯相当于多走这么远
const BEND_COST: f32 = 60.;
/// 代价换成整数时的倍数
const COST_SCALE: f32 = 8.;
/// 拐弯的位置离两端的正中间越近越好，这是每偏一个单位加的代价（很小，只用来在一样长的路里挑）
const CENTER_PULL: f32 = 0.02;
/// 判断点在不在障碍里面时让出的一点余量，贴着边走不算进去
const EDGE_SLACK: f32 = 0.5;
/// 离得太远的障碍不管，也不让网格太大
const SEARCH_MARGIN: f32 = 400.;
const MAX_OBSTACLES: usize = 40;
const SAME_LINE: f32 = 0.5;
/// 间距大的走法比间距小的贵出这么多（比例和绝对值取大的）就改用间距小的：
/// 两个形状靠得近时，大间距的两段出头会叠在一起，只能绕一大圈，不如贴近一点直接过去
const DETOUR_RATIO: f32 = 0.25;
const DETOUR_SLACK: f32 = 80.;

const DIRECTIONS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];
/// 还没有方向：没连在形状上的起点可以朝任何方向走
const FREE: usize = 4;

/// 连线的一端。shape 是它连着的形状在画布上占的范围，没连时是 None。
#[derive(Clone, Copy, Debug)]
pub struct End {
    pub point: Vec2,
    pub shape: Option<Rect>,
}

/// 点在形状的哪一侧，返回朝外的方向（DIRECTIONS 的下标）。
fn side(point: Vec2, shape: Rect) -> usize {
    let center = shape.center();
    let dx = (point.x - center.x) / (shape.w / 2.).max(1.);
    let dy = (point.y - center.y) / (shape.h / 2.).max(1.);
    match (dx.abs() >= dy.abs(), dx >= 0., dy >= 0.) {
        (true, true, _) => 0,
        (true, false, _) => 2,
        (false, _, true) => 1,
        (false, _, false) => 3,
    }
}

/// 点在形状的哪一侧，返回朝外的单位方向。
pub fn outward(point: Vec2, shape: Rect) -> Vec2 {
    let (dx, dy) = DIRECTIONS[side(point, shape)];
    vec2(dx as f32, dy as f32)
}

/// 从形状边上的点垂直走出去，到离形状 clearance 远的地方。
fn exit(end: End, clearance: f32) -> (Vec2, usize) {
    let Some(shape) = end.shape else {
        return (end.point, FREE);
    };
    let direction = side(end.point, shape);
    let point = match direction {
        0 => vec2(shape.right() + clearance, end.point.y),
        1 => vec2(end.point.x, shape.bottom() + clearance),
        2 => vec2(shape.x - clearance, end.point.y),
        _ => vec2(end.point.x, shape.y - clearance),
    };
    (point, direction)
}

fn strictly_inside(point: Vec2, rect: Rect) -> bool {
    point.x > rect.x + EDGE_SLACK
        && point.x < rect.right() - EDGE_SLACK
        && point.y > rect.y + EDGE_SLACK
        && point.y < rect.bottom() - EDGE_SLACK
}

fn sorted_lines(mut values: Vec<f32>) -> Vec<f32> {
    values.sort_by(f32::total_cmp);
    values.dedup_by(|a, b| (*a - *b).abs() < SAME_LINE);
    values
}

fn index_of(lines: &[f32], value: f32) -> usize {
    let mut best = 0;
    for (index, line) in lines.iter().enumerate() {
        if (line - value).abs() < (lines[best] - value).abs() {
            best = index;
        }
    }
    best
}

/// 去掉重复的点和一条直线上多余的点。
pub fn simplify(points: &[Vec2]) -> Vec<Vec2> {
    let mut result: Vec<Vec2> = Vec::new();
    for point in points {
        if result.last().is_some_and(|last| (*last - *point).length() < SAME_LINE) {
            continue;
        }
        while result.len() >= 2 {
            let (a, b) = (result[result.len() - 2], result[result.len() - 1]);
            let cross = (b.x - a.x) * (point.y - b.y) - (b.y - a.y) * (point.x - b.x);
            let forward = (b.x - a.x) * (point.x - b.x) + (b.y - a.y) * (point.y - b.y) >= 0.;
            if cross.abs() < SAME_LINE && forward {
                result.pop();
            } else {
                break;
            }
        }
        result.push(*point);
    }
    result
}

/// 不管障碍时的走法：出去、在中间拐、进去。
fn plain(start: Vec2, start_direction: usize, end: Vec2) -> Vec<Vec2> {
    let middle = start.lerp(end, 0.5);
    let horizontal = match start_direction {
        0 | 2 => true,
        1 | 3 => false,
        _ => (end.x - start.x).abs() >= (end.y - start.y).abs(),
    };
    if horizontal {
        vec![start, vec2(middle.x, start.y), vec2(middle.x, end.y), end]
    } else {
        vec![start, vec2(start.x, middle.y), vec2(end.x, middle.y), end]
    }
}

/// 在网格上找路。boxes 是已经外扩过的障碍。找不到时返回 None。
fn search(from: (Vec2, usize), to: (Vec2, usize), boxes: &[Rect]) -> Option<Vec<Vec2>> {
    let (start, start_direction) = from;
    let (goal, goal_direction) = to;
    if boxes.iter().any(|rect| strictly_inside(start, *rect) || strictly_inside(goal, *rect)) {
        return None;
    }
    let middle = start.lerp(goal, 0.5);
    let mut xs = vec![start.x, goal.x, middle.x];
    let mut ys = vec![start.y, goal.y, middle.y];
    for rect in boxes {
        xs.extend([rect.x, rect.right()]);
        ys.extend([rect.y, rect.bottom()]);
    }
    let (xs, ys) = (sorted_lines(xs), sorted_lines(ys));
    let (columns, rows) = (xs.len(), ys.len());
    let at = |column: usize, row: usize| vec2(xs[column], ys[row]);
    let open = |a: Vec2, b: Vec2| {
        let half = a.lerp(b, 0.5);
        !boxes.iter().any(|rect| strictly_inside(half, *rect))
    };
    let cost = |distance: f32| (distance * COST_SCALE).round() as u32;
    let state = |column: usize, row: usize, direction: usize| (row * columns + column) * 5 + direction;
    let (start_cell, goal_cell) = ((index_of(&xs, start.x), index_of(&ys, start.y)), (index_of(&xs, goal.x), index_of(&ys, goal.y)));
    // 到终点时的方向要和进形状的方向一致，否则还得再拐一下
    let arrival = if goal_direction == FREE { FREE } else { (goal_direction + 2) % 4 };
    let finish = columns * rows * 5;

    let mut best = vec![u32::MAX; finish + 1];
    let mut previous = vec![usize::MAX; finish + 1];
    let mut queue = BinaryHeap::new();
    let first = state(start_cell.0, start_cell.1, start_direction);
    best[first] = 0;
    queue.push(Reverse((0u32, 0u32, first)));
    while let Some(Reverse((_, spent, current))) = queue.pop() {
        if current == finish {
            break;
        }
        if spent > best[current] {
            continue;
        }
        let (cell, heading) = (current / 5, current % 5);
        let (column, row) = (cell % columns, cell / columns);
        let here = at(column, row);
        if (column, row) == goal_cell {
            let offset = here - middle;
            let bend = cost(BEND_COST + (offset.x.abs() + offset.y.abs()) * CENTER_PULL);
            let turn = if arrival != FREE && heading != FREE && heading != arrival { bend } else { 0 };
            if spent + turn < best[finish] {
                best[finish] = spent + turn;
                previous[finish] = current;
                queue.push(Reverse((spent + turn, spent + turn, finish)));
            }
        }
        for (direction, (dx, dy)) in DIRECTIONS.iter().enumerate() {
            // 不能原地掉头
            if heading != FREE && direction == (heading + 2) % 4 {
                continue;
            }
            let (next_column, next_row) = (column as i32 + dx, row as i32 + dy);
            if next_column < 0 || next_row < 0 || next_column >= columns as i32 || next_row >= rows as i32 {
                continue;
            }
            let (next_column, next_row) = (next_column as usize, next_row as usize);
            let there = at(next_column, next_row);
            if !open(here, there) {
                continue;
            }
            let mut step = cost((there - here).length());
            if heading != FREE && direction != heading {
                let offset = here - middle;
                step += cost(BEND_COST + (offset.x.abs() + offset.y.abs()) * CENTER_PULL);
            }
            let next = state(next_column, next_row, direction);
            if spent + step < best[next] {
                best[next] = spent + step;
                previous[next] = current;
                let remaining = cost((goal.x - there.x).abs() + (goal.y - there.y).abs());
                queue.push(Reverse((spent + step + remaining, spent + step, next)));
            }
        }
    }
    if best[finish] == u32::MAX {
        return None;
    }
    let mut path = Vec::new();
    let mut current = previous[finish];
    while current != usize::MAX {
        let cell = current / 5;
        path.push(at(cell % columns, cell / columns));
        current = previous[current];
    }
    path.reverse();
    Some(path)
}

/// 从 start 到 end 的折线。obstacles 是要绕开的其他形状（不含两端连着的那两个）。
pub fn elbow(start: End, end: End, obstacles: &[Rect]) -> Vec<Vec2> {
    let reach = Rect::from_corners(start.point, end.point).expanded(SEARCH_MARGIN);
    let mut nearby: Vec<Rect> = obstacles.iter().copied().filter(|rect| rect.intersects(reach)).collect();
    let middle = start.point.lerp(end.point, 0.5);
    nearby.sort_by(|a, b| (a.center() - middle).length().total_cmp(&(b.center() - middle).length()));
    nearby.truncate(MAX_OBSTACLES);
    let own: Vec<Rect> = [start.shape, end.shape].into_iter().flatten().collect();

    let attempt = |clearance: f32, others: &[Rect]| {
        let (from, to) = (exit(start, clearance), exit(end, clearance));
        let boxes: Vec<Rect> = own.iter().chain(others).map(|rect| rect.expanded(clearance)).collect();
        search(from, to, &boxes).map(|path| {
            let mut points = vec![start.point];
            points.extend(path);
            points.push(end.point);
            simplify(&points)
        })
    };
    // 间距从大到小试：找到的路不比更小间距的路贵太多就用它，否则换小的。
    // 自己连自己的线整条都是绕着形状走的，间距越小越“省”，但缩成一个小环看不清，用大间距的
    let looped = start.shape.is_some() && start.shape == end.shape;
    let mut chosen: Option<(Vec<Vec2>, f32)> = None;
    for clearance in CLEARANCES {
        let Some(points) = attempt(clearance, &nearby) else {
            continue;
        };
        let price = cost(&points);
        match &chosen {
            None => chosen = Some((points, price)),
            Some((_, best)) if *best - price > DETOUR_SLACK.max(price * DETOUR_RATIO) => chosen = Some((points, price)),
            Some(_) => {}
        }
        // 已经是最省的走法（直着过去，或者只拐必要的弯），不用再试小的
        let (_, best) = chosen.as_ref().expect("just set");
        if looped || *best <= ideal(start, end) + DETOUR_SLACK {
            break;
        }
    }
    if let Some((points, _)) = chosen {
        return points;
    }
    // 实在绕不开别的形状时，至少不从两端的形状里穿过去
    if let Some(points) = attempt(CLEARANCES[CLEARANCES.len() - 1], &[]) {
        return points;
    }
    let (from, direction) = exit(start, 0.);
    simplify(&plain(from, direction, end.point))
}

/// 自己连自己的线：从右边出去，绕到上面，从上边回来。reach 是往外伸多远，每段都至少这么长，
/// 两头放得下箭头、菱形这些标记，线上的字也不会压在形状上。
pub fn self_loop(area: Rect, reach: f32) -> Vec<Vec2> {
    let (right, top) = (area.right(), area.y);
    let (out, back) = (area.y + area.h.min(reach * 2.) / 2., right - area.w.min(reach * 2.) / 2.);
    vec![vec2(right, out), vec2(right + reach, out), vec2(right + reach, top - reach), vec2(back, top - reach), vec2(back, top)]
}

/// 一条折线的代价：长度加上拐弯，和找路时的算法一样。
fn cost(points: &[Vec2]) -> f32 {
    let length: f32 = points.windows(2).map(|pair| (pair[1] - pair[0]).length()).sum();
    length + BEND_COST * points.len().saturating_sub(2) as f32
}

/// 两端之间最省的走法大概多少：横竖距离加上两次拐弯（端点不对齐时一般要拐两次）。
fn ideal(start: End, end: End) -> f32 {
    let gap = end.point - start.point;
    let aligned = gap.x.abs() < SAME_LINE || gap.y.abs() < SAME_LINE;
    gap.x.abs() + gap.y.abs() + if aligned { 0. } else { BEND_COST * 2. }
}

/// 线段和矩形的内部有没有交集。
fn crosses(a: Vec2, b: Vec2, rect: Rect) -> bool {
    let (low, high) = (vec2(rect.x + 1., rect.y + 1.), vec2(rect.right() - 1., rect.bottom() - 1.));
    if low.x >= high.x || low.y >= high.y {
        return false;
    }
    let delta = b - a;
    let (mut enter, mut leave) = (0f32, 1f32);
    for (start, change, min, max) in [(a.x, delta.x, low.x, high.x), (a.y, delta.y, low.y, high.y)] {
        if change.abs() < f32::EPSILON {
            if start <= min || start >= max {
                return false;
            }
            continue;
        }
        let (first, second) = ((min - start) / change, (max - start) / change);
        enter = enter.max(first.min(second));
        leave = leave.min(first.max(second));
    }
    enter < leave
}

/// 这条线有没有从某个障碍里穿过去。
pub fn blocked(points: &[Vec2], obstacles: &[Rect]) -> bool {
    points.windows(2).any(|pair| obstacles.iter().any(|rect| crosses(pair[0], pair[1], *rect)))
}

/// 是不是每一段都横平竖直。
pub fn orthogonal(points: &[Vec2]) -> bool {
    points.windows(2).all(|pair| (pair[0].x - pair[1].x).abs() < SAME_LINE || (pair[0].y - pair[1].y).abs() < SAME_LINE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn free(x: f32, y: f32) -> End {
        End { point: vec2(x, y), shape: None }
    }

    fn bends(points: &[Vec2]) -> usize {
        points.len().saturating_sub(2)
    }

    #[test]
    fn aligned_ends_are_joined_by_one_straight_segment() {
        let left = rect(0., 0., 100., 60.);
        let right = rect(300., 0., 100., 60.);
        let points = elbow(
            End { point: vec2(100., 30.), shape: Some(left) },
            End { point: vec2(300., 30.), shape: Some(right) },
            &[],
        );
        assert_eq!(points, vec![vec2(100., 30.), vec2(300., 30.)]);
    }

    #[test]
    fn offset_ends_bend_twice_in_the_middle() {
        let left = rect(0., 0., 100., 60.);
        let right = rect(300., 200., 100., 60.);
        let points = elbow(
            End { point: vec2(100., 30.), shape: Some(left) },
            End { point: vec2(300., 230.), shape: Some(right) },
            &[],
        );
        assert!(orthogonal(&points), "{points:?}");
        assert_eq!(bends(&points), 2, "{points:?}");
        assert_eq!(points[1], vec2(200., 30.));
        assert_eq!(points[2], vec2(200., 230.));
    }

    #[test]
    fn a_side_exit_into_a_top_entry_needs_one_bend() {
        let left = rect(0., 0., 100., 60.);
        let below = rect(300., 200., 100., 60.);
        let points = elbow(
            End { point: vec2(100., 30.), shape: Some(left) },
            End { point: vec2(350., 200.), shape: Some(below) },
            &[],
        );
        assert_eq!(points, vec![vec2(100., 30.), vec2(350., 30.), vec2(350., 200.)]);
    }

    #[test]
    fn the_line_goes_around_a_shape_in_the_way() {
        let left = rect(0., 0., 100., 60.);
        let right = rect(400., 0., 100., 60.);
        let wall = rect(220., -100., 60., 200.);
        let points = elbow(
            End { point: vec2(100., 30.), shape: Some(left) },
            End { point: vec2(400., 30.), shape: Some(right) },
            &[wall],
        );
        assert!(orthogonal(&points), "{points:?}");
        assert!(!blocked(&points, &[wall]), "{points:?}");
        assert!(blocked(&[vec2(100., 30.), vec2(400., 30.)], &[wall]));
        // 从下面绕过去比从上面近
        assert!(points.iter().any(|point| point.y > 100.), "{points:?}");
    }

    #[test]
    fn it_leaves_and_enters_shapes_at_right_angles() {
        let top = rect(0., 0., 100., 60.);
        let bottom = rect(0., 200., 100., 60.);
        // 都从右边出入：出去、往下、回来
        let points = elbow(
            End { point: vec2(100., 30.), shape: Some(top) },
            End { point: vec2(100., 230.), shape: Some(bottom) },
            &[],
        );
        assert!(orthogonal(&points), "{points:?}");
        assert_eq!(points.len(), 4, "{points:?}");
        assert!(points[1].x > 100. && points[1].y == 30., "{points:?}");
        assert!(points[2].x > 100. && points[2].y == 230., "{points:?}");
    }

    #[test]
    fn a_free_end_is_reached_without_a_stub() {
        let shape = rect(0., 0., 100., 60.);
        let points = elbow(End { point: vec2(50., 60.), shape: Some(shape) }, free(50., 200.), &[]);
        assert_eq!(points, vec![vec2(50., 60.), vec2(50., 200.)]);
        let points = elbow(free(0., 0.), free(120., 80.), &[]);
        assert!(orthogonal(&points) && bends(&points) == 1, "{points:?}");
    }

    #[test]
    fn crowded_shapes_still_get_a_line() {
        // 两个形状几乎贴在一起，中间放不下正常的间距
        let left = rect(0., 0., 100., 60.);
        let right = rect(106., 100., 100., 60.);
        let points = elbow(
            End { point: vec2(100., 30.), shape: Some(left) },
            End { point: vec2(106., 130.), shape: Some(right) },
            &[],
        );
        assert!(orthogonal(&points), "{points:?}");
        assert_eq!(points.first(), Some(&vec2(100., 30.)));
        assert_eq!(points.last(), Some(&vec2(106., 130.)));
    }

    #[test]
    fn close_shapes_are_joined_directly_instead_of_around() {
        // 上下两个形状只隔 60，正常的间距两头加起来放不下：贴近一点直接连，不要绕一大圈
        let top = rect(380., 280., 220., 112.);
        let bottom = rect(337.5, 452., 76., 44.);
        let points = elbow(
            End { point: vec2(489., 392.), shape: Some(top) },
            End { point: vec2(375.5, 452.), shape: Some(bottom) },
            &[],
        );
        assert!(orthogonal(&points), "{points:?}");
        assert_eq!(points.len(), 4, "{points:?}");
        assert!(points.iter().all(|point| point.y >= 392. && point.y <= 452.), "{points:?}");
    }

    #[test]
    fn a_loop_back_onto_the_same_shape_keeps_its_distance() {
        let shape = rect(0., 0., 180., 120.);
        let points = elbow(End { point: vec2(180., 20.), shape: Some(shape) }, End { point: vec2(140., 0.), shape: Some(shape) }, &[]);
        assert!(orthogonal(&points), "{points:?}");
        assert!(points.iter().any(|point| point.x >= 180. + CLEARANCES[0]) && points.iter().any(|point| point.y <= -CLEARANCES[0]), "{points:?}");
    }

    #[test]
    fn simplify_drops_points_on_a_straight_run() {
        let points = [vec2(0., 0.), vec2(5., 0.), vec2(5., 0.), vec2(10., 0.), vec2(10., 8.)];
        assert_eq!(simplify(&points), vec![vec2(0., 0.), vec2(10., 0.), vec2(10., 8.)]);
    }
}
