//! 放大查看的画布怎么缩放、平移：看图和看表格共用一套，手感一致。
//! 滚轮、捏合以指针为中心缩放，触控板双指滑动或按住拖动平移，拖过边界有橡皮筋阻尼，点内容外的空白处关闭。

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::h_flex;
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Bounds, Context, CursorStyle, DispatchPhase, FontWeight, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, StatefulInteractiveElement, Styled, Window, canvas, div, point,
    px,
};

use crate::ui::i18n::Locale;
use crate::ui::motion::{self, SpringParams};

use super::image_lightbox::{LbColors, lb_divider, lb_icon_btn};

/// 按钮 / 键盘 / 滚轮一格的缩放倍率
pub(super) const ZOOM_STEP: f32 = 1.2;
/// 拖动时内容至少留在画布里的长度（逻辑像素）
const PAN_KEEP_VISIBLE: f32 = 120.0;

/// 内容画多大、画在哪：`pan` 是内容中心相对画布中心的偏移（逻辑像素）
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pose {
    pub(super) zoom: f32,
    pub(super) pan: (f32, f32),
}

impl Pose {
    /// 内容左上角在画布里的位置
    pub(super) fn origin(&self, natural: (f32, f32), stage: (f32, f32)) -> (f32, f32) {
        (
            (stage.0 - natural.0 * self.zoom) / 2.0 + self.pan.0,
            (stage.1 - natural.1 * self.zoom) / 2.0 + self.pan.1,
        )
    }

    /// 反过来：左上角要在 `origin`，平移量是多少
    pub(super) fn at_origin(zoom: f32, origin: (f32, f32), natural: (f32, f32), stage: (f32, f32)) -> Self {
        Self {
            zoom,
            pan: (origin.0 - (stage.0 - natural.0 * zoom) / 2.0, origin.1 - (stage.1 - natural.1 * zoom) / 2.0),
        }
    }
}

/// 拖动状态：按下时的鼠标位置、当时的平移量、是否按在内容上、是否已经拖动过
#[derive(Clone, Copy)]
struct Drag {
    origin: Point<Pixels>,
    start_pan: (f32, f32),
    on_content: bool,
    moved: bool,
}

pub(super) struct PanZoom {
    limits: (f32, f32),
    /// `None`：停在默认的位置（`rest`），跟着画布大小走；`Some` 是手动缩放、平移过
    zoom: Option<f32>,
    pan: (f32, f32),
    /// 渲染用弹簧（按钮/滚轮/双击/还原走弹簧；捏合与拖拽 1:1 跟手）
    anim_zoom: motion::Spring,
    anim_x: motion::Spring,
    anim_y: motion::Spring,
    ready: bool,
    drag: Option<Drag>,
    /// 最近一次按下之后拖动过：松手时不算点击
    dragged: bool,
    /// 上一帧画布在窗口里的位置与大小（缩放锚点按它算）
    stage: Rc<Cell<Bounds<Pixels>>>,
    // 最近一帧的内容原始大小、画布大小和默认位置
    natural: (f32, f32),
    stage_size: (f32, f32),
    rest: Pose,
}

impl PanZoom {
    pub(super) fn new(min: f32, max: f32) -> Self {
        let pan = || motion::Spring::new(0.0, motion::SPRING_POPOVER).with_rest(motion::PIXEL_REST);
        Self {
            limits: (min, max),
            zoom: None,
            pan: (0.0, 0.0),
            anim_zoom: motion::Spring::new(1.0, motion::SPRING_POPOVER).with_rest(0.0008),
            anim_x: pan(),
            anim_y: pan(),
            ready: false,
            drag: None,
            dragged: false,
            stage: Rc::new(Cell::new(Bounds::default())),
            natural: (1.0, 1.0),
            stage_size: (1.0, 1.0),
            rest: Pose { zoom: 1.0, pan: (0.0, 0.0) },
        }
    }

