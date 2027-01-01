//! 连线吸附形状、跟着形状走、折线绕路，以及元素属于哪个画框。

use std::collections::HashMap;

use crate::whiteboard::core::elbow;
use crate::whiteboard::core::model::{ArrowKind, Bind, Element, Form, Kind, LABEL_MIDDLE, Rect, Vec2};
use crate::whiteboard::core::route;

use super::{
    ALIGN_TOLERANCE, ANCHOR_REACH, Drag, Editor, REROUTE_REACH, SNAP_DISTANCE, SYNC_TOLERANCE, Snap,
    id_set,
};

impl Editor {
    // ---- 连线吸附和画框 ----

    /// 连线端点在 point 时应该落在哪里。靠近形状时吸到它的边上（优先四边中点），
    /// 否则和 other（连线的另一端）接近水平或垂直时对齐。exclude 是连线自己。
    pub(super) fn snap_end(&self, point: Vec2, exclude: &str, other: Option<Vec2>) -> (Vec2, Option<Bind>, Option<Snap>) {
        let near = self.reach(SNAP_DISTANCE);
        let target = self.elements.iter().rev().find(|element| {
            element.kind.can_bind() && element.id != exclude && element.aabb().expanded(near).contains(point)
        });
        if let Some(target) = target {
            let anchor = target
                .anchors()
                .into_iter()
                .min_by(|a, b| (*a - point).length().total_cmp(&(*b - point).length()))
                .filter(|anchor| (*anchor - point).length() <= self.reach(ANCHOR_REACH));
            let end = anchor.unwrap_or_else(|| target.nearest_on_outline(point));
            let bind = Bind {
                id: target.id.clone(),
                ratio: target.ratio_of(end),
            };
            let snap = Snap {
                target: Some(target.id.clone()),
                point: Some(end),
                guides: Vec::new(),
            };
            return (end, Some(bind), Some(snap));
        }
        let Some(other) = other else {
            return (point, None, None);
        };
        let tolerance = self.reach(ALIGN_TOLERANCE);
        let mut end = point;
        if (point.x - other.x).abs() <= tolerance {
            end.x = other.x;
        } else if (point.y - other.y).abs() <= tolerance {
            end.y = other.y;
        }
        if end == point {
            return (point, None, None);
        }
        let snap = Snap {
            target: None,
            point: None,
            guides: vec![(other, end)],
        };
        (end, None, Some(snap))
    }

    /// 折线要绕开的东西：能写字的形状、便签和图片。
    fn is_obstacle(kind: Kind) -> bool {
        kind.is_container() || kind == Kind::Image
    }

    /// 折线要绕开的形状：连着的那两个、把端点包在里面的大形状（比如当底板用的矩形）和细胞膜（线本来就要穿过它）不算。
    pub(super) fn elbow_obstacles(&self, element: &Element, ends: (Vec2, Vec2)) -> Vec<Rect> {
        let bound = |id: &str| [&element.start_bind, &element.end_bind].into_iter().flatten().any(|bind| bind.id == id);
        self.elements
            .iter()
            .filter(|other| Self::is_obstacle(other.kind) && other.form() != Some(Form::Membrane) && !bound(&other.id))
            .map(Element::aabb)
            .filter(|area| !area.contains(ends.0) && !area.contains(ends.1))
            .collect()
    }

    /// 连线两端现在的位置和连着的形状占的范围（形状找不到时当没连）。
    pub(super) fn line_ends(&self, element: &Element) -> (route::End, route::End) {
        let points = element.absolute_points();
        let shape = |bind: &Option<Bind>| {
            bind.as_ref().and_then(|bind| self.element(&bind.id)).filter(|target| target.kind.can_bind()).map(Element::aabb)
        };
        let start = route::End { point: points[0], shape: shape(&element.start_bind) };
        let end = route::End { point: points[points.len() - 1], shape: shape(&element.end_bind) };
        (start, end)
    }

