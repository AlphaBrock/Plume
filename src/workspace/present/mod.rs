//! 演示（放映）模式：文档按 [`split`] 的规则分页，全屏逐页播放（方案见 `docs/design/SLIDES_MODE_DESIGN.md`）。
//!
//! 放映复用编辑区的渲染：当前页以外的块全部隐藏，铺满当前视口（自适应 4:3、3:2、16:10、16:9、21:9 等各种
//! 屏幕比例，无黑边），编辑交互全部关掉。为了不动编辑状态：
//! - 放映层有自己的焦点，按键和文字输入都到不了编辑区，文档只读；
//! - 有自己的滚动句柄和测量缓存，编辑区的滚动位置、各块实测高度原样保留，退出后不用还原；
//! - 盖在整个窗口上，鼠标事件由最上面一层透明输入层统一处理（单击翻页、滚轮翻页）。
//!
//! 外框收起、系统全屏、顶栏浮现和退出按钮复用沉浸模式套件（[`ImmersiveKind::Present`]）。
//! 时序图逐步播放见 [`playback`]。画笔、激光笔、橡皮擦复用白板的画法，见 [`ink`]；左下角折叠胶囊浮动工具栏见 [`toolbar`]，底部实时字幕见 [`captions`]。

pub(in crate::workspace) mod captions;
pub(in crate::workspace) mod ink;
mod playback;
pub(in crate::workspace) mod split;
pub(in crate::workspace) mod toolbar;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, Context, FillOptions, FillRule, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    LineCap, LineJoin, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, PathBuilder, PathStyle, Pixels,
    Point, ScrollDelta, ScrollEvent, ScrollHandle, StrokeOptions, Styled, Window, canvas, div, point, px,
};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{WindowExt, h_flex};
use gpui_kit::prelude::*;

use crate::ui::motion::{self, Spring};
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{Color, Vec2, vec2};
use crate::whiteboard::render::{LASER_COLOR, LASER_WIDTH, laser_shape};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::types::{EditorViewMode, MeasureCache};

use captions::Captions;
use ink::{Ink, PEN_COLOR, PEN_LINE, PresentTool};
use playback::{PLAYER_INK, SlidePlayback};
use split::{SlideUnit, SplitRule};
use toolbar::{BAR_H, INTRO_REVEAL, TIMER_SLOP, ToolbarState, corner_edges};

/// 参考设计尺寸：字号与边距以 1280×720 为基准，按当前视口的较小边等比缩放，同时纸面铺满整个视口
const DESIGN_W: f32 = 1280.0;
const DESIGN_H: f32 = 720.0;
/// 超宽屏（21:9 / 32:9）上正文排版列的最大设计宽度，避免单行文字拉得过长；纸面背景仍铺满全屏无黑边
const MAX_CONTENT_DESIGN_W: f32 = 1520.0;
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
/// 换页时新一页的内容从这么远（设计单位）滑进来；进放映时内容从下面这么远升上来
const TURN_SHIFT: f32 = 96.0;
const ENTER_RISE: f32 = 28.0;
/// 进放映后这么久内画布尺寸变了（窗口刚切到全屏），进场动画重新来
const ENTER_SETTLE: Duration = Duration::from_millis(800);

/// 视口自适应排版参数：画布始终铺满窗口无黑边，字号按短边相对 1280×720 等比缩放
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ViewportLayout {
    pub(super) canvas_w: f32,
    pub(super) canvas_h: f32,
    pub(super) content_w: f32,
    pub(super) scale: f32,
}