    pub(super) fn clamp_zoom(&self, zoom: f32) -> f32 {
        zoom.clamp(self.limits.0, self.limits.1)
    }

    /// 要去的倍率（动画的终点）
    pub(super) fn zoom(&self) -> f32 {
        self.clamp_zoom(self.zoom.unwrap_or(self.rest.zoom))
    }

    /// 停在默认位置，没有手动缩放、平移过
    pub(super) fn at_rest(&self) -> bool {
        self.zoom.is_none()
    }

    pub(super) fn moving(&self) -> bool {
        self.anim_zoom.is_moving() || self.anim_x.is_moving() || self.anim_y.is_moving()
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some_and(|d| d.moved)
    }

    pub(super) fn dragged(&self) -> bool {
        self.dragged
    }

    pub(super) fn stage_bounds(&self) -> Bounds<Pixels> {
        self.stage.get()
    }

    /// 每帧调用一次：登记内容和画布的大小，推进动画，返回这一帧画成什么样。
    /// `natural` 是内容 100% 时的大小，还没有内容时给 `None`。
    pub(super) fn frame(&mut self, natural: Option<(f32, f32)>, stage: (f32, f32), rest: Pose, window: &mut Window) -> Pose {
        self.settle(natural, stage, rest);
        if self.moving() {
            window.request_animation_frame();
        }
        self.drawn()
    }

    fn settle(&mut self, natural: Option<(f32, f32)>, stage: (f32, f32), rest: Pose) {
        self.stage_size = stage;
        self.rest = rest;
        if let Some(natural) = natural {
            self.natural = natural;
        }
        if self.zoom.is_none() {
            self.pan = rest.pan;
        } else if self.drag.is_none() {
            self.clamp_pan(self.zoom());
        }
        if natural.is_some() {
            self.start();
        }
        // 停在默认位置时直接跟着画布走，全屏、展开时内容和外框同步；
        // 正在弹回默认位置的途中画布变了大小，就平滑改到新的位置
        if self.ready && self.zoom.is_none() {
            if self.moving() {
                let off = |spring: &motion::Spring, to: f32, by: f32| (spring.target() - to).abs() > by;
                if off(&self.anim_zoom, rest.zoom, 0.002) || off(&self.anim_x, rest.pan.0, 0.5) || off(&self.anim_y, rest.pan.1, 0.5) {
                    self.aim(rest, Some(motion::SPRING_ENTER));
                }
            } else {
                self.aim(rest, None);
            }
        }
        self.anim_zoom.on_frame_render();
        self.anim_x.on_frame_render();
        self.anim_y.on_frame_render();
    }

    fn drawn(&self) -> Pose {
        if self.ready {
            Pose {
                zoom: self.anim_zoom.value().clamp(self.limits.0 * 0.85, self.limits.1 * 1.1),
                pan: (self.anim_x.value(), self.anim_y.value()),
            }
        } else {
            Pose { zoom: self.zoom(), pan: self.pan }
        }
    }

    /// 第一次有内容时直接摆好，不从别处弹过来
    fn start(&mut self) {
        if !self.ready {
            self.aim(Pose { zoom: self.zoom(), pan: self.pan }, None);
            self.ready = true;
        }
    }

    /// 弹向 `to`；`spring` 是 `None` 时直接到位
    fn aim(&mut self, to: Pose, spring: Option<SpringParams>) {
        for (anim, target) in [(&mut self.anim_zoom, to.zoom), (&mut self.anim_x, to.pan.0), (&mut self.anim_y, to.pan.1)] {
            match spring {
                Some(params) => anim.animate_to_with(target, params),
                None => anim.jump(target),
            }
        }
    }

    fn pan_bounds(&self, zoom: f32) -> (f32, f32) {
        let limit = |content: f32, stage: f32| {
            let keep = content.min((stage * 0.25).max(PAN_KEEP_VISIBLE));
            ((content + stage) / 2.0 - keep).max(0.0)
        };
        (limit(self.natural.0 * zoom, self.stage_size.0), limit(self.natural.1 * zoom, self.stage_size.1))
    }

