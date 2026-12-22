//! 画布的全部操作：工具、选择、拖动、文字编辑、撤销。不依赖窗口，board.rs 只负责把事件转过来再把结果画出来。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::whiteboard::core::elbow;
use crate::whiteboard::codec::file;
use crate::whiteboard::core::layout;
pub use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::{COMMENT_COLOR, COMMENT_SIZE, Reply};
use crate::whiteboard::core::model::{
    ArrowKind, Bind, Head, Color, Element, FillStyle, Handle, Kind, LABEL_MIDDLE, Rect, STICKY_COLOR, STICKY_SIZE, Style,
    Picture, Vec2, handles_beside, inside_polygon, resized, rotation_toward, snap_direction, vec2,
};
use crate::whiteboard::core::route;
use crate::whiteboard::render::{Camera, extent, footprint};
use crate::whiteboard::render::rough::Rng;
use crate::whiteboard::core::text_edit::{self, TextEdit};

/// 以下距离都是屏幕像素，换算成画布单位时除以缩放比例
const HIT_TOLERANCE: f32 = 6.;
const HANDLE_REACH: f32 = 9.;
/// 编辑文字时点在文字周围这么远（屏幕像素）以内还算点在文字上，放光标而不是结束编辑
const TEXT_HIT_MARGIN: f32 = 8.;
const MIN_CREATE_SIZE: f32 = 4.;
const DRAW_SPACING: f32 = 1.5;
/// 套索至少圈出这么多个点才算一个范围
const LASSO_MIN_POINTS: usize = 3;
/// 油漆桶刚选上时用的颜色
const BUCKET_COLOR: Color = Color(0xa5, 0xd8, 0xff);
const FIT_PADDING: f32 = 48.;
const DUPLICATE_OFFSET: f32 = 12.;
/// 连线离形状多近开始吸附，离边的中点多近吸到中点上
const SNAP_DISTANCE: f32 = 14.;
const ANCHOR_REACH: f32 = 18.;
/// 连线接近水平或垂直时拉直
const ALIGN_TOLERANCE: f32 = 6.;
/// 拖折线的段时，按下后挪开这么远才开始动
const DRAG_THRESHOLD: f32 = 3.;
const SYNC_TOLERANCE: f32 = 0.01;
/// 插入的图片最多占窗口的多大一部分
const PICTURE_FIT: f32 = 0.6;
/// 导入、插入的新内容和已有内容之间至少留这么宽（画布单位）
const INSERT_GAP: f32 = 40.;
/// 形状在折线旁边这么近的地方动了，折线就重新找一次路
const REROUTE_REACH: f32 = 48.;
const HISTORY_LIMIT: usize = 50;
const ID_LENGTH: usize = 20;
const ID_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 30.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Hand,
    Create(Kind),
    Eraser,
    /// 套索：随手圈一块，圈里的元素选中，接着可以直接拖动
    Lasso,
    /// 油漆桶：点一下形状、便签或画框的里面，填上选好的颜色
    Bucket,
    /// 激光笔：画出来的轨迹过一会儿自己消失，不留在画布上。轨迹由窗口管
    Laser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Front,
    Forward,
    Backward,
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hover {
    Nothing,
    Element,
    /// 手柄和元素的角度，用来选鼠标指针的方向
    Handle(Handle, f32),
}

/// 连线在画的时候显示的定位标识。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snap {
    /// 连线靠近的形状，画出它的轮廓和四个连接点
    pub target: Option<String>,
    /// 松手后连线端点落在的位置
    pub point: Option<Vec2>,
    /// 和另一端对齐时的参考线
    pub guide: Option<(Vec2, Vec2)>,
}

#[derive(Debug, PartialEq)]
enum Drag {
    None,
    Pan { last: Vec2 },
    Create { id: String, origin: Vec2 },
    Draw { id: String },
    Move { last: Vec2, ids: Vec<String> },
    /// offset 是按下时鼠标到元素角的距离：手柄画在元素外面一点，不减掉的话一按下元素就会跳
    Resize { original: Box<Element>, horizontal: i8, vertical: i8, offset: Vec2 },
    Rotate { id: String },
    /// tail：拖的是终点。折线拖端点时中间的点数会变，终点的序号不能按下时记死
    Point { id: String, index: usize, tail: bool },
    /// 拖折线某一段中间的圆点。origin 是按下的位置，挪开一点才算开始拖，免得点一下就把这段固定了；
    /// index 是被拖的段现在在 points 里的序号（拖的时候前面可能多出或少掉几段）
    Segment { id: String, grab: elbow::Grab, origin: Vec2, started: bool, index: usize },
    /// 按住直线或曲线某段中间的圆点：挪开一点才在这里加一个拐点，接着变成拖这个点
    Insert { id: String, segment: usize, origin: Vec2 },
    /// 点着画多段线：已经点下的点固定，最后一个点跟着鼠标，再点一下加一个点
    Polyline { id: String },
    Marquee { origin: Vec2, current: Vec2, base: Vec<String> },
    Erase { ids: Vec<String> },
    Lasso { points: Vec<Vec2>, base: Vec<String> },
    /// 编辑文字时按住拖动选字
    Text,
}

pub struct Editor {
    pub elements: Vec<Element>,
    pub selected: Vec<String>,
    pub camera: Camera,
    pub tool: Tool,
    pub style: Style,
    pub editing: Option<TextEdit>,
    /// 按住空格时拖动是平移画布
    pub space: bool,
    drag: Drag,
    /// 一次操作开始前的元素。操作结束时有变化才记入撤销
    before: Option<Vec<Element>>,
    undo: Vec<Vec<Element>>,
    redo: Vec<Vec<Element>>,
    rng: Rng,
    measure: Measure,
    /// 鼠标最后的位置（画布坐标），粘贴到这里
    pointer: Vec2,
    pub snap: Option<Snap>,
    adjusting: bool,
    /// 新箭头两头的样子
    pub heads: (Option<Head>, Option<Head>),
    /// 新画框的默认名称，后面接序号。界面语言变了由窗口更新
    pub frame_label: String,
    /// 拖动时跟着动的连线，它们也不能用缓存的画面
    followers: Vec<String>,
    /// 今天的日期，新的便签和评论会记下来。编辑器不碰系统时间，由窗口填
    pub today: String,
    /// 油漆桶要填的颜色（None 是清掉背景）和填充方式
    pub bucket: (Option<Color>, FillStyle),
    /// 这次操作里形状动过的地方，经过附近的折线要重新找路
    disturbed: Vec<Rect>,
}

/// 按 id 查有没有，比在列表里一个个找快得多：全选几千个元素拖动时差别很大。
fn id_set(ids: &[String]) -> HashSet<&str> {
    ids.iter().map(String::as_str).collect()
}

impl Editor {
    pub fn new(measure: Measure, seed: u64) -> Self {
        Self {
            elements: Vec::new(),
            selected: Vec::new(),
            camera: Camera::default(),
            tool: Tool::Select,
            style: Style::default(),
            editing: None,
            space: false,
            drag: Drag::None,
            before: None,
            undo: Vec::new(),
            redo: Vec::new(),
            rng: Rng::new(seed),
            measure,
            pointer: Vec2::default(),
            snap: None,
            adjusting: false,
            heads: (None, Some(Head::Arrow)),
            frame_label: "Frame".into(),
            followers: Vec::new(),
            today: String::new(),
            bucket: (Some(BUCKET_COLOR), FillStyle::Solid),
            disturbed: Vec::new(),
        }
    }

    fn new_id(&mut self) -> String {
        (0..ID_LENGTH)
            .map(|_| ID_ALPHABET[(self.rng.next_u64() % ID_ALPHABET.len() as u64) as usize] as char)
            .collect()
    }

    fn new_seed(&mut self) -> u32 {
        // Excalidraw 的种子是 31 位正整数
        (self.rng.next_u64() >> 33) as u32 + 1
    }

    pub fn element(&self, id: &str) -> Option<&Element> {
        self.elements.iter().find(|element| element.id == id)
    }

    fn element_mut(&mut self, id: &str) -> Option<&mut Element> {
        self.elements.iter_mut().find(|element| element.id == id)
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selected.iter().any(|selected| selected == id)
    }

    pub fn selected_elements(&self) -> impl Iterator<Item = &Element> {
        let selected = id_set(&self.selected);
        self.elements.iter().filter(move |element| selected.contains(element.id.as_str()))
    }

    fn reach(&self, pixels: f32) -> f32 {
        pixels / self.camera.zoom
    }

    /// 最上面那个被点中的元素。
    fn hit(&self, point: Vec2) -> Option<&Element> {
        let tolerance = self.reach(HIT_TOLERANCE);
        // 评论浮在画布上面，由窗口自己管，画布上的工具碰不到
        self.elements
            .iter()
            .rev()
            .filter(|element| element.kind != Kind::Comment)
            .find(|element| element.hit(point, tolerance) || self.on_label(element, point))
    }

    /// 连线上写的字占的地方，没写字时是 None。
    fn label_area(&self, element: &Element) -> Option<Rect> {
        (element.kind.is_linear() && !element.text.is_empty()).then(|| layout::label_box(element, &layout::layout(element, self.measure), self.measure))
    }

    /// 点在连线上写的字上（字那里的线是断开的，也要能点中连线）。
    fn on_label(&self, element: &Element, point: Vec2) -> bool {
        if !element.kind.is_linear() || element.text.is_empty() {
            return false;
        }
        let local = point.rotated_around(element.center(), -element.angle);
        layout::label_box(element, &layout::layout(element, self.measure), self.measure).contains(local)
    }

    fn handle_at(&self, point: Vec2) -> Option<(&Element, Handle)> {
        let [id] = self.selected.as_slice() else {
            return None;
        };
        let element = self.element(id)?;
        let reach = self.reach(HANDLE_REACH);
        handles_beside(element, self.camera.zoom, self.label_area(element))
            .into_iter()
            .find(|(_, position)| (*position - point).length() <= reach)
            .map(|(handle, _)| (element, handle))
    }

    /// ids 连同它们所在的最外层编组里的其他元素：点中编组里的一个就是选中整组。
    fn with_groups(&self, mut ids: Vec<String>) -> Vec<String> {
        let chosen = id_set(&ids);
        let groups: HashSet<&str> = self
            .elements
            .iter()
            .filter(|element| chosen.contains(element.id.as_str()))
            .filter_map(|element| element.groups.last().map(String::as_str))
            .collect();
        if groups.is_empty() {
            return ids;
        }
        let added: Vec<String> = self
            .elements
            .iter()
            .filter(|element| element.groups.last().is_some_and(|group| groups.contains(group.as_str())))
            .filter(|element| !chosen.contains(element.id.as_str()))
            .map(|element| element.id.clone())
            .collect();
        ids.extend(added);
        ids
    }

