//! 演示（放映）模式：文档按 [`split`] 的规则分页，全屏逐页播放（方案见 `docs/SLIDES_MODE_DESIGN.md`）。
//!
//! 放映复用编辑区的渲染：当前页以外的块全部隐藏，按 16:9 画布放大，编辑交互全部关掉。为了不动编辑状态：
//! - 放映层有自己的焦点，按键和文字输入都到不了编辑区，文档只读；
//! - 有自己的滚动句柄和测量缓存，编辑区的滚动位置、各块实测高度原样保留，退出后不用还原；
//! - 盖在整个窗口上，鼠标事件由最上面一层透明输入层统一处理（单击翻页、滚轮翻页）。
//!
//! 外框收起、系统全屏、顶栏浮现和退出按钮复用沉浸模式套件（[`ImmersiveKind::Present`]）。
//! 画笔、激光笔、橡皮擦复用白板的画法，见 [`ink`]。

pub(in crate::workspace) mod ink;
pub(in crate::workspace) mod split;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, Context, FillOptions, FillRule, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    LineCap, LineJoin, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, PathBuilder, PathStyle,
    Pixels, Point, ScrollDelta, ScrollEvent, ScrollHandle, StrokeOptions, Styled, Window, canvas, div, point,
    px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Icon, WindowExt};
use gpui_kit::prelude::*;

use crate::ui::motion::{self, Spring};
use crate::ui::theme::Palette;
use crate::whiteboard::core::model::{Color, Vec2, vec2};
use crate::whiteboard::render::{LASER_COLOR, LASER_WIDTH, laser_shape};
use crate::whiteboard::session::LASER_TICK;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::types::{EditorViewMode, MeasureCache};

use ink::{Ink, PEN_COLOR, PEN_LINE, PresentTool};
use split::{SlideUnit, SplitRule};


/// 设计画布：所有尺寸按 1280×720 设计，再按实际画布等比缩放
const DESIGN_W: f32 = 1280.0;
/// 设计画布上的正文字号
const DESIGN_BODY_FONT: f32 = 24.0;
/// 设计画布上的左右、上下页边距
const DESIGN_MARGIN_X: f32 = 72.0;
const DESIGN_MARGIN_Y: f32 = 48.0;
/// 内容放不下时最多缩到原字号的这么多，再放不下就允许页内滚动
const MIN_FIT: f32 = 0.6;
/// 一次滚动手势累计到这么多行翻一页（鼠标滚轮一格通常是 3 行，触控板要划出一小段）
const FLIP_LINES: f32 = 1.0;
/// 两次滚动事件间隔超过这么久算新的手势；触控板惯性期间事件是连着的，整段惯性都算同一次
const WHEEL_GESTURE_GAP: Duration = Duration::from_millis(250);
/// 长页页内滚动时一行滚多少像素
const LINE_PX: f32 = 40.0;
/// 画布底部的工具条（左边画笔等工具、中间提示、右边页码）有多高（设计单位）；内容排在它上面，永远不会被工具挡住
const FOOTER_H: f32 = 52.0;
/// 换页时新一页的内容从这么远（设计单位）滑进来；进放映时内容从下面这么远升上来
const TURN_SHIFT: f32 = 96.0;
const ENTER_RISE: f32 = 28.0;
/// 进放映后这么久内画布尺寸变了（窗口刚切到全屏），进场动画重新来
const ENTER_SETTLE: Duration = Duration::from_millis(800);
/// 一进放映工具条旁边带一句提示，过这么久收起
const TOOLS_HINT: Duration = Duration::from_millis(5000);

pub(in crate::workspace) struct Presentation {
    slides: Vec<Range<usize>>,
    units: Vec<SlideUnit>,
    rule: SplitRule,
    /// 放映的是哪个标签；换了标签（从命令面板打开别的文件等）就结束放映
    tab_id: u64,
    /// 分页依据的文档版本，变了（外部改动重新载入等）就重新分页
    revision: u64,
    /// 开始放映前的视图模式（源码模式进来时先切到所见即所得），结束时还原
    prev_mode: EditorViewMode,
    current: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// 放映用的测量缓存，和编辑区的分开
    measured: Rc<RefCell<MeasureCache>>,
    /// 当前页的缩放状态
    fit: FitState,
    /// 量好的每页缩放比：`(页, 画布宽, 画布高) → 比例`，再翻回来时直接用
    fits: HashMap<(usize, u32, u32), f32>,
    /// 这一帧排出来的内容高度，以及排版时用的缩放比（位模式）
    content_h: Rc<Cell<(u32, f32)>>,
    wheel: WheelGesture,
    /// 画布在窗口里的位置（逻辑像素）和缩放，鼠标坐标换算到设计画布用；每帧渲染时更新
    canvas: Canvas,
    /// 画笔、激光笔、橡皮擦
    ink: Ink,
    /// 放映开始的时间：开头那几秒工具条旁边带一句提示
    started: Instant,
    /// 进场、换页动画的进度（0 → 1 的弹簧）
    turn: Spring,
    /// 1 往后翻（新页从右边滑进来），-1 往前翻，0 刚进放映（整页从黑场淡入、内容升上来）
    turn_dir: f32,
    /// 等这一页排好（缩放比定下来、看得见了）再开始弹，不然还没露面就弹完了
    turn_pending: bool,
    /// 底部进度条的长度，也用弹簧跟过去
    progress: Spring,
}