fn compute_viewport_layout(viewport_w: f32, viewport_h: f32) -> ViewportLayout {
    let canvas_w = viewport_w.max(320.0);
    let canvas_h = viewport_h.max(180.0);
    let scale = (canvas_w / DESIGN_W).min(canvas_h / DESIGN_H).max(0.35);
    let content_w = canvas_w.min((MAX_CONTENT_DESIGN_W * scale).round());
    ViewportLayout {
        canvas_w,
        canvas_h,
        content_w,
        scale,
    }
}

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
    /// 量好的每页缩放比：`(页, 视口宽, 视口高) → 比例`，再翻回来时直接用
    fits: HashMap<(usize, u32, u32), f32>,
    /// 这一帧排出来的内容高度，以及排版时用的缩放比（位模式）
    content_h: Rc<Cell<(u32, f32)>>,
    wheel: WheelGesture,
    /// 画布在窗口里的位置（逻辑像素）和缩放，鼠标坐标换算用；每帧渲染时更新
    canvas: Canvas,
    /// 上一帧的排版参数
    layout: ViewportLayout,
    /// 画笔、激光笔、橡皮擦
    ink: Ink,
    /// 时序图逐步播放
    playback: SlidePlayback,
    /// 放映开始的时间：刚切全屏导致尺寸变化时重播进场动画
    started: Instant,
    /// 底部浮动工具栏的状态机与弹簧
    toolbar: ToolbarState,
    /// 开着的实时字幕，`None` 是关着
    captions: Option<Captions>,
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
    /// 内容坐标的原点离画布顶端多远（逻辑像素）：放得下的页内容上下居中，笔迹跟着中线走，
    /// 开关字幕时画布变高变矮，圈出来的字还在圈里
    mid: f32,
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
    /// 同一页只是画布变矮（开了字幕）：定下来之前也照常显示，不闪一下
    keep: bool,
}

