//! 演示时的画笔、激光笔和橡皮擦，复用白板：
//! - 画笔的一笔就是白板的笔迹元素（`Kind::Draw`）：采样、磨圆（相邻两点中点连二次曲线）、线宽比例、橡皮擦的命中测试都和白板一样；
//! - 激光笔的采样间距、淡出时长、按笔分段和尖尾轨迹的形状（[`laser_shape`](crate::whiteboard::render::laser_shape)）用白板那一套。
//!
//! 白板把这些画进位图；演示时位图要盖满整页，每动一下鼠标就重画、重新上传一整张，笔迹一长就跟不上手。
//! 所以这里只管数据，画由放映层交给 GPUI 直接画矢量路径（描边轮廓和白板同一个 tiny-skia 描边算法），每帧几乎不花时间。
//!
//! 坐标都是设计画布单位（按 1280×720 基准等比缩放，铺满当前窗口）。笔迹按「内容坐标」存：长页滚动时笔迹跟着内容走；
//! 激光笔是一闪而过的，按画布坐标存。笔迹只在这次放映里有，不写进文档，退出就没了。

use std::collections::HashMap;
use std::time::Instant;

use crate::whiteboard::core::model::{Color, Element, Kind, Style, Vec2, vec2};
use crate::whiteboard::render::cursor::ToolCursor;
use crate::whiteboard::render::rough::DRAW_WIDTH_RATIO;
use crate::whiteboard::session::{LASER_LIFE, LASER_SPACING, LaserPoint, laser_strokes};

/// 放映时鼠标左键做什么
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum PresentTool {
    /// 单击翻页
    #[default]
    Pointer,
    Pen,
    Laser,
    Eraser,
}

impl PresentTool {
    /// 鼠标指针：和白板同一套工具光标（画笔、激光笔、橡皮擦的图标），指针工具用系统箭头
    pub(in crate::workspace) fn cursor(self) -> Option<ToolCursor> {
        match self {
            PresentTool::Pointer => None,
            PresentTool::Pen => Some(ToolCursor::Pencil),
            PresentTool::Laser => Some(ToolCursor::Laser),
            PresentTool::Eraser => Some(ToolCursor::Eraser),
        }
    }
}

/// 画笔颜色和粗细（白板笔迹实际线宽是 `stroke_width` 的 `DRAW_WIDTH_RATIO` 倍，这里是 4 个设计单位）
pub(in crate::workspace) const PEN_COLOR: Color = Color(0xe0, 0x2f, 0x2f);
const PEN_WIDTH: f32 = 2.0;
/// 画出来的线宽（设计单位）
pub(in crate::workspace) const PEN_LINE: f32 = PEN_WIDTH * DRAW_WIDTH_RATIO;
/// 画笔相邻采样点至少隔多远（屏幕像素）
const PEN_SPACING: f32 = 1.5;
/// 橡皮擦碰到笔迹的距离（设计单位）
const ERASE_REACH: f32 = 10.0;

#[derive(Default)]
pub(in crate::workspace) struct Ink {
    pub(in crate::workspace) tool: PresentTool,
    /// 每页画完的笔迹
    strokes: HashMap<usize, Vec<Element>>,
    /// 正在画的一笔和它所在的页
    drawing: Option<(usize, Element)>,
    erasing: bool,
    laser: Vec<LaserPoint>,
    pub(in crate::workspace) laser_down: bool,
    pub(in crate::workspace) laser_ticking: bool,
    next_id: u64,
}

impl Ink {
    /// 有没有按着鼠标在画、擦或者打激光
    pub(in crate::workspace) fn busy(&self) -> bool {
        self.drawing.is_some() || self.erasing || self.laser_down
    }

    pub(in crate::workspace) fn set_tool(&mut self, tool: PresentTool) {
        self.finish();
        self.tool = tool;
    }

    /// 松开鼠标（或者翻页、换工具）：正在画的一笔收进这一页
    pub(in crate::workspace) fn finish(&mut self) {
        if let Some((slide, element)) = self.drawing.take() {
            self.strokes.entry(slide).or_default().push(element);
        }
        self.erasing = false;
        self.laser_down = false;
    }

    pub(in crate::workspace) fn pen_down(&mut self, slide: usize, at: Vec2) {
        self.finish();
        self.next_id += 1;
        let style = Style { stroke: PEN_COLOR, stroke_width: PEN_WIDTH, roughness: 0, opacity: 100, ..Style::default() };
        // 白板的笔迹元素自带起笔那一点（点相对元素原点）
        let element = Element::new(Kind::Draw, format!("present-ink-{}", self.next_id), self.next_id as u32, style, at);
        self.drawing = Some((slide, element));
    }

    /// 画笔拖到 `at`；`scale` 是画布缩放（一个设计单位多少屏幕像素）。加了点就返回 true
    pub(in crate::workspace) fn pen_move(&mut self, at: Vec2, scale: f32) -> bool {
        let Some((_, element)) = self.drawing.as_mut() else { return false };
        let next = at - vec2(element.x, element.y);
        let far_enough = element.points.last().is_none_or(|last| (next - *last).length() >= PEN_SPACING / scale);
        if far_enough {
            element.points.push(next);
            element.refresh_size();
        }
        far_enough
    }