    /// 平移可以自由拖到任意方向，只要求内容在画布里至少留下一块（不会被甩出视野找不回来）
    fn clamp_pan(&mut self, zoom: f32) {
        let (x, y) = self.pan_bounds(zoom);
        self.pan = (self.pan.0.clamp(-x, x), self.pan.1.clamp(-y, y));
    }

    /// 缩放到 `next` 倍；`anchor`（相对画布中心）下面的那一点保持不动。
    /// `spring` 是 `None` 时直接到位（触控板捏合 1:1 跟手）。
    fn zoom_around(&mut self, next: f32, anchor: (f32, f32), spring: Option<SpringParams>) -> bool {
        self.start();
        let cur = self.zoom();
        let next = self.clamp_zoom(next);
        if (next - cur).abs() < 1e-4 {
            return false;
        }
        let k = next / cur;
        self.pan = (anchor.0 - (anchor.0 - self.pan.0) * k, anchor.1 - (anchor.1 - self.pan.1) * k);
        self.zoom = Some(next);
        self.clamp_pan(next);
        self.aim(Pose { zoom: next, pan: self.pan }, spring);
        true
    }

    /// 内容换了一份、同样大小的画面对应的倍率变成原来的 `k` 倍：屏幕上的大小和位置不跳
    pub(super) fn rescale(&mut self, k: f32) {
        if let Some(zoom) = self.zoom.as_mut() {
            *zoom *= k;
            let zoom = *zoom;
            self.anim_zoom.jump(zoom);
        }
    }

    pub(super) fn zoom_to(&mut self, next: f32, anchor: Option<Point<Pixels>>, instant: bool, cx: &App) {
        let center = self.stage.get().center();
        let anchor = anchor.map_or((0.0, 0.0), |p| (f32::from(p.x - center.x), f32::from(p.y - center.y)));
        self.zoom_around(next, anchor, (!instant && !cx.reduce_motion()).then_some(motion::SPRING_POPOVER));
    }

    pub(super) fn zoom_by(&mut self, factor: f32, anchor: Option<Point<Pixels>>, instant: bool, cx: &App) {
        self.zoom_to(self.zoom() * factor, anchor, instant, cx);
    }

    /// 弹回 `rest`（以后跟着画布大小走）
    pub(super) fn reset(&mut self, rest: Pose, cx: &App) {
        self.start();
        self.rest = rest;
        self.zoom = None;
        self.pan = rest.pan;
        self.drag = None;
        self.aim(rest, (!cx.reduce_motion()).then_some(motion::SPRING_ENTER));
    }

    /// 平移到 `pan`，倍率不变。`spring` 是 `None` 时直接到位
    pub(super) fn pan_to(&mut self, pan: (f32, f32), spring: Option<SpringParams>) {
        self.start();
        let zoom = self.zoom();
        self.zoom = Some(zoom);
        self.pan = pan;
        self.clamp_pan(zoom);
        for (anim, target) in [(&mut self.anim_x, self.pan.0), (&mut self.anim_y, self.pan.1)] {
            match spring {
                Some(params) => anim.animate_to_with(target, params),
                None => anim.jump(target),
            }
        }
    }

    /// 要去的平移量
    pub(super) fn pan(&self) -> (f32, f32) {
        self.pan
    }

    fn press(&mut self, at: Point<Pixels>, on_content: bool) {
        self.dragged = false;
        // 动画途中按住：停在手下
        let pan = (self.anim_x.value(), self.anim_y.value());
        if self.ready {
            self.pan = pan;
            self.anim_x.jump(pan.0);
            self.anim_y.jump(pan.1);
        }
        self.drag = Some(Drag { origin: at, start_pan: self.pan, on_content, moved: false });
    }

