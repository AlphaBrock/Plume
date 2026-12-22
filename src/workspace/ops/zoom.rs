//! 编辑区缩放：Ctrl+滚轮、触控板捏合、缩放比例提示条。

use std::time::Duration;

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    PinchEvent, ScrollDelta, ScrollEvent, StatefulInteractiveElement, Styled, TouchPhase, Window,
    div, point, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::prelude::*;

use crate::storage::PageWidth;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, lucide_icon};

impl MarkdownWorkspace {
    /// Ctrl + 滚轮等比缩放编辑器内容（在捕获阶段调用，不触发页面滚动）。
    pub(in crate::workspace) fn handle_editor_ctrl_wheel(
        &mut self,
        event: &ScrollEvent,
        cx: &mut Context<Self>,
    ) {
        let delta = match event.delta {
            ScrollDelta::Lines(pt) => {
                if pt.y.abs() < 1e-4 {
                    0.0
                } else if pt.y.abs() >= 0.6 {
                    // 标准鼠标滚轮一格 ±10%
                    if pt.y > 0.0 {
                        EDITOR_ZOOM_STEP
                    } else {
                        -EDITOR_ZOOM_STEP
                    }
                } else {
                    self.zoom.accumulate(pt.y * 0.12, EDITOR_ZOOM_FINE_STEP)
                }
            }
            ScrollDelta::Pixels(pt) => {
                let py = f32::from(pt.y);
                if py.abs() < 1e-3 {
                    0.0
                } else {
                    self.zoom.accumulate(py / 480.0, EDITOR_ZOOM_FINE_STEP)
                }
            }
        };
        if delta.abs() >= 0.01 {
            let quantum = if delta.abs() >= EDITOR_ZOOM_STEP - 1e-4 {
                EDITOR_ZOOM_STEP
            } else {
                EDITOR_ZOOM_FINE_STEP
            };
            self.apply_editor_zoom_delta(delta, quantum, cx);
        }
    }

    /// 触控板双指捏合等比缩放编辑器内容（原生 `PinchEvent`，按 5% 平滑步进避免微抖动重排）。
    pub(in crate::workspace) fn handle_editor_pinch(
        &mut self,
        event: &PinchEvent,
        cx: &mut Context<Self>,
    ) {
        match event.phase {
            TouchPhase::Started => {
                self.zoom.reset_accum();
            }
            TouchPhase::Moved => {
                if event.delta.is_finite() && event.delta.abs() > 1e-5 {
                    let step = self.zoom.accumulate(event.delta, EDITOR_ZOOM_FINE_STEP);
                    if step.abs() >= 0.01 {
                        self.apply_editor_zoom_delta(step, EDITOR_ZOOM_FINE_STEP, cx);
                    }
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.zoom.reset_accum();
            }
        }
    }

    /// 应用编辑器等比缩放增量：同步按比例缩放虚拟化高度缓存与滚动位置，避免多帧跳动与磁盘阻塞。
    pub(in crate::workspace) fn apply_editor_zoom_delta(
        &mut self,
        delta: f32,
        quantum: f32,
        cx: &mut Context<Self>,
    ) {
        let next = step_zoom(self.zoom.factor(), delta, quantum);
        self.set_editor_zoom(next, Duration::from_millis(2600), cx);
    }

    /// 重置编辑器缩放至默认 `100%`（不影响设置中心的基准正文字号）。
    pub(in crate::workspace) fn reset_editor_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoom.reset_accum();
        self.set_editor_zoom(EDITOR_ZOOM_DEFAULT, Duration::from_millis(1200), cx);
    }

    /// 原子切换编辑器等比缩放倍率：
    /// 1. 立即按 `new_z / old_z` 缩放 `MeasureCache` 中全部块高与 `block_tops`，离屏块与可视块比例完全一致；
    /// 2. 立即按同一倍率绕视口阅读锚点调整滚动偏移；
    /// 3. 清除旧 `pending_resize_anchor` / `viewport_anchor`，彻底杜绝多帧来回拉扯跳动。
    fn set_editor_zoom(
        &mut self,
        next_zoom: f32,
        auto_hide_delay: Duration,
        cx: &mut Context<Self>,
    ) {
        if let Some(ratio) = self.zoom.set_factor(next_zoom) {
            self.view_cache.scale_heights(ratio);
            if self.mode == EditorViewMode::Wysiwyg {
                let cur_off = self.scroll_handle.offset();
                let cur_scroll_top = -f32::from(cur_off.y);
                if cur_scroll_top > 0.5 {
                    let view_h = f32::from(self.scroll_handle.bounds().size.height);
                    let next_top = proportional_scroll_top(cur_scroll_top, view_h, ratio);
                    self.scroll_handle
                        .set_offset(point(cur_off.x, px(-next_top)));
                }
            }
            self.pending_resize_anchor.borrow_mut().take();
            self.viewport_anchor.borrow_mut().take();
            self.cancel_smooth_scroll();
            self.close_anchored_overlays();
        }
        self.show_zoom_hud(auto_hide_delay, cx);
        cx.notify();
    }

