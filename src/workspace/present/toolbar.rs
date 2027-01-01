//! 演示模式左下角折叠胶囊浮动工具栏：
//! - 不占底部固定高度，内容 100% 利用视口；
//! - 进入放映时先完整展开 3.5 秒并附轻量提示，随后用弹簧平滑折回左下角紧凑胶囊；
//! - 鼠标悬停（或触屏轻点）即原位展开完整工具栏；激活画笔 / 激光笔 / 橡皮擦期间以高对比徽章常显提醒当前标注态。

use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, MouseButton, ParentElement, ScrollEvent,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::*;

use crate::ui::motion::{self, Spring};
use crate::ui::theme::{self, Palette};
use crate::whiteboard::render::LASER_COLOR;
use crate::workspace::MarkdownWorkspace;

use super::ink::{PEN_COLOR, PresentTool};
use super::{ViewportLayout, color_hex};

/// 浮动工具栏几何常量（与白板悬浮栏同一套 32px 按钮 + 2px 间距 + 4px 内边距）
const TOOL_BTN_SIZE: f32 = 32.0;
const TOOL_GAP: f32 = 2.0;
const TOOL_INSET: f32 = 4.0;
/// 8 个按钮 (256) + 2 条分隔线 (18) + 9 个间距 (18) + 左右内边距 (8) + 左右边框 (2) = 302
const BAR_EXPANDED_W: f32 = 302.0;
/// 完整工具栏的宽度：本页有能逐步播放的图时多一个按钮
pub(super) fn bar_expanded_w(playback: bool) -> f32 {
    BAR_EXPANDED_W + if playback { TOOL_BTN_SIZE + TOOL_GAP } else { 0.0 }
}
/// 折回后的紧凑胶囊宽度（图标 + 展开箭头）
pub(super) const BAR_COLLAPSED_W: f32 = 56.0;
/// 浮动工具栏高度（32 按钮 + 8 内边距 + 2 边框），右下角页码与滚动提示胶囊共用同一基线高度
pub(super) const BAR_H: f32 = 42.0;

/// 进入放映时工具栏先完整亮相这么久再折回左下角胶囊
pub(super) const INTRO_REVEAL: Duration = Duration::from_millis(3500);
/// 指针离开工具栏后的防抖宽限，避免斜移微抖导致反复开合
const LEAVE_GRACE: Duration = Duration::from_millis(260);
/// 定时器多等一小截，避免唤醒时 `elapsed()` 差几毫秒还没越界
pub(super) const TIMER_SLOP: Duration = Duration::from_millis(25);

/// 左下角与右下角悬浮元素的统一边距（保证工具栏、滚动提示与页码对齐在同一基线上）
pub(super) fn corner_edges(scale: f32) -> (f32, f32) {
    let edge_x = (24.0 * scale).clamp(16.0, 36.0).round();
    let edge_y = (18.0 * scale).clamp(14.0, 28.0).round();
    (edge_x, edge_y)
}

pub(super) struct ToolbarState {
    /// 0 = 折回左下角紧凑胶囊，1 = 展开完整工具栏
    pub(super) reveal: Spring,
    /// 进入放映的时间：前 `INTRO_REVEAL` 秒主动展开亮相
    intro_since: Instant,
    /// 指针离开工具栏的时间（短宽限防抖）
    leave_since: Option<Instant>,
    /// 指针当前悬停在工具栏胶囊上
    pub(super) hovered: bool,
    /// 触屏点击折叠胶囊后临时展开固定，直到点页面别处或指针移出
    pub(super) pinned_open: bool,
}

impl ToolbarState {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            reveal: Spring::new(1.0, motion::SPRING_POPOVER),
            intro_since: now,
            leave_since: None,
            hovered: false,
            pinned_open: false,
        }
    }

    fn intro_active(&self, now: Instant) -> bool {
        now.duration_since(self.intro_since) < INTRO_REVEAL
    }

    fn leave_grace_active(&self, now: Instant) -> bool {
        self.leave_since
            .is_some_and(|t| now.duration_since(t) < LEAVE_GRACE)
    }

    /// 纯时间戳驱动的目标展开状态，避免过期定时器竞态
    fn desired_expanded(&self, now: Instant, ink_busy: bool) -> bool {
        self.intro_active(now) || self.hovered || self.pinned_open || (!ink_busy && self.leave_grace_active(now))
    }

    /// 按当前目标推进弹簧；返回目标是否变化
    pub(super) fn sync_target(&mut self, now: Instant, ink_busy: bool, reduce_motion: bool) -> bool {
        let target = if self.desired_expanded(now, ink_busy) { 1.0 } else { 0.0 };
        if (self.reveal.target() - target).abs() <= f32::EPSILON {
            return false;
        }
        if reduce_motion {
            self.reveal.jump(target);
        } else {
            let feel = if target > 0.5 { motion::SPRING_POPOVER } else { motion::SPRING_PANEL };
            self.reveal.animate_to_with(target, feel);
        }
        true
    }
}