    /// 连在形状上的线跟着形状走，形状没了连接也就断开；曲线补上中间的控制点；
    /// 折线在端点动了、被形状挡住或者正在拖的时候重新找路，手动调过的折线只让两端跟着动；
    /// 两端挪得一样多的（连同两头的形状一起拖走）整条平移，不改样子。
    pub(super) fn sync_bindings(&mut self) {
        let mut updates = Vec::new();
        let shapes: HashMap<&str, &Element> =
            self.elements.iter().filter(|element| element.kind.can_bind()).map(|element| (element.id.as_str(), element)).collect();
        let active = self.active();
        for (index, element) in self.elements.iter().enumerate() {
            if !element.kind.is_linear() || element.points.len() < 2 {
                continue;
            }
            let resolve = |bind: &Option<Bind>| {
                bind.as_ref().map(|bind| shapes.get(bind.id.as_str()).map(|target| (target.point_at(bind.ratio), target.aabb())))
            };
            let (start, end) = (resolve(&element.start_bind), resolve(&element.end_bind));
            let points = element.absolute_points();
            let ends = (start.flatten().map_or(points[0], |(point, _)| point), end.flatten().map_or(points[points.len() - 1], |(point, _)| point));
            let far = |a: Vec2, b: Vec2| (a - b).length() > SYNC_TOLERANCE;
            let moved = far(points[0], ends.0) || far(points[points.len() - 1], ends.1);
            let mut path = None;
            if element.is_elbow() && element.angle == 0. {
                let (start_shape, end_shape) = (start.flatten().map(|(_, shape)| shape), end.flatten().map(|(_, shape)| shape));
                let route_ends = (route::End { point: ends.0, shape: start_shape }, route::End { point: ends.1, shape: end_shape });
                let obstacles = self.elbow_obstacles(element, ends);
                let reroute = || route::elbow(route_ends.0, route_ends.1, &obstacles);
                if !element.fixed.is_empty() {
                    // 手动调过的折线不自己绕路，两端动了才跟着变。这次操作里两端动过时从操作开始前的样子算，
                    // 中途为了出形状绕出来的弯，形状挪回去就没了；两端挪得一样多是整条跟着平移
                    let old = self.before.iter().flatten().find(|old| old.id == element.id && old.is_elbow() && old.angle == 0. && !old.fixed.is_empty());
                    let old_points = old.map(Element::absolute_points);
                    let shifted = old_points.as_ref().is_some_and(|old| far(old[0], ends.0) || far(old[old.len() - 1], ends.1));
                    if moved || shifted {
                        let (base, fixed) = match (old_points, old) {
                            (Some(old_points), Some(old)) => {
                                let (delta, other) = (ends.0 - old_points[0], ends.1 - old_points[old_points.len() - 1]);
                                let shift = if far(delta, other) { Vec2::default() } else { delta };
                                (old_points.iter().map(|point| *point + shift).collect(), old.fixed.clone())
                            }
                            _ => (points.clone(), element.fixed.clone()),
                        };
                        let found = elbow::follow(&base, &fixed, route_ends.0, route_ends.1).unwrap_or_else(|| (reroute(), Vec::new()));
                        path = (found.0 != points || found.1 != element.fixed).then(|| {
                            // 重新找的路和原来的不是一回事，原来给字留的位置不算数了
                            let label_at = if found.1.is_empty() { LABEL_MIDDLE } else { element.label_at };
                            (found.0, found.1, label_at)
                        });
                    }
                } else if let Some((carried, label_at)) = self.carried(element, ends).filter(|(line, _)| !route::blocked(line, &obstacles)) {
                    let same = carried.iter().zip(&points).all(|(a, b)| !far(*a, *b)) && carried.len() == points.len();
                    path = (!same || element.label_at != label_at).then(|| (carried, Vec::new(), label_at));
                } else {
                    let reach = element.bounds().expanded(REROUTE_REACH);
                    let stale = moved
                        || !route::orthogonal(&points)
                        || active.contains(element.id.as_str())
                        || self.disturbed.iter().any(|area| area.intersects(reach))
                        || route::blocked(&points, &obstacles);
                    if stale {
                        let found = reroute();
                        path = (found != points).then_some((found, Vec::new(), LABEL_MIDDLE));
                    }
                }
            }
            let lost = (start == Some(None), end == Some(None));
            // 点着画的曲线还没画完时不自动弯，不然跟着鼠标的那个点就不是最后一个了
            let placing = matches!(&self.drag, Drag::Polyline { id } if *id == element.id);
            let straighten = element.style.arrow == ArrowKind::Curve && element.points.len() == 2 && !placing;
            if moved || path.is_some() || lost.0 || lost.1 || straighten {
                updates.push((index, ends, path, lost, straighten));
            }
        }
        let dragging = self.drag != Drag::None;
        for (index, ends, path, lost, bend) in updates {
            let element = &mut self.elements[index];
            if lost.0 {
                element.start_bind = None;
            }
            if lost.1 {
                element.end_bind = None;
            }
            element.bake_rotation();
            match path {
                Some((path, fixed, label_at)) => {
                    element.set_absolute_points(&path);
                    element.label_at = label_at;
                    element.fixed = fixed;
                    // 这次拖动里它会一直跟着变，不能再用缓存的画面
                    let id = element.id.clone();
                    if dragging && !self.followers.contains(&id) {
                        self.followers.push(id);
                    }
                }
                None => {
                    element.move_ends(ends.0, ends.1);
                    if bend {
                        element.bend();
                    }
                }
            }
        }
    }