    fn show_zoom_hud(&mut self, auto_hide_delay: Duration, cx: &mut Context<Self>) {
        self.zoom.show_hud();
        self.schedule_zoom_hud_hide(auto_hide_delay, cx);
    }

    fn schedule_zoom_hud_hide(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let epoch = self.zoom.next_hide_timer();
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(delay).await;
            let _ = weak.update(cx, |this, cx| {
                if this.zoom.hide_if_timer_current(epoch) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_zoom_hud_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.zoom.hud_hovered = hovered;
        if !hovered && self.zoom.hud_visible {
            self.schedule_zoom_hud_hide(Duration::from_millis(1400), cx);
        }
    }

    /// 右上角浮动缩放比例控制条（`120%   −  +  |  重置`），支持 Presence 果冻进退场与查找栏让位滑移。
    pub(in crate::workspace) fn render_editor_zoom_hud(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("zoom-hud-presence", self.zoom.hud_visible, window, cx);
        if !presence.visible() {
            return None;
        }
        let locale = Self::locale(cx);
        let zoom = self.zoom.factor();
        let pct = zoom_percent(zoom);
        let at_min = zoom <= EDITOR_ZOOM_MIN + 0.005;
        let at_max = zoom >= EDITOR_ZOOM_MAX - 0.005;
        let at_default = (zoom - EDITOR_ZOOM_DEFAULT).abs() < 0.005;
        let right_offset = px(motion::spring_px(
            "zoom-hud-right",
            if self.find.open { 416.0 } else { 18.0 },
            motion::LENS_SPRING,
            window,
            cx,
        ));

        let bar = presence.apply(
            theme::floating_panel(cx)
                .id("editor-zoom-hud")
                .h(px(36.))
                .px(px(8.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .gap(px(2.))
                .when(presence.open, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            this.on_zoom_hud_hover(*hovered, cx);
                        }))
                })
            .child(
                div()
                    .min_w(px(48.))
                    .px(px(6.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text)
                    .child(format!("{pct}%")),
            )
            .child(
                Button::new("zoom-hud-out")
                    .ghost()
                    .xsmall()
                    .compact()
                    .disabled(at_min)
                    .icon(lucide_icon("icons/minus.svg"))
                    .tooltip(locale.text("zoom_out"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_editor_zoom_delta(-EDITOR_ZOOM_STEP, EDITOR_ZOOM_STEP, cx);
                    })),
            )
            .child(
                Button::new("zoom-hud-in")
                    .ghost()
                    .xsmall()
                    .compact()
                    .disabled(at_max)
                    .icon(lucide_icon("icons/plus.svg"))
                    .tooltip(locale.text("zoom_in"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_editor_zoom_delta(EDITOR_ZOOM_STEP, EDITOR_ZOOM_STEP, cx);
                    })),
            )
            .child(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .mx(px(4.))
                    .bg(pal.subtle_border),
            )
            .child(
                Button::new("zoom-hud-reset")
                    .ghost()
                    .xsmall()
                    .disabled(at_default)
                    .label(locale.text("zoom_reset"))
                    .text_color(if at_default { pal.text_dimmed } else { pal.accent })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reset_editor_zoom(cx);
                    })),
            ),
            motion::PopoverDirection::Down(10.0),
        );

        Some(
            div()
                .absolute()
                .top(px(12.))
                .right(right_offset)
                .child(bar)
                .into_any_element(),
        )
    }
}

pub(in crate::workspace) const EDITOR_ZOOM_MIN: f32 = 0.50;
pub(in crate::workspace) const EDITOR_ZOOM_MAX: f32 = 2.00;
pub(in crate::workspace) const EDITOR_ZOOM_DEFAULT: f32 = 1.00;
pub(in crate::workspace) const EDITOR_ZOOM_STEP: f32 = 0.10;
pub(in crate::workspace) const EDITOR_ZOOM_FINE_STEP: f32 = 0.05;

/// 按 `0.05`（5%）精度量化并夹紧编辑器缩放倍率。
pub(in crate::workspace) fn clamp_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return EDITOR_ZOOM_DEFAULT;
    }
    ((zoom * 20.0).round() / 20.0).clamp(EDITOR_ZOOM_MIN, EDITOR_ZOOM_MAX)
}