#[derive(Clone, Copy, Default)]
struct Canvas {
    x: f32,
    y: f32,
    /// 一个设计单位多少逻辑像素
    scale: f32,
}

/// 滚轮 / 触控板翻页手势的状态
#[derive(Default)]
struct WheelGesture {
    /// 本次手势累计的行数（往下为负）
    acc: f32,
    /// 上一个滚动事件的时间
    last: Option<Instant>,
    /// 本次手势已经翻过一页
    flipped: bool,
}

#[derive(Clone, Copy)]
struct FitState {
    key: (usize, u32, u32),
    fit: f32,
    /// 缩放比已经定下来（首次进入某页时，定下来之前先不显示，免得看到先溢出再缩小的一跳）
    settled: bool,
}

/// 编辑区渲染放映页时需要的参数，见 `render_wysiwyg_document`
pub(in crate::workspace) struct SlideFrame {
    /// `true` = 这一块本页不画
    pub mask: Vec<bool>,
    /// 相对用户基准字号的缩放倍率
    pub zoom: f32,
    pub canvas_w: f32,
    /// 排内容的那块高度：画布去掉底部工具条
    pub canvas_h: f32,
    pub margin_x: f32,
    pub margin_y: f32,
    /// 内容下边距：下面还有底部工具条，比上边距小
    pub margin_bottom: f32,
    pub measured: Rc<RefCell<MeasureCache>>,
    pub scroll: ScrollHandle,
    pub content_h: Rc<Cell<(u32, f32)>>,
    pub fit_bits: u32,
    /// 内容放得下：上下居中、不滚动
    pub fits: bool,
}

impl Presentation {
    fn shows(&self, block: usize) -> bool {
        self.units.get(block).is_some_and(|&u| split::unit_shows(u, self.rule))
    }
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn presenting(&self) -> bool {
        self.presentation.is_some()
    }

    /// 按当前文档分页：`(各块类型, 规则, 各页区间)`
    fn split_current_doc(&self) -> (Vec<SlideUnit>, SplitRule, Vec<Range<usize>>) {
        let units = split::doc_units(&self.doc);
        let rule = split::doc_rule(&self.doc);
        let atomic: Vec<Range<usize>> = self
            .doc_block_index()
            .details_spans
            .iter()
            .map(|s| s.open_idx..s.close_idx + 1)
            .collect();
        let slides = split::split_slides(&units, &atomic, rule);
        (units, rule, slides)
    }

    /// 开始放映：`from_current` 时从光标所在页开始，否则从第一页
    pub(in crate::workspace) fn start_presentation(&mut self, from_current: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.presenting()
            || self.show_home
            || self.tabs.is_empty()
            || self.pending_doc_open.is_some()
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
            || self.whiteboard_loading.as_ref().is_some_and(|l| l.is_active())
        {
            return;
        }
        let tab_id = self.active_tab_id();
        let prev_mode = self.mode;
        if self.mode != EditorViewMode::Wysiwyg {
            self.set_mode(EditorViewMode::Wysiwyg, window, cx);
        }
        let (units, rule, slides) = self.split_current_doc();
        if slides.is_empty() {
            let locale = Self::locale(cx);
            window.push_notification(Notification::info(locale.text("present_empty_notice")), cx);
            if prev_mode != self.mode {
                self.set_mode(prev_mode, window, cx);
            }
            return;
        }
        let current = if from_current { split::slide_at(&slides, self.current_block_index()) } else { 0 };

        // 卡片的编辑态、正在播的视频都收起来，放映页上只出现成品
        self.stop_inline_video();
        self.editing_video_id = None;
        self.editing_mermaid_id = None;
        self.editing_html_id = None;
        self.editing_code_lang_id = None;
        self.selected_image = None;

        self.enter_immersive(ImmersiveKind::Present, window, cx);
        if self.immersive_kind() != Some(ImmersiveKind::Present) {
            if prev_mode != self.mode {
                self.set_mode(prev_mode, window, cx);
            }
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.presentation = Some(Presentation {
            slides,
            units,
            rule,
            tab_id,
            revision: self.doc.revision,
            prev_mode,
            current,
            focus,
            scroll: ScrollHandle::new(),
            measured: Rc::new(RefCell::new(MeasureCache::default())),
            fit: FitState { key: (usize::MAX, 0, 0), fit: 1.0, settled: false },
            fits: HashMap::new(),
            content_h: Rc::new(Cell::new((u32::MAX, 0.0))),
            wheel: WheelGesture::default(),
            canvas: Canvas::default(),
            ink: Ink::default(),
            started: Instant::now(),
            turn: Spring::new(0.0, motion::SPRING_ENTER),
            turn_dir: 0.0,
            turn_pending: true,
            progress: Spring::new(0.0, motion::SPRING_ENTER),
        });
        // 到点收起工具条旁边那句提示
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOOLS_HINT).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// 丢掉放映状态，还原视图模式，焦点回到编辑区（`exit_immersive` 退出放映时调用；可重复调用）
    pub(in crate::workspace) fn end_presentation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.take() else { return };
        // 工具光标还给系统
        crate::whiteboard::platform::set_tool_cursor(window, None);
        // 只还原放映自己切的模式；放映中从菜单切到源码模式的，按用户选的来
        if p.prev_mode != EditorViewMode::Wysiwyg
            && self.mode == EditorViewMode::Wysiwyg
            && self.active_tab_id() == p.tab_id
        {
            self.set_mode(p.prev_mode, window, cx);
        }
        self.focus_active_editor(window, cx);
        cx.notify();
    }