    /// 这次操作里折线两端挪得一样多时，操作开始前的那条线整条平移过来的样子，和字在线上的位置。
    fn carried(&self, element: &Element, ends: (Vec2, Vec2)) -> Option<(Vec<Vec2>, f32)> {
        let old = self.before.iter().flatten().find(|old| old.id == element.id && old.is_elbow() && old.angle == 0. && old.fixed.is_empty())?;
        let points = old.absolute_points();
        let shift = ends.0 - points[0];
        let uneven = (shift - (ends.1 - points[points.len() - 1])).length() > SYNC_TOLERANCE;
        let dragged = matches!(&self.drag, Drag::Move { ids, .. } if ids.contains(&element.id));
        if uneven || !(dragged || shift.length() > SYNC_TOLERANCE) || !route::orthogonal(&points) {
            return None;
        }
        Some((points.iter().map(|point| *point + shift).collect(), old.label_at))
    }

    /// 元素的中心在哪个画框里就属于哪个画框，重叠时算最上面的那个。
    pub(super) fn refresh_frames(&mut self) {
        let frames: Vec<(String, Rect)> = self
            .elements
            .iter()
            .filter(|element| element.kind == Kind::Frame)
            .map(|frame| (frame.id.clone(), frame.bounds()))
            .collect();
        // 评论不属于哪个画框，画框复制、删除时不带上它
        for element in self.elements.iter_mut().filter(|element| !matches!(element.kind, Kind::Frame | Kind::Comment)) {
            let center = element.aabb().center();
            element.frame = frames.iter().rev().find(|(_, area)| area.contains(center)).map(|(id, _)| id.clone());
        }
    }

    /// 要移动的连线如果另一头连着不动的形状，就从那个形状上断开。
    pub(super) fn detach(&mut self, moving: &[String]) {
        let moving = id_set(moving);
        for element in self.elements.iter_mut().filter(|element| moving.contains(element.id.as_str())) {
            for bind in [&mut element.start_bind, &mut element.end_bind] {
                if bind.as_ref().is_some_and(|bind| !moving.contains(bind.id.as_str())) {
                    *bind = None;
                }
            }
        }
    }

    /// 拖动 ids 这些元素时会跟着变的连线：连在它们上面的，和从它们旁边经过的折线。
    pub(super) fn bound_to(&self, ids: &[String]) -> Vec<String> {
        let ids = id_set(ids);
        let moving: Vec<Rect> = self
            .elements
            .iter()
            .filter(|element| ids.contains(element.id.as_str()) && Self::is_obstacle(element.kind))
            .map(Element::aabb)
            .collect();
        self.elements
            .iter()
            .filter(|element| {
                let bound = [&element.start_bind, &element.end_bind].into_iter().flatten().any(|bind| ids.contains(bind.id.as_str()));
                let reach = element.bounds().expanded(REROUTE_REACH);
                bound || (element.is_elbow() && !ids.contains(element.id.as_str()) && moving.iter().any(|area| area.intersects(reach)))
            })
            .map(|element| element.id.clone())
            .collect()
    }

    /// 这次操作前后形状不一样的地方：动过的、新加的、删掉的形状各自占的范围。
    pub(super) fn changed_areas(before: &[Element], after: &[Element]) -> Vec<Rect> {
        fn shapes(elements: &[Element]) -> HashMap<&str, Rect> {
            elements.iter().filter(|element| Editor::is_obstacle(element.kind)).map(|element| (element.id.as_str(), element.aabb())).collect()
        }
        let (old, new) = (shapes(before), shapes(after));
        // 整个画布换掉了（打开文件）：新内容的连线原样留着
        if !old.keys().any(|id| new.contains_key(id)) {
            return Vec::new();
        }
        // 新加的形状不算：它真挡了路的话，被挡的折线自己会发现
        let moved = old.iter().filter(|(id, area)| new.get(*id) != Some(area));
        moved.flat_map(|(id, area)| [Some(*area), new.get(id).copied()]).flatten().collect()
    }
}