    fn drag_to(&mut self, at: Point<Pixels>) -> bool {
        let Some(mut drag) = self.drag else { return false };
        let delta = (f32::from(at.x - drag.origin.x), f32::from(at.y - drag.origin.y));
        if !drag.moved && delta.0.abs() + delta.1.abs() < 3.0 {
            return false;
        }
        drag.moved = true;
        self.drag = Some(drag);
        self.dragged = true;
        if !self.ready {
            return true;
        }
        let zoom = self.zoom();
        self.zoom = Some(zoom);
        let bounds = self.pan_bounds(zoom);
        let damp = |v: f32, limit: f32| {
            if v > limit {
                limit + motion::rubber_band(v - limit, 72.0, 0.55)
            } else if v < -limit {
                -limit + motion::rubber_band(v + limit, 72.0, 0.55)
            } else {
                v
            }
        };
        self.pan = (damp(drag.start_pan.0 + delta.0, bounds.0), damp(drag.start_pan.1 + delta.1, bounds.1));
        self.anim_x.jump(self.pan.0);
        self.anim_y.jump(self.pan.1);
        true
    }

    /// 松手：拖过头的弹回来。返回这次是不是在内容外的空白处点了一下
    fn release(&mut self, reduce_motion: bool) -> bool {
        let Some(drag) = self.drag.take() else { return false };
        if drag.moved {
            let before = self.pan;
            self.clamp_pan(self.zoom());
            if (self.pan.0 - before.0).abs() > 0.5 || (self.pan.1 - before.1).abs() > 0.5 {
                self.pan_to(self.pan, (!reduce_motion).then_some(motion::SPRING_ENTER));
            }
        }
        !drag.moved && !drag.on_content
    }

    /// 能拖就是手形光标
    pub(super) fn cursor(&self) -> CursorStyle {
        if self.dragging() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand }
    }

    pub(super) fn percent(&self) -> String {
        format!("{}%", (self.drawn().zoom * 100.0).round().max(1.0) as u32)
    }
}

/// 有这种画布的视图
pub(super) trait ZoomView: Sized + 'static {
    fn pan_zoom(&mut self) -> &mut PanZoom;
    fn request_close(&self, window: &mut Window, cx: &mut Context<Self>);
}