/// 按给定步长精度（例如滚轮 10% 或捏合 5%）步进缩放倍率。
pub(in crate::workspace) fn step_zoom(current: f32, delta: f32, quantum: f32) -> f32 {
    let q = quantum.max(0.05);
    let raw = (current + delta).clamp(EDITOR_ZOOM_MIN, EDITOR_ZOOM_MAX);
    let snapped = (raw / q).round() * q;
    clamp_zoom(snapped)
}

/// 将倍率换算为百分比整数（如 `1.2 -> 120`）。
pub(in crate::workspace) fn zoom_percent(zoom: f32) -> u32 {
    (zoom * 100.0).round().max(1.0) as u32
}

/// 等比计算缩放后的正文列最大宽度：保持固定左侧手柄与两侧留白（116px）不变，
/// 纯正文有效宽严格按 `zoom` 等比缩放，确保正常视口范围内缩放时不触发断行重排。
/// 全宽不设上限，正文列铺满编辑区（取一个足够大的有限值，避免无穷大进布局）。
pub(in crate::workspace) fn proportional_col_max_width(page_width: PageWidth, zoom: f32) -> f32 {
    let base_col = match page_width {
        PageWidth::Standard => 820.0,
        PageWidth::Wide => 1100.0,
        PageWidth::Full => return 100_000.0,
    };
    let chrome = 116.0; // pl(14) + gutter(46) + pr(56)
    ((base_col - chrome) * zoom + chrome).round()
}

/// 绕视口阅读锚点（35% 处）等比换算缩放后的 `scroll_top`。
pub(in crate::workspace) fn proportional_scroll_top(
    cur_scroll_top: f32,
    view_h: f32,
    ratio: f32,
) -> f32 {
    if cur_scroll_top <= 0.5 || !ratio.is_finite() || ratio <= 0.0 {
        return 0.0;
    }
    let pivot = view_h.max(0.0) * 0.35;
    ((cur_scroll_top + pivot) * ratio - pivot).max(0.0)
}

/// 将连续的细粒度缩放增量（触控板捏合 / 像素滚动）累积并提取出 `quantum` 的整数倍步进与剩余尾数。
pub(in crate::workspace) fn extract_zoom_steps(
    accum: f32,
    raw_delta: f32,
    quantum: f32,
) -> (f32, f32) {
    let total = accum + raw_delta;
    if total.abs() < quantum {
        return (0.0, total);
    }
    let steps = (total / quantum).trunc() * quantum;
    (steps, total - steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_zoom_clamps_quantizes_and_accumulates() {
        assert!((step_zoom(1.0, 0.10, 0.10) - 1.10).abs() < 1e-4);
        assert!((step_zoom(1.0, -0.10, 0.10) - 0.90).abs() < 1e-4);
        assert!((clamp_zoom(0.20) - 0.50).abs() < 1e-4);
        assert!((clamp_zoom(3.00) - 2.00).abs() < 1e-4);
        assert_eq!(zoom_percent(1.0), 100);
        assert_eq!(zoom_percent(1.45), 145);

        // 正文纯文本宽度严格按 zoom 等比缩放，保持每行字数一致不乱折行
        assert_eq!(proportional_col_max_width(PageWidth::Standard, 1.0), 820.0);
        assert_eq!(
            proportional_col_max_width(PageWidth::Standard, 1.5),
            (704.0f32 * 1.5 + 116.0).round()
        );
        assert_eq!(proportional_col_max_width(PageWidth::Wide, 1.0), 1100.0);
        assert!(proportional_col_max_width(PageWidth::Full, 1.0) > 10_000.0);

        // 绕视口 35% 锚点等比缩放滚动位置
        assert_eq!(proportional_scroll_top(0.0, 800.0, 1.2), 0.0);
        assert!((proportional_scroll_top(1000.0, 800.0, 1.2) - 1256.0).abs() < 0.5);

        let (s1, r1) = extract_zoom_steps(0.0, 0.03, 0.05);
        assert_eq!(s1, 0.0);
        let (s2, r2) = extract_zoom_steps(r1, 0.035, 0.05);
        assert!((s2 - 0.05).abs() < 1e-4);
        assert!((r2 - 0.015).abs() < 1e-4);

        let (sn, rn) = extract_zoom_steps(0.0, -0.12, 0.05);
        assert!((sn + 0.10).abs() < 1e-4);
        assert!((rn + 0.02).abs() < 1e-4);
    }
}