    /// 每帧渲染前调用（紧跟 `sync_immersive`）：放映状态和外面的状态对不上时在这一处收拾，
    /// 不在各个入口分别拦——沉浸模式换成了别的、离开了文档、换了标签、开了模态界面都结束放映；
    /// 文档改了就重新分页，分完一页都没有也结束
    pub(in crate::workspace) fn sync_presentation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.as_ref() else { return };
        if self.immersive_kind() != Some(ImmersiveKind::Present) {
            self.end_presentation(window, cx);
            return;
        }
        let (tab_id, revision) = (p.tab_id, p.revision);
        // 从顶栏菜单切到源码模式也结束：源码编辑器自己收按键，放映层下面就能改文档了
        if self.show_home
            || self.mode != EditorViewMode::Wysiwyg
            || self.tabs.is_empty()
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
            || self.active_tab_id() != tab_id
        {
            self.exit_immersive(window, cx);
            return;
        }
        if revision != self.doc.revision {
            let (units, rule, slides) = self.split_current_doc();
            if slides.is_empty() {
                self.exit_immersive(window, cx);
                return;
            }
            let revision = self.doc.revision;
            if let Some(p) = self.presentation.as_mut() {
                p.units = units;
                p.rule = rule;
                p.slides = slides;
                p.revision = revision;
                p.current = p.current.min(p.slides.len() - 1);
                p.fits.clear();
                p.fit.key = (usize::MAX, 0, 0);
                // 页码对不上了，笔迹全清
                p.ink.clear_all();
            }
        }
    }

    fn go_to_slide(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.as_mut() else { return };
        let index = index.min(p.slides.len().saturating_sub(1));
        if index != p.current {
            // 翻页时正画着的那一笔留在原来那页
            p.ink.finish();
            p.turn_dir = if index > p.current { 1.0 } else { -1.0 };
            p.turn.jump(0.0);
            p.turn_pending = true;
            p.current = index;
            p.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    fn step_slide(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.as_ref() else { return };
        let next = if forward { p.current + 1 } else { p.current.saturating_sub(1) };
        self.go_to_slide(next, cx);
    }

    /// 放映时的按键：放映层有焦点时由它直接调用；焦点被菜单、命令面板带走又还回编辑区时，
    /// 根节点的 `on_key_down` 也转到这里，保证文档只读
    pub(in crate::workspace) fn on_present_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 放映时所有按键都在这里截住，一个也不落到编辑区（只读）
        cx.stop_propagation();
        let ks = &event.keystroke;
        let shift = ks.modifiers.shift;
        let Some(p) = self.presentation.as_ref() else { return };
        let last = p.slides.len().saturating_sub(1);
        let tool = p.ink.tool;
        let toggle = |t: PresentTool| if tool == t { PresentTool::Pointer } else { t };
        match ks.key.as_str() {
            // 拿着画笔等工具时 Esc 先放下工具，再按一次才退出放映
            "escape" if tool != PresentTool::Pointer => self.set_present_tool(PresentTool::Pointer, cx),
            "escape" => {
                self.exit_immersive(window, cx);
                self.end_presentation(window, cx);
            }
            // 工具的按键和白板一致：P 画笔、K 激光笔、E 橡皮擦、V 指针
            "p" => self.set_present_tool(toggle(PresentTool::Pen), cx),
            "k" => self.set_present_tool(toggle(PresentTool::Laser), cx),
            "e" => self.set_present_tool(toggle(PresentTool::Eraser), cx),
            "v" => self.set_present_tool(PresentTool::Pointer, cx),
            "delete" => self.clear_slide_ink(cx),
            "right" | "down" | "pagedown" | "enter" | "n" => self.step_slide(true, cx),
            "space" => self.step_slide(!shift, cx),
            "left" | "up" | "pageup" | "backspace" => self.step_slide(false, cx),
            "home" | "f5" => self.go_to_slide(0, cx),
            "end" => self.go_to_slide(last, cx),
            _ => {}
        }
    }

    fn set_present_tool(&mut self, tool: PresentTool, cx: &mut Context<Self>) {
        if let Some(p) = self.presentation.as_mut() {
            p.ink.set_tool(tool);
            cx.notify();
        }
    }

    fn clear_slide_ink(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.presentation.as_mut()
            && p.ink.clear_slide(p.current)
        {
            cx.notify();
        }
    }

    /// 窗口坐标换成设计画布坐标：`(画布坐标, 内容坐标)`，内容坐标加上了长页的页内滚动
    fn present_point(&self, pos: Point<Pixels>) -> Option<(Vec2, Vec2)> {
        let p = self.presentation.as_ref()?;
        let c = p.canvas;
        if c.scale <= 0.0 {
            return None;
        }
        let canvas = vec2((f32::from(pos.x) - c.x) / c.scale, (f32::from(pos.y) - c.y) / c.scale);
        let content = vec2(canvas.x, canvas.y - f32::from(p.scroll.offset().y) / c.scale);
        Some((canvas, content))
    }

    fn on_present_mouse_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some((canvas, content)) = self.present_point(ev.position) else { return };
        let Some(p) = self.presentation.as_mut() else { return };
        let (slide, scale) = (p.current, p.canvas.scale);
        match p.ink.tool {
            PresentTool::Pointer => {
                self.step_slide(true, cx);
                return;
            }
            PresentTool::Pen => p.ink.pen_down(slide, content),
            PresentTool::Laser => {
                p.ink.finish();
                p.ink.laser_down = true;
                p.ink.laser_point(canvas, true, scale);
                self.ensure_laser_tick(cx);
            }
            PresentTool::Eraser => {
                p.ink.erase_at(slide, content);
            }
        }
        cx.notify();
    }

    fn on_present_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        // 盖住了根节点，顶栏的悬停浮现靠这里转交指针位置
        self.track_immersive_pointer(ev.position.y, cx);
        if ev.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some((canvas, content)) = self.present_point(ev.position) else { return };
        let Some(p) = self.presentation.as_mut() else { return };
        let (slide, scale) = (p.current, p.canvas.scale);
        // 加了点、擦掉了东西才重画
        let changed = match p.ink.tool {
            PresentTool::Pen => p.ink.pen_move(content, scale),
            PresentTool::Laser if p.ink.laser_down => p.ink.laser_point(canvas, false, scale),
            PresentTool::Eraser if p.ink.busy() => p.ink.erase_at(slide, content),
            _ => false,
        };
        if changed {
            cx.notify();
        }
    }

    fn on_present_mouse_up(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.presentation.as_mut()
            && p.ink.busy()
        {
            p.ink.finish();
            cx.notify();
        }
    }

    /// 激光轨迹在淡出：每 16ms 刷新一次，没有轨迹也没按着就停（和白板激光笔同一节奏）
    fn ensure_laser_tick(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.as_mut() else { return };
        if p.ink.laser_ticking {
            return;
        }
        p.ink.laser_ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LASER_TICK).await;
                let alive = this.update(cx, |this, cx| {
                    let Some(p) = this.presentation.as_mut() else { return false };
                    let alive = p.ink.prune_laser(Instant::now());
                    p.ink.laser_ticking = alive;
                    cx.notify();
                    alive
                });
                if !alive.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_present_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Windows 上鼠标滚轮和触控板都报成「行」（滚轮一格 = 系统设置的行数，通常 3 行；触控板是一串零点几行的小量，
        // 抬手后还有一段惯性）。连续的一串滚动算一次手势，一次手势最多翻一页，否则触控板一划会连翻好几页
        let lines = match event.delta {
            ScrollDelta::Pixels(p) => f32::from(p.y) / LINE_PX,
            ScrollDelta::Lines(l) => l.y,
        };
        let now = Instant::now();
        let Some(p) = self.presentation.as_mut() else { return };
        let new_gesture = p.wheel.last.is_none_or(|t| now.duration_since(t) >= WHEEL_GESTURE_GAP);
        p.wheel.last = Some(now);
        if new_gesture {
            p.wheel.acc = 0.0;
            p.wheel.flipped = false;
        }

        let overflow = f32::from(p.scroll.max_offset().y.abs());
        if overflow > 0.5 {
            // 缩到最小仍放不下的长页：滚轮只在页内滚，滚到头也不翻页（滚过头一下就跳页太容易误触），
            // 翻页交给单击和方向键，页底有提示
            let cur = f32::from(p.scroll.offset().y);
            let next = (cur + lines * LINE_PX).clamp(-overflow, 0.0);
            if (next - cur).abs() > 0.1 {
                p.scroll.set_offset(point(px(0.), px(next)));
                window.refresh();
            }
            return;
        }
        if p.wheel.flipped {
            return;
        }
        // 反方向就重新累计
        if p.wheel.acc * lines < 0.0 {
            p.wheel.acc = 0.0;
        }
        p.wheel.acc += lines;
        if p.wheel.acc.abs() >= FLIP_LINES {
            let forward = p.wheel.acc < 0.0;
            p.wheel.acc = 0.0;
            p.wheel.flipped = true;
            self.step_slide(forward, cx);
        }
    }

    /// 每帧渲染前算好放映页参数（分页、画布、缩放比），没在放映时返回 None
    fn prepare_slide_frame(&mut self, window: &mut Window) -> Option<(SlideFrame, usize, usize, bool)> {
        self.presentation.as_ref()?;
        let base_font = self.base_font_size();
        let total_blocks = self.doc.blocks.len();
        let p = self.presentation.as_mut()?;
        if p.slides.is_empty() {
            return None;
        }

        // 16:9 画布放在窗口正中，多出来的地方留黑边
        let vs = window.viewport_size();
        let (win_w, win_h) = (f32::from(vs.width).max(320.0), f32::from(vs.height).max(180.0));
        let canvas_w = win_w.min(win_h * 16.0 / 9.0).floor();
        let canvas_h = (canvas_w * 9.0 / 16.0).floor();
        let scale = canvas_w / DESIGN_W;
        // 内容只排在底部工具条上面
        let area_h = canvas_h - footer_h(scale);
        p.canvas = Canvas {
            x: ((f32::from(vs.width) - canvas_w) / 2.0).max(0.0),
            y: ((f32::from(vs.height) - canvas_h) / 2.0).max(0.0),
            scale,
        };

        // 缩放比：进新页（或画布尺寸变了）时从 1 开始；排出来放不下就按比例缩小再排，直到放得下或到下限
        let key = (p.current, canvas_w as u32, canvas_h as u32);
        if p.fit.key != key {
            // 刚进放映窗口才切到全屏：画布尺寸变了，进场动画在新尺寸上重新来
            if p.fit.key.0 == key.0 && p.turn_dir == 0.0 && p.started.elapsed() < ENTER_SETTLE {
                p.turn.jump(0.0);
                p.turn_pending = true;
            }
            let cached = p.fits.get(&key).copied();
            p.fit = FitState { key, fit: cached.unwrap_or(1.0), settled: cached.is_some() };
            p.content_h.set((u32::MAX, 0.0));
        }
        let (measured_bits, measured_h) = p.content_h.get();
        let measured_now = measured_bits == p.fit.fit.to_bits();
        if measured_now {
            if measured_h > area_h + 0.5 && p.fit.fit > MIN_FIT + 0.001 {
                p.fit.fit = (p.fit.fit * area_h / measured_h * 0.98).max(MIN_FIT);
                p.fit.settled = false;
                // 在渲染中，`refresh` 不起作用，要排到下一帧
                window.request_animation_frame();
            } else {
                p.fit.settled = true;
                p.fits.insert(key, p.fit.fit);
            }
        }
        let fits = if measured_now { measured_h <= area_h + 0.5 } else { p.fit.fit > MIN_FIT + 0.001 };

        let range = p.slides[p.current].clone();
        let mut mask = vec![true; total_blocks];
        for i in range.clone().take_while(|&i| i < total_blocks) {
            mask[i] = !p.shows(i);
        }
        let zoom = DESIGN_BODY_FONT * scale * p.fit.fit / base_font.max(1.0);
        let frame = SlideFrame {
            mask,
            zoom,
            canvas_w,
            canvas_h: area_h,
            margin_x: (DESIGN_MARGIN_X * scale).round(),
            margin_y: (DESIGN_MARGIN_Y * scale).round(),
            margin_bottom: (DESIGN_MARGIN_Y * 0.5 * scale).round(),
            measured: p.measured.clone(),
            scroll: p.scroll.clone(),
            content_h: p.content_h.clone(),
            fit_bits: p.fit.fit.to_bits(),
            fits,
        };
        Some((frame, p.current, p.slides.len(), p.fit.settled))
    }

    /// 盖住整个窗口的放映层；没在放映时返回 None
    pub(in crate::workspace) fn render_presentation_layer(
        &mut self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (frame, current, count, settled) = self.prepare_slide_frame(window)?;
        let focus = self.presentation.as_ref()?.focus.clone();
        let canvas_w = frame.canvas_w;
        let scale = canvas_w / DESIGN_W;
        let canvas_h = (canvas_w * 9.0 / 16.0).floor();
        let footer = footer_h(scale);
        let doc = self.render_wysiwyg_document(pal, Some(&frame), window, cx);
        let locale = Self::locale(cx);

        let progress = (current + 1) as f32 / count.max(1) as f32;
        let text_size = px((13.0 * scale).clamp(11.0, 18.0));

        // 长页（页内可滚动）的提示放在底部工具条中间：还没滚到底时提示往下滚，到底了提示怎么翻页
        let p = self.presentation.as_ref()?;
        let overflow = f32::from(p.scroll.max_offset().y.abs());
        let scroll_hint = (overflow > 0.5).then(|| {
            let at_end = f32::from(p.scroll.offset().y) <= -overflow + 1.0;
            if at_end { locale.text("present_scroll_end_hint") } else { locale.text("present_scroll_more_hint") }
        });
        // 一进放映的头几秒，工具旁边说一句有画笔和激光笔（长页的滚动提示优先）
        let show_tools_hint = scroll_hint.is_none() && p.started.elapsed() < TOOLS_HINT;
        let scroll_hint_presence =
            motion::overlay_presence("present-scroll-hint-presence", scroll_hint.is_some(), window, cx);
        let tools_hint_presence =
            motion::overlay_presence("present-tools-hint-presence", show_tools_hint, window, cx);

        // 进场、换页的弹簧：这一页排好了才开始弹（统一使用灵动果冻 SPRING_ENTER）
        let reduce = cx.reduce_motion();
        let p = self.presentation.as_mut()?;
        if settled && p.turn_pending {
            p.turn_pending = false;
            if reduce {
                p.turn.jump(1.0);
            } else {
                p.turn.jump(0.0);
                p.turn.animate_to_with(1.0, motion::SPRING_ENTER);
            }
        }
        if (p.progress.target() - progress).abs() > f32::EPSILON {
            if reduce || p.progress.target() == 0.0 {
                p.progress.jump(progress);
            } else {
                p.progress.animate_to_with(progress, motion::SPRING_ENTER);
            }
        }
        p.turn.on_frame_render();
        p.progress.on_frame_render();
        if p.turn.is_moving() || p.progress.is_moving() {
            window.request_animation_frame();
        }
        let turn = if settled && !p.turn_pending { p.turn.value() } else { 0.0 };
        let (turn_dir, progress_now) = (p.turn_dir, p.progress.value().clamp(0.0, 1.0));
        // 内容的亚像素 GPU 位移与清脆不透明度曲线：前 42% 行程内迅速达到清晰，后段保留灵动果冻回弹
        let shift_x = turn_dir * (1.0 - turn) * TURN_SHIFT * scale;
        let shift_y = if turn_dir == 0.0 { (1.0 - turn) * ENTER_RISE * scale } else { 0.0 };
        let content_opacity = (turn / 0.42).clamp(0.0, 1.0);
        // 进放映时整页从黑场淡入
        let page_opacity = if turn_dir == 0.0 { content_opacity } else { 1.0 };

        // 笔迹和激光轨迹：交给 GPUI 直接画矢量，画在页面上、输入层下面（它们不接鼠标）
        let tool = p.ink.tool;
        let scroll_y = f32::from(p.scroll.offset().y);
        let pens = p.ink.pen_paths(current);
        let lasers = p.ink.laser_trails(Instant::now());
        crate::whiteboard::platform::set_tool_cursor(window, tool.cursor());
        let ink = (!pens.is_empty() || !lasers.is_empty())
            .then(|| ink_canvas(pens, lasers, scale, scroll_y));

        // 底部工具条：内容排在它上面。左边工具（画在输入层上面，见下）、中间提示、右边滚动页码
        let page_dir = if turn_dir < 0.0 {
            motion::PopoverDirection::Down(6.0)
        } else {
            motion::PopoverDirection::Up(6.0)
        };
        let scroll_hint_el = (scroll_hint_presence.visible())
            .then(|| scroll_hint.unwrap_or(locale.text("present_scroll_more_hint")))
            .map(|hint| {
                scroll_hint_presence.apply(div().child(hint), motion::PopoverDirection::Up(5.0))
            });
        let footer_strip = div()
            .flex_none()
            .h(px(footer))
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(text_size)
            .text_color(pal.text_dimmed)
            .children(scroll_hint_el)
            .child(
                div()
                    .absolute()
                    .right(px((24.0 * scale).round()))
                    .bottom_0()
                    .h(px(footer))
                    .flex()
                    .items_center()
                    .child(motion::animate_popover_dir(
                        div().child(format!("{} / {}", current + 1, count)),
                        ("present-page-num", current),
                        page_dir,
                    )),
            );

        let progress_bar = div()
            .absolute()
            .left_0()
            .bottom_0()
            .h(px((3.0 * scale).max(2.0)))
            .w(px(canvas_w * progress_now))
            .bg(pal.accent.opacity(0.75));
        // 内容（和这一页的笔迹）经亚像素 GPU 偏移滑入（零 Taffy 重排，杜绝切页掉帧/阶梯感）；
        // 纸面、底部工具条和页码不动，换页时不会闪黑
        let content = motion::offset(
            shift_x,
            shift_y,
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .opacity(content_opacity)
                .child(doc)
                .children(ink),
        );
        let slide = div()
            .relative()
            .flex_none()
            .w(px(canvas_w))
            .h(px(canvas_h))
            .overflow_hidden()
            .bg(pal.paper_bg)
            .flex()
            .flex_col()
            .opacity(page_opacity)
            .child(content)
            .child(footer_strip)
            .child(progress_bar);

        // 最上面一层透明输入层：吞掉所有鼠标事件，卡片上的按钮、链接、勾选框在放映时都点不到
        let input_layer = div()
            .id("present-input")
            .absolute()
            .inset_0()
            .occlude()
            // 拿着工具时设十字光标，白板的窗口钩子再把它换成该工具的图标光标（和白板同一套）
            .map(|d| if tool == PresentTool::Pointer { d.cursor_default() } else { d.cursor_crosshair() })
            .on_mouse_down(MouseButton::Left, {
                // 焦点被菜单等带走过的话，点一下就回到放映层
                let focus = focus.clone();
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&focus, cx);
                    this.on_present_mouse_down(ev, cx);
                })
            })
            .on_mouse_down(MouseButton::Right, {
                let focus = focus.clone();
                cx.listener(move |this, _, window, cx| {
                    window.focus(&focus, cx);
                    this.step_slide(false, cx);
                })
            })
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| this.on_present_wheel(ev, window, cx)))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.on_present_mouse_move(ev, cx)));

        // 工具一直在底部工具条左边，不浮在内容上；平时淡一点免得抢观众视线，指针移上去才全亮。
        // 它盖在输入层上面（不然点不到），在它上面滚动照样交给翻页/页内滚动
        let vs = window.viewport_size();
        let left = ((f32::from(vs.width) - canvas_w) / 2.0).max(0.0) + (DESIGN_MARGIN_X * scale * 0.5).round();
        let top = ((f32::from(vs.height) - canvas_h) / 2.0).max(0.0) + canvas_h - footer;
        let tool_idx: usize = match tool {
            PresentTool::Pointer => 0,
            PresentTool::Pen => 1,
            PresentTool::Laser => 2,
            PresentTool::Eraser => 3,
        };
        const TOOL_BTN_W: f32 = 32.0;
        const TOOL_BTN_GAP: f32 = 2.0;
        let tool_lens_x = motion::spring_px(
            "present-tool-lens-x",
            tool_idx as f32 * (TOOL_BTN_W + TOOL_BTN_GAP),
            motion::LENS_SPRING,
            window,
            cx,
        );
        let tool_button = |id: &'static str, icon: &'static str, tip: &'static str, t: PresentTool, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .w(px(TOOL_BTN_W))
                .h(px(TOOL_BTN_W))
                .p_0()
                .icon(
                    Icon::default()
                        .path(icon)
                        .text_color(if tool == t { pal.accent } else { pal.text }),
                )
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let next = if tool == t && t != PresentTool::Pointer { PresentTool::Pointer } else { t };
                    this.set_present_tool(next, cx);
                }))
        };
        let tool_group = div()
            .relative()
            .flex()
            .items_center()
            .gap(px(TOOL_BTN_GAP))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(tool_lens_x))
                    .w(px(TOOL_BTN_W))
                    .h(px(TOOL_BTN_W))
                    .rounded(px(8.))
                    .bg(pal.active_bg)
                    .border_1()
                    .border_color(pal.subtle_border),
            )
            .child(tool_button("present-pointer", "icons/mouse-pointer-2.svg", locale.text("present_pointer"), PresentTool::Pointer, cx))
            .child(tool_button("present-pen", "icons/pencil.svg", locale.text("present_pen"), PresentTool::Pen, cx))
            .child(tool_button("present-laser", "icons/mouse-pointer-click.svg", locale.text("present_laser"), PresentTool::Laser, cx))
            .child(tool_button("present-eraser", "icons/eraser.svg", locale.text("present_eraser"), PresentTool::Eraser, cx));
        let separator = || div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(pal.subtle_border);
        let tools_hint_el = tools_hint_presence.visible().then(|| {
            tools_hint_presence.apply(
                div()
                    .text_size(text_size)
                    .text_color(pal.text_dimmed)
                    .child(locale.text("present_tools_hint")),
                motion::PopoverDirection::Right(6.0),
            )
        });
        let toolbar = div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .h(px(footer))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(motion::animate_popover_dir(
                div()
                    .id("present-toolbar")
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .opacity(if tool == PresentTool::Pointer { 0.55 } else { 0.88 })
                    .hover(|s| s.opacity(1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| this.on_present_wheel(ev, window, cx)))
                    .child(
                        Button::new("present-prev")
                            .ghost()
                            .icon(Icon::default().path("icons/chevron-left.svg"))
                            .tooltip(locale.text("present_prev"))
                            .on_click(cx.listener(|this, _, _, cx| this.step_slide(false, cx))),
                    )
                    .child(
                        Button::new("present-next")
                            .ghost()
                            .icon(Icon::default().path("icons/chevron-right.svg"))
                            .tooltip(locale.text("present_next"))
                            .on_click(cx.listener(|this, _, _, cx| this.step_slide(true, cx))),
                    )
                    .child(separator())
                    .child(tool_group)
                    .child(separator())
                    .child(
                        Button::new("present-clear-ink")
                            .ghost()
                            .icon(Icon::default().path("icons/brush-cleaning.svg"))
                            .tooltip(locale.text("present_clear_ink"))
                            .on_click(cx.listener(|this, _, _, cx| this.clear_slide_ink(cx))),
                    ),
                "present-toolbar-enter",
                motion::PopoverDirection::Up(8.0),
            ))
            .children(tools_hint_el);

        Some(
            div()
                .id("present-layer")
                .absolute()
                .inset_0()
                .track_focus(&focus)
                .key_context("Presentation")
                .on_key_down(cx.listener(Self::on_present_key))
                // 在哪儿松开都收笔：工具条上、窗口外（按着时窗口抓着鼠标）都算
                .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.on_present_mouse_up(cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.on_present_mouse_up(cx)))
                .bg(gpui_kit::black())
                .flex()
                .items_center()
                .justify_center()
                .child(slide)
                .child(input_layer)
                .child(toolbar)
                .into_any_element(),
        )
    }
}