    /// 擦掉这一页上碰到 `at` 的笔迹，擦到了就返回 true
    pub(in crate::workspace) fn erase_at(&mut self, slide: usize, at: Vec2) -> bool {
        self.erasing = true;
        let Some(strokes) = self.strokes.get_mut(&slide) else { return false };
        let before = strokes.len();
        strokes.retain(|stroke| !stroke.hit(at, ERASE_REACH));
        strokes.len() != before
    }

    /// 清掉这一页的笔迹，有东西可清就返回 true
    pub(in crate::workspace) fn clear_slide(&mut self, slide: usize) -> bool {
        let drawing_here = self.drawing.as_ref().is_some_and(|(s, _)| *s == slide);
        if drawing_here {
            self.drawing = None;
        }
        self.strokes.remove(&slide).is_some_and(|s| !s.is_empty()) || drawing_here
    }

    /// 文档重新分页后页码对不上了：笔迹全部清掉
    pub(in crate::workspace) fn clear_all(&mut self) {
        self.strokes.clear();
        self.drawing = None;
    }

    /// 这一页要画的笔迹（含正在画的那一笔），每笔是内容坐标下的采样点
    pub(in crate::workspace) fn pen_paths(&self, slide: usize) -> Vec<Vec<Vec2>> {
        let live = self.drawing.iter().filter(|(s, _)| *s == slide).map(|(_, e)| e);
        self.strokes
            .get(&slide)
            .into_iter()
            .flatten()
            .chain(live)
            .map(|e| e.points.iter().map(|p| *p + vec2(e.x, e.y)).collect())
            .collect()
    }

    /// 激光笔采样一个点（画布坐标）；和上一个点太近就不加。加了就返回 true
    pub(in crate::workspace) fn laser_point(&mut self, at: Vec2, start: bool, scale: f32) -> bool {
        if !start && self.laser.last().is_some_and(|last| (last.at - at).length() < LASER_SPACING / scale) {
            return false;
        }
        self.laser.push(LaserPoint { at, born: Instant::now(), start });
        true
    }

    /// 删掉过期的激光点；返回激光还要不要接着刷新
    pub(in crate::workspace) fn prune_laser(&mut self, now: Instant) -> bool {
        self.laser.retain(|p| now.duration_since(p.born) < LASER_LIFE);
        self.laser_down || !self.laser.is_empty()
    }

    /// 要画的激光轨迹：按笔分开，每点带浓淡（画布坐标）
    pub(in crate::workspace) fn laser_trails(&self, now: Instant) -> Vec<Vec<(Vec2, f32)>> {
        laser_strokes(&self.laser, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strokes_belong_to_their_slide_and_the_eraser_removes_whole_strokes() {
        let mut ink = Ink::default();
        ink.pen_down(0, vec2(100., 100.));
        assert!(ink.pen_move(vec2(200., 100.), 1.0));
        ink.finish();
        ink.pen_down(0, vec2(100., 300.));
        ink.pen_move(vec2(200., 300.), 1.0);
        ink.finish();
        ink.pen_down(1, vec2(100., 100.));
        ink.pen_move(vec2(200., 100.), 1.0);
        ink.finish();
        assert_eq!(ink.strokes[&0].len(), 2);

        // 擦第 0 页上面那笔，第 1 页同位置的那笔不受影响
        assert!(ink.erase_at(0, vec2(150., 102.)));
        assert_eq!(ink.strokes[&0].len(), 1);
        assert_eq!(ink.strokes[&1].len(), 1);
        assert!(!ink.erase_at(0, vec2(600., 600.)));

        assert!(ink.clear_slide(0));
        assert!(!ink.clear_slide(0));
        assert_eq!(ink.strokes[&1].len(), 1);
    }

    #[test]
    fn dense_samples_are_skipped_by_screen_distance() {
        let mut ink = Ink::default();
        ink.pen_down(0, vec2(0., 0.));
        // 画布放大 2 倍时 1 个设计单位就是 2 个屏幕像素，够远
        assert!(ink.pen_move(vec2(1., 0.), 2.0));
        assert!(!ink.pen_move(vec2(1.2, 0.), 2.0));
        assert!(ink.laser_point(vec2(0., 0.), true, 1.0));
        assert!(!ink.laser_point(vec2(0.5, 0.), false, 1.0));
        assert!(ink.laser_point(vec2(5., 0.), false, 1.0));
    }

    #[test]
    fn switching_tools_finishes_the_stroke_in_progress() {
        let mut ink = Ink::default();
        ink.set_tool(PresentTool::Pen);
        ink.pen_down(2, vec2(10., 10.));
        ink.pen_move(vec2(50., 50.), 1.0);
        assert!(ink.busy());
        ink.set_tool(PresentTool::Laser);
        assert!(!ink.busy());
        assert_eq!(ink.strokes[&2].len(), 1);
    }
}