/// 编辑区渲染放映页时需要的参数，见 `render_wysiwyg_document`
pub(in crate::workspace) struct SlideFrame {
    /// `true` = 这一块本页不画
    pub mask: Vec<bool>,
    /// 相对用户基准字号的缩放倍率
    pub zoom: f32,
    /// 正文列最大宽度（4:3 / 3:2 / 16:10 / 16:9 铺满视口宽，超宽屏居中限宽）
    pub canvas_w: f32,
    /// 排内容可用的完整高度（不再被底部工具栏硬切分）
    pub canvas_h: f32,
    pub margin_x: f32,
    pub margin_y: f32,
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
        self.close_inline_video_runtime();
        self.editing_video_id = None;
        self.editing_mermaid_id = None;
        self.editing_html_id = None;
        self.editing_code_lang_id = None;
        self.code_find.close();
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
        let now = Instant::now();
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
            fit: FitState { key: (usize::MAX, 0, 0), fit: 1.0, settled: false, keep: false },
            fits: HashMap::new(),
            content_h: Rc::new(Cell::new((u32::MAX, 0.0))),
            wheel: WheelGesture::default(),
            canvas: Canvas::default(),
            layout: ViewportLayout::default(),
            ink: Ink::default(),
            playback: SlidePlayback::default(),
            started: now,
            toolbar: ToolbarState::new(now),
            captions: None,
            turn: Spring::new(0.0, motion::SPRING_ENTER),
            turn_dir: 0.0,
            turn_pending: true,
            progress: Spring::new(0.0, motion::SPRING_ENTER),
        });
        self.refresh_playable();
        self.schedule_toolbar_refresh(INTRO_REVEAL + TIMER_SLOP, cx);
        cx.notify();
    }

    /// 正在放映的这一页的第一块。
    pub(in crate::workspace) fn presented_block(&self) -> Option<usize> {
        self.presentation.as_ref().and_then(|p| p.slides.get(p.current)).map(|slide| slide.start)
    }

    /// 丢掉放映状态，还原视图模式，焦点回到编辑区（`exit_immersive` 退出放映时调用；可重复调用）
    pub(in crate::workspace) fn end_presentation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.take() else { return };
        self.stop_captions(window, cx);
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
                // 页码对不上了，笔迹全清；正在播放的图可能已经改了
                p.ink.clear_all();
                p.playback = SlidePlayback::default();
            }
            self.refresh_playable();
        }
        self.sync_player(cx);
        // 指针移出窗口外时清掉悬停状态，避免工具栏一直卡在展开态
        let reduce = cx.reduce_motion();
        if let Some(p) = self.presentation.as_mut() {
            if !window.is_window_hovered() {
                p.toolbar.hovered = false;
            }
            p.toolbar.sync_target(Instant::now(), p.ink.busy(), reduce);
            p.toolbar.reveal.on_frame_render();
            // 激光轨迹还在淡出也要接着画
            if p.ink.prune_laser(Instant::now()) || p.toolbar.reveal.is_moving() {
                window.request_animation_frame();
            }
        }
    }

    fn go_to_slide(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_player(cx);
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
            self.refresh_playable();
            cx.notify();
        }
    }

    pub(super) fn step_slide(&mut self, forward: bool, cx: &mut Context<Self>) {
        // 本页的轮播图、要逐步播放的图先走完，再换放映页
        if self.step_inside_slide(forward, cx) {
            return;
        }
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
            "escape" if self.escape_closes_player(cx) => self.leave_player(cx),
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
            "c" if !ks.modifiers.control && !ks.modifiers.alt => self.toggle_captions(window, cx),
            "right" | "down" | "pagedown" | "enter" | "n" => self.step_slide(true, cx),
            "space" => self.step_slide(!shift, cx),
            "left" | "up" | "pageup" | "backspace" => self.step_slide(false, cx),
            "r" if !ks.modifiers.control && !ks.modifiers.alt => self.with_player_or_open(cx, |player, cx| player.toggle(cx)),
            "home" if self.with_player(cx, |player, cx| player.go_to(0, cx)) => {}
            "end" if self.with_player(cx, |player, cx| player.go_to_end(cx)) => {}
            "home" | "f5" => self.go_to_slide(0, cx),
            "end" => self.go_to_slide(last, cx),
            key => {
                if let Ok(n @ 1..=9) = key.parse::<usize>() {
                    self.with_player(cx, |player, cx| player.press_case(n - 1, cx));
                }
            }
        }
    }

    pub(super) fn set_present_tool(&mut self, tool: PresentTool, cx: &mut Context<Self>) {
        if let Some(p) = self.presentation.as_mut() {
            p.ink.set_tool(tool);
            cx.notify();
        }
    }

    pub(super) fn clear_slide_ink(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.presentation.as_mut() {
            let page = p.ink_page(cx);
            if p.ink.clear_slide(page) {
                cx.notify();
            }
        }
    }

    /// 窗口坐标换成设计画布坐标：`(画布坐标, 内容坐标)`，内容坐标加上了长页的页内滚动
    fn present_point(&self, pos: Point<Pixels>, cx: &gpui_kit::App) -> Option<(Vec2, Vec2)> {
        let p = self.presentation.as_ref()?;
        let c = p.canvas;
        if c.scale <= 0.0 {
            return None;
        }
        let canvas = vec2((f32::from(pos.x) - c.x) / c.scale, (f32::from(pos.y) - c.y) / c.scale);
        if p.playback.is_open(cx) {
            return Some((canvas, canvas));
        }
        let content = vec2(canvas.x, canvas.y - (f32::from(p.scroll.offset().y) + c.mid) / c.scale);
        Some((canvas, content))
    }

    fn on_present_mouse_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some((canvas, content)) = self.present_point(ev.position, cx) else { return };
        let reduce = cx.reduce_motion();
        let Some(p) = self.presentation.as_mut() else { return };
        // 点击页面任意处时取消触屏对折叠胶囊的临时固定
        if p.toolbar.pinned_open {
            p.toolbar.pinned_open = false;
            p.toolbar.sync_target(Instant::now(), p.ink.busy(), reduce);
        }
        let (slide, scale) = (p.ink_page(cx), p.canvas.scale);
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
        let Some((canvas, content)) = self.present_point(ev.position, cx) else { return };
        let Some(p) = self.presentation.as_mut() else { return };
        let (slide, scale) = (p.ink_page(cx), p.canvas.scale);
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

    pub(super) fn on_present_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Windows 上鼠标滚轮和触控板都报成「行」（滚轮一格 = 系统设置的行数，通常 3 行；触控板是一串零点几行的小量，
        // 抬手后还有一段惯性）。连续的一串滚动算一次手势，一次手势最多翻一页，否则触控板一划会连翻好几页
        let lines = match event.delta {
            ScrollDelta::Pixels(p) => f32::from(p.y) / LINE_PX,
            ScrollDelta::Lines(l) => l.y,
        };
        let now = Instant::now();
        let Some(p) = self.presentation.as_mut() else { return };
        let playing = p.playback.is_open(cx);
        let new_gesture = p.wheel.last.is_none_or(|t| now.duration_since(t) >= WHEEL_GESTURE_GAP);
        p.wheel.last = Some(now);
        if new_gesture {
            p.wheel.acc = 0.0;
            p.wheel.flipped = false;
        }

        let overflow = f32::from(p.scroll.max_offset().y.abs());
        // 播放器盖着页面时滚轮是上一步、下一步
        if overflow > 0.5 && !playing {
            // 缩到最小仍放不下的长页：滚轮只在页内滚，滚到头也不翻页（滚过头一下就跳页太容易误触），
            // 翻页交给单击和方向键，页底有浮动提示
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

    /// 每帧渲染前算好放映页参数（分页、自适应视口画布、缩放比），没在放映时返回 None
    fn prepare_slide_frame(&mut self, window: &mut Window) -> Option<(SlideFrame, ViewportLayout, usize, usize, bool)> {
        self.presentation.as_ref()?;
        let base_font = self.base_font_size();
        let total_blocks = self.doc.blocks.len();
        let p = self.presentation.as_mut()?;
        if p.slides.is_empty() {
            return None;
        }

        // 画布直接铺满当前视口（消除 4:3 / 3:2 / 16:10 等屏幕的黑边），字号与边距按短边等比缩放
        let vs = window.viewport_size();
        let layout = compute_viewport_layout(f32::from(vs.width), f32::from(vs.height));
        p.layout = layout;
        // 开着字幕时底部让出一条，幻灯片在剩下的高度里排
        let area_h = match p.captions {
            Some(_) => layout.canvas_h - captions::strip_height(layout),
            None => layout.canvas_h,
        };

        // 缩放比：进新页（或视口尺寸变了）时从 1 开始；排出来放不下就按比例缩小再排，直到放得下或到下限
        let key = (p.current, layout.canvas_w.round() as u32, area_h.round() as u32);
        if p.fit.key != key {
            // 刚进放映窗口才切到全屏：画布尺寸变了，进场动画在新尺寸上重新来
            if p.fit.key.0 == key.0 && p.turn_dir == 0.0 && p.started.elapsed() < ENTER_SETTLE {
                p.turn.jump(0.0);
                p.turn_pending = true;
            }
            let cached = p.fits.get(&key).copied();
            // 同一页变矮了，缩放比只会更小：从现在的接着往下缩，画面不用先藏起来
            let shorter = p.fit.settled && p.fit.key.0 == key.0 && p.fit.key.1 == key.1 && key.2 < p.fit.key.2;
            p.fit = FitState {
                key,
                fit: cached.unwrap_or(if shorter { p.fit.fit } else { 1.0 }),
                settled: cached.is_some(),
                keep: shorter,
            };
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

        p.canvas = Canvas {
            x: 0.0,
            y: 0.0,
            scale: layout.scale,
            mid: if fits { area_h / 2.0 } else { 0.0 },
        };

        let range = p.slides[p.current].clone();
        let mut mask = vec![true; total_blocks];
        for i in range.clone().take_while(|&i| i < total_blocks) {
            mask[i] = !p.shows(i);
        }
        let zoom = DESIGN_BODY_FONT * layout.scale * p.fit.fit / base_font.max(1.0);
        let margin_y = (DESIGN_MARGIN_Y * layout.scale).round();
        let frame = SlideFrame {
            mask,
            zoom,
            canvas_w: layout.content_w,
            canvas_h: area_h,
            margin_x: (DESIGN_MARGIN_X * layout.scale).round(),
            margin_y,
            margin_bottom: margin_y,
            measured: p.measured.clone(),
            scroll: p.scroll.clone(),
            content_h: p.content_h.clone(),
            fit_bits: p.fit.fit.to_bits(),
            fits,
        };
        Some((frame, layout, p.current, p.slides.len(), p.fit.settled || p.fit.keep))
    }

    /// 盖住整个窗口的放映层；没在放映时返回 None
    pub(in crate::workspace) fn render_presentation_layer(
        &mut self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (frame, layout, current, count, settled) = self.prepare_slide_frame(window)?;
        let focus = self.presentation.as_ref()?.focus.clone();
        let scale = layout.scale;
        let doc = self.render_wysiwyg_document(pal, Some(&frame), window, cx);
        let caption_strip = self.render_captions(pal, layout, window, cx);
        let caption_notice = self.render_caption_notice(pal, layout, &focus, cx);
        let strip_h = layout.canvas_h - frame.canvas_h;
        let locale = Self::locale(cx);

        let progress = (current + 1) as f32 / count.max(1) as f32;
        let (edge_x, edge_y) = corner_edges(scale);
        let page_text_size = px((13.0 * scale).clamp(11.0, 16.0));

        // 长页（页内可滚动）的提示改为底部居中轻量浮动胶囊，不占用普通页高度
        let p = self.presentation.as_ref()?;
        let playing = p.playback.is_open(cx);
        let player = p.playback.player().cloned();
        let overflow = f32::from(p.scroll.max_offset().y.abs());
        let scroll_hint = (overflow > 0.5 && !playing).then(|| {
            let at_end = f32::from(p.scroll.offset().y) <= -overflow + 1.0;
            if at_end {
                locale.text("present_scroll_end_hint")
            } else {
                locale.text("present_scroll_more_hint")
            }
        });
        let scroll_hint_presence =
            motion::overlay_presence("present-scroll-hint-presence", scroll_hint.is_some(), window, cx);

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
        let scroll_y = f32::from(p.scroll.offset().y) + p.canvas.mid;
        let pens = p.ink.pen_paths(current);
        let lasers = p.ink.laser_trails(Instant::now());
        crate::whiteboard::platform::set_tool_cursor(window, tool.cursor());
        // 播放器盖在页面上：激光画在它上面，页上的笔迹留在下面
        let player_pens = if playing { p.ink.pen_paths(PLAYER_INK) } else { Vec::new() };
        let (lasers, top_lasers) = if playing { (Vec::new(), lasers) } else { (lasers, Vec::new()) };
        let ink = (!pens.is_empty() || !lasers.is_empty()).then(|| ink_canvas(pens, lasers, scale, scroll_y));
        let player_ink =
            (!player_pens.is_empty() || !top_lasers.is_empty()).then(|| ink_canvas(player_pens, top_lasers, scale, 0.0));
        let player = player.map(|player| {
            player.update(cx, |player, _| player.set_layout(playback::player_layout(layout)));
            div().absolute().top_0().left_0().w_full().h(px(frame.canvas_h)).child(player)
        });

        // 底部极细进度条 + 右下角低干扰悬浮页码（不占内容高度）
        let progress_bar = div()
            .absolute()
            .left_0()
            .bottom_0()
            .h(px((2.5 * scale).clamp(2.0, 3.5).round()))
            .w(px(layout.canvas_w * progress_now))
            .bg(pal.accent.opacity(0.65));

        let page_dir = if turn_dir < 0.0 {
            motion::PopoverDirection::Down(6.0)
        } else {
            motion::PopoverDirection::Up(6.0)
        };
        let page_counter = div()
            .absolute()
            .right(px(edge_x))
            .bottom(px(edge_y))
            .h(px(BAR_H))
            .flex()
            .items_center()
            .text_size(page_text_size)
            .text_color(pal.text_dimmed.opacity(0.72))
            .child(motion::animate_popover_dir(
                div().child(format!("{} / {}", current + 1, count)),
                ("present-page-num", current),
                page_dir,
            ));

        let scroll_hint_pill = scroll_hint_presence
            .visible()
            .then(|| scroll_hint.unwrap_or(locale.text("present_scroll_more_hint")))
            .map(|hint| {
                h_flex()
                    .absolute()
                    .left_0()
                    .right_0()
                    // 开着字幕时移到字幕上面
                    .bottom(px(if strip_h > 0.0 { strip_h } else { edge_y }))
                    .h(px(BAR_H))
                    .items_center()
                    .justify_center()
                    .child(scroll_hint_presence.apply(
                        div()
                            .h(px(28.))
                            .px(px(12.))
                            .rounded_full()
                            .bg(pal.card_surface.opacity(0.90))
                            .border_1()
                            .border_color(pal.panel_border)
                            .shadow(theme::card_shadow(cx))
                            .flex()
                            .items_center()
                            .text_size(px(12.))
                            .text_color(pal.text_muted)
                            .child(hint),
                        motion::PopoverDirection::Up(5.0),
                    ))
            });

        // 内容（和这一页的笔迹）铺满整屏并经亚像素 GPU 偏移滑入（零 Taffy 重排，杜绝切页掉帧/阶梯感）；
        // 纸面与页码不动，换页时不会闪黑
        let content = motion::offset(
            shift_x,
            shift_y,
            div()
                .relative()
                .flex_1()
                .w_full()
                .min_h_0()
                .flex()
                .flex_col()
                .opacity(content_opacity)
                .child(doc)
                .children(ink),
        );
        // 播放器要盖住页面、又不能盖住页码和进度条
        let corner = [page_counter.into_any_element(), progress_bar.into_any_element()];
        let (slide_corner, top_corner) = if player.is_some() { (None, Some(corner)) } else { (Some(corner), None) };
        let slide = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(pal.paper_bg)
            .flex()
            .flex_col()
            .opacity(page_opacity)
            .child(content)
            .children(caption_strip)
            .children(slide_corner.into_iter().flatten())
            .children(scroll_hint_pill);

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

        let floating_toolbar =
            self.render_floating_toolbar(pal, layout, scroll_hint.is_some(), window, cx);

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
                .child(slide)
                .child(input_layer)
                // 播放器的按钮要点得到，所以在输入层上面；空白处不接鼠标，还是落到输入层
                .children(player)
                .children(player_ink)
                .children(top_corner.into_iter().flatten())
                .children(caption_notice)
                .children(floating_toolbar)
                .into_any_element(),
        )
    }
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
                let mut path =
                    PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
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

pub(super) fn color_hex(color: Color) -> u32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_layout_fills_all_aspect_ratios_without_letterboxing() {
        // Surface Laptop 3:2 (1504×1003 逻辑像素)
        let surface = compute_viewport_layout(1504.0, 1003.0);
        assert_eq!(surface.canvas_w, 1504.0);
        assert_eq!(surface.canvas_h, 1003.0);
        assert_eq!(surface.content_w, 1504.0);
        assert!((surface.scale - 1504.0 / DESIGN_W).abs() < 1e-4);

        // 4:3 (1024×768)
        let four_three = compute_viewport_layout(1024.0, 768.0);
        assert_eq!(four_three.canvas_w, 1024.0);
        assert_eq!(four_three.canvas_h, 768.0);
        assert_eq!(four_three.content_w, 1024.0);
        assert!((four_three.scale - 0.8).abs() < 1e-4);

        // 16:9 (1920×1080)
        let widescreen = compute_viewport_layout(1920.0, 1080.0);
        assert_eq!(widescreen.canvas_w, 1920.0);
        assert_eq!(widescreen.canvas_h, 1080.0);
        assert_eq!(widescreen.content_w, 1920.0);
        assert!((widescreen.scale - 1.5).abs() < 1e-4);

        // 21:9 超宽屏 (2560×1080)：纸面铺满 2560，字号由高度定标，正文列宽适度封顶居中
        let ultrawide = compute_viewport_layout(2560.0, 1080.0);
        assert_eq!(ultrawide.canvas_w, 2560.0);
        assert_eq!(ultrawide.canvas_h, 1080.0);
        assert!((ultrawide.scale - 1.5).abs() < 1e-4);
        assert_eq!(ultrawide.content_w, (MAX_CONTENT_DESIGN_W * 1.5).round());
    }
}