/// 底部工具条的高度（逻辑像素）：跟着画布缩放，但不小于放得下一排按钮
fn footer_h(scale: f32) -> f32 {
    (FOOTER_H * scale).clamp(44.0, 80.0).round()
}

/// 画笔和激光的矢量画布，盖满整张放映页。`pens` 是内容坐标（跟着页内滚动 `scroll_y` 走），`lasers` 是画布坐标
fn ink_canvas(pens: Vec<Vec<Vec2>>, lasers: Vec<Vec<(Vec2, f32)>>, scale: f32, scroll_y: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let origin = bounds.origin;
            let at = |p: Vec2, dy: f32| point(origin.x + px(p.x * scale), origin.y + px(p.y * scale + dy));

            // 画笔：和白板笔迹同一个磨圆法（每个点当控制点，线从相邻两点的中点穿过），圆头圆角
            let pen = gpui_kit::rgb(color_hex(PEN_COLOR));
            let width = PEN_LINE * scale;
            for points in &pens {
                let Some(first) = points.first() else { continue };
                let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: width,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    miter_limit: 4.0,
                }));
                path.move_to(at(*first, scroll_y));
                if points.len() < 3 {
                    // 只点了一下时画一个点：零长度的线配圆头
                    let last = points.last().copied().unwrap_or(*first);
                    path.line_to(at(vec2(last.x + 0.01, last.y), scroll_y));
                } else {
                    for pair in points[1..].windows(2) {
                        let middle = pair[0].lerp(pair[1], 0.5);
                        path.curve_to(at(middle, scroll_y), at(pair[0], scroll_y));
                    }
                    if let Some(last) = points.last() {
                        path.line_to(at(*last, scroll_y));
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, pen);
                }
            }

            // 激光：白板的尖尾轨迹形状（采样点上的圆 + 相邻两圆之间的梯形），越旧越细
            let laser = gpui_kit::rgb(color_hex(LASER_COLOR));
            for trail in &lasers {
                let screen: Vec<(Vec2, f32)> =
                    trail.iter().map(|(p, strength)| (vec2(p.x * scale, p.y * scale), *strength)).collect();
                let (dots, joins) = laser_shape(&screen, LASER_WIDTH);
                let mut path = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
                // 各块方向一致，非零规则下重叠处不会抵消
                let mut add = |mut polygon: Vec<Vec2>| {
                    if signed_area(&polygon) < 0.0 {
                        polygon.reverse();
                    }
                    // 已经是屏幕坐标（相对放映页左上角），不再乘缩放
                    let polygon: Vec<_> =
                        polygon.into_iter().map(|p| point(origin.x + px(p.x), origin.y + px(p.y))).collect();
                    path.add_polygon(&polygon, true);
                };
                for (center, radius) in dots {
                    add((0..12)
                        .map(|i| {
                            let angle = i as f32 / 12.0 * std::f32::consts::TAU;
                            center + vec2(angle.cos(), angle.sin()) * radius
                        })
                        .collect());
                }
                for corners in joins {
                    add(corners.to_vec());
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, laser);
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

fn color_hex(color: Color) -> u32 {
    (u32::from(color.0) << 16) | (u32::from(color.1) << 8) | u32::from(color.2)
}

/// 多边形的有向面积，用来统一各块的方向
fn signed_area(polygon: &[Vec2]) -> f32 {
    polygon
        .iter()
        .zip(polygon.iter().cycle().skip(1))
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum::<f32>()
        / 2.0
}