    /// 选中的元素编成一组（Ctrl+G）：以后点中其中一个就是选中整组，一起拖动。
    pub fn group_selected(&mut self) {
        if self.selected.len() < 2 {
            return;
        }
        let group = self.new_id();
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                element.groups.push(group.clone());
            }
        });
    }

    /// 拆开选中的编组（Ctrl+Shift+G）：去掉最外面那一层，里面还有编组的照旧。
    pub fn ungroup_selected(&mut self) {
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                element.groups.pop();
            }
        });
    }

    /// 选中的元素里有没有编组：能不能拆开、能不能编组。
    pub fn grouping(&self) -> (bool, bool) {
        let selected: Vec<&Element> = self.selected_elements().collect();
        let outer: Vec<Option<&String>> = selected.iter().map(|element| element.groups.last()).collect();
        let one_group = outer.first().is_some_and(|first| first.is_some() && outer.iter().all(|group| group == first));
        (selected.len() >= 2 && !one_group, outer.iter().any(Option::is_some))
    }

    /// 选中的元素，加上选中的画框里面的元素。移动、复制、删除都按这个范围。
    fn grouped_ids(&self) -> Vec<String> {
        let selected = id_set(&self.selected);
        let inside = |element: &&Element| element.frame.as_ref().is_some_and(|frame| selected.contains(frame.as_str()));
        let added = self.elements.iter().filter(inside).filter(|element| !selected.contains(element.id.as_str()));
        self.selected.iter().cloned().chain(added.map(|element| element.id.clone())).collect()
    }

    /// 导出的范围：选中了元素时只导出选中的（连同画框里的），否则导出整个画布。
    /// 评论是给看画布的人留的话，不进导出的图片。
    pub fn export_set(&self) -> Vec<&Element> {
        let drawn = || self.elements.iter().filter(|element| element.kind != Kind::Comment);
        let ids = self.grouped_ids();
        let ids = id_set(&ids);
        let chosen: Vec<&Element> = drawn().filter(|element| ids.contains(element.id.as_str())).collect();
        if chosen.is_empty() { drawn().collect() } else { chosen }
    }

    // ---- 连线吸附和画框 ----

    /// 连线端点在 point 时应该落在哪里。靠近形状时吸到它的边上（优先四边中点），
    /// 否则和 other（连线的另一端）接近水平或垂直时对齐。exclude 是连线自己。
    fn snap_end(&self, point: Vec2, exclude: &str, other: Option<Vec2>) -> (Vec2, Option<Bind>, Option<Snap>) {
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
                guide: None,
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
            guide: Some((other, end)),
        };
        (end, None, Some(snap))
    }

    /// 折线要绕开的东西：能写字的形状、便签和图片。
    fn is_obstacle(kind: Kind) -> bool {
        kind.is_container() || kind == Kind::Image
    }

    /// 折线要绕开的形状：连着的那两个和把端点包在里面的大形状（比如当底板用的矩形）不算。
    fn elbow_obstacles(&self, element: &Element, ends: (Vec2, Vec2)) -> Vec<Rect> {
        let bound = |id: &str| [&element.start_bind, &element.end_bind].into_iter().flatten().any(|bind| bind.id == id);
        self.elements
            .iter()
            .filter(|other| Self::is_obstacle(other.kind) && !bound(&other.id))
            .map(Element::aabb)
            .filter(|area| !area.contains(ends.0) && !area.contains(ends.1))
            .collect()
    }

    /// 连线两端现在的位置和连着的形状占的范围（形状找不到时当没连）。
    fn line_ends(&self, element: &Element) -> (route::End, route::End) {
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
    fn sync_bindings(&mut self) {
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
    fn refresh_frames(&mut self) {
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
    fn detach(&mut self, moving: &[String]) {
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
    fn bound_to(&self, ids: &[String]) -> Vec<String> {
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
    fn changed_areas(before: &[Element], after: &[Element]) -> Vec<Rect> {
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

    /// 围住全部选中元素的框。
    pub fn selection_frame(&self) -> Option<Rect> {
        extent(self.selected_elements())
    }

    /// 选中的元素怎么画框：不在编组里的一个个画，编组里的整组画一个框（和 Excalidraw 一样），
    /// 不然一张表里每格字都框一下，框线横七竖八地穿过表格。
    pub fn selection_outlines(&self) -> (Vec<&Element>, Vec<Rect>) {
        let mut loose = Vec::new();
        let mut groups: Vec<(&String, Rect)> = Vec::new();
        for element in self.selected_elements() {
            match element.groups.last() {
                None => loose.push(element),
                Some(group) => match groups.iter_mut().find(|(id, _)| *id == group) {
                    Some((_, area)) => *area = area.union(element.aabb()),
                    None => groups.push((group, element.aabb())),
                },
            }
        }
        (loose, groups.into_iter().map(|(_, area)| area).collect())
    }

    pub fn hover(&self, screen: Vec2) -> Hover {
        let point = self.camera.to_scene(screen);
        // 拖着折线的段时，指针和高亮一直是这一段的，圆点离开鼠标底下也一样
        if let Drag::Segment { grab, index, .. } = &self.drag {
            return Hover::Handle(Handle::Segment(*index, grab.horizontal()), 0.);
        }
        if !self.selects() {
            return Hover::Nothing;
        }
        if let Some((element, handle)) = self.handle_at(point) {
            return Hover::Handle(handle, element.angle);
        }
        let inside = self.selection_frame().is_some_and(|frame| frame.contains(point));
        // 套索下只有已经选中的元素能直接拖，按在别的元素上是开始圈
        let grabbable = |element: &Element| self.tool == Tool::Select || self.is_selected(&element.id);
        if inside || self.hit(point).is_some_and(grabbable) { Hover::Element } else { Hover::Nothing }
    }

    /// 当前工具能不能选中和拖动元素：选择工具和套索。
    pub fn selects(&self) -> bool {
        matches!(self.tool, Tool::Select | Tool::Lasso)
    }

    /// 套索正在圈的范围。
    pub fn lasso(&self) -> Option<&[Vec2]> {
        match &self.drag {
            Drag::Lasso { points, .. } => Some(points),
            _ => None,
        }
    }

    pub fn is_panning(&self) -> bool {
        matches!(self.drag, Drag::Pan { .. })
    }

    pub fn is_dragging(&self) -> bool {
        self.drag != Drag::None
    }

    pub fn marquee(&self) -> Option<Rect> {
        match &self.drag {
            Drag::Marquee { origin, current, .. } => Some(Rect::from_corners(*origin, *current)),
            _ => None,
        }
    }

    /// 橡皮擦划过、松手后会删掉的元素。
    pub fn erasing(&self) -> &[String] {
        match &self.drag {
            Drag::Erase { ids } => ids,
            _ => &[],
        }
    }

    /// 正在被拖动或编辑的元素。其余元素这段时间不会变，画面可以复用。
    pub fn active(&self) -> HashSet<&str> {
        let mut active = id_set(&self.followers);
        active.extend(self.editing.as_ref().map(|edit| edit.id.as_str()));
        match &self.drag {
            Drag::Create { id, .. }
            | Drag::Draw { id }
            | Drag::Rotate { id }
            | Drag::Point { id, .. }
            | Drag::Segment { id, .. }
            | Drag::Insert { id, .. }
            | Drag::Polyline { id } => {
                active.insert(id);
            }
            Drag::Resize { original, .. } => {
                active.insert(&original.id);
            }
            Drag::Move { ids, .. } | Drag::Erase { ids } => active.extend(ids.iter().map(String::as_str)),
            _ => {}
        }
        active
    }

    // ---- 撤销 ----

    fn begin(&mut self) {
        if self.before.is_none() {
            self.before = Some(self.elements.clone());
        }
    }

    fn finish(&mut self) {
        let Some(before) = &self.before else {
            return;
        };
        self.disturbed = Self::changed_areas(before, &self.elements);
        self.sync_bindings();
        self.disturbed.clear();
        self.refresh_frames();
        let Some(before) = self.before.take() else {
            return;
        };
        if before != self.elements {
            self.undo.push(before);
            if self.undo.len() > HISTORY_LIMIT {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
    }

    /// 执行别的命令之前，先把手上没做完的事了结：拖到一半的当作在这里松手，点着画的线画完，
    /// 写着的字、正在调的透明度各自落定。每件事在撤销里仍是单独一步。平移画布不改内容，不打断。
    fn settle(&mut self) {
        if !matches!(self.drag, Drag::None | Drag::Pan { .. }) {
            self.pointer_up();
            self.finish_line();
        }
        self.commit_text();
        self.adjusting = false;
        self.finish();
    }

    fn change(&mut self, action: impl FnOnce(&mut Self)) {
        self.settle();
        self.begin();
        action(self);
        self.finish();
    }

    fn drop_missing_selection(&mut self) {
        let elements = &self.elements;
        self.selected.retain(|id| elements.iter().any(|element| element.id == *id));
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.settle();
        if let Some(previous) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.elements, previous));
            self.drop_missing_selection();
        }
    }

    pub fn redo(&mut self) {
        self.settle();
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.elements, next));
            self.drop_missing_selection();
        }
    }

    // ---- 鼠标 ----

    pub fn pointer_down(&mut self, screen: Vec2, button: Button, modifiers: Modifiers, clicks: usize) {
        let point = self.camera.to_scene(screen);
        self.pointer = point;
        if let Drag::Polyline { id } = &self.drag {
            let id = id.clone();
            if button == Button::Left {
                self.place_point(&id, point, modifiers, clicks);
            }
            return;
        }
        // 拖着的时候又按下另一个键：手上的事接着做，不管这个键
        if self.is_dragging() {
            return;
        }
        // 刚输过透明度、色号：先记成一步，别和接下来的拖动混在一起
        self.end_adjusting();
        let plain_left = button == Button::Left && !self.space && self.tool != Tool::Hand;
        if plain_left && self.text_down(point, modifiers, clicks) {
            return;
        }
        self.commit_text();
        if button == Button::Middle || (button == Button::Left && (self.tool == Tool::Hand || self.space)) {
            self.drag = Drag::Pan { last: screen };
            return;
        }
        if button != Button::Left {
            return;
        }
        match self.tool {
            Tool::Select => self.select_down(point, modifiers, clicks),
            Tool::Create(Kind::Text) => self.start_text(point),
            Tool::Create(Kind::Sticky) => self.start_sticky(point),
            // 评论由窗口接手：点一下弹出输入框，写完才调 add_comment
            Tool::Create(Kind::Comment) => {}
            Tool::Lasso => self.lasso_down(point, modifiers, clicks),
            Tool::Bucket => self.fill_at(point),
            Tool::Create(kind) => {
                self.begin();
                let (id, seed) = (self.new_id(), self.new_seed());
                let mut origin = point;
                let mut element = Element::new(kind, id.clone(), seed, self.style, point);
                if kind.is_linear() {
                    // 连线从形状上起笔时连在形状上
                    let (start, bind, _) = self.snap_end(point, &id, None);
                    origin = start;
                    (element.x, element.y) = (start.x, start.y);
                    element.start_bind = bind;
                }
                match kind {
                    Kind::Arrow => (element.start_head, element.end_head) = self.heads,
                    Kind::Frame => {
                        let count = self.elements.iter().filter(|element| element.kind == Kind::Frame).count();
                        element.text = format!("{} {}", self.frame_label, count + 1);
                        element.style = Style::default();
                    }
                    _ => {}
                }
                self.elements.push(element);
                self.selected.clear();
                self.drag = if kind == Kind::Draw { Drag::Draw { id } } else { Drag::Create { id, origin } };
            }
            Tool::Eraser => {
                self.begin();
                self.drag = Drag::Erase { ids: Vec::new() };
                self.erase_at(point);
            }
            Tool::Hand | Tool::Laser => {}
        }
    }

    /// 套索：按在已经选中的元素或它的手柄上是拖动和缩放，按在别处开始圈新的范围。
    fn lasso_down(&mut self, point: Vec2, modifiers: Modifiers, clicks: usize) {
        let on_selection = self.handle_at(point).is_some()
            || self.selection_frame().is_some_and(|frame| frame.contains(point))
            || self.hit(point).is_some_and(|element| self.is_selected(&element.id));
        if on_selection && !modifiers.shift {
            self.select_down(point, modifiers, clicks);
            return;
        }
        if !modifiers.shift {
            self.selected.clear();
        }
        self.drag = Drag::Lasso {
            points: vec![point],
            base: self.selected.clone(),
        };
    }

    /// 圈里的元素：元素上取几个点，过半在圈里就算。
    fn lassoed(&self, outline: &[Vec2]) -> Vec<String> {
        if outline.len() < LASSO_MIN_POINTS {
            return Vec::new();
        }
        self.elements
            .iter()
            .filter(|element| element.kind != Kind::Comment)
            .filter(|element| {
                let probes = element.probes();
                let inside = probes.iter().filter(|point| inside_polygon(**point, outline)).count();
                inside * 2 > probes.len()
            })
            .map(|element| element.id.clone())
            .collect()
    }

    /// 油漆桶：给点中的那块地方填上颜色。形状和便签在前，画框最后，
    /// 这样点画框里的形状填的是形状，点空的地方才是画框。
    fn fill_at(&mut self, point: Vec2) {
        let inside = |element: &&Element| element.kind.is_fillable() && element.encloses(point);
        let target = self
            .elements
            .iter()
            .rev()
            .filter(|element| element.kind != Kind::Frame)
            .find(inside)
            .or_else(|| self.elements.iter().rev().find(inside))
            .map(|element| element.id.clone());
        let Some(id) = target else {
            return;
        };
        let (color, fill) = self.bucket;
        self.change(|editor| {
            if let Some(element) = editor.element_mut(&id) {
                element.style.background = color;
                // 便签是一张纸，只有实心一种
                if element.kind != Kind::Sticky {
                    element.style.fill = fill;
                }
            }
        });
    }

    fn select_down(&mut self, point: Vec2, modifiers: Modifiers, clicks: usize) {
        if let Some((element, handle)) = self.handle_at(point) {
            let original = element.clone();
            let id = original.id.clone();
            if let Handle::Segment(index, _) = handle {
                self.segment_down(&original, index, clicks, point);
                return;
            }
            self.begin();
            self.drag = match handle {
                Handle::Resize(horizontal, vertical) => {
                    let bounds = original.bounds();
                    let corner = vec2(horizontal as f32 * bounds.w / 2., vertical as f32 * bounds.h / 2.);
                    let offset = bounds.center() + corner.rotated(original.angle) - point;
                    Drag::Resize { original: Box::new(original), horizontal, vertical, offset }
                }
                Handle::Rotate => Drag::Rotate { id: original.id.clone() },
                Handle::Segment(..) => Drag::None,
                Handle::Insert(segment) => Drag::Insert { id: id.clone(), segment, origin: point },
                Handle::Point(index) if clicks >= 2 && index > 0 && index < original.points.len() - 1 && !original.is_elbow() => {
                    // 双击中间的拐点把它删掉；曲线至少留一个控制点
                    if !original.is_curve() || original.points.len() > 3 {
                        self.change(|editor| {
                            if let Some(element) = editor.element_mut(&id) {
                                element.bake_rotation();
                                let mut points = element.absolute_points();
                                points.remove(index);
                                element.set_absolute_points(&points);
                            }
                        });
                    }
                    Drag::None
                }
                Handle::Point(index) => {
                    if let Some(element) = self.element_mut(&original.id) {
                        element.bake_rotation();
                        // 拖开的这一头先断开，松手时再看落在哪里
                        if index == 0 {
                            element.start_bind = None;
                        } else if index + 1 == element.points.len() {
                            element.end_bind = None;
                        }
                    }
                    let tail = index > 0 && index + 1 == original.points.len();
                    Drag::Point { id: original.id.clone(), index, tail }
                }
            };
            self.followers = self.bound_to(std::slice::from_ref(&id));
            return;
        }
        let hit = self.hit(point).map(|element| (element.id.clone(), element.kind));
        if clicks >= 2 {
            match hit {
                // 双击连线是在线上写字
                Some((id, kind)) if matches!(kind, Kind::Text | Kind::Frame) || kind.is_container() || kind.is_linear() => {
                    self.edit_text(&id)
                }
                Some(_) => {}
                None => {
                    // 空心的形状点不中里面，但双击它里面是要在形状里写字
                    let inside = self
                        .elements
                        .iter()
                        .rev()
                        .find(|element| element.kind.is_container() && element.angle == 0. && element.bounds().contains(point))
                        .map(|element| element.id.clone());
                    match inside {
                        Some(id) => self.edit_text(&id),
                        None => self.start_text(point),
                    }
                }
            }
            return;
        }
        let in_frame = self.selection_frame().is_some_and(|frame| frame.contains(point));
        match hit {
            Some((id, _)) if modifiers.shift => {
                let members = self.with_groups(vec![id.clone()]);
                if self.is_selected(&id) {
                    self.selected.retain(|selected| !members.contains(selected));
                    return;
                }
                for member in members {
                    if !self.is_selected(&member) {
                        self.selected.push(member);
                    }
                }
            }
            Some((id, _)) if !self.is_selected(&id) && !in_frame => self.selected = self.with_groups(vec![id]),
            Some(_) => {}
            None if in_frame && !modifiers.shift => {}
            None => {
                if !modifiers.shift {
                    self.selected.clear();
                }
                self.drag = Drag::Marquee {
                    origin: point,
                    current: point,
                    base: self.selected.clone(),
                };
                return;
            }
        }
        self.begin();
        let ids = self.grouped_ids();
        self.followers = self.bound_to(&ids);
        self.drag = Drag::Move { last: point, ids };
    }

    /// 是不是正在点着画多段线。
    pub fn placing_line(&self) -> bool {
        matches!(self.drag, Drag::Polyline { .. })
    }

    /// 点着画多段线时又点了一下：固定跟着鼠标的那个点，再加一个跟着鼠标的点。
    /// 双击、点回上一个点上是画完；点在形状上（连上了）和折线点第二下也是画完。
    fn place_point(&mut self, id: &str, point: Vec2, modifiers: Modifiers, clicks: usize) {
        let Some(element) = self.element(id) else {
            self.drag = Drag::None;
            return;
        };
        let (points, elbow) = (element.absolute_points(), element.is_elbow());
        let anchor = if elbow { points[0] } else { points[points.len() - 2] };
        if clicks >= 2 || (point - anchor).length() <= self.reach(HANDLE_REACH) {
            self.finish_line();
            return;
        }
        let (end, bind) = self.place_end(id, point, anchor, modifiers.shift);
        let done = bind.is_some() || elbow;
        if let Some(element) = self.element_mut(id) {
            let mut points = points;
            if elbow {
                points = vec![points[0], end];
            } else {
                if let Some(last) = points.last_mut() {
                    *last = end;
                }
                if !done {
                    points.push(end);
                }
            }
            element.set_absolute_points(&points);
            element.end_bind = bind;
        }
        if done {
            self.close_line(false);
        } else {
            self.sync_bindings();
        }
    }

    /// 点着画的多段线画完（Enter、Esc、换工具）：最后那个跟着鼠标的点没点下去，不要。只剩一个点就整条不要。
    pub fn finish_line(&mut self) {
        self.close_line(true);
    }

    /// floating 时最后一个点是跟着鼠标的，不要它；否则最后一个点是刚点下的终点。
    fn close_line(&mut self, floating: bool) {
        let Drag::Polyline { id } = &self.drag else {
            return;
        };
        let id = id.clone();
        self.drag = Drag::None;
        self.snap = None;
        let mut keep = false;
        if let Some(element) = self.element_mut(&id) {
            let mut points = element.absolute_points();
            if floating {
                points.pop();
                element.end_bind = None;
            }
            // 两个点重合的线看不见
            keep = points.len() >= 2 && points.windows(2).any(|pair| pair[0] != pair[1]);
            element.set_absolute_points(&points);
        }
        if keep {
            self.selected = vec![id];
            self.tool = Tool::Select;
        } else {
            self.elements.retain(|element| element.id != id);
        }
        self.finish();
    }

    /// 按在折线某段中间的圆点上：按住拖是平移这一段，双击是取消这一段的固定。
    fn segment_down(&mut self, element: &Element, index: usize, clicks: usize, point: Vec2) {
        let (start, end) = self.line_ends(element);
        let points = element.absolute_points();
        if clicks >= 2 {
            let Some((mut released, fixed)) = elbow::release(&points, &element.fixed, index, start, end) else {
                return;
            };
            // 一段固定的都不剩：整条线重新自动走
            if fixed.is_empty() {
                released = route::elbow(start, end, &self.elbow_obstacles(element, (start.point, end.point)));
            }
            let id = element.id.clone();
            self.change(|editor| {
                if let Some(line) = editor.element_mut(&id) {
                    line.set_absolute_points(&released);
                    line.fixed = fixed;
                }
            });
            return;
        }
        if let Some(grab) = elbow::grab(&points, &element.fixed, index, start, end) {
            self.begin();
            self.drag = Drag::Segment {
                id: element.id.clone(),
                grab,
                origin: point,
                started: false,
                index,
            };
        }
    }

    fn erase_at(&mut self, point: Vec2) {
        let hit = self.hit(point).map(|element| element.id.clone());
        if let (Some(id), Drag::Erase { ids }) = (hit, &mut self.drag)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }

    /// 画连线或拖端点时端点落在哪里：靠近形状就连上去，按住 Shift 时不连，方向按 15 度一档。
    fn place_end(&mut self, id: &str, point: Vec2, other: Vec2, shift: bool) -> (Vec2, Option<Bind>) {
        if shift {
            self.snap = None;
            return (snap_direction(other, point), None);
        }
        let (end, bind, snap) = self.snap_end(point, id, Some(other));
        self.snap = snap;
        (end, bind)
    }

    pub fn pointer_move(&mut self, screen: Vec2, modifiers: Modifiers) {
        let point = self.camera.to_scene(screen);
        self.pointer = point;
        let zoom = self.camera.zoom;
        let mut remeasure = None;
        // 连线的端点动了，曲线和折线要跟着重新算
        let mut relink = false;
        // 先把拖动状态拿出来，下面的分支才能随意用 self
        let mut drag = std::mem::replace(&mut self.drag, Drag::None);
        // 这次移动之后换成的拖动方式
        let mut next = None;
        match &mut drag {
            Drag::None => {
                let line = matches!(self.tool, Tool::Create(kind) if kind.is_linear());
                // 还没按下时就显示会连到哪里
                self.snap = if line { self.snap_end(point, "", None).2.filter(|snap| snap.target.is_some()) } else { None };
            }
            Drag::Pan { last } => {
                self.camera.scroll = self.camera.scroll + (screen - *last) * (1. / zoom);
                *last = screen;
            }
            Drag::Create { id, origin } => {
                let origin = *origin;
                let linear = self.element(id).is_some_and(|element| element.kind.is_linear());
                let placed = linear.then(|| self.place_end(id, point, origin, modifiers.shift));
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                    if let Some((end, bind)) = placed {
                        element.points = vec![Vec2::default(), end - origin];
                        element.end_bind = bind;
                        element.refresh_size();
                        relink = true;
                    } else {
                        let mut corner = point;
                        if modifiers.shift {
                            // 按住 Shift 画正方形和圆
                            let offset = point - origin;
                            let side = offset.x.abs().max(offset.y.abs());
                            corner = origin + vec2(side.copysign(offset.x), side.copysign(offset.y));
                        }
                        let rect = Rect::from_corners(origin, corner);
                        (element.x, element.y, element.width, element.height) = (rect.x, rect.y, rect.w, rect.h);
                    }
                }
            }
            Drag::Draw { id } => {
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                    let next = point - vec2(element.x, element.y);
                    let far_enough = element.points.last().is_none_or(|last| (next - *last).length() >= DRAW_SPACING / zoom);
                    if far_enough {
                        element.points.push(next);
                        element.refresh_size();
                    }
                }
            }
            Drag::Move { last, ids } => {
                let delta = point - *last;
                *last = point;
                // 真的拖动了才从形状上断开，只是点一下选中时连接还在
                if delta != Vec2::default() {
                    self.detach(ids);
                }
                let moving = id_set(ids);
                for element in self.elements.iter_mut().filter(|element| moving.contains(element.id.as_str())) {
                    element.translate(delta);
                }
                relink = true;
            }
            Drag::Resize { original, horizontal, vertical, offset } => {
                // 图片默认保持比例，按住 Shift 才能拉变形；其他元素反过来
                let keep_ratio = modifiers.shift != (original.kind == Kind::Image);
                let changed = resized(original, *horizontal, *vertical, point + *offset, keep_ratio);
                remeasure = (changed.kind == Kind::Text || changed.kind.is_container()).then(|| changed.id.clone());
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == changed.id) {
                    *element = changed;
                }
            }
            Drag::Rotate { id } => {
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                    element.angle = rotation_toward(element.center(), point, modifiers.shift);
                }
                relink = true;
            }
            Drag::Point { id, index, tail } => {
                let points = self.element(id).map(Element::absolute_points).unwrap_or_default();
                let last = points.len().saturating_sub(1);
                if *tail {
                    *index = last;
                }
                if *index > 0 && *index < last {
                    // 曲线中间的控制点：拖到哪算哪
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        let mut points = points;
                        points[*index] = point;
                        element.set_absolute_points(&points);
                    }
                } else if last > 0 {
                    let other = if *index == 0 { points[last] } else { points[0] };
                    let (end, bind) = self.place_end(id, point, other, modifiers.shift);
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        if *index == 0 {
                            element.move_ends(end, points[last]);
                            element.start_bind = bind;
                        } else {
                            element.move_ends(points[0], end);
                            element.end_bind = bind;
                        }
                    }
                    relink = true;
                }
            }
            Drag::Segment { id, grab, origin, started, index } => {
                *started |= (point - *origin).length() >= self.reach(DRAG_THRESHOLD);
                if *started {
                    let mut line = if grab.horizontal() { point.y } else { point.x };
                    // 拖到和隔一段的那段对齐时吸过去，中间的拐弯就收掉了
                    let tolerance = self.reach(ALIGN_TOLERANCE);
                    let guide = grab.guides().into_iter().filter(|guide| (guide - line).abs() <= tolerance).min_by(|a, b| (a - line).abs().total_cmp(&(b - line).abs()));
                    line = guide.unwrap_or(line);
                    let (points, fixed) = grab.moved(line);
                    *index = grab.locate(&points, &fixed, line).unwrap_or(*index);
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        element.set_absolute_points(&points);
                        element.fixed = fixed;
                    }
                }
            }
            Drag::Polyline { id } => {
                let (points, elbow) = self.element(id).map_or((Vec::new(), false), |element| (element.absolute_points(), element.is_elbow()));
                if points.len() >= 2 {
                    // 折线只有起点和终点，中间怎么走是算出来的
                    let anchor = if elbow { points[0] } else { points[points.len() - 2] };
                    let (end, bind) = self.place_end(id, point, anchor, modifiers.shift);
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        let mut points = points;
                        if elbow {
                            points = vec![points[0], end];
                        } else if let Some(last) = points.last_mut() {
                            *last = end;
                        }
                        element.set_absolute_points(&points);
                        element.end_bind = bind;
                    }
                    relink = true;
                }
            }
            Drag::Insert { id, segment, origin } => {
                if (point - *origin).length() >= self.reach(DRAG_THRESHOLD) {
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        element.bake_rotation();
                        let mut points = element.absolute_points();
                        points.insert(*segment + 1, point);
                        element.set_absolute_points(&points);
                    }
                    next = Some(Drag::Point { id: id.clone(), index: *segment + 1, tail: false });
                }
            }
            Drag::Marquee { origin, current, base } => {
                *current = point;
                let area = Rect::from_corners(*origin, point);
                let mut selected = base.clone();
                for element in self.elements.iter().filter(|element| element.kind != Kind::Comment) {
                    if area.contains_rect(element.aabb()) && !selected.contains(&element.id) {
                        selected.push(element.id.clone());
                    }
                }
                self.selected = self.with_groups(selected);
            }
            Drag::Erase { ids } => {
                if let Some(id) = self.hit(point).map(|element| element.id.clone())
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            Drag::Lasso { points, base } => {
                let far_enough = points.last().is_none_or(|last| (point - *last).length() >= DRAW_SPACING / zoom);
                if far_enough {
                    points.push(point);
                    let mut selected = base.clone();
                    for id in self.lassoed(points) {
                        if !selected.contains(&id) {
                            selected.push(id);
                        }
                    }
                    self.selected = self.with_groups(selected);
                }
            }
            Drag::Text => self.drag_text(point),
        }
        self.drag = next.unwrap_or(drag);
        if let Some(id) = remeasure {
            self.remeasure(&id);
            self.sync_bindings();
        }
        if relink {
            self.sync_bindings();
        }
    }

    pub fn pointer_up(&mut self) {
        // 点着画多段线时松开鼠标不算画完
        if self.placing_line() {
            return;
        }
        self.snap = None;
        self.followers.clear();
        // 正在写字：这次点击只是开始编辑（双击、文字工具、便签）或选字，写完由 commit_text 一起记撤销，
        // 在这里收尾会把开始编辑时存的快照提前用掉，打的字就撤销不了
        if self.editing.is_some() {
            self.drag = Drag::None;
            return;
        }
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Create { id, .. } => {
                let minimum = self.reach(MIN_CREATE_SIZE);
                let big_enough = self.element(&id).is_some_and(|element| {
                    let bounds = element.bounds();
                    bounds.w.max(bounds.h) >= minimum
                });
                let linear = self.element(&id).is_some_and(|element| element.kind.is_linear());
                if big_enough {
                    self.selected = vec![id];
                    self.tool = Tool::Select;
                } else if linear {
                    // 线和箭头点一下没拖：开始一个点一个点地画，后面那个点先跟着鼠标
                    if let Some(element) = self.element_mut(&id) {
                        element.points = vec![Vec2::default(), Vec2::default()];
                        element.end_bind = None;
                        element.refresh_size();
                    }
                    self.drag = Drag::Polyline { id };
                    return;
                } else {
                    // 只点了一下没有拖动，不留下看不见的元素
                    self.elements.retain(|element| element.id != id);
                }
            }
            Drag::Erase { ids } => self.elements.retain(|element| !ids.contains(&element.id)),
            _ => {}
        }
        self.drop_missing_selection();
        self.finish();
    }

    /// Esc：依次放弃正在进行的拖动、退出当前工具、取消选择。
    pub fn escape(&mut self) {
        if self.editing.is_some() {
            self.commit_text();
        } else if self.placing_line() {
            self.finish_line();
        } else if self.cancel_drag() {
        } else if self.tool != Tool::Select {
            self.tool = Tool::Select;
        } else {
            self.selected.clear();
        }
    }

    /// 放弃正在进行的拖动（画了一半的线、拖了一半的元素都回到按下之前）。没有在拖时返回 false。
    pub fn cancel_drag(&mut self) -> bool {
        if self.drag == Drag::None {
            return false;
        }
        self.drag = Drag::None;
        self.snap = None;
        self.followers.clear();
        if let Some(before) = self.before.take() {
            self.elements = before;
        }
        self.drop_missing_selection();
        true
    }

    pub fn set_tool(&mut self, tool: Tool) {
        self.settle();
        self.tool = tool;
        self.snap = None;
        if !self.selects() {
            self.selected.clear();
        }
    }

    // ---- 文字 ----

    fn line_height(&self, style: &Style) -> f32 {
        (self.measure)("Ag", style.font_size, style.font).1
    }

    /// 文字元素的大小跟着内容走；形状和便签放不下里面的文字时长高。
    fn remeasure(&mut self, id: &str) {
        let measure = self.measure;
        if let Some(element) = self.element_mut(id) {
            if element.kind == Kind::Text {
                let lines = element.text.split('\n').count() as f32;
                let style = element.style;
                element.width = measure(&element.text, style.font_size, style.font).0;
                element.height = lines * measure("Ag", style.font_size, style.font).1;
            } else if element.kind.is_container() && !element.text.is_empty() {
                element.height = element.height.max(layout::needed_height(element, measure));
            }
        }
    }

    /// 便签点一下就放下，大小固定，接着直接输入文字。
    fn start_sticky(&mut self, point: Vec2) {
        self.begin();
        let (id, seed) = (self.new_id(), self.new_seed());
        let origin = point - vec2(STICKY_SIZE / 2., STICKY_SIZE / 2.);
        let mut element = Element::new(Kind::Sticky, id.clone(), seed, self.style, origin);
        (element.width, element.height) = (STICKY_SIZE, STICKY_SIZE);
        // 便签总是从黄色开始，不跟着上一个形状的背景色走；放下以后可以在面板里换
        element.style.background = Some(STICKY_COLOR);
        element.style.fill = FillStyle::Solid;
        element.date = self.today.clone();
        self.elements.push(element);
        self.selected.clear();
        self.tool = Tool::Select;
        self.editing = Some(TextEdit::at(id, 0));
    }

    fn start_text(&mut self, point: Vec2) {
        self.begin();
        let (id, seed) = (self.new_id(), self.new_seed());
        // 点的位置是第一行的中间
        let origin = point - vec2(0., self.line_height(&self.style) / 2.);
        self.elements.push(Element::new(Kind::Text, id.clone(), seed, self.style, origin));
        self.remeasure(&id);
        self.selected.clear();
        self.tool = Tool::Select;
        self.editing = Some(TextEdit::at(id, 0));
    }

    /// 双击已有的文字或形状开始编辑：全部选中，接着打字就替换掉。
    fn edit_text(&mut self, id: &str) {
        let Some(element) = self.element(id) else {
            return;
        };
        let all = 0..element.text.len();
        self.begin();
        self.selected.clear();
        self.editing = Some(TextEdit::selecting(id.to_string(), all));
    }

    /// 正在编辑的是哪种元素的文字。
    pub fn editing_kind(&self) -> Option<Kind> {
        self.editing.as_ref().and_then(|edit| self.element(&edit.id)).map(|element| element.kind)
    }

    /// 结束编辑。没有内容的文字元素不保留。
    pub fn commit_text(&mut self) {
        let Some(edit) = self.editing.take() else {
            return;
        };
        let empty_text = |element: &Element| element.kind == Kind::Text && element.text.trim().is_empty();
        if self.element(&edit.id).is_some_and(empty_text) {
            self.elements.retain(|element| element.id != edit.id);
        } else {
            self.selected = vec![edit.id];
        }
        self.finish();
    }

    /// 正在编辑的文字内容和光标。
    pub fn editing_text(&self) -> Option<(&str, &TextEdit)> {
        let edit = self.editing.as_ref()?;
        Some((self.element(&edit.id)?.text.as_str(), edit))
    }

    fn edit(&mut self, action: impl FnOnce(&mut String, &mut TextEdit)) {
        let Some(mut edit) = self.editing.take() else {
            return;
        };
        if let Some(element) = self.element_mut(&edit.id) {
            action(&mut element.text, &mut edit);
        }
        self.remeasure(&edit.id);
        self.editing = Some(edit);
    }

    /// range 是字节范围；没有给时替换输入法的临时文字，再没有就替换选中的文字（没选中就是在光标处插入）。
    /// mark 表示新文字还没确认，下次输入会替换它。
    pub fn replace_text(&mut self, range: Option<Range<usize>>, new_text: &str, mark: bool) {
        self.edit(|content, edit| {
            let target = range.or(edit.marked.take()).unwrap_or(edit.selection());
            let target = target.start.min(content.len())..target.end.min(content.len());
            let start = target.start;
            content.replace_range(target, new_text);
            edit.move_to(start + new_text.len(), false);
            edit.goal = None;
            edit.marked = (mark && !new_text.is_empty()).then(|| start..start + new_text.len());
        });
    }

    pub fn unmark_text(&mut self) {
        self.edit(|_, edit| edit.marked = None);
    }

    pub fn insert_text(&mut self, text: &str) {
        self.replace_text(None, &text.replace("\r\n", "\n"), false);
    }

    /// 删掉选中的文字；没选中时删掉光标到 target（比如前一个字、前一个词）之间的文字。
    fn delete_toward(&mut self, target: fn(&str, usize) -> usize) {
        self.edit(|content, edit| {
            let range = if edit.has_selection() {
                edit.selection()
            } else {
                let to = target(content, edit.cursor);
                edit.cursor.min(to)..edit.cursor.max(to)
            };
            content.replace_range(range.clone(), "");
            edit.move_to(range.start, false);
            edit.goal = None;
            edit.marked = None;
        });
    }

    pub fn delete_backward(&mut self) {
        self.delete_toward(text_edit::previous_boundary);
    }

    pub fn delete_forward(&mut self) {
        self.delete_toward(text_edit::next_boundary);
    }

    pub fn delete_word_backward(&mut self) {
        self.delete_toward(text_edit::previous_word);
    }

    pub fn delete_word_forward(&mut self) {
        self.delete_toward(text_edit::next_word);
    }

    /// 用 text_edit 里的函数移动光标，比如 line_end、next_word。extend 时（按着 Shift）扩大选区。
    pub fn move_cursor(&mut self, target: fn(&str, usize) -> usize, extend: bool) {
        self.edit(|content, edit| {
            edit.move_to(target(content, edit.cursor), extend);
            edit.goal = None;
        });
    }

    /// 左右方向键：有选区又没按 Shift 时，光标落到选区的那一头，选区收起来；否则走一个字。
    pub fn move_horizontal(&mut self, forward: bool, extend: bool) {
        self.edit(|content, edit| {
            let to = match (edit.has_selection() && !extend, forward) {
                (true, false) => edit.selection().start,
                (true, true) => edit.selection().end,
                (false, false) => text_edit::previous_boundary(content, edit.cursor),
                (false, true) => text_edit::next_boundary(content, edit.cursor),
            };
            edit.move_to(to, extend);
            edit.goal = None;
        });
    }

    /// 上下方向键：到上一行或下一行里横坐标最近的地方。第一行再往上到开头，最后一行再往下到结尾。
    pub fn move_vertical(&mut self, down: bool, extend: bool) {
        let Some(edit) = self.editing.clone() else {
            return;
        };
        let Some(element) = self.element(&edit.id) else {
            return;
        };
        let measure = self.measure;
        let layout = layout::layout(element, measure);
        let index = layout::caret_line(&layout, edit.cursor, edit.wrap_end);
        let goal = edit.goal.unwrap_or_else(|| self.caret_x(element, &layout, &edit));
        let target = if down { Some(index + 1).filter(|index| *index < layout.lines.len()) } else { index.checked_sub(1) };
        let (to, wrap_end) = match target {
            Some(target) => layout::offset_on_line(element, &layout, target, goal, measure),
            None if down => (element.text.len(), false),
            None => (0, false),
        };
        if let Some(edit) = self.editing.as_mut() {
            edit.move_to(to, extend);
            edit.wrap_end = wrap_end;
            edit.goal = Some(goal);
        }
    }

    /// Ctrl+A：选中正在编辑的全部文字。
    pub fn select_all_text(&mut self) {
        self.edit(|content, edit| edit.select(0..content.len()));
    }

    /// 选中的文字，复制和剪切用。
    pub fn selected_text(&self) -> Option<String> {
        let (content, edit) = self.editing_text()?;
        edit.has_selection().then(|| content[edit.selection()].to_string())
    }

    /// 光标相对元素的横坐标（元素没转时）。
    fn caret_x(&self, element: &Element, layout: &layout::TextLayout, edit: &TextEdit) -> f32 {
        let line = &layout.lines[layout::caret_line(layout, edit.cursor, edit.wrap_end)];
        let prefix = &element.text[line.range.start..edit.cursor.clamp(line.range.start, line.range.end)];
        line.origin.x + (self.measure)(prefix, layout.font_size, layout.font).0
    }

    /// 光标的上下两端（画布坐标）和文字颜色。
    pub fn caret(&self) -> Option<(Vec2, Vec2, crate::whiteboard::core::model::Color)> {
        let (_, edit) = self.editing_text()?;
        let element = self.element(&edit.id)?;
        let layout = layout::layout(element, self.measure);
        let line = &layout.lines[layout::caret_line(&layout, edit.cursor, edit.wrap_end)];
        let top = vec2(element.x + self.caret_x(element, &layout, edit), element.y + line.origin.y);
        let center = element.center();
        let place = |point: Vec2| point.rotated_around(center, element.angle);
        Some((place(top), place(top + vec2(0., layout.line_height)), layout.color))
    }

    /// 选中的文字要铺底色的地方（画布坐标），没有选区时没有。
    pub fn text_selection(&self) -> Option<(&Element, Vec<[Vec2; 4]>)> {
        let (_, edit) = self.editing_text()?;
        if !edit.has_selection() {
            return None;
        }
        let element = self.element(&edit.id)?;
        let layout = layout::layout(element, self.measure);
        Some((element, layout::range_quads(element, &layout, &edit.selection(), true, self.measure)))
    }

    /// 点在 point（画布坐标）处是不是落在正在编辑的文字上：文字周围一圈、形状和便签整个里面、画框的名称那一行。
    /// 落在上面时返回对应的字符边界。
    fn text_offset_at(&self, point: Vec2) -> Option<(usize, bool)> {
        let edit = self.editing.as_ref()?;
        let element = self.element(&edit.id)?;
        let local = point.rotated_around(element.center(), -element.angle);
        let layout = layout::layout(element, self.measure);
        let margin = self.reach(TEXT_HIT_MARGIN);
        let area = match element.kind {
            Kind::Frame => {
                let line = &layout.lines[0];
                let width = (self.measure)(&element.text, layout.font_size, layout.font).0;
                Rect { x: element.x + line.origin.x, y: element.y + line.origin.y, w: width, h: layout.line_height }
            }
            kind if kind.is_container() => Rect { x: element.x, y: element.y, w: element.width, h: element.height },
            kind if kind.is_linear() => layout::label_box(element, &layout, self.measure),
            _ => Rect { x: element.x, y: element.y, w: element.width, h: element.height.max(layout.height()) },
        };
        if !area.expanded(margin).contains(local) {
            return None;
        }
        Some(layout::offset_at(element, &layout, local, self.measure))
    }

    /// 鼠标是不是停在正在编辑的文字上，用来换成文字光标。
    pub fn over_text(&self, screen: Vec2) -> bool {
        self.text_offset_at(self.camera.to_scene(screen)).is_some()
    }

    /// 编辑文字时按在文字上：单击放光标（按着 Shift 扩大选区）并可以拖着选，双击选词，三击选一整段。
    /// 没按在正在编辑的文字上时返回 false，由调用的地方结束编辑。
    fn text_down(&mut self, point: Vec2, modifiers: Modifiers, clicks: usize) -> bool {
        let Some((offset, wrap_end)) = self.text_offset_at(point) else {
            return false;
        };
        let Some((content, edit)) = self.editing_text() else {
            return false;
        };
        let mut next = edit.clone();
        next.marked = None;
        next.goal = None;
        match clicks {
            0 | 1 => {
                next.move_to(offset, modifiers.shift);
                next.wrap_end = wrap_end;
                self.drag = Drag::Text;
            }
            2 => next.select(text_edit::word_at(content, offset)),
            _ => next.select(text_edit::paragraph_at(content, offset)),
        }
        self.editing = Some(next);
        true
    }

    /// 正在编辑的文字里离 point（画布坐标）最近的字符边界，点在文字外面也算。
    fn nearest_offset(&self, point: Vec2) -> Option<(usize, bool)> {
        let edit = self.editing.as_ref()?;
        let element = self.element(&edit.id)?;
        let local = point.rotated_around(element.center(), -element.angle);
        let layout = layout::layout(element, self.measure);
        Some(layout::offset_at(element, &layout, local, self.measure))
    }

    /// 输入法问屏幕上某一点对应第几个字。
    pub fn text_index_at(&self, screen: Vec2) -> Option<usize> {
        self.nearest_offset(self.camera.to_scene(screen)).map(|(offset, _)| offset)
    }

    /// 正在按住拖着选字。
    pub fn selecting_text(&self) -> bool {
        self.drag == Drag::Text
    }

    /// 按住拖动选字：光标跟着鼠标走，拖出文字范围时停在最近的那一行。
    fn drag_text(&mut self, point: Vec2) {
        let Some((offset, wrap_end)) = self.nearest_offset(point) else {
            return;
        };
        if let Some(edit) = self.editing.as_mut() {
            edit.move_to(offset, true);
            edit.wrap_end = wrap_end;
        }
    }

    // ---- 样式 ----

    /// 选中了元素时面板显示它的样式，否则显示新元素会用的样式。
    pub fn shown_style(&self) -> Style {
        let editing = self.editing.as_ref().and_then(|edit| self.element(&edit.id));
        self.selected_elements().next().or(editing).map_or(self.style, |element| element.style)
    }

    /// 属性面板针对哪些类型：选中的元素，或者当前要画的类型。
    pub fn styled_kinds(&self) -> Vec<Kind> {
        let mut kinds: Vec<Kind> = self.selected_elements().map(|element| element.kind).collect();
        // 评论没有可调的样式
        if let (true, Tool::Create(kind)) = (kinds.is_empty(), self.tool)
            && kind != Kind::Comment
        {
            kinds.push(kind);
        }
        if let Some(element) = self.editing.as_ref().and_then(|edit| self.element(&edit.id)) {
            kinds.push(element.kind);
        }
        kinds.dedup();
        kinds
    }

    /// 修改样式：新元素以后用它，选中的和正在编辑的元素立即生效。
    pub fn set_style(&mut self, apply: impl Fn(&mut Style)) {
        apply(&mut self.style);
        let editing = self.editing.as_ref().map(|edit| edit.id.clone());
        let targets: Vec<String> = self.selected.iter().cloned().chain(editing).collect();
        if targets.is_empty() {
            return;
        }
        self.begin();
        for id in &targets {
            if let Some(element) = self.element_mut(id) {
                let stroke = element.style.stroke;
                apply(&mut element.style);
                if element.style.stroke != stroke {
                    // 换了描边色，文字跟着走
                    element.text_color = None;
                }
            }
            self.remeasure(id);
        }
        // 编辑文字时等编辑结束再一起记入撤销；拖滑块时等松手
        if self.editing.is_none() && !self.adjusting {
            self.finish();
        }
    }

    /// 拖滑块、输入色号这类连续的修改：开始后每次 set_style 都不记撤销，结束时算一步。
    pub fn begin_adjusting(&mut self) {
        self.adjusting = true;
    }

    pub fn end_adjusting(&mut self) {
        // 输入框失去焦点的通知来得晚，这时可能已经在做别的事了
        if !std::mem::take(&mut self.adjusting) {
            return;
        }
        if self.editing.is_none() {
            self.finish();
        }
    }

    /// 换连线的走法。已有的连线只留两端，中间怎么走按新的走法重新来。
    pub fn set_arrow(&mut self, kind: ArrowKind) {
        self.style.arrow = kind;
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                if element.kind.is_linear() && element.style.arrow != kind && element.points.len() >= 2 {
                    element.bake_rotation();
                    let points = element.absolute_points();
                    element.style.arrow = kind;
                    element.fixed.clear();
                    element.set_absolute_points(&[points[0], points[points.len() - 1]]);
                }
            }
        });
    }

    /// 把一张图片放到窗口中间的空地上（见 [`Editor::free_spot`]），太大就缩小到合适的大小。
    /// size 是图片本来的宽高。
    pub fn insert_picture(&mut self, picture: Picture, size: (f32, f32), viewport: Vec2) {
        let room = viewport * (PICTURE_FIT / self.camera.zoom);
        let shrink = (room.x / size.0).min(room.y / size.1).min(1.);
        let (width, height) = (size.0 * shrink, size.1 * shrink);
        let center = self.free_spot(vec2(width, height), self.camera.to_scene(viewport * 0.5));
        self.reveal(Rect { x: center.x - width / 2., y: center.y - height / 2., w: width, h: height }, viewport);
        self.change(|editor| {
            let (id, seed) = (editor.new_id(), editor.new_seed());
            let origin = center - vec2(width / 2., height / 2.);
            let mut element = Element::new(Kind::Image, id.clone(), seed, Style::default(), origin);
            (element.width, element.height) = (width, height);
            element.picture = Some(picture);
            editor.elements.push(element);
            editor.selected = vec![id];
        });
        self.tool = Tool::Select;
    }

    /// 选中的连线两头的样子；没有选中连线时是新箭头的设置。
    pub fn shown_heads(&self) -> (Option<Head>, Option<Head>) {
        self.selected_elements()
            .find(|element| element.kind.is_linear())
            .map_or(self.heads, |element| (element.start_head, element.end_head))
    }

    /// 换一头的样子：end 是终点，否则是起点。对选中的连线和之后新画的箭头都生效。
    pub fn set_head(&mut self, end: bool, head: Option<Head>) {
        if end {
            self.heads.1 = head;
        } else {
            self.heads.0 = head;
        }
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                if element.kind.is_linear() {
                    *(if end { &mut element.end_head } else { &mut element.start_head }) = head;
                }
            }
        });
    }

    // ---- 对选中元素的操作 ----

    pub fn delete_selected(&mut self) {
        self.change(|editor| {
            let doomed = editor.grouped_ids();
            editor.selected.clear();
            editor.elements.retain(|element| !doomed.contains(&element.id));
        });
    }

    /// 放进新元素并选中。id 都换成新的，它们之间的连接和画框关系保留，指向外面的断开。
    fn insert_copies(&mut self, copies: Vec<Element>, offset: Vec2) {
        self.selected.clear();
        let renamed: Vec<(String, String)> = copies.iter().map(|copy| (copy.id.clone(), self.new_id())).collect();
        let rename = |id: &str| renamed.iter().find(|(old, _)| old == id).map(|(_, new)| new.clone());
        // 编组也换成新的，复制出来的是另一组，不会和原来的连在一起
        let mut regrouped: Vec<(String, String)> = Vec::new();
        for group in copies.iter().flat_map(|copy| copy.groups.iter()) {
            if !regrouped.iter().any(|(old, _)| old == group) {
                regrouped.push((group.clone(), self.new_id()));
            }
        }
        for mut copy in copies {
            let Some(id) = rename(&copy.id) else {
                continue;
            };
            copy.id = id;
            copy.seed = self.new_seed();
            copy.translate(offset);
            copy.frame = copy.frame.as_deref().and_then(rename);
            for group in &mut copy.groups {
                if let Some((_, new)) = regrouped.iter().find(|(old, _)| old == group) {
                    *group = new.clone();
                }
            }
            for bind in [&mut copy.start_bind, &mut copy.end_bind] {
                *bind = bind.take().and_then(|bind| Some(Bind { id: rename(&bind.id)?, ratio: bind.ratio }));
            }
            // 画框里的元素跟着画框走，不单独选中，否则移动时会被算两次
            if copy.frame.is_none() {
                self.selected.push(copy.id.clone());
            }
            self.elements.push(copy);
        }
    }

    fn grouped_elements(&self) -> Vec<Element> {
        let ids = self.grouped_ids();
        self.elements.iter().filter(|element| ids.contains(&element.id)).cloned().collect()
    }

    pub fn duplicate_selected(&mut self) {
        self.change(|editor| {
            let copies = editor.grouped_elements();
            editor.insert_copies(copies, vec2(DUPLICATE_OFFSET, DUPLICATE_OFFSET));
        });
    }

    /// 把一组新元素（导入的图表、文件）放到窗口中间的空地上（见 [`Editor::free_spot`]），
    /// 不在视野里就把视图移过去。viewport 是画布区域的大小（屏幕像素）。
    pub fn insert_in_view(&mut self, elements: Vec<Element>, viewport: Vec2) {
        let Some(area) = extent(elements.iter()) else {
            return;
        };
        let target = self.free_spot(vec2(area.w, area.h), self.camera.to_scene(viewport * 0.5));
        let offset = target - area.center();
        self.reveal(Rect { x: area.x + offset.x, y: area.y + offset.y, ..area }, viewport);
        self.change(|editor| editor.insert_copies(elements, offset));
        self.tool = Tool::Select;
    }

    /// 放一块 size 大小的新内容的中心：wanted（一般是视口中心）放得下、不压着已有的东西就放那里；
    /// 否则在已有内容的上下左右找紧挨着的位置（和旁边的内容对齐，留出 [`INSERT_GAP`]），
    /// 取不压东西、离 wanted 最近的。最外面一圈总是空的，一定找得到。评论标记不算占地方。
    ///
    /// 挨得近的元素（一张图的节点和连着它们的箭头）合成一整块算：图里节点之间的空隙不能塞别的东西，
    /// 否则两张图虽然元素各不相压，看起来还是搅在一起。
    pub fn free_spot(&self, size: Vec2, wanted: Vec2) -> Vec2 {
        let near = |a: Rect, b: Rect| a.expanded(INSERT_GAP / 2. - 1.).intersects(b.expanded(INSERT_GAP / 2. - 1.));
        let mut clusters: Vec<Rect> = Vec::new();
        for element in self.elements.iter().filter(|element| element.kind != Kind::Comment) {
            let mut merged = footprint(element);
            // 合大以后可能又碰到别的块，一直合到不再变
            loop {
                let count = clusters.len();
                clusters.retain(|cluster| {
                    let touches = near(*cluster, merged);
                    if touches {
                        merged = merged.union(*cluster);
                    }
                    !touches
                });
                if clusters.len() == count {
                    break;
                }
            }
            clusters.push(merged);
        }
        let taken: Vec<Rect> = clusters.into_iter().map(|cluster| cluster.expanded(INSERT_GAP)).collect();
        let (half_w, half_h) = (size.x / 2., size.y / 2.);
        // 候选位置正好贴着间距的边；边挨边不算压着，缩一点再比，免得浮点误差把它们全排除掉
        let fits = |center: Vec2| {
            let spot = Rect { x: center.x - half_w, y: center.y - half_h, w: size.x, h: size.y }.expanded(-0.5);
            !taken.iter().any(|other| other.intersects(spot))
        };
        if fits(wanted) {
            return wanted;
        }
        let mut candidates = Vec::with_capacity(taken.len() * 8 + 4);
        for o in &taken {
            // 紧挨着右边、左边、下边、上边：和 wanted 对齐，或者和这个元素本身（不算间距）的上边、左边对齐
            let (right, left) = (o.right() + half_w, o.x - half_w);
            let (below, above) = (o.bottom() + half_h, o.y - half_h);
            let (top, side) = (o.y + INSERT_GAP + half_h, o.x + INSERT_GAP + half_w);
            candidates.extend([
                vec2(right, wanted.y),
                vec2(left, wanted.y),
                vec2(wanted.x, below),
                vec2(wanted.x, above),
                vec2(right, top),
                vec2(left, top),
                vec2(side, below),
                vec2(side, above),
            ]);
        }
        let fallback = taken.iter().copied().reduce(Rect::union).map_or(wanted, |all| vec2(all.right() + half_w, all.y + half_h));
        candidates
            .into_iter()
            .filter(|center| fits(*center))
            .min_by(|a, b| (*a - wanted).length().total_cmp(&(*b - wanted).length()))
            .unwrap_or(fallback)
    }

    /// 让 area（画布坐标）出现在窗口里：已经整个看得见就不动；否则移到正中，太大时缩小到放得下。
    pub fn reveal(&mut self, area: Rect, viewport: Vec2) {
        let seen = {
            let (top_left, bottom_right) = (self.camera.to_scene(Vec2::default()), self.camera.to_scene(viewport));
            Rect { x: top_left.x, y: top_left.y, w: bottom_right.x - top_left.x, h: bottom_right.y - top_left.y }
        };
        if seen.contains_rect(area) {
            return;
        }
        let available = vec2((viewport.x - FIT_PADDING * 2.).max(1.), (viewport.y - FIT_PADDING * 2.).max(1.));
        let zoom = (available.x / area.w.max(1.)).min(available.y / area.h.max(1.)).min(self.camera.zoom).clamp(MIN_ZOOM, MAX_ZOOM);
        self.camera = Camera {
            scroll: viewport * (0.5 / zoom) - area.center(),
            zoom,
        };
    }

    pub fn select_all(&mut self) {
        self.settle();
        self.tool = Tool::Select;
        self.selected =
            self.elements.iter().filter(|element| element.kind != Kind::Comment).map(|element| element.id.clone()).collect();
    }

    // ---- 评论 ----

    /// 画布上的评论，按添加的先后。
    pub fn comments(&self) -> impl Iterator<Item = &Element> {
        self.elements.iter().filter(|element| element.kind == Kind::Comment)
    }

    /// 在 point（画布坐标）留一条评论，标记的尖角指着这里。返回它的 id；内容是空的就不留。
    pub fn add_comment(&mut self, point: Vec2, text: &str, now: &str) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (id, seed) = (self.new_id(), self.new_seed());
        let style = Style {
            background: Some(COMMENT_COLOR),
            fill: FillStyle::Solid,
            ..Style::default()
        };
        let mut element = Element::new(Kind::Comment, id.clone(), seed, style, point - vec2(0., COMMENT_SIZE));
        (element.width, element.height) = (COMMENT_SIZE, COMMENT_SIZE);
        element.text = text.to_string();
        element.date = now.to_string();
        self.change(|editor| editor.elements.push(element));
        Some(id)
    }

    fn change_comment(&mut self, id: &str, action: impl FnOnce(&mut Element)) {
        self.change(|editor| {
            if let Some(element) = editor.element_mut(id).filter(|element| element.kind == Kind::Comment) {
                action(element);
            }
        });
    }

    pub fn reply_to_comment(&mut self, id: &str, text: &str, now: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let reply = Reply { text: text.to_string(), date: now.to_string() };
        // 有了新的回复，处理完的评论又活过来
        self.change_comment(id, |comment| {
            comment.replies.push(reply);
            comment.resolved = false;
        });
    }

    /// 改写评论里的一条：index 是 0 时改评论本身，1 起是各条回复。改成空的不算数。
    pub fn edit_comment(&mut self, id: &str, index: usize, text: &str) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.change_comment(id, |comment| match index {
            0 => comment.text = text,
            _ => {
                if let Some(reply) = comment.replies.get_mut(index - 1) {
                    reply.text = text;
                }
            }
        });
    }

    /// 删掉一条回复，index 从 1 起。
    pub fn delete_reply(&mut self, id: &str, index: usize) {
        self.change_comment(id, |comment| {
            if (1..=comment.replies.len()).contains(&index) {
                comment.replies.remove(index - 1);
            }
        });
    }

    pub fn resolve_comment(&mut self, id: &str, resolved: bool) {
        self.change_comment(id, |comment| comment.resolved = resolved);
    }

    pub fn delete_comment(&mut self, id: &str) {
        self.change(|editor| editor.elements.retain(|element| element.id != id || element.kind != Kind::Comment));
    }

    /// 拖动评论的标记，tip 是尖角的新位置（画布坐标）。拖完要调 drop_comment，整个拖动算一步撤销。
    pub fn drag_comment(&mut self, id: &str, tip: Vec2) {
        self.begin();
        if let Some(comment) = self.element_mut(id).filter(|element| element.kind == Kind::Comment) {
            (comment.x, comment.y) = (tip.x, tip.y - comment.height);
        }
    }

    pub fn drop_comment(&mut self) {
        self.finish();
    }

    /// 平移画面，让 point（画布坐标）落在屏幕上的 target。
    pub fn bring_to(&mut self, point: Vec2, target: Vec2) {
        let shown = self.camera.to_screen(point);
        self.pan(target - shown);
    }

    pub fn nudge(&mut self, delta: Vec2) {
        self.change(|editor| {
            let moving = editor.grouped_ids();
            editor.detach(&moving);
            for element in editor.elements.iter_mut().filter(|element| moving.contains(&element.id)) {
                element.translate(delta);
            }
        });
    }

    pub fn reorder(&mut self, order: Order) {
        self.change(|editor| {
            let selected = editor.selected.clone();
            let chosen = |element: &Element| selected.contains(&element.id);
            let elements = &mut editor.elements;
            match order {
                // 稳定排序：选中的整体移到最上或最下，各自的先后不变
                Order::Front => elements.sort_by_key(|element| chosen(element)),
                Order::Back => elements.sort_by_key(|element| !chosen(element)),
                Order::Forward => {
                    for index in (0..elements.len().saturating_sub(1)).rev() {
                        if chosen(&elements[index]) && !chosen(&elements[index + 1]) {
                            elements.swap(index, index + 1);
                        }
                    }
                }
                Order::Backward => {
                    for index in 1..elements.len() {
                        if chosen(&elements[index]) && !chosen(&elements[index - 1]) {
                            elements.swap(index, index - 1);
                        }
                    }
                }
            }
        });
    }

    /// 选中元素的剪贴板内容，没有选中时返回 None。
    pub fn copy(&self) -> Option<String> {
        let copied = self.grouped_elements();
        (!copied.is_empty()).then(|| file::to_clipboard(&copied, self.measure))
    }

    /// 粘贴到鼠标所在位置。内容是画布元素就还原成元素，否则当作一段文字。
    pub fn paste(&mut self, content: &str) {
        let target = self.pointer;
        if let Some(copies) = file::from_clipboard(content) {
            let Some(area) = extent(copies.iter()) else {
                return;
            };
            self.change(|editor| editor.insert_copies(copies, target - area.center()));
        } else if !content.trim().is_empty() {
            let content = content.replace("\r\n", "\n");
            self.change(|editor| {
                let (id, seed) = (editor.new_id(), editor.new_seed());
                let mut element = Element::new(Kind::Text, id.clone(), seed, editor.style, target);
                element.text = content.trim_end().to_string();
                editor.elements.push(element);
                editor.remeasure(&id);
                editor.selected = vec![id];
            });
        }
        self.tool = Tool::Select;
    }

    pub fn clear(&mut self) {
        self.change(|editor| {
            editor.elements.clear();
            editor.selected.clear();
        });
    }

    /// 启动时恢复上次的画布，不进撤销记录。连线和画框归属先整理一遍，之后点一下不会多出一步撤销。
    pub fn restore(&mut self, elements: Vec<Element>) {
        self.elements = elements;
        self.sync_bindings();
        self.refresh_frames();
    }

    /// 打开文件：替换全部内容，可以撤销。
    pub fn replace_all(&mut self, elements: Vec<Element>) {
        self.change(|editor| {
            editor.elements = elements;
            editor.selected.clear();
        });
        self.tool = Tool::Select;
    }

    // ---- 视图 ----

    pub fn pan(&mut self, screen_delta: Vec2) {
        self.camera.scroll = self.camera.scroll + screen_delta * (1. / self.camera.zoom);
    }

    pub fn zoom_to(&mut self, zoom: f32, anchor: Vec2) {
        self.camera = self.camera.zoomed_at(anchor, zoom.clamp(MIN_ZOOM, MAX_ZOOM));
    }

    /// 让全部内容出现在窗口里，最多放大到 100%。
    pub fn fit(&mut self, viewport: Vec2) {
        let Some(area) = extent(self.elements.iter()) else {
            self.camera = Camera::default();
            return;
        };
        let available = vec2((viewport.x - FIT_PADDING * 2.).max(1.), (viewport.y - FIT_PADDING * 2.).max(1.));
        let zoom = (available.x / area.w.max(1.)).min(available.y / area.h.max(1.)).clamp(MIN_ZOOM, 1.);
        self.camera = Camera {
            scroll: viewport * (0.5 / zoom) - area.center(),
            zoom,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::{Color, FillStyle, handles};

    /// 每个字符宽半个字号，行高 1.25 倍字号。
    fn measure(text: &str, size: f32, _: crate::whiteboard::core::model::Font) -> (f32, f32) {
        let widest = text.split('\n').map(|line| line.chars().count()).max().unwrap_or(0);
        (widest as f32 * size / 2., text.split('\n').count() as f32 * size * 1.25)
    }

    const PLAIN: Modifiers = Modifiers { shift: false };
    const SHIFT: Modifiers = Modifiers { shift: true };

    fn editor() -> Editor {
        Editor::new(measure, 42)
    }

    fn drag(editor: &mut Editor, from: (f32, f32), to: (f32, f32), modifiers: Modifiers) {
        editor.pointer_down(vec2(from.0, from.1), Button::Left, modifiers, 1);
        editor.pointer_move(vec2(to.0, to.1), modifiers);
        editor.pointer_up();
    }

    fn draw(editor: &mut Editor, kind: Kind, from: (f32, f32), to: (f32, f32)) -> String {
        editor.set_tool(Tool::Create(kind));
        drag(editor, from, to, PLAIN);
        editor.elements.last().unwrap().id.clone()
    }

    fn click(editor: &mut Editor, at: (f32, f32), modifiers: Modifiers) {
        editor.pointer_down(vec2(at.0, at.1), Button::Left, modifiers, 1);
        editor.pointer_up();
    }

    #[test]
    fn dragging_a_shape_tool_creates_and_selects_the_shape() {
        let mut editor = editor();
        let id = draw(&mut editor, Kind::Rectangle, (150., 120.), (50., 40.));
        let rect = editor.element(&id).unwrap();
        assert_eq!(rect.bounds(), Rect { x: 50., y: 40., w: 100., h: 80. });
        assert_eq!(editor.selected, vec![id]);
        assert_eq!(editor.tool, Tool::Select);
        assert!(editor.can_undo());
    }

    #[test]
    fn clicking_without_dragging_creates_nothing() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Ellipse));
        click(&mut editor, (50., 50.), PLAIN);
        assert!(editor.elements.is_empty());
        assert!(!editor.can_undo());
        assert_eq!(editor.tool, Tool::Create(Kind::Ellipse));
    }

    #[test]
    fn shift_makes_squares_and_snaps_lines() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Rectangle));
        drag(&mut editor, (0., 0.), (100., 40.), SHIFT);
        assert_eq!(editor.elements[0].bounds(), Rect { x: 0., y: 0., w: 100., h: 100. });
        editor.set_tool(Tool::Create(Kind::Line));
        drag(&mut editor, (0., 0.), (100., 6.), SHIFT);
        assert!(editor.elements[1].points[1].y.abs() < 0.001);
    }

    #[test]
    fn ids_and_seeds_are_unique() {
        let mut editor = editor();
        let first = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        let second = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        assert_ne!(first, second);
        assert_eq!(first.len(), ID_LENGTH);
        assert_ne!(editor.elements[0].seed, editor.elements[1].seed);
    }

    #[test]
    fn freehand_collects_points_and_keeps_the_tool() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Draw));
        editor.pointer_down(vec2(10., 10.), Button::Left, PLAIN, 1);
        for step in 1..=5 {
            editor.pointer_move(vec2(10. + step as f32 * 10., 10.), PLAIN);
        }
        // 离上一个点太近的不记
        editor.pointer_move(vec2(60.5, 10.), PLAIN);
        editor.pointer_up();
        assert_eq!(editor.elements[0].points.len(), 6);
        assert_eq!(editor.elements[0].width, 50.);
        assert_eq!(editor.tool, Tool::Create(Kind::Draw));
    }

    #[test]
    fn clicking_selects_the_top_element_and_empty_space_deselects() {
        let mut editor = editor();
        let below = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 100.));
        let above = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 100.));
        click(&mut editor, (400., 400.), PLAIN);
        assert!(editor.selected.is_empty());
        click(&mut editor, (0., 50.), PLAIN);
        assert_eq!(editor.selected, vec![above.clone()]);
        editor.reorder(Order::Back);
        click(&mut editor, (400., 400.), PLAIN);
        click(&mut editor, (0., 50.), PLAIN);
        assert_eq!(editor.selected, vec![below]);
    }

    #[test]
    fn shift_click_toggles_and_marquee_selects_what_it_contains() {
        let mut editor = editor();
        let first = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        let second = draw(&mut editor, Kind::Rectangle, (100., 0.), (150., 50.));
        let third = draw(&mut editor, Kind::Rectangle, (300., 0.), (350., 50.));
        click(&mut editor, (100., 25.), PLAIN);
        click(&mut editor, (0., 25.), SHIFT);
        assert_eq!(editor.selected, vec![second.clone(), first.clone()]);
        click(&mut editor, (100., 25.), SHIFT);
        assert_eq!(editor.selected, vec![first.clone()]);
        click(&mut editor, (500., 500.), PLAIN);
        drag(&mut editor, (-20., -20.), (200., 100.), PLAIN);
        assert_eq!(editor.selected, vec![first, second]);
        assert!(!editor.is_selected(&third));
        assert!(editor.marquee().is_none());
    }

    #[test]
    fn dragging_moves_the_whole_selection_and_undo_restores_it() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        draw(&mut editor, Kind::Ellipse, (100., 0.), (150., 50.));
        editor.select_all();
        // 在两个元素之间的空白处按下也能拖动
        drag(&mut editor, (75., 25.), (95., 65.), PLAIN);
        assert_eq!((editor.elements[0].x, editor.elements[0].y), (20., 40.));
        assert_eq!((editor.elements[1].x, editor.elements[1].y), (120., 40.));
        editor.undo();
        assert_eq!((editor.elements[0].x, editor.elements[1].x), (0., 100.));
        editor.redo();
        assert_eq!(editor.elements[1].y, 40.);
    }

    #[test]
    fn a_click_that_changes_nothing_is_not_an_undo_step() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        editor.undo();
        editor.redo();
        click(&mut editor, (0., 25.), PLAIN);
        editor.undo();
        assert!(editor.elements.is_empty());
        assert!(!editor.can_undo());
    }

    #[test]
    fn handles_resize_rotate_and_move_endpoints() {
        let mut editor = editor();
        let rect = draw(&mut editor, Kind::Rectangle, (100., 100.), (200., 160.));
        // 右下角的手柄在元素外 5 像素
        drag(&mut editor, (205., 165.), (305., 225.), PLAIN);
        assert_eq!(editor.element(&rect).unwrap().bounds(), Rect { x: 100., y: 100., w: 200., h: 120. });
        assert_eq!(editor.hover(vec2(200., 73.)), Hover::Handle(Handle::Rotate, 0.));
        drag(&mut editor, (200., 73.), (400., 160.), PLAIN);
        assert!((editor.element(&rect).unwrap().angle - std::f32::consts::FRAC_PI_2).abs() < 0.001);

        let line = draw(&mut editor, Kind::Line, (0., 300.), (100., 300.));
        drag(&mut editor, (100., 300.), (100., 400.), PLAIN);
        assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(0., 300.), vec2(100., 400.)]);
        drag(&mut editor, (0., 300.), (50., 350.), PLAIN);
        assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(50., 350.), vec2(100., 400.)]);
    }

    #[test]
    fn eraser_removes_what_it_passes_over_on_release() {
        let mut editor = editor();
        draw(&mut editor, Kind::Line, (0., 0.), (0., 100.));
        draw(&mut editor, Kind::Line, (50., 0.), (50., 100.));
        let kept = draw(&mut editor, Kind::Line, (300., 0.), (300., 100.));
        editor.set_tool(Tool::Eraser);
        editor.pointer_down(vec2(-20., 50.), Button::Left, PLAIN, 1);
        editor.pointer_move(vec2(0., 50.), PLAIN);
        editor.pointer_move(vec2(50., 50.), PLAIN);
        assert_eq!(editor.erasing().len(), 2);
        assert_eq!(editor.elements.len(), 3);
        editor.pointer_up();
        assert_eq!(editor.elements.len(), 1);
        assert_eq!(editor.elements[0].id, kept);
        editor.undo();
        assert_eq!(editor.elements.len(), 3);
    }

    #[test]
    fn escape_cancels_the_drag_then_the_tool_then_the_selection() {
        let mut editor = editor();
        let id = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        editor.pointer_down(vec2(0., 25.), Button::Left, PLAIN, 1);
        editor.pointer_move(vec2(200., 25.), PLAIN);
        editor.escape();
        assert_eq!(editor.element(&id).unwrap().x, 0.);
        assert!(!editor.is_dragging());
        editor.set_tool(Tool::Eraser);
        editor.escape();
        assert_eq!(editor.tool, Tool::Select);
        editor.select_all();
        editor.escape();
        assert!(editor.selected.is_empty());
    }

    #[test]
    fn text_tool_types_measures_and_commits() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Text));
        click(&mut editor, (100., 100.), PLAIN);
        assert_eq!(editor.tool, Tool::Select);
        editor.insert_text("ab");
        editor.replace_text(None, "zhong", true);
        editor.replace_text(None, "中", false);
        editor.insert_text("\r\nc");
        let (content, edit) = editor.editing_text().unwrap();
        assert_eq!((content, edit.cursor, edit.marked.clone()), ("ab中\nc", 7, None));
        let (top, bottom, _) = editor.caret().unwrap();
        // 第二行，一个字符之后；点击位置是第一行的中间
        assert_eq!((top, bottom), (vec2(110., 112.5), vec2(110., 137.5)));
        editor.move_cursor(text_edit::line_start, false);
        editor.delete_backward();
        editor.delete_forward();
        editor.move_horizontal(false, false);
        editor.commit_text();
        let text = &editor.elements[0];
        assert_eq!(text.text, "ab中");
        assert_eq!((text.width, text.height), (30., 25.));
        assert_eq!(editor.selected, vec![text.id.clone()]);
        editor.undo();
        assert!(editor.elements.is_empty());
    }

    #[test]
    fn empty_text_is_dropped_and_double_click_edits_existing_text() {
        let mut editor = editor();
        editor.pointer_down(vec2(10., 10.), Button::Left, PLAIN, 2);
        assert!(editor.editing.is_some());
        editor.insert_text("  ");
        editor.escape();
        assert!(editor.elements.is_empty() && !editor.can_undo());

        editor.pointer_down(vec2(10., 10.), Button::Left, PLAIN, 2);
        editor.insert_text("hi");
        click(&mut editor, (300., 300.), PLAIN);
        assert_eq!(editor.elements[0].text, "hi");
        editor.pointer_down(vec2(12., 10.), Button::Left, PLAIN, 2);
        // 双击已有的文字：全部选中，光标在末尾
        let edit = editor.editing_text().unwrap().1;
        assert_eq!((edit.selection(), edit.cursor), (0..2, 2));
        editor.move_cursor(text_edit::text_end, false);
        editor.insert_text("!");
        editor.commit_text();
        assert_eq!(editor.elements[0].text, "hi!");
        editor.undo();
        assert_eq!(editor.elements[0].text, "hi");
    }

    /// 真实的双击：按下、松开、再按下（第 2 次）、松开，然后才打字
    fn double_click(editor: &mut Editor, at: (f32, f32)) {
        click(editor, at, PLAIN);
        editor.pointer_down(vec2(at.0, at.1), Button::Left, PLAIN, 2);
        editor.pointer_up();
    }

    #[test]
    fn text_typed_after_a_real_double_click_is_one_undo_step() {
        let mut editor = editor();
        let id = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        let steps = editor.undo.len();
        double_click(&mut editor, (50., 30.));
        assert_eq!(editor.undo.len(), steps);
        editor.insert_text("ab");
        click(&mut editor, (400., 400.), PLAIN);
        assert_eq!(editor.element(&id).unwrap().text, "ab");
        assert_eq!(editor.undo.len(), steps + 1);
        editor.undo();
        assert_eq!(editor.element(&id).unwrap().text, "");
        editor.redo();
        assert_eq!(editor.element(&id).unwrap().text, "ab");

        // 双击空白处新写一段：整段一步撤销；什么都没写就不留撤销步骤
        double_click(&mut editor, (300., 300.));
        editor.insert_text("new");
        editor.commit_text();
        assert_eq!((editor.elements.len(), editor.undo.len()), (2, steps + 2));
        editor.undo();
        assert_eq!((editor.elements.len(), editor.undo.len()), (1, steps + 1));
        double_click(&mut editor, (300., 300.));
        editor.escape();
        assert_eq!((editor.elements.len(), editor.undo.len()), (1, steps + 1));
    }

    #[test]
    fn a_shape_that_grows_with_its_text_takes_its_arrow_along() {
        let mut editor = editor();
        let shape = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 40.));
        let arrow = draw(&mut editor, Kind::Arrow, (50., 200.), (50., 42.));
        assert!(editor.element(&arrow).unwrap().end_bind.is_some());
        double_click(&mut editor, (20., 20.));
        editor.insert_text("a\nb\nc\nd\ne");
        editor.commit_text();
        let bottom = editor.element(&shape).unwrap().bounds();
        let end = *editor.element(&arrow).unwrap().absolute_points().last().unwrap();
        assert!(bottom.h > 60., "{bottom:?}");
        assert!(end.y >= bottom.y + bottom.h, "{end:?} {bottom:?}");
    }

    /// 写一段文字并结束编辑，返回它的 id。文字从 (100, 87.5) 开始，每个字宽 10、行高 25。
    fn written(editor: &mut Editor, text: &str) -> String {
        editor.set_tool(Tool::Create(Kind::Text));
        click(editor, (100., 100.), PLAIN);
        editor.insert_text(text);
        editor.commit_text();
        editor.elements.last().unwrap().id.clone()
    }

    fn editing(editor: &Editor) -> (String, TextEdit) {
        let (content, edit) = editor.editing_text().unwrap();
        (content.to_string(), edit.clone())
    }

    #[test]
    fn typing_replaces_the_selection_that_double_click_made() {
        let mut editor = editor();
        written(&mut editor, "hello");
        editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
        assert_eq!(editing(&editor).1.selection(), 0..5);
        editor.insert_text("中");
        assert_eq!(editing(&editor).0, "中");
        // 选中一段以后退格删掉整段
        editor.select_all_text();
        editor.delete_backward();
        assert_eq!(editing(&editor).0, "");
        editor.insert_text("abc def");
        editor.move_cursor(text_edit::text_start, false);
        editor.move_cursor(text_edit::next_word, true);
        // 和 Windows 一样，Ctrl+Shift+右 连同后面的空格一起选中
        assert_eq!(editor.selected_text().as_deref(), Some("abc "));
        editor.delete_forward();
        assert_eq!(editing(&editor).0, "def");
    }

    #[test]
    fn clicking_inside_edited_text_moves_the_caret_instead_of_ending_the_edit() {
        let mut editor = editor();
        written(&mut editor, "hello\nworld");
        editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
        // 单击第二行第三个字后面：光标过去，选区收起来，编辑没有结束
        click(&mut editor, (131., 120.), PLAIN);
        let (_, edit) = editing(&editor);
        assert_eq!((edit.cursor, edit.has_selection()), (9, false));
        // 按着 Shift 再点第一行开头：选到那里
        click(&mut editor, (99., 95.), SHIFT);
        assert_eq!(editing(&editor).1.selection(), 0..9);
        // 双击选词，三击选一整行
        editor.pointer_down(vec2(122., 120.), Button::Left, PLAIN, 2);
        assert_eq!(editor.selected_text().as_deref(), Some("world"));
        editor.pointer_down(vec2(122., 95.), Button::Left, PLAIN, 3);
        assert_eq!(editor.selected_text().as_deref(), Some("hello"));
        // 点到文字外面才结束编辑
        click(&mut editor, (400., 400.), PLAIN);
        assert!(editor.editing.is_none());
        assert_eq!(editor.elements.last().unwrap().text, "hello\nworld");
    }

    #[test]
    fn dragging_across_edited_text_selects_it() {
        let mut editor = editor();
        written(&mut editor, "hello\nworld");
        editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
        editor.pointer_down(vec2(111., 95.), Button::Left, PLAIN, 1);
        assert!(editor.selecting_text());
        editor.pointer_move(vec2(500., 120.), PLAIN);
        editor.pointer_up();
        assert!(!editor.selecting_text());
        assert_eq!(editor.selected_text().as_deref(), Some("ello\nworld"));
        // 选字不记撤销，编辑还在
        assert!(editor.editing.is_some());
    }

    #[test]
    fn arrow_keys_collapse_extend_and_move_between_lines() {
        let mut editor = editor();
        written(&mut editor, "hello\nhi\nworld");
        editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
        // 全选时按左键回到开头，按右键到末尾
        editor.move_horizontal(false, false);
        assert_eq!(editing(&editor).1.cursor, 0);
        editor.move_cursor(text_edit::line_end, false);
        assert_eq!(editing(&editor).1.cursor, 5);
        // 往下一行：hi 只有两个字，停在行尾；再往下回到第 5 列
        editor.move_vertical(true, false);
        assert_eq!(editing(&editor).1.cursor, 8);
        editor.move_vertical(true, true);
        assert_eq!(editing(&editor).1.cursor, 14);
        assert_eq!(editor.selected_text().as_deref(), Some("\nworld"));
        // 最后一行再往下到结尾，第一行再往上到开头
        editor.move_horizontal(true, false);
        editor.move_horizontal(false, false);
        assert_eq!(editing(&editor).1.cursor, 13);
        editor.move_vertical(true, false);
        assert_eq!(editing(&editor).1.cursor, 14);
        editor.move_vertical(false, false);
        editor.move_vertical(false, false);
        editor.move_vertical(false, false);
        assert_eq!(editing(&editor).1.cursor, 0);
        editor.move_horizontal(true, true);
        editor.move_horizontal(true, true);
        assert_eq!(editor.selected_text().as_deref(), Some("he"));
        editor.move_horizontal(true, false);
        assert_eq!((editing(&editor).1.cursor, editing(&editor).1.has_selection()), (2, false));
    }

    #[test]
    fn text_selection_has_quads_only_when_something_is_selected() {
        let mut editor = editor();
        written(&mut editor, "hello");
        editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
        let (_, quads) = editor.text_selection().unwrap();
        assert_eq!(quads.len(), 1);
        assert_eq!((quads[0][0], quads[0][2]), (vec2(100., 87.5), vec2(150., 112.5)));
        editor.move_horizontal(true, false);
        assert!(editor.text_selection().is_none());
        assert!(editor.caret().is_some());
    }

    #[test]
    fn style_changes_apply_to_the_selection_and_to_new_elements() {
        let mut editor = editor();
        let first = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        editor.set_style(|style| style.background = Some(Color(0xff, 0xc9, 0xc9)));
        editor.set_style(|style| style.fill = FillStyle::Solid);
        assert_eq!(editor.element(&first).unwrap().style.fill, FillStyle::Solid);
        assert_eq!(editor.shown_style().background, Some(Color(0xff, 0xc9, 0xc9)));
        let second = draw(&mut editor, Kind::Ellipse, (100., 0.), (150., 50.));
        assert_eq!(editor.element(&second).unwrap().style.fill, FillStyle::Solid);
        editor.undo();
        editor.undo();
        assert_eq!(editor.element(&first).unwrap().style.fill, FillStyle::Hachure);
        assert_eq!(editor.styled_kinds(), vec![]);
        editor.set_tool(Tool::Create(Kind::Arrow));
        assert_eq!(editor.styled_kinds(), vec![Kind::Arrow]);
    }

    #[test]
    fn font_size_change_remeasures_text() {
        let mut editor = editor();
        editor.paste("hello\r\n");
        assert_eq!((editor.elements[0].text.as_str(), editor.elements[0].width), ("hello", 50.));
        editor.set_style(|style| style.font_size = 40.);
        assert_eq!((editor.elements[0].width, editor.elements[0].height), (100., 50.));
    }

    #[test]
    fn duplicate_delete_and_nudge_work_on_the_selection() {
        let mut editor = editor();
        let original = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        editor.duplicate_selected();
        assert_eq!(editor.elements.len(), 2);
        let copy = editor.selected[0].clone();
        assert_ne!(copy, original);
        assert_eq!(editor.element(&copy).unwrap().x, DUPLICATE_OFFSET);
        editor.nudge(vec2(-2., 0.));
        assert_eq!(editor.element(&copy).unwrap().x, DUPLICATE_OFFSET - 2.);
        editor.delete_selected();
        assert_eq!(editor.elements.len(), 1);
        assert!(editor.selected.is_empty());
        editor.undo();
        assert_eq!(editor.elements.len(), 2);
    }

    #[test]
    fn reorder_moves_one_step_or_all_the_way() {
        let mut editor = editor();
        let ids: Vec<String> = (0..4)
            .map(|index| draw(&mut editor, Kind::Rectangle, (index as f32 * 100., 0.), (index as f32 * 100. + 50., 50.)))
            .collect();
        let order = |editor: &Editor| -> Vec<usize> {
            editor.elements.iter().map(|element| ids.iter().position(|id| *id == element.id).unwrap()).collect()
        };
        editor.selected = vec![ids[0].clone()];
        editor.reorder(Order::Forward);
        assert_eq!(order(&editor), [1, 0, 2, 3]);
        editor.reorder(Order::Front);
        assert_eq!(order(&editor), [1, 2, 3, 0]);
        editor.reorder(Order::Backward);
        assert_eq!(order(&editor), [1, 2, 0, 3]);
        editor.reorder(Order::Back);
        assert_eq!(order(&editor), [0, 1, 2, 3]);
    }

    #[test]
    fn copy_and_paste_puts_new_elements_under_the_pointer() {
        let mut editor = editor();
        let original = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        let copied = editor.copy().unwrap();
        editor.pointer_move(vec2(500., 300.), PLAIN);
        editor.paste(&copied);
        assert_eq!(editor.elements.len(), 2);
        let pasted = &editor.elements[1];
        assert_ne!(pasted.id, original);
        assert_eq!(pasted.center(), vec2(500., 300.));
        assert_eq!(editor.selected, vec![pasted.id.clone()]);
        editor.selected.clear();
        assert!(editor.copy().is_none());
        editor.paste("   ");
        assert_eq!(editor.elements.len(), 2);
    }

    #[test]
    fn panning_and_zooming_keep_the_scene_coordinates() {
        let mut editor = editor();
        editor.zoom_to(2., vec2(100., 100.));
        assert_eq!(editor.camera.to_scene(vec2(100., 100.)), vec2(100., 100.));
        editor.pointer_down(vec2(0., 0.), Button::Middle, PLAIN, 1);
        assert!(editor.is_panning());
        editor.pointer_move(vec2(40., 20.), PLAIN);
        editor.pointer_up();
        assert_eq!(editor.camera.to_screen(vec2(100., 100.)), vec2(140., 120.));
        // 缩放后画出来的图形仍然落在鼠标经过的画布位置
        let id = draw(&mut editor, Kind::Rectangle, (140., 120.), (240., 220.));
        assert_eq!(editor.element(&id).unwrap().bounds(), Rect { x: 100., y: 100., w: 50., h: 50. });
        editor.zoom_to(1000., vec2(0., 0.));
        assert_eq!(editor.camera.zoom, MAX_ZOOM);
        editor.space = true;
        editor.pointer_down(vec2(0., 0.), Button::Left, PLAIN, 1);
        assert!(editor.is_panning());
    }

    #[test]
    fn fit_centers_the_content_without_enlarging_it() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (1000., 1000.), (3000., 2000.));
        editor.fit(vec2(1096., 596.));
        assert!((editor.camera.zoom - 0.499).abs() < 0.01);
        let center = editor.camera.to_screen(vec2(2000., 1500.));
        assert!((center - vec2(548., 298.)).length() < 0.5);
        editor.clear();
        editor.fit(vec2(800., 600.));
        assert_eq!(editor.camera, Camera::default());
    }

    #[test]
    fn opening_a_file_replaces_everything_and_can_be_undone() {
        let mut editor = editor();
        let old = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        let loaded = file::load(&file::save(&[crate::whiteboard::core::model::tests::element(Kind::Ellipse, 5., 5., 20., 20.)], measure)).unwrap();
        editor.replace_all(loaded.elements);
        assert_eq!(editor.elements.len(), 1);
        assert!(editor.selected.is_empty());
        editor.undo();
        assert_eq!(editor.elements[0].id, old);
    }

    #[test]
    fn history_is_limited() {
        let mut editor = editor();
        for index in 0..HISTORY_LIMIT + 5 {
            draw(&mut editor, Kind::Rectangle, (0., 0.), (50. + index as f32, 50.));
        }
        assert_eq!(editor.undo.len(), HISTORY_LIMIT);
    }

    fn tidy(editor: &mut Editor) {
        editor.set_style(|style| style.roughness = 0);
    }

    #[test]
    fn tidy_arrows_snap_to_shapes_and_follow_them() {
        let mut editor = editor();
        tidy(&mut editor);
        let left = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        let right = draw(&mut editor, Kind::Rectangle, (300., 0.), (400., 60.));
        // 起点、终点都只是靠近边的中点
        let arrow = draw(&mut editor, Kind::Arrow, (104., 33.), (296., 27.));
        let found = editor.element(&arrow).unwrap().clone();
        assert_eq!(found.start_bind.as_ref().map(|bind| bind.id.as_str()), Some(left.as_str()));
        assert_eq!(found.end_bind.as_ref().map(|bind| bind.id.as_str()), Some(right.as_str()));
        assert_eq!(found.absolute_points(), vec![vec2(100., 30.), vec2(300., 30.)]);
        // 拖走右边的矩形，箭头的终点跟着走
        click(&mut editor, (320., 0.), PLAIN);
        drag(&mut editor, (320., 0.), (320., 100.), PLAIN);
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 30.), vec2(300., 130.)]);
        editor.undo();
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 30.), vec2(300., 30.)]);
    }

    #[test]
    fn hand_drawn_arrows_snap_too_unless_shift_is_held() {
        let mut editor = editor();
        let shape = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        assert_eq!(editor.style.roughness, 1);
        let arrow = draw(&mut editor, Kind::Arrow, (104., 33.), (250., 80.));
        let found = editor.element(&arrow).unwrap();
        assert_eq!(found.start_bind.as_ref().map(|bind| bind.id.as_str()), Some(shape.as_str()));
        assert_eq!(found.absolute_points()[0], vec2(100., 30.));
        // 按住 Shift 拖端点：不往形状上连
        editor.selected = vec![arrow.clone()];
        drag(&mut editor, (250., 80.), (104., 30.), Modifiers { shift: true });
        assert!(editor.element(&arrow).unwrap().end_bind.is_none());
    }

    fn elbow(editor: &mut Editor) {
        editor.set_arrow(ArrowKind::Elbow);
    }

    #[test]
    fn elbow_arrows_turn_at_right_angles_and_go_around_shapes() {
        let mut editor = editor();
        let left = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        let right = draw(&mut editor, Kind::Rectangle, (400., 200.), (500., 260.));
        elbow(&mut editor);
        let arrow = draw(&mut editor, Kind::Arrow, (102., 30.), (398., 230.));
        let found = editor.element(&arrow).unwrap().clone();
        assert_eq!(found.style.arrow, ArrowKind::Elbow);
        assert_eq!(found.absolute_points(), vec![vec2(100., 30.), vec2(250., 30.), vec2(250., 230.), vec2(400., 230.)]);
        assert_eq!(found.start_bind.as_ref().map(|bind| bind.id.as_str()), Some(left.as_str()));
        assert_eq!(found.end_bind.as_ref().map(|bind| bind.id.as_str()), Some(right.as_str()));
        // 两端能拖，三段中间各有一个圆点
        let kinds: Vec<Handle> = handles(&found, 1.).into_iter().map(|(handle, _)| handle).collect();
        assert_eq!(kinds, vec![Handle::Point(0), Handle::Point(3), Handle::Segment(0, true), Handle::Segment(1, false), Handle::Segment(2, true)]);

        // 在路上放一个形状，连线自己绕开
        let wall = draw(&mut editor, Kind::Rectangle, (220., 80.), (280., 180.));
        let area = editor.element(&wall).unwrap().aabb();
        let rerouted = editor.element(&arrow).unwrap().absolute_points();
        assert!(route::orthogonal(&rerouted), "{rerouted:?}");
        assert!(!route::blocked(&rerouted, &[area]), "{rerouted:?}");
        // 把挡路的拖走，在同一次拖动里连线回到原来的走法
        click(&mut editor, (220., 100.), PLAIN);
        drag(&mut editor, (220., 100.), (220., 600.), PLAIN);
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), found.absolute_points());

        // 拖动连着的形状，连线跟着重新找路
        click(&mut editor, (400., 220.), PLAIN);
        drag(&mut editor, (400., 220.), (400., 20.), PLAIN);
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 30.), vec2(400., 30.)]);
    }

    /// 左右两个形状，中间一条 Z 字折线：(100,30) → (250,30) → (250,230) → (400,230)。
    fn zigzag(editor: &mut Editor) -> (String, String, String) {
        let left = draw(editor, Kind::Rectangle, (0., 0.), (100., 60.));
        let right = draw(editor, Kind::Rectangle, (400., 200.), (500., 260.));
        elbow(editor);
        let arrow = draw(editor, Kind::Arrow, (102., 30.), (398., 230.));
        (left, right, arrow)
    }

    #[test]
    fn a_line_dragged_along_with_both_shapes_keeps_its_way() {
        let mut editor = editor();
        let (left, right, arrow) = zigzag(&mut editor);
        let wall = draw(&mut editor, Kind::Rectangle, (760., 80.), (800., 180.));
        let area = editor.element(&wall).unwrap().aabb();
        // 导入的图表会这样：拐弯不在正中间，字也不在一半的地方
        let own = [vec2(100., 30.), vec2(180., 30.), vec2(180., 230.), vec2(400., 230.)];
        let line = editor.element_mut(&arrow).unwrap();
        line.set_absolute_points(&own);
        line.label_at = 0.2;
        editor.selected = vec![left, right, arrow.clone()];
        editor.pointer_down(vec2(0., 20.), Button::Left, PLAIN, 1);
        // 路上压到别的形状时先绕开
        editor.pointer_move(vec2(600., 20.), PLAIN);
        let around = editor.element(&arrow).unwrap().absolute_points();
        assert!(!route::blocked(&around, &[area]), "{around:?}");
        // 过去之后恢复原来的走法，字也回到原来的地方
        editor.pointer_move(vec2(1200., 70.), PLAIN);
        editor.pointer_up();
        let moved = editor.element(&arrow).unwrap();
        assert_eq!(moved.absolute_points(), own.map(|point| point + vec2(1200., 50.)));
        assert_eq!(moved.label_at, 0.2);
    }

    fn line(editor: &Editor, id: &str) -> (Vec<Vec2>, Vec<usize>) {
        let element = editor.element(id).unwrap();
        (element.absolute_points(), element.fixed.clone())
    }

    #[test]
    fn dragging_the_dot_on_an_elbow_segment_moves_that_segment() {
        let mut editor = editor();
        let (_, _, arrow) = zigzag(&mut editor);
        // 竖段中间的圆点在 (250,130)：横着拖，指针是左右的
        assert_eq!(editor.hover(vec2(250., 130.)), Hover::Handle(Handle::Segment(1, false), 0.));
        drag(&mut editor, (250., 130.), (180., 140.), PLAIN);
        assert_eq!(line(&editor, &arrow), (vec![vec2(100., 30.), vec2(180., 30.), vec2(180., 230.), vec2(400., 230.)], vec![1]));
        assert!(editor.can_undo());
        editor.undo();
        assert_eq!(line(&editor, &arrow).1, Vec::<usize>::new());
        // 只是点一下不动：什么都不变，也不固定
        editor.redo();
        let before = line(&editor, &arrow);
        click(&mut editor, (180., 130.), PLAIN);
        assert_eq!(line(&editor, &arrow), before);
    }

    #[test]
    fn dragging_the_first_segment_steps_out_of_the_shape_before_bending() {
        let mut editor = editor();
        let (_, _, arrow) = zigzag(&mut editor);
        // 第一段从左边的形状出来：往上拖，先伸出 32 再拐上去
        drag(&mut editor, (175., 30.), (175., -40.), PLAIN);
        assert_eq!(
            line(&editor, &arrow),
            (vec![vec2(100., 30.), vec2(132., 30.), vec2(132., -40.), vec2(250., -40.), vec2(250., 230.), vec2(400., 230.)], vec![2])
        );
        // 拖到离原来的高度很近时吸回去，加出来的拐弯没了
        drag(&mut editor, (191., -40.), (191., 33.), PLAIN);
        assert_eq!(line(&editor, &arrow), (vec![vec2(100., 30.), vec2(250., 30.), vec2(250., 230.), vec2(400., 230.)], vec![]));
    }

    #[test]
    fn a_fixed_segment_stays_put_while_the_shapes_move() {
        let mut editor = editor();
        let (left, _, arrow) = zigzag(&mut editor);
        drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
        // 左边的形状往下挪 40：竖段还在 x = 180，只有第一段跟着下来
        click(&mut editor, (25., 0.), PLAIN);
        assert_eq!(editor.selected, vec![left.clone()]);
        drag(&mut editor, (50., 30.), (50., 70.), PLAIN);
        assert_eq!(line(&editor, &arrow), (vec![vec2(100., 70.), vec2(180., 70.), vec2(180., 230.), vec2(400., 230.)], vec![1]));
        // 挪到竖段右边去：线从形状右边出来，绕到下面再回到 x = 180；同一次拖回来，绕的弯又没了
        editor.pointer_down(vec2(50., 70.), Button::Left, PLAIN, 1);
        editor.pointer_move(vec2(250., 70.), PLAIN);
        let (around, fixed) = line(&editor, &arrow);
        assert!(route::orthogonal(&around) && around.len() > 4, "{around:?}");
        assert_eq!((around[fixed[0]].x, around[fixed[0] + 1].x), (180., 180.), "{around:?}");
        assert!(around[1].x > 300., "{around:?}");
        editor.pointer_move(vec2(50., 70.), PLAIN);
        editor.pointer_up();
        assert_eq!(line(&editor, &arrow), (vec![vec2(100., 70.), vec2(180., 70.), vec2(180., 230.), vec2(400., 230.)], vec![1]));
        // 两个形状和线一起拖：整条线平移，固定的段也跟着
        editor.select_all();
        drag(&mut editor, (50., 70.), (50., 170.), PLAIN);
        assert_eq!(line(&editor, &arrow).0, vec![vec2(100., 170.), vec2(180., 170.), vec2(180., 330.), vec2(400., 330.)]);
    }

    #[test]
    fn dragging_an_elbow_end_follows_the_pointer_over_several_moves() {
        let mut editor = editor();
        let (_, _, arrow) = zigzag(&mut editor);
        drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
        // 按住终点，先拖到右边形状的上边，再沿上边挪：中途点数会变，拖的还是终点
        editor.pointer_down(vec2(400., 230.), Button::Left, PLAIN, 1);
        editor.pointer_move(vec2(450., 203.), PLAIN);
        editor.pointer_move(vec2(470., 203.), PLAIN);
        editor.pointer_move(vec2(480., 140.), PLAIN);
        editor.pointer_up();
        let (points, fixed) = line(&editor, &arrow);
        assert!(route::orthogonal(&points), "{points:?}");
        assert_eq!(points.last(), Some(&vec2(480., 140.)), "{points:?}");
        assert_eq!((points[fixed[0]].x, points[fixed[0] + 1].x), (180., 180.), "{points:?}");
        // 没固定过的折线也一样：直的两点折线拖歪
        let mut plain = Editor::new(measure, 7);
        elbow(&mut plain);
        let arrow = draw(&mut plain, Kind::Arrow, (0., 0.), (200., 0.));
        plain.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 1);
        plain.pointer_move(vec2(200., 80.), PLAIN);
        plain.pointer_move(vec2(260., 120.), PLAIN);
        plain.pointer_up();
        let (points, _) = line(&plain, &arrow);
        assert!(route::orthogonal(&points), "{points:?}");
        assert_eq!(points.last(), Some(&vec2(260., 120.)), "{points:?}");
    }

    #[test]
    fn double_clicking_a_line_writes_on_it_and_the_text_moves_with_it() {
        let mut editor = editor();
        let arrow = draw(&mut editor, Kind::Arrow, (0., 0.), (200., 0.));
        editor.pointer_down(vec2(60., 1.), Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(vec2(60., 1.), Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(editor.editing_kind(), Some(Kind::Arrow));
        editor.insert_text("yes");
        editor.commit_text();
        let found = editor.element(&arrow).unwrap();
        assert_eq!(found.text, "yes");
        // 字在线的中间，那里的线断开了也能点中连线
        let layout = layout::layout(found, measure);
        let area = layout::label_box(found, &layout, measure);
        assert!(area.contains(vec2(100., 0.)), "{area:?}");
        editor.selected.clear();
        click(&mut editor, (100., area.y + 1.), PLAIN);
        assert_eq!(editor.selected, vec![arrow.clone()]);
        // 拖终点：字跟着到新的中间
        editor.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 1);
        editor.pointer_move(vec2(400., 0.), PLAIN);
        editor.pointer_up();
        let moved = editor.element(&arrow).unwrap();
        let area = layout::label_box(moved, &layout::layout(moved, measure), measure);
        assert!(area.contains(vec2(200., 0.)), "{area:?}");
        // 竖着的字盖住了折线中段的圆点时，圆点挪到字旁边
        let mut bent = Editor::new(measure, 9);
        let (_, _, line) = zigzag(&mut bent);
        let middle = bent.element(&line).unwrap().absolute_points()[1].lerp(bent.element(&line).unwrap().absolute_points()[2], 0.5);
        bent.element_mut(&line).unwrap().text = "yes".into();
        let found = bent.element(&line).unwrap();
        let label = layout::label_box(found, &layout::layout(found, measure), measure);
        let dot = handles_beside(found, 1., Some(label)).into_iter().find(|(handle, _)| *handle == Handle::Segment(1, false)).unwrap().1;
        assert!(label.contains(middle) && !label.contains(dot) && dot.x == middle.x, "{middle:?} {dot:?} {label:?}");
        // 再双击文字是接着改，整段选中
        editor.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(editor.selected_text().as_deref(), Some("yes"));
    }

    #[test]
    fn straight_and_curved_lines_take_extra_bends_and_drop_them_again() {
        let mut editor = editor();
        let line = draw(&mut editor, Kind::Line, (0., 0.), (200., 0.));
        // 只点一下中间的圆点不加点
        click(&mut editor, (100., 0.), PLAIN);
        assert_eq!(editor.element(&line).unwrap().points.len(), 2);
        assert!(!editor.can_redo());
        // 拖它：在这里加一个拐点，跟着鼠标走
        drag(&mut editor, (100., 0.), (120., 80.), PLAIN);
        assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(120., 80.), vec2(200., 0.)]);
        // 新的拐点两边又各有一个圆点，接着加
        drag(&mut editor, (60., 40.), (40., 100.), PLAIN);
        assert_eq!(editor.element(&line).unwrap().points.len(), 4);
        // 双击中间的拐点删掉
        editor.pointer_down(vec2(40., 100.), Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(vec2(40., 100.), Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(120., 80.), vec2(200., 0.)]);
        editor.undo();
        assert_eq!(editor.element(&line).unwrap().points.len(), 4);

        // 曲线：圆点在曲线上，加的点也在曲线上
        let mut editor = Editor::new(measure, 3);
        editor.set_arrow(ArrowKind::Curve);
        let curve = draw(&mut editor, Kind::Arrow, (0., 0.), (200., 0.));
        let found = editor.element(&curve).unwrap().clone();
        assert_eq!(found.points.len(), 3);
        let dots: Vec<Vec2> = handles(&found, 1.).into_iter().filter(|(handle, _)| matches!(handle, Handle::Insert(_))).map(|(_, at)| at).collect();
        assert_eq!(dots.len(), 2);
        let trace: Vec<Vec2> = found.trace().into_iter().map(|point| point + vec2(found.x, found.y)).collect();
        assert!(dots.iter().all(|dot| trace.iter().any(|point| (*point - *dot).length() < 3.)), "{dots:?}");
        drag(&mut editor, (dots[0].x, dots[0].y), (dots[0].x, dots[0].y - 30.), PLAIN);
        assert_eq!(editor.element(&curve).unwrap().points.len(), 4);
        // 只剩一个控制点时双击不删
        let middle = editor.element(&curve).unwrap().absolute_points()[1];
        editor.pointer_down(middle, Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(middle, Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(editor.element(&curve).unwrap().points.len(), 3);
        let middle = editor.element(&curve).unwrap().absolute_points()[1];
        editor.pointer_down(middle, Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(middle, Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(editor.element(&curve).unwrap().points.len(), 3);
    }

    #[test]
    fn lines_can_be_placed_point_by_point() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Line));
        click(&mut editor, (0., 0.), PLAIN);
        assert!(editor.placing_line());
        // 后面那个点跟着鼠标
        editor.pointer_move(vec2(100., 3.), PLAIN);
        let id = editor.elements.last().unwrap().id.clone();
        assert_eq!(editor.element(&id).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(100., 0.)]);
        click(&mut editor, (100., 3.), PLAIN);
        editor.pointer_move(vec2(100., 100.), PLAIN);
        click(&mut editor, (100., 100.), PLAIN);
        editor.pointer_move(vec2(170., 140.), PLAIN);
        // Enter：跟着鼠标的那段不要，点下的三个点留下，选中它
        editor.finish_line();
        assert!(!editor.placing_line());
        assert_eq!(editor.element(&id).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(100., 0.), vec2(100., 100.)]);
        assert_eq!((editor.selected.clone(), editor.tool), (vec![id.clone()], Tool::Select));
        editor.undo();
        assert!(editor.element(&id).is_none());

        // 双击结束：双击的地方是最后一个点
        editor.set_tool(Tool::Create(Kind::Arrow));
        click(&mut editor, (0., 200.), PLAIN);
        editor.pointer_move(vec2(150., 200.), PLAIN);
        click(&mut editor, (150., 200.), PLAIN);
        editor.pointer_move(vec2(150., 260.), PLAIN);
        editor.pointer_down(vec2(150., 260.), Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(vec2(150., 260.), Button::Left, PLAIN, 2);
        editor.pointer_up();
        let arrow = editor.elements.last().unwrap();
        assert_eq!(arrow.absolute_points(), vec![vec2(0., 200.), vec2(150., 200.), vec2(150., 260.)]);
        assert!(!editor.placing_line());

        // 点到形状上就连上并结束
        let shape = draw(&mut editor, Kind::Rectangle, (300., 0.), (400., 60.));
        editor.set_tool(Tool::Create(Kind::Arrow));
        click(&mut editor, (100., 400.), PLAIN);
        editor.pointer_move(vec2(200., 400.), PLAIN);
        click(&mut editor, (200., 400.), PLAIN);
        editor.pointer_move(vec2(302., 30.), PLAIN);
        click(&mut editor, (302., 30.), PLAIN);
        let bound = editor.elements.last().unwrap();
        assert!(!editor.placing_line());
        assert_eq!(bound.end_bind.as_ref().map(|bind| bind.id.as_str()), Some(shape.as_str()));
        assert_eq!(bound.points.len(), 3);

        // 只点了一下就按 Esc：什么都不留
        let count = editor.elements.len();
        editor.set_tool(Tool::Create(Kind::Line));
        click(&mut editor, (500., 500.), PLAIN);
        editor.escape();
        assert_eq!(editor.elements.len(), count);

        // 折线点两下：起点和终点，中间自己走
        elbow(&mut editor);
        editor.set_tool(Tool::Create(Kind::Arrow));
        click(&mut editor, (600., 0.), PLAIN);
        editor.pointer_move(vec2(700., 80.), PLAIN);
        click(&mut editor, (700., 80.), PLAIN);
        let routed = editor.elements.last().unwrap().absolute_points();
        assert!(!editor.placing_line());
        assert!(route::orthogonal(&routed) && routed.first() == Some(&vec2(600., 0.)) && routed.last() == Some(&vec2(700., 80.)), "{routed:?}");
    }

    #[test]
    fn grouped_elements_are_picked_and_moved_together() {
        let mut editor = editor();
        let a = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        let b = draw(&mut editor, Kind::Rectangle, (200., 0.), (300., 60.));
        let c = draw(&mut editor, Kind::Rectangle, (0., 200.), (100., 260.));
        editor.selected = vec![a.clone(), b.clone()];
        assert_eq!(editor.grouping(), (true, false));
        editor.group_selected();
        assert_eq!(editor.grouping(), (false, true));
        // 点中其中一个就是整组
        click(&mut editor, (700., 700.), PLAIN);
        click(&mut editor, (250., 0.), PLAIN);
        assert_eq!(editor.selected, vec![b.clone(), a.clone()]);
        // 拖动一起走
        drag(&mut editor, (250., 30.), (250., 80.), PLAIN);
        assert_eq!((editor.element(&a).unwrap().y, editor.element(&b).unwrap().y), (50., 50.));
        // 框选只框到一个也选中整组；Shift 点整组取消
        click(&mut editor, (700., 700.), PLAIN);
        drag(&mut editor, (-10., 40.), (110., 270.), PLAIN);
        assert_eq!(editor.selected.len(), 3);
        click(&mut editor, (250., 50.), SHIFT);
        assert_eq!(editor.selected, vec![c.clone()]);
        // 复制出来的是新的一组
        click(&mut editor, (0., 80.), PLAIN);
        editor.duplicate_selected();
        let copies: Vec<&Element> = editor.elements.iter().filter(|element| editor.selected.contains(&element.id)).collect();
        let original = editor.element(&a).unwrap().groups.clone();
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|copy| copy.groups.len() == 1 && copy.groups != original));
        // 拆开以后各选各的
        editor.selected = vec![a.clone(), b.clone()];
        editor.ungroup_selected();
        click(&mut editor, (700., 700.), PLAIN);
        click(&mut editor, (250., 50.), PLAIN);
        assert_eq!(editor.selected, vec![b.clone()]);
        // 存进文件再读回来编组还在
        editor.undo();
        // 选中框整组画一个，不在组里的单独画
        editor.selected = vec![a.clone(), b.clone(), c.clone()];
        let (loose, groups) = editor.selection_outlines();
        assert_eq!(loose.iter().map(|element| element.id.clone()).collect::<Vec<_>>(), vec![c.clone()]);
        assert_eq!(groups, vec![editor.element(&a).unwrap().aabb().union(editor.element(&b).unwrap().aabb())]);
        let loaded = file::load(&file::save(&editor.elements, measure)).unwrap().elements;
        assert_eq!(loaded.iter().find(|element| element.id == a).unwrap().groups, original);
    }

    #[test]
    fn double_clicking_a_fixed_dot_hands_the_line_back_to_auto_routing() {
        let mut editor = editor();
        let (_, _, arrow) = zigzag(&mut editor);
        let auto = line(&editor, &arrow);
        drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
        editor.pointer_down(vec2(180., 130.), Button::Left, PLAIN, 1);
        editor.pointer_up();
        editor.pointer_down(vec2(180., 130.), Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(line(&editor, &arrow), auto);
        editor.undo();
        assert_eq!(line(&editor, &arrow).1, vec![1]);
    }

    #[test]
    fn fixed_segments_are_saved_and_survive_a_type_change_reset() {
        let mut editor = editor();
        let (_, _, arrow) = zigzag(&mut editor);
        drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
        let saved = file::save(&editor.elements, measure);
        let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let entry = value["elements"].as_array().unwrap().iter().find(|entry| entry["id"] == arrow.as_str()).unwrap();
        assert_eq!(entry["fixedSegments"], serde_json::json!([{ "index": 2, "start": [80., 0.], "end": [80., 200.] }]));
        let loaded = file::load(&saved).unwrap().elements;
        assert_eq!(loaded.iter().find(|element| element.id == arrow).unwrap().fixed, vec![1]);
        // 换成直线再换回折线：手动调的都不要了
        editor.selected = vec![arrow.clone()];
        editor.set_arrow(ArrowKind::Straight);
        editor.set_arrow(ArrowKind::Elbow);
        assert!(editor.element(&arrow).unwrap().fixed.is_empty());
    }

    #[test]
    fn clicking_a_bound_arrow_keeps_it_attached() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        draw(&mut editor, Kind::Rectangle, (400., 0.), (500., 60.));
        let arrow = draw(&mut editor, Kind::Arrow, (102., 30.), (398., 30.));
        let undo = editor.undo.len();
        click(&mut editor, (700., 700.), PLAIN);
        click(&mut editor, (250., 30.), PLAIN);
        assert_eq!(editor.selected, vec![arrow.clone()]);
        assert!(editor.element(&arrow).unwrap().start_bind.is_some());
        assert_eq!(editor.undo.len(), undo);
        // 拖走它才断开（中间的圆点是加拐点用的，从别处拖）
        drag(&mut editor, (180., 30.), (180., 130.), PLAIN);
        assert!(editor.element(&arrow).unwrap().start_bind.is_none());
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 130.), vec2(400., 130.)]);
    }

    #[test]
    fn deleting_what_was_in_the_way_straightens_the_elbow_again() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        draw(&mut editor, Kind::Rectangle, (400., 0.), (500., 60.));
        elbow(&mut editor);
        let arrow = draw(&mut editor, Kind::Arrow, (102., 30.), (398., 30.));
        let direct = vec![vec2(100., 30.), vec2(400., 30.)];
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), direct);
        let wall = draw(&mut editor, Kind::Rectangle, (220., -40.), (280., 100.));
        assert!(editor.element(&arrow).unwrap().points.len() > 2);
        editor.selected = vec![wall];
        editor.delete_selected();
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), direct);
    }

    #[test]
    fn switching_the_line_type_reshapes_selected_lines() {
        let mut editor = editor();
        let arrow = draw(&mut editor, Kind::Arrow, (0., 0.), (200., 100.));
        assert_eq!(editor.element(&arrow).unwrap().points.len(), 2);
        editor.set_arrow(ArrowKind::Elbow);
        let points = editor.element(&arrow).unwrap().absolute_points();
        assert!(points.len() > 2 && route::orthogonal(&points), "{points:?}");
        editor.set_arrow(ArrowKind::Curve);
        let curve = editor.element(&arrow).unwrap().clone();
        assert_eq!(curve.points.len(), 3);
        assert_eq!((curve.absolute_points()[0], curve.absolute_points()[2]), (vec2(0., 0.), vec2(200., 100.)));
        // 中间的控制点也能拖，两段中间还各有一个加点的圆点
        assert_eq!(handles(&curve, 1.).len(), 5);
        let middle = curve.absolute_points()[1];
        drag(&mut editor, (middle.x, middle.y), (150., 0.), PLAIN);
        assert_eq!(editor.element(&arrow).unwrap().absolute_points()[1], vec2(150., 0.));
        // 拖端点，弯的样子跟着转
        drag(&mut editor, (200., 100.), (0., 200.), PLAIN);
        let moved = editor.element(&arrow).unwrap().absolute_points();
        assert_eq!(moved[2], vec2(0., 200.));
        assert!((moved[1] - vec2(150., 0.)).length() > 10.);
        editor.set_arrow(ArrowKind::Straight);
        assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(0., 200.)]);
        editor.undo();
        assert_eq!(editor.element(&arrow).unwrap().points.len(), 3);
    }

    #[test]
    fn pictures_land_in_the_middle_and_keep_their_shape() {
        let mut editor = editor();
        let picture = Picture {
            id: "p".into(),
            mime: "image/png".into(),
            data: std::sync::Arc::new(Vec::new()),
        };
        editor.insert_picture(picture, (2000., 1000.), vec2(1000., 800.));
        let image = editor.elements[0].clone();
        assert_eq!(image.kind, Kind::Image);
        assert_eq!((image.width, image.height), (600., 300.));
        assert_eq!(image.center(), vec2(500., 400.));
        assert_eq!(editor.selected, vec![image.id.clone()]);
        // 拖角上的手柄，比例不变
        let corner = handles(&image, 1.).into_iter().find(|(handle, _)| *handle == Handle::Resize(1, 1)).unwrap().1;
        drag(&mut editor, (corner.x, corner.y), (corner.x + 100., corner.y + 10.), PLAIN);
        let resized = &editor.elements[0];
        assert!((resized.width / resized.height - 2.).abs() < 0.01, "{} {}", resized.width, resized.height);
        assert!(resized.width > 650.);
        editor.undo();
        editor.undo();
        assert!(editor.elements.is_empty());
    }

    #[test]
    fn each_end_takes_its_own_head() {
        let mut editor = editor();
        let arrow = draw(&mut editor, Kind::Arrow, (0., 0.), (100., 0.));
        assert_eq!(editor.shown_heads(), (None, Some(Head::Arrow)));
        editor.set_head(false, Some(Head::Diamond));
        editor.set_head(true, Some(Head::ZeroOrMany));
        let found = editor.element(&arrow).unwrap();
        assert_eq!((found.start_head, found.end_head), (Some(Head::Diamond), Some(Head::ZeroOrMany)));
        // 以后画的箭头也是这样
        let next = draw(&mut editor, Kind::Arrow, (0., 50.), (100., 50.));
        assert_eq!(editor.element(&next).unwrap().start_head, Some(Head::Diamond));
        editor.set_head(true, None);
        assert_eq!(editor.element(&next).unwrap().end_head, None);
    }

    #[test]
    fn frames_carry_what_is_inside_them() {
        let mut editor = editor();
        let frame = draw(&mut editor, Kind::Frame, (0., 0.), (300., 200.));
        let inside = draw(&mut editor, Kind::Rectangle, (50., 50.), (150., 120.));
        let outside = draw(&mut editor, Kind::Rectangle, (400., 50.), (500., 120.));
        assert_eq!(editor.element(&inside).unwrap().frame.as_deref(), Some(frame.as_str()));
        assert!(editor.element(&outside).unwrap().frame.is_none());
        // 画框只有边框能点中，拖它的时候里面的东西一起走
        click(&mut editor, (0., 60.), PLAIN);
        assert_eq!(editor.selected, vec![frame.clone()]);
        drag(&mut editor, (0., 60.), (20., 70.), PLAIN);
        let moved = editor.element(&inside).unwrap();
        assert_eq!((moved.x, moved.y), (70., 60.));
        assert_eq!(editor.element(&outside).unwrap().x, 400.);
        // 删掉画框，里面的也删掉
        editor.delete_selected();
        assert_eq!(editor.elements.iter().map(|element| element.id.clone()).collect::<Vec<_>>(), vec![outside]);
    }

    #[test]
    fn sticky_notes_start_yellow_and_take_text_right_away() {
        let mut editor = editor();
        editor.set_style(|style| style.background = Some(Color(1, 2, 3)));
        editor.set_tool(Tool::Create(Kind::Sticky));
        click(&mut editor, (200., 200.), PLAIN);
        assert_eq!(editor.editing_kind(), Some(Kind::Sticky));
        editor.insert_text("待办");
        editor.commit_text();
        let note = editor.elements.last().unwrap();
        assert_eq!((note.kind, note.text.as_str()), (Kind::Sticky, "待办"));
        assert_eq!((note.width, note.height), (STICKY_SIZE, STICKY_SIZE));
        assert_eq!(note.style.background, Some(STICKY_COLOR));
        assert_eq!((note.x, note.y), (100., 100.));
    }

    #[test]
    fn shapes_hold_text_and_grow_to_fit_it() {
        let mut editor = editor();
        let rect = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 40.));
        editor.pointer_down(vec2(50., 20.), Button::Left, PLAIN, 2);
        editor.pointer_up();
        assert_eq!(editor.editing_kind(), Some(Kind::Rectangle));
        // 每个字宽 10，一行放 8 个；24 个字要三行，每行高 25
        editor.insert_text(&"字".repeat(24));
        editor.commit_text();
        let found = editor.element(&rect).unwrap();
        assert_eq!(found.text.chars().count(), 24);
        assert_eq!(found.height, 95.);
    }

    #[test]
    fn a_slider_drag_is_one_undo_step() {
        let mut editor = editor();
        let rect = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 40.));
        editor.begin_adjusting();
        for opacity in [80, 60, 40] {
            editor.set_style(|style| style.opacity = opacity);
        }
        editor.end_adjusting();
        assert_eq!(editor.element(&rect).unwrap().style.opacity, 40);
        editor.undo();
        assert_eq!(editor.element(&rect).unwrap().style.opacity, 100);
    }

    #[test]
    fn inserted_groups_land_in_the_middle_with_fresh_ids() {
        let mut editor = editor();
        let mut first = Element::new(Kind::Rectangle, "a".into(), 1, Style::default(), vec2(0., 0.));
        (first.width, first.height) = (100., 50.);
        let mut second = Element::new(Kind::Arrow, "b".into(), 2, Style::default(), vec2(50., 50.));
        second.points.push(vec2(0., 50.));
        second.refresh_size();
        second.start_bind = Some(Bind { id: "a".into(), ratio: vec2(0.5, 1.) });
        editor.insert_in_view(vec![first, second], vec2(800., 600.));
        assert_eq!(editor.elements.len(), 2);
        let rect = &editor.elements[0];
        assert_ne!(rect.id, "a");
        assert_eq!((rect.x, rect.y), (350., 250.));
        assert_eq!(editor.elements[1].start_bind.as_ref().unwrap().id, rect.id);
        assert_eq!(editor.selected.len(), 2);
        editor.undo();
        assert!(editor.elements.is_empty());
    }

    /// 一块 100×50 的矩形，左上角在原点，用来反复导入。
    fn block() -> Vec<Element> {
        let mut rect = Element::new(Kind::Rectangle, "a".into(), 1, Style::default(), vec2(0., 0.));
        (rect.width, rect.height) = (100., 50.);
        vec![rect]
    }

    #[test]
    fn repeated_imports_go_to_empty_space_and_never_overlap() {
        let mut editor = editor();
        let viewport = vec2(800., 600.);
        for _ in 0..6 {
            editor.insert_in_view(block(), viewport);
        }
        let boxes: Vec<Rect> = editor.elements.iter().map(|element| element.bounds()).collect();
        assert_eq!(boxes.len(), 6);
        for (index, first) in boxes.iter().enumerate() {
            for second in &boxes[index + 1..] {
                // 不重叠，还留出间距
                assert!(!first.expanded(INSERT_GAP - 1.).intersects(*second), "{first:?} {second:?}");
            }
        }
        // 第一块在正中，后面的挨着放，不会跑得很远
        assert_eq!((boxes[0].x, boxes[0].y), (350., 275.));
        let all = boxes.iter().copied().reduce(Rect::union).unwrap();
        assert!(all.w < 800. && all.h < 600., "{all:?}");
    }

    #[test]
    fn an_import_beside_another_lines_up_with_it() {
        let mut editor = editor();
        let viewport = vec2(800., 600.);
        // 先放一块占住正中，下一块放到它旁边时和它上边或左边对齐
        editor.insert_in_view(block(), viewport);
        editor.insert_in_view(block(), viewport);
        let (first, second) = (editor.elements[0].bounds(), editor.elements[1].bounds());
        assert!((first.y - second.y).abs() < 0.01 || (first.x - second.x).abs() < 0.01, "{first:?} {second:?}");
    }

    #[test]
    fn pictures_also_go_beside_what_is_there() {
        let mut editor = editor();
        editor.insert_in_view(block(), vec2(800., 600.));
        let picture = Picture { id: "p".into(), mime: "image/png".into(), data: std::sync::Arc::new(Vec::new()) };
        editor.insert_picture(picture, (100., 50.), vec2(800., 600.));
        let (first, second) = (editor.elements[0].bounds(), editor.elements[1].bounds());
        assert!(!first.intersects(second), "{first:?} {second:?}");
    }

    #[test]
    fn a_spot_out_of_view_brings_the_view_along() {
        let mut editor = editor();
        let viewport = vec2(800., 600.);
        // 一块大板子占满了视野，新内容只能放到外面
        let mut wall = Element::new(Kind::Rectangle, "w".into(), 1, Style::default(), vec2(-200., -200.));
        (wall.width, wall.height) = (1200., 1000.);
        editor.insert_in_view(vec![wall], viewport);
        editor.camera = Camera::default();
        editor.insert_in_view(block(), viewport);
        let placed = editor.elements[1].bounds();
        let (top_left, bottom_right) = (editor.camera.to_scene(Vec2::default()), editor.camera.to_scene(viewport));
        let seen = Rect { x: top_left.x, y: top_left.y, w: bottom_right.x - top_left.x, h: bottom_right.y - top_left.y };
        assert!(seen.contains_rect(placed), "{placed:?} not in {seen:?}");
        assert!(!placed.intersects(editor.elements[0].bounds()));
    }

    #[test]
    fn restoring_a_board_tidies_it_without_an_undo_step() {
        let mut editor = editor();
        let mut frame = Element::new(Kind::Frame, "f".into(), 1, Style::default(), vec2(0., 0.));
        (frame.width, frame.height) = (300., 200.);
        let mut rect = Element::new(Kind::Rectangle, "r".into(), 2, Style::default(), vec2(50., 50.));
        (rect.width, rect.height) = (100., 50.);
        editor.restore(vec![frame, rect]);
        assert_eq!(editor.element("r").unwrap().frame.as_deref(), Some("f"));
        click(&mut editor, (100., 50.), PLAIN);
        assert!(!editor.can_undo());
    }

    #[test]
    fn only_the_dragged_elements_are_active() {
        let mut editor = editor();
        let still = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
        let moving = draw(&mut editor, Kind::Rectangle, (100., 0.), (150., 50.));
        editor.pointer_down(vec2(100., 25.), Button::Left, PLAIN, 1);
        assert!(editor.active().contains(moving.as_str()) && !editor.active().contains(still.as_str()));
        editor.pointer_up();
        assert!(!editor.active().contains(moving.as_str()));
    }

    /// 沿着一圈点拖一遍套索。
    fn lasso(editor: &mut Editor, outline: &[(f32, f32)], modifiers: Modifiers) {
        editor.set_tool(Tool::Lasso);
        editor.pointer_down(vec2(outline[0].0, outline[0].1), Button::Left, modifiers, 1);
        for point in &outline[1..] {
            editor.pointer_move(vec2(point.0, point.1), modifiers);
        }
    }

    #[test]
    fn lasso_selects_what_it_encloses_and_then_drags_it() {
        let mut editor = editor();
        let inside = draw(&mut editor, Kind::Rectangle, (100., 100.), (160., 140.));
        let line = draw(&mut editor, Kind::Line, (120., 160.), (180., 180.));
        let outside = draw(&mut editor, Kind::Rectangle, (400., 100.), (460., 140.));
        let around = [(80., 80.), (200., 80.), (200., 200.), (80., 200.)];
        lasso(&mut editor, &around, PLAIN);
        // 还没松手就能看到圈住了什么
        assert_eq!(editor.lasso().map(<[Vec2]>::len), Some(4));
        assert_eq!(editor.selected, vec![inside.clone(), line.clone()]);
        editor.pointer_up();
        assert!(editor.lasso().is_none());
        assert_eq!((editor.tool, editor.selected.len()), (Tool::Lasso, 2));
        assert!(!editor.can_undo() || editor.elements.len() == 3);

        // 按在选中的东西上拖，是移动，不是重新圈
        let before = editor.element(&inside).unwrap().bounds();
        assert_eq!(editor.hover(vec2(130., 120.)), Hover::Element);
        drag(&mut editor, (130., 120.), (150., 150.), PLAIN);
        assert_eq!(editor.element(&inside).unwrap().bounds(), Rect { x: before.x + 20., y: before.y + 30., ..before });
        assert_eq!(editor.element(&line).unwrap().bounds().x, 140.);
        assert_eq!(editor.element(&outside).unwrap().bounds().x, 400.);
        assert_eq!(editor.selected.len(), 2);

        // 按住 Shift 再圈是加选；不按是重新选
        lasso(&mut editor, &[(380., 80.), (480., 80.), (480., 160.), (380., 160.)], PLAIN);
        editor.pointer_up();
        assert_eq!(editor.selected, vec![outside.clone()]);
        editor.pointer_down(vec2(90., 90.), Button::Left, SHIFT, 1);
        for point in [(240., 90.), (240., 240.), (90., 240.)] {
            editor.pointer_move(vec2(point.0, point.1), SHIFT);
        }
        editor.pointer_up();
        assert_eq!(editor.selected.len(), 3);
    }

    #[test]
    fn lasso_ignores_elements_that_are_mostly_outside() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (100., 100.), (300., 200.));
        // 只圈住了左上角
        lasso(&mut editor, &[(80., 80.), (160., 80.), (160., 160.), (80., 160.)], PLAIN);
        editor.pointer_up();
        assert!(editor.selected.is_empty());
        // 两个点圈不出范围
        lasso(&mut editor, &[(0., 0.), (500., 500.)], PLAIN);
        editor.pointer_up();
        assert!(editor.selected.is_empty());
    }

    #[test]
    fn bucket_fills_the_shape_under_the_pointer() {
        let mut editor = editor();
        let frame = draw(&mut editor, Kind::Frame, (0., 0.), (400., 300.));
        let rect = draw(&mut editor, Kind::Rectangle, (50., 50.), (150., 120.));
        let ellipse = draw(&mut editor, Kind::Ellipse, (200., 50.), (300., 150.));
        editor.set_tool(Tool::Bucket);
        let red = Color(0xff, 0xc9, 0xc9);
        editor.bucket = (Some(red), FillStyle::CrossHatch);

        // 空心的矩形点不中里面，油漆桶照样能填
        click(&mut editor, (100., 85.), PLAIN);
        let filled = editor.element(&rect).unwrap().style;
        assert_eq!((filled.background, filled.fill), (Some(red), FillStyle::CrossHatch));
        assert_eq!(editor.tool, Tool::Bucket);
        // 椭圆外接框的角上不算在椭圆里，填的是后面的画框
        click(&mut editor, (203., 53.), PLAIN);
        assert_eq!(editor.element(&ellipse).unwrap().style.background, None);
        assert_eq!(editor.element(&frame).unwrap().style.background, Some(red));
        // 点在什么都没有的地方不产生撤销记录
        let steps = editor.undo.len();
        click(&mut editor, (900., 900.), PLAIN);
        assert_eq!(editor.undo.len(), steps);

        // 选透明就是清掉背景；每次填充是一步撤销
        editor.bucket.0 = None;
        click(&mut editor, (100., 85.), PLAIN);
        assert_eq!(editor.element(&rect).unwrap().style.background, None);
        editor.undo();
        assert_eq!(editor.element(&rect).unwrap().style.background, Some(red));
    }

    #[test]
    fn bucket_keeps_sticky_notes_solid() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Sticky));
        click(&mut editor, (300., 300.), PLAIN);
        editor.commit_text();
        editor.set_tool(Tool::Bucket);
        editor.bucket = (Some(Color(0xb2, 0xf2, 0xbb)), FillStyle::Hachure);
        click(&mut editor, (300., 300.), PLAIN);
        let note = editor.elements[0].style;
        assert_eq!((note.background, note.fill), (Some(Color(0xb2, 0xf2, 0xbb)), FillStyle::Solid));
    }

    #[test]
    fn sticky_notes_and_comments_remember_the_day_they_were_made() {
        let mut editor = editor();
        editor.today = "2026-11-11".into();
        editor.set_tool(Tool::Create(Kind::Sticky));
        click(&mut editor, (300., 300.), PLAIN);
        editor.insert_text("备忘");
        editor.commit_text();
        assert_eq!(editor.elements[0].date, "2026-11-11");
        // 复制出来的还是原来的日期
        editor.today = "2026-12-01".into();
        editor.duplicate_selected();
        assert_eq!(editor.elements[1].date, "2026-11-11");
    }

    const NOW: &str = "2026-11-12 09:30";

    #[test]
    fn comments_sit_above_the_canvas_out_of_reach_of_its_tools() {
        let mut editor = editor();
        draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
        editor.set_tool(Tool::Create(Kind::Comment));
        // 评论工具点在画布上，编辑器自己不放东西
        click(&mut editor, (200., 100.), PLAIN);
        assert_eq!(editor.elements.len(), 1);
        assert_eq!(editor.add_comment(vec2(200., 100.), "   ", NOW), None);
        let id = editor.add_comment(vec2(200., 100.), " 这里要改 ", NOW).unwrap();
        let comment = editor.element(&id).unwrap().clone();
        assert_eq!((comment.kind, comment.tip(), comment.text.as_str(), comment.date.as_str()), (Kind::Comment, vec2(200., 100.), "这里要改", NOW));

        // 点、框选、全选、橡皮擦都碰不到它，导出的图里也没有
        editor.set_tool(Tool::Select);
        click(&mut editor, (210., 90.), PLAIN);
        assert!(editor.selected.is_empty());
        drag(&mut editor, (-50., -50.), (400., 400.), PLAIN);
        assert_eq!(editor.selected.len(), 1);
        editor.select_all();
        assert_eq!(editor.selected.len(), 1);
        editor.set_tool(Tool::Eraser);
        drag(&mut editor, (205., 95.), (215., 85.), PLAIN);
        assert_eq!(editor.comments().count(), 1);
        assert_eq!(editor.export_set().iter().map(|element| element.kind).collect::<Vec<_>>(), [Kind::Rectangle]);

        // 放下评论可以撤销
        editor.undo();
        assert_eq!(editor.comments().count(), 0);
        editor.redo();
        assert_eq!(editor.comments().count(), 1);
    }

    #[test]
    fn comment_threads_take_replies_edits_and_get_resolved() {
        let mut editor = editor();
        let id = editor.add_comment(vec2(10., 10.), "第一条", NOW).unwrap();
        editor.reply_to_comment(&id, "", NOW);
        editor.reply_to_comment(&id, "补充一下", "2026-11-12 10:00");
        editor.reply_to_comment(&id, "再补充", "2026-11-12 10:05");
        let texts = |editor: &Editor| -> Vec<String> {
            let comment = editor.element(&id).unwrap();
            std::iter::once(comment.text.clone()).chain(comment.replies.iter().map(|reply| reply.text.clone())).collect()
        };
        assert_eq!(texts(&editor), ["第一条", "补充一下", "再补充"]);
        editor.edit_comment(&id, 0, "第一条（改）");
        editor.edit_comment(&id, 2, "再补充（改）");
        editor.edit_comment(&id, 1, "  ");
        assert_eq!(texts(&editor), ["第一条（改）", "补充一下", "再补充（改）"]);
        editor.delete_reply(&id, 1);
        editor.delete_reply(&id, 9);
        assert_eq!(texts(&editor), ["第一条（改）", "再补充（改）"]);

        editor.resolve_comment(&id, true);
        assert!(editor.element(&id).unwrap().resolved);
        // 处理完的评论又有人回复，就重新打开
        editor.reply_to_comment(&id, "还有问题", NOW);
        assert!(!editor.element(&id).unwrap().resolved);
        editor.undo();
        assert!(editor.element(&id).unwrap().resolved);

        editor.delete_comment(&id);
        assert_eq!(editor.comments().count(), 0);
    }

    #[test]
    fn dragging_a_comment_is_one_undo_step_and_frames_leave_it_alone() {
        let mut editor = editor();
        draw(&mut editor, Kind::Frame, (0., 0.), (300., 300.));
        let id = editor.add_comment(vec2(100., 100.), "看这里", NOW).unwrap();
        assert_eq!(editor.element(&id).unwrap().frame, None);
        let steps = editor.undo.len();
        editor.drag_comment(&id, vec2(120., 110.));
        editor.drag_comment(&id, vec2(150., 140.));
        editor.drop_comment();
        assert_eq!((editor.element(&id).unwrap().tip(), editor.undo.len()), (vec2(150., 140.), steps + 1));
        editor.undo();
        assert_eq!(editor.element(&id).unwrap().tip(), vec2(100., 100.));

        // 把评论的位置挪到屏幕上指定的地方
        editor.bring_to(vec2(100., 100.), vec2(400., 300.));
        assert_eq!(editor.camera.to_screen(vec2(100., 100.)), vec2(400., 300.));
    }

    /// 拖到一半、还没松手。
    fn half_drag(editor: &mut Editor, from: (f32, f32), to: (f32, f32)) {
        editor.pointer_down(vec2(from.0, from.1), Button::Left, PLAIN, 1);
        editor.pointer_move(vec2(to.0, to.1), PLAIN);
    }

    fn position(editor: &Editor, id: &str) -> (f32, f32) {
        let element = editor.element(id).unwrap();
        (element.x, element.y)
    }

    fn solid(editor: &mut Editor) -> String {
        let id = draw(editor, Kind::Rectangle, (0., 0.), (100., 80.));
        editor.set_style(|style| style.background = Some(Color(1, 2, 3)));
        id
    }

    #[test]
    fn undo_in_the_middle_of_a_drag_takes_back_that_drag() {
        let mut editor = editor();
        let id = solid(&mut editor);
        half_drag(&mut editor, (50., 40.), (150., 40.));
        assert_eq!(position(&editor, &id), (100., 0.));
        editor.undo();
        assert_eq!(position(&editor, &id), (0., 0.));
        // 鼠标还按着，接着动、再松手都不该再改画布，也不能把重做冲掉
        editor.pointer_move(vec2(300., 40.), PLAIN);
        editor.pointer_up();
        assert_eq!(position(&editor, &id), (0., 0.));
        assert!(editor.can_redo());
        editor.redo();
        assert_eq!(position(&editor, &id), (100., 0.));
    }

    #[test]
    fn a_command_in_the_middle_of_a_drag_leaves_both_undoable() {
        let mut editor = editor();
        let id = solid(&mut editor);
        half_drag(&mut editor, (50., 40.), (150., 40.));
        editor.nudge(vec2(0., 5.));
        editor.pointer_move(vec2(400., 40.), PLAIN);
        editor.pointer_up();
        assert_eq!(position(&editor, &id), (100., 5.));
        editor.undo();
        assert_eq!(position(&editor, &id), (100., 0.));
        editor.undo();
        assert_eq!(position(&editor, &id), (0., 0.));
    }

    #[test]
    fn switching_tools_in_the_middle_of_drawing_keeps_one_undo_step() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Rectangle));
        half_drag(&mut editor, (0., 0.), (100., 80.));
        editor.set_tool(Tool::Create(Kind::Ellipse));
        editor.pointer_up();
        assert_eq!(editor.tool, Tool::Create(Kind::Ellipse));
        assert_eq!(editor.elements.len(), 1);
        editor.undo();
        assert!(editor.elements.is_empty());
        assert!(!editor.can_undo());
    }

    #[test]
    fn a_second_button_does_not_disturb_the_drag() {
        let mut editor = editor();
        editor.set_tool(Tool::Create(Kind::Rectangle));
        half_drag(&mut editor, (0., 0.), (1., 1.));
        editor.pointer_down(vec2(1., 1.), Button::Middle, PLAIN, 1);
        editor.pointer_move(vec2(100., 80.), PLAIN);
        editor.pointer_up();
        assert_eq!(editor.elements.len(), 1);
        assert_eq!(editor.elements[0].bounds(), Rect { x: 0., y: 0., w: 100., h: 80. });
    }

    #[test]
    fn typing_an_opacity_then_dragging_are_two_steps() {
        let mut editor = editor();
        let id = solid(&mut editor);
        editor.begin_adjusting();
        editor.set_style(|style| style.opacity = 50);
        // 输入框失去焦点的通知要到下一帧才来，这时已经按下鼠标开始拖了
        half_drag(&mut editor, (50., 40.), (150., 40.));
        editor.end_adjusting();
        editor.pointer_move(vec2(250., 40.), PLAIN);
        editor.pointer_up();
        assert_eq!(position(&editor, &id), (200., 0.));
        editor.undo();
        assert_eq!((position(&editor, &id), editor.element(&id).unwrap().style.opacity), ((0., 0.), 50));
        editor.undo();
        assert_eq!(editor.element(&id).unwrap().style.opacity, 100);
    }
}