/// 铺在画布上，接住捏合、拖动与点击空白关闭
pub(super) fn stage_events<V: ZoomView>(view: &mut V, cx: &mut Context<V>) -> impl IntoElement + use<V> {
    let slot = view.pan_zoom().stage.clone();
    let weak = cx.entity().downgrade();
    canvas(
        move |bounds, _, _| slot.set(bounds),
        move |bounds, _, window, _| {
            // 触控板捏合：窗口层面接住（1:1 实时跟手不滞后）
            let view = weak.clone();
            window.on_mouse_event(move |ev: &PinchEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble || !bounds.contains(&ev.position) {
                    return;
                }
                cx.stop_propagation();
                if !ev.delta.is_finite() || ev.delta.abs() < 1e-5 {
                    return;
                }
                let factor = (1.0 + ev.delta).max(0.2);
                let _ = view.update(cx, |this, cx| {
                    this.pan_zoom().zoom_by(factor, Some(ev.position), true, cx);
                    cx.notify();
                });
            });
            // 拖动：移出画布也跟手
            let view = weak.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let _ = view.update(cx, |this, cx| {
                    let reduce = cx.reduce_motion();
                    let canvas = this.pan_zoom();
                    if canvas.drag.is_none() {
                        return;
                    }
                    let changed = if ev.pressed_button == Some(MouseButton::Left) {
                        canvas.drag_to(ev.position)
                    } else {
                        canvas.release(reduce);
                        true
                    };
                    if changed {
                        cx.notify();
                    }
                });
            });
            let view = weak.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                    return;
                }
                let _ = view.update(cx, |this, cx| {
                    let reduce = cx.reduce_motion();
                    let canvas = this.pan_zoom();
                    if canvas.drag.is_none() {
                        return;
                    }
                    let blank = canvas.release(reduce);
                    cx.notify();
                    if blank && ev.click_count <= 1 && bounds.contains(&ev.position) {
                        this.request_close(window, cx);
                    }
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

/// 在画布上按下左键。双击返回 `true`，由调用方决定缩放到多大
pub(super) fn on_press<V: ZoomView>(view: &mut V, ev: &MouseDownEvent, on_content: bool, cx: &mut Context<V>) -> bool {
    let canvas = view.pan_zoom();
    if ev.click_count >= 2 {
        canvas.drag = None;
        return on_content;
    }
    canvas.press(ev.position, on_content);
    cx.notify();
    false
}

/// 滚轮（按不按 Ctrl 都一样）以指针为中心缩放。触控板双指滑动返回滑动的距离，由调用方平移
pub(super) fn on_scroll<V: ZoomView>(view: &mut V, ev: &ScrollEvent, cx: &mut Context<V>) -> Option<(f32, f32)> {
    cx.stop_propagation();
    let ctrl = ev.modifiers.control || ev.modifiers.platform;
    // 一格滚轮在 Windows 上是 3 行；精确设备按约 60px 一格折算，缩放连续
    let steps = match ev.delta {
        ScrollDelta::Pixels(d) if !ctrl => return Some((f32::from(d.x), f32::from(d.y))),
        ScrollDelta::Pixels(d) => f32::from(d.y) / 60.0,
        ScrollDelta::Lines(l) => l.y / 3.0,
    };
    if steps.abs() > 1e-3 {
        view.pan_zoom().zoom_by(ZOOM_STEP.powf(steps), Some(ev.position), false, cx);
        cx.notify();
    }
    None
}

/// 「适应窗口 ↔ 100%」按钮现在是哪一个
#[derive(Clone, Copy, PartialEq)]
pub(super) enum FitToggle {
    ToActual,
    ToFit,
}

/// 底部控件条里的「缩小 · 倍率 · 放大 · 适应窗口」。`reset` 是点倍率时的提示和动作
pub(super) fn zoom_controls<V: ZoomView>(
    percent: String,
    toggle: FitToggle,
    locale: Locale,
    c: LbColors,
    (reset_tip, on_reset): (&'static str, impl Fn(&mut V, &mut Context<V>) + 'static),
    on_toggle: impl Fn(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) -> gpui_kit::Div {
    let step = |id, icon, tip, factor: f32, cx: &mut Context<V>| {
        lb_icon_btn(id, icon, tip, c).on_click(cx.listener(move |this: &mut V, _, _, cx| {
            this.pan_zoom().zoom_by(factor, None, false, cx);
            cx.notify();
        }))
    };
    let (icon, tip) = match toggle {
        FitToggle::ToActual => ("icons/scan.svg", locale.text("image_zoom_actual")),
        FitToggle::ToFit => ("icons/maximize.svg", locale.text("image_zoom_fit")),
    };
    h_flex()
        .items_center()
        .gap(px(2.))
        .child(step("img-lb-zoom-out", "icons/zoom-out.svg", locale.text("image_zoom_out"), 1.0 / ZOOM_STEP, cx))
        .child(
            div()
                .id("img-lb-zoom-pct")
                .h(px(32.))
                .min_w(px(56.))
                .px(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.fg)
                .hover(move |s| s.bg(c.hover))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(reset_tip).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    on_reset(this, cx);
                    cx.notify();
                }))
                .child(percent),
        )
        .child(step("img-lb-zoom-in", "icons/zoom-in.svg", locale.text("image_zoom_in"), ZOOM_STEP, cx))
        .child(lb_divider(c))
        .child(lb_icon_btn("img-lb-fit-toggle", icon, tip, c).on_click(cx.listener(move |this, _, _, cx| {
            on_toggle(this, cx);
            cx.notify();
        })))
}

