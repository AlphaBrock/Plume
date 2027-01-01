//! 画布的全部操作：工具、选择、拖动、文字编辑、撤销。不依赖窗口，board.rs 只负责把事件转过来再把结果画出来。
//! 这里是编辑器的状态、命中检测、撤销和视图，其余按操作分在子模块里。

mod arrange;
mod binding;
mod comments;
mod elements;
mod pointer;
mod selection;
mod snapping;
mod print;
mod style;
mod text;

use std::collections::HashSet;

use crate::whiteboard::core::elbow;
use crate::whiteboard::core::layout;
pub use crate::whiteboard::core::layout::Measure;
pub use arrange::Arrange;
pub use print::Printed;
pub use style::{Subject, shared_of, shared_style};
use crate::whiteboard::core::model::{
    Head, Color, Element, FillStyle, Handle, Kind, Rect, Style, Vec2, handles_beside, vec2,
};
use crate::whiteboard::render::{Camera, extent};
use crate::whiteboard::render::rough::Rng;
use crate::whiteboard::core::text_edit::TextEdit;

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
/// 连线接近水平或垂直时拉直；拖动时离旁边元素的边、中线这么近就对齐
const ALIGN_TOLERANCE: f32 = 6.;
/// 拖折线的段时，按下后挪开这么远才开始动；没挪开这么远的拖动不去对齐，算是点了一下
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
    /// 按住 Ctrl 时和旁边的元素对齐，平时不吸附、不出参考线
    pub ctrl: bool,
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
    /// 和连线另一端、旁边的元素对齐时的参考线
    pub guides: Vec<(Vec2, Vec2)>,
}

#[derive(Debug, PartialEq)]
enum Drag {
    None,
    Pan { last: Vec2 },
    Create { id: String, origin: Vec2 },
    Draw { id: String },
    /// area 是按下时这些元素占的范围，moved 是到现在一共挪了多少：总从按下的位置算，对齐时才不会越差越多
    Move { origin: Vec2, moved: Vec2, area: Option<Rect>, ids: Vec<String> },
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
    /// 画完一个不跳回选择工具，接着画下一个
    pub keep_tool: bool,
    /// 画布区域的大小（屏幕像素），由窗口填。拖动时只和看得见的元素对齐
    pub viewport: Vec2,
    /// 这次拖动可以对齐的东西
    aligners: Vec<Rect>,
    /// 复制样式时记住的元素
    copied_style: Option<Element>,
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
            keep_tool: false,
            viewport: Vec2::default(),
            aligners: Vec::new(),
            copied_style: None,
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

    /// 最上面那个被点中的元素。锁定的点不中，好像它不在那里。
    fn hit(&self, point: Vec2) -> Option<&Element> {
        self.topmost(point, false)
    }

    /// 点中的锁定元素。只有单击时用：选中它才能解锁。
    fn locked_at(&self, point: Vec2) -> Option<&Element> {
        self.topmost(point, true)
    }

    fn topmost(&self, point: Vec2, locked: bool) -> Option<&Element> {
        let tolerance = self.reach(HIT_TOLERANCE);
        // 评论浮在画布上面，由窗口自己管，画布上的工具碰不到
        self.elements
            .iter()
            .rev()
            .filter(|element| element.kind != Kind::Comment && element.locked == locked)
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
        let inside = self.on_selection(point);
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
        self.settle_pins();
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

    pub fn set_tool(&mut self, tool: Tool) {
        self.settle();
        self.tool = tool;
        self.snap = None;
        if !self.selects() {
            self.selected.clear();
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

    /// 平移画面，让 point（画布坐标）落在屏幕上的 target。
    pub fn bring_to(&mut self, point: Vec2, target: Vec2) {
        let shown = self.camera.to_screen(point);
        self.pan(target - shown);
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
mod tests;
