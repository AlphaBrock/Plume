//! 拖动、新建、缩放时按住 Ctrl，和旁边的元素对齐：找最近的边和中线吸过去，并给出参考线。

use std::collections::HashSet;

use crate::whiteboard::core::model::{Element, Kind, Rect, Vec2, vec2};

use super::{ALIGN_TOLERANCE, Editor, Snap};

/// 坐标差这么多以内算对齐了
const SAME: f32 = 0.05;

/// 一个范围在横向或纵向上能对齐的三个位置：两条边和中线。
fn marks(area: Rect, vertical: bool) -> [f32; 3] {
    let (start, extent) = if vertical { (area.y, area.h) } else { (area.x, area.w) };
    [start, start + extent / 2., start + extent]
}

/// values 里离某个可对齐位置最近的，要挪多少才对上。离得都太远时不挪。
fn nudge(values: &[f32], others: &[Rect], vertical: bool, reach: f32) -> f32 {
    let mut best = reach;
    let mut offset = 0.;
    for mark in others.iter().flat_map(|other| marks(*other, vertical)) {
        for value in values {
            let away = mark - value;
            if away.abs() < best {
                (best, offset) = (away.abs(), away);
            }
        }
    }
    offset
}

/// 对齐以后的参考线：每条都从 area 连到所有对齐的元素。
fn guides(area: Rect, values: &[f32], others: &[Rect], vertical: bool, lines: &mut Vec<(Vec2, Vec2)>) {
    for value in values {
        let mut reached: Option<Rect> = None;
        for other in others {
            if marks(*other, vertical).iter().any(|mark| (mark - value).abs() < SAME) {
                reached = Some(reached.map_or(*other, |all| all.union(*other)));
            }
        }
        if let Some(all) = reached.map(|all| all.union(area)) {
            lines.push(match vertical {
                true => (vec2(all.x, *value), vec2(all.right(), *value)),
                false => (vec2(*value, all.y), vec2(*value, all.bottom())),
            });
        }
    }
}

impl Editor {
    /// 按下时记住可以对齐的东西：看得见的、不在 moving 里的元素，编组算一整块。连线、笔迹和评论不参与。
    pub(super) fn collect_aligners(&mut self, moving: &[String]) {
        let moving: HashSet<&str> = super::id_set(moving);
        let seen = (self.viewport != Vec2::default())
            .then(|| Rect::from_corners(self.camera.to_scene(Vec2::default()), self.camera.to_scene(self.viewport)));
        let mut found: Vec<Rect> = Vec::new();
        let mut groups: Vec<(&str, Rect)> = Vec::new();
        for element in self.elements.iter().filter(|element| !moving.contains(element.id.as_str())) {
            let area = element.aabb();
            if element.kind == Kind::Comment || seen.is_some_and(|seen| !seen.intersects(area)) {
                continue;
            }
            match element.groups.last() {
                Some(group) => match groups.iter_mut().find(|(id, _)| id == group) {
                    Some((_, all)) => *all = all.union(area),
                    None => groups.push((group, area)),
                },
                None if element.kind.has_points() => {}
                None => found.push(area),
            }
        }
        found.extend(groups.into_iter().map(|(_, area)| area));
        self.aligners = found;
    }

    /// 整块拖到 area 时要再挪多少才和旁边对齐，参考线放进 snap。
    pub(super) fn align_area(&mut self, area: Rect) -> Vec2 {
        let reach = self.reach(ALIGN_TOLERANCE);
        let offset = vec2(
            nudge(&marks(area, false), &self.aligners, false, reach),
            nudge(&marks(area, true), &self.aligners, true, reach),
        );
        let area = Rect { x: area.x + offset.x, y: area.y + offset.y, ..area };
        self.show_guides(area, &marks(area, false), &marks(area, true));
        offset
    }

    /// 拖一条边或一个角时，角落在哪里才和旁边对齐。axes 是横向、纵向各自动不动。
    pub(super) fn align_corner(&self, corner: Vec2, axes: (bool, bool)) -> Vec2 {
        let reach = self.reach(ALIGN_TOLERANCE);
        let offset = |moves: bool, value: f32, vertical: bool| if moves { nudge(&[value], &self.aligners, vertical, reach) } else { 0. };
        corner + vec2(offset(axes.0, corner.x, false), offset(axes.1, corner.y, true))
    }

    /// 显示 area 的这几个横坐标、纵坐标和旁边对齐的参考线。
    pub(super) fn show_guides(&mut self, area: Rect, xs: &[f32], ys: &[f32]) {
        let mut lines = Vec::new();
        guides(area, xs, &self.aligners, false, &mut lines);
        guides(area, ys, &self.aligners, true, &mut lines);
        self.snap = (!lines.is_empty()).then(|| Snap { guides: lines, ..Snap::default() });
    }

    /// 元素拖到一半的样子要不要对齐：转过的、保持比例的不管。
    pub(super) fn can_align(element: &Element, keep_ratio: bool) -> bool {
        element.angle == 0. && !keep_ratio && element.kind != Kind::Text
    }
}