/// 内容在窗口里的范围
pub(super) fn content_bounds(stage: Bounds<Pixels>, origin: (f32, f32), size: (f32, f32)) -> Bounds<Pixels> {
    Bounds::new(stage.origin + point(px(origin.0), px(origin.1)), gpui_kit::size(px(size.0), px(size.1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NATURAL: (f32, f32) = (1000.0, 4000.0);
    const STAGE: (f32, f32) = (800.0, 600.0);
    const REST: Pose = Pose { zoom: 1.0, pan: (0.0, 0.0) };

    fn canvas() -> PanZoom {
        let mut canvas = PanZoom::new(0.1, 5.0);
        canvas.settle(Some(NATURAL), STAGE, REST);
        canvas
    }

    /// 画布里 `at`（相对画布中心）下面是内容的哪一点（占内容的比例）
    fn under(canvas: &PanZoom, at: (f32, f32)) -> (f32, f32) {
        let pose = canvas.drawn();
        let origin = pose.origin(NATURAL, STAGE);
        let on = |at: f32, stage: f32, origin: f32, natural: f32| (at + stage / 2.0 - origin) / (natural * pose.zoom);
        (on(at.0, STAGE.0, origin.0, NATURAL.0), on(at.1, STAGE.1, origin.1, NATURAL.1))
    }

    #[test]
    fn what_is_under_the_pointer_stays_there_while_zooming() {
        let mut canvas = canvas();
        let at = (120.0, -80.0);
        let before = under(&canvas, at);
        for next in [1.2, 2.9, 5.0, 0.7] {
            assert!(canvas.zoom_around(next, at, None));
            let now = under(&canvas, at);
            assert!((now.0 - before.0).abs() < 1e-4 && (now.1 - before.1).abs() < 1e-4, "{next}: {before:?} -> {now:?}");
        }
    }

    #[test]
    fn zoom_stops_at_the_limits() {
        let mut canvas = canvas();
        assert!(canvas.zoom_around(99.0, (0.0, 0.0), None));
        assert_eq!(canvas.zoom(), 5.0);
        assert!(!canvas.zoom_around(99.0, (0.0, 0.0), None));
        assert!(canvas.zoom_around(0.0, (0.0, 0.0), None));
        assert_eq!(canvas.zoom(), 0.1);
    }

    #[test]
    fn the_default_view_follows_the_window_until_it_is_moved() {
        let mut canvas = canvas();
        let wider = Pose { zoom: 0.5, pan: (0.0, 30.0) };
        canvas.settle(Some(NATURAL), (1600.0, 900.0), wider);
        assert_eq!(canvas.drawn(), wider);
        canvas.zoom_around(2.0, (0.0, 0.0), None);
        let mine = canvas.drawn();
        canvas.settle(Some(NATURAL), STAGE, REST);
        assert_eq!(canvas.drawn(), mine);
    }

    #[test]
    fn dragging_moves_the_content_and_a_plain_press_does_not() {
        let mut canvas = canvas();
        let at = |x: f32, y: f32| point(px(x), px(y));
        canvas.press(at(10.0, 10.0), false);
        assert!(!canvas.drag_to(at(11.0, 11.0)));
        assert!(canvas.release(true), "在空白处点一下＝关闭");
        assert!(!canvas.dragged());

        canvas.press(at(10.0, 10.0), false);
        assert!(canvas.drag_to(at(60.0, -190.0)));
        assert_eq!(canvas.drawn().pan, (50.0, -200.0));
        assert!(!canvas.release(true));
        assert!(canvas.dragged(), "拖动之后松手不能当成点了链接");
    }

    #[test]
    fn content_cannot_be_thrown_out_of_sight() {
        let mut canvas = canvas();
        canvas.pan_to((1e6, -1e6), None);
        let (left, top) = canvas.drawn().origin(NATURAL, STAGE);
        assert!(left < STAGE.0 && top + NATURAL.1 > 0.0, "{left} {top}");
    }
}