impl MarkdownWorkspace {
    /// 安排一次延后重算工具栏展开/折叠状态（时间戳驱动，多次调度无竞态）
    pub(super) fn schedule_toolbar_refresh(&self, delay: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                let reduce = cx.reduce_motion();
                let Some(p) = this.presentation.as_mut() else { return };
                p.toolbar.sync_target(Instant::now(), p.ink.busy(), reduce);
                cx.notify();
            });
        })
        .detach();
    }

    fn on_present_toolbar_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        let reduce = cx.reduce_motion();
        let now = Instant::now();
        let mut schedule_grace = false;
        if let Some(p) = self.presentation.as_mut() {
            if p.toolbar.hovered == hovered {
                return;
            }
            p.toolbar.hovered = hovered;
            if hovered {
                p.toolbar.leave_since = None;
            } else {
                p.toolbar.pinned_open = false;
                p.toolbar.leave_since = Some(now);
                schedule_grace = true;
            }
            p.toolbar.sync_target(now, p.ink.busy(), reduce);
        }
        if schedule_grace {
            self.schedule_toolbar_refresh(LEAVE_GRACE + TIMER_SLOP, cx);
        }
        cx.notify();
    }

    /// 完整按钮行（按钮固定 32×32 与白板一致，标注工具组使用 Traveling Lens 滑动指示胶囊）
    fn render_toolbar_buttons(
        &self,
        pal: Palette,
        tool: PresentTool,
        focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let focus_prev = focus.clone();
        let focus_next = focus.clone();
        let focus_clear = focus.clone();
        let focus_captions = focus.clone();
        let focus_playback = focus.clone();
        let captions_on = self.captions_on();
        let playback = self.presentation.as_ref().filter(|p| p.playback.available()).map(|p| p.playback.is_open(cx));
        let tool_idx: usize = match tool {
            PresentTool::Pointer => 0,
            PresentTool::Pen => 1,
            PresentTool::Laser => 2,
            PresentTool::Eraser => 3,
        };
        let tool_lens_x = motion::spring_px(
            "present-tool-lens-x",
            tool_idx as f32 * motion::lens_pitch(TOOL_BTN_SIZE, TOOL_GAP, window),
            motion::LENS_SPRING,
            window,
            cx,
        );
        let tool_button = |id: &'static str, icon: &'static str, tip: &'static str, t: PresentTool, cx: &mut Context<Self>| {
            let focus = focus.clone();
            Button::new(id)
                .ghost()
                .w(px(TOOL_BTN_SIZE))
                .h(px(TOOL_BTN_SIZE))
                .p_0()
                .icon(
                    Icon::default()
                        .path(icon)
                        .text_color(if tool == t { pal.accent } else { pal.text }),
                )
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&focus, cx);
                    let next = if tool == t && t != PresentTool::Pointer {
                        PresentTool::Pointer
                    } else {
                        t
                    };
                    this.set_present_tool(next, cx);
                }))
        };
        let tool_group = div()
            .relative()
            .flex()
            .items_center()
            .gap(px(TOOL_GAP))
            .child(motion::offset(
                tool_lens_x,
                0.0,
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(TOOL_BTN_SIZE))
                    .h(px(TOOL_BTN_SIZE))
                    .rounded(px(8.))
                    .bg(pal.active_bg)
                    .border_1()
                    .border_color(pal.subtle_border),
            ))
            .child(tool_button(
                "present-pointer",
                "icons/mouse-pointer-2.svg",
                locale.text("present_pointer"),
                PresentTool::Pointer,
                cx,
            ))
            .child(tool_button(
                "present-pen",
                "icons/pencil.svg",
                locale.text("present_pen"),
                PresentTool::Pen,
                cx,
            ))
            .child(tool_button(
                "present-laser",
                "icons/mouse-pointer-click.svg",
                locale.text("present_laser"),
                PresentTool::Laser,
                cx,
            ))
            .child(tool_button(
                "present-eraser",
                "icons/eraser.svg",
                locale.text("present_eraser"),
                PresentTool::Eraser,
                cx,
            ));
        let separator = || div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(pal.subtle_border);

        h_flex()
            .flex_none()
            .items_center()
            .gap(px(TOOL_GAP))
            .child(
                Button::new("present-prev")
                    .ghost()
                    .w(px(TOOL_BTN_SIZE))
                    .h(px(TOOL_BTN_SIZE))
                    .p_0()
                    .icon(Icon::default().path("icons/chevron-left.svg"))
                    .tooltip(locale.text("present_prev"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_prev, cx);
                        this.step_slide(false, cx);
                    })),
            )
            .child(
                Button::new("present-next")
                    .ghost()
                    .w(px(TOOL_BTN_SIZE))
                    .h(px(TOOL_BTN_SIZE))
                    .p_0()
                    .icon(Icon::default().path("icons/chevron-right.svg"))
                    .tooltip(locale.text("present_next"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_next, cx);
                        this.step_slide(true, cx);
                    })),
            )
            .child(separator())
            .child(tool_group)
            .child(separator())
            .child(
                Button::new("present-clear-ink")
                    .ghost()
                    .w(px(TOOL_BTN_SIZE))
                    .h(px(TOOL_BTN_SIZE))
                    .p_0()
                    .icon(Icon::default().path("icons/brush-cleaning.svg"))
                    .tooltip(locale.text("present_clear_ink"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_clear, cx);
                        this.clear_slide_ink(cx);
                    })),
            )
            .child(
                Button::new("present-captions")
                    .ghost()
                    .w(px(TOOL_BTN_SIZE))
                    .h(px(TOOL_BTN_SIZE))
                    .p_0()
                    .icon(
                        Icon::default()
                            .path("icons/captions.svg")
                            .text_color(if captions_on { pal.accent } else { pal.text }),
                    )
                    .when(captions_on, |button| button.bg(pal.active_bg))
                    .tooltip(locale.text("present_captions"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_captions, cx);
                        this.toggle_captions(window, cx);
                    })),
            )
            .children(playback.map(|open| {
                Button::new("present-playback")
                    .ghost()
                    .w(px(TOOL_BTN_SIZE))
                    .h(px(TOOL_BTN_SIZE))
                    .p_0()
                    .icon(Icon::default().path("icons/square-play.svg").text_color(if open { pal.accent } else { pal.text }))
                    .when(open, |button| button.bg(pal.active_bg))
                    .tooltip(locale.text("present_playback"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&focus_playback, cx);
                        if open {
                            this.leave_player(cx);
                        } else {
                            this.with_player_or_open(cx, |_, _| {});
                        }
                    }))
            }))
            .into_any_element()
    }

    /// 左下角折叠胶囊浮动工具栏（单个物理胶囊平滑伸缩：折叠态 56px ↔ 展开态 302px，高度恒定 42px）
    pub(super) fn render_floating_toolbar(
        &self,
        pal: Palette,
        layout: ViewportLayout,
        scroll_hint_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = self.presentation.as_ref()?;
        let tool = p.ink.tool;
        let focus = p.focus.clone();
        let now = Instant::now();
        let locale = Self::locale(cx);
        let (edge_x, edge_y) = corner_edges(layout.scale);
        let reveal_raw = p.toolbar.reveal.value();
        let reveal = reveal_raw.clamp(0.0, 1.0);
        let intro_active = p.toolbar.intro_active(now);
        let captions_on = p.captions.is_some();

        let w_t = reveal_raw.clamp(0.0, 1.015);
        let expanded_w = bar_expanded_w(p.playback.available());
        let bar_w = (BAR_COLLAPSED_W + (expanded_w - BAR_COLLAPSED_W) * w_t).round();
        let idle_alpha = if tool == PresentTool::Pointer { 0.42 } else { 0.90 };
        let capsule_opacity = idle_alpha + (1.0 - idle_alpha) * reveal;

        let (badge_icon, badge_dot) = match tool {
            PresentTool::Pointer => ("icons/pencil.svg", None),
            PresentTool::Pen => ("icons/pencil.svg", Some(rgb(color_hex(PEN_COLOR)).into())),
            PresentTool::Laser => ("icons/mouse-pointer-click.svg", Some(rgb(color_hex(LASER_COLOR)).into())),
            PresentTool::Eraser => ("icons/eraser.svg", Some(pal.accent)),
        };
        let badge_alpha = (1.0 - reveal * 2.8).clamp(0.0, 1.0);
        let buttons_alpha = ((reveal - 0.18) / 0.82).clamp(0.0, 1.0);
        let buttons_shift = -(1.0 - reveal) * 10.0;
        let focus_pin = focus.clone();

        let capsule = theme::floating_panel(cx)
            .id("present-toolbar")
            .occlude()
            .relative()
            .overflow_hidden()
            .h(px(BAR_H))
            .w(px(bar_w))
            .opacity(capsule_opacity)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.on_present_toolbar_hover(*hovered, cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                window.focus(&focus_pin, cx);
                // 触屏（如 Surface Laptop）轻点折叠胶囊时展开固定
                let reduce = cx.reduce_motion();
                if let Some(p) = this.presentation.as_mut()
                    && p.toolbar.reveal.value() < 0.5
                {
                    p.toolbar.pinned_open = true;
                    p.toolbar.leave_since = None;
                    p.toolbar.sync_target(Instant::now(), p.ink.busy(), reduce);
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| this.on_present_wheel(ev, window, cx)))
            .when(badge_alpha > 0.01, |d| {
                d.child(
                    h_flex()
                        .absolute()
                        .left_0()
                        .top_0()
                        .w(px(BAR_COLLAPSED_W - 2.0))
                        .h(px(BAR_H - 2.0))
                        .items_center()
                        .justify_center()
                        .gap(px(4.))
                        .opacity(badge_alpha)
                        .when_some(badge_dot, |row, dot| {
                            row.child(div().size(px(6.)).rounded_full().bg(dot))
                        })
                        .child(
                            Icon::default()
                                .path(badge_icon)
                                .size(px(15.))
                                .text_color(if tool == PresentTool::Pointer { pal.text_muted } else { pal.text }),
                        )
                        .child(
                            Icon::default()
                                .path("icons/chevron-right.svg")
                                .size(px(12.))
                                .text_color(pal.text_dimmed),
                        ),
                )
            })
            .when(buttons_alpha > 0.01, |d| {
                d.child(motion::offset(
                    buttons_shift,
                    0.0,
                    div()
                        .absolute()
                        .left(px(TOOL_INSET))
                        .top(px(TOOL_INSET))
                        .opacity(buttons_alpha)
                        .child(self.render_toolbar_buttons(pal, tool, &focus, window, cx)),
                ))
            });

        // 提示正好盖在字幕上，开着字幕时不显示
        // 播放器的控制条在底部中间，说明会挡住它
        let playing = p.playback.is_open(cx);
        let show_intro_hint =
            intro_active && !captions_on && !scroll_hint_active && !playing && layout.canvas_w >= 860.0 && reveal > 0.35;
        let intro_hint_presence =
            motion::overlay_presence("present-tools-hint-presence", show_intro_hint, window, cx);
        let intro_hint = intro_hint_presence.visible().then(|| {
            intro_hint_presence.apply(
                div()
                    .flex_none()
                    .h(px(34.))
                    .px(px(12.))
                    .rounded(px(10.))
                    .bg(pal.card_surface.opacity(0.92))
                    .border_1()
                    .border_color(pal.panel_border)
                    .shadow(theme::card_shadow(cx))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(locale.text("present_tools_hint")),
                motion::PopoverDirection::Right(6.0),
            )
        });

        Some(
            h_flex()
                .absolute()
                .left(px(edge_x))
                .bottom(px(edge_y))
                .items_center()
                .gap(px(10.))
                .child(motion::animate_popover_dir(
                    capsule,
                    "present-toolbar-enter",
                    motion::PopoverDirection::Up(8.0),
                ))
                .children(intro_hint)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_dock_expands_on_intro_hover_and_touch_pin() {
        let t0 = Instant::now();
        let mut tb = ToolbarState::new(t0);
        assert!(tb.desired_expanded(t0, false));
        let after_intro = t0 + INTRO_REVEAL + Duration::from_millis(10);
        assert!(!tb.desired_expanded(after_intro, false));

        tb.hovered = true;
        assert!(tb.desired_expanded(after_intro, false));
        tb.hovered = false;
        tb.leave_since = Some(after_intro);
        assert!(tb.desired_expanded(after_intro + Duration::from_millis(100), false));
        // 正在画笔拖画时不因离开宽限维持展开
        assert!(!tb.desired_expanded(after_intro + Duration::from_millis(100), true));
        assert!(!tb.desired_expanded(after_intro + LEAVE_GRACE + Duration::from_millis(10), false));

        tb.pinned_open = true;
        assert!(tb.desired_expanded(after_intro + LEAVE_GRACE + Duration::from_millis(10), false));
    }
}
