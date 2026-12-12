//! 轻量动效工具，全部基于阻尼弹簧（Apple 式 response + 阻尼比）：
//! - `Spring`：有状态的弹簧数值（侧栏宽度、格式栏高度、平滑滚动、白板与看图层的进出场），
//!   可中途改目标并带着当前速度继续，绝不回跳
//! - `spring_animation`：把弹簧从 0 弹到 1 的曲线做成一段 gpui 动画，给无状态的进场效果用
//! - `animate_popover` / `animate_view_enter`：浮层菜单、查找卡片与页面切换的统一进场

use std::time::{Duration, Instant};

use gpui_kit::{Animation, AnimationExt, ElementId, IntoElement, Styled, px};

/// 弹簧手感：`response` 为无阻尼时走一个来回的时长（秒，越小越快），
/// `damping` 为阻尼比（1 = 不回弹，越小回弹越明显；Apple 默认约 0.8）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringParams {
    pub response: f32,
    pub damping: f32,
}

impl SpringParams {
    pub const fn new(response: f32, damping: f32) -> Self {
        Self { response, damping }
    }

    fn omega(self) -> f32 {
        std::f32::consts::TAU / self.response.max(0.01)
    }

    fn zeta(self) -> f32 {
        self.damping.clamp(0.05, 1.0)
    }
}

/// 进场：和块拖动落位同一种手感（略欠阻尼，到位前轻轻冲过头再回来）
pub const SPRING_ENTER: SpringParams = SpringParams::new(0.36, 0.78);
/// 退场：快、不回弹，干脆让开
pub const SPRING_LEAVE: SpringParams = SpringParams::new(0.28, 1.0);
/// 大幅变形（编辑区 ↔ 全屏）：慢一点、回弹更轻
pub const SPRING_MORPH: SpringParams = SpringParams::new(0.42, 0.86);

/// 浮层、菜单、卡片：快、带一点点弹
pub const SPRING_POPOVER: SpringParams = SpringParams::new(0.30, 0.82);
/// 侧栏、抽屉、格式栏这类会挤动正文的面板：几乎不回弹，免得正文跟着晃
pub const SPRING_PANEL: SpringParams = SpringParams::new(0.34, 0.86);
/// 平滑滚动：不冲过头，正文不来回晃
pub const SPRING_SCROLL: SpringParams = SpringParams::new(0.40, 1.0);
/// 像素单位的弹簧差不到这么多就算停稳
pub const PIXEL_REST: f32 = 0.3;

/// 位置与速度都在这么小以内就算停稳（单位跟着数值走：进度 0..1 时约等于千分之一）
const SPRING_REST: f32 = 0.0015;

/// 阻尼弹簧数值：按解析解随时间求值，不需要每帧步进；改目标时从当前位置和速度接着走，绝不回跳。
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    target: f32,
    /// 起点时刻相对目标的偏移与速度
    x0: f32,
    v0: f32,
    since: Option<Instant>,
    params: SpringParams,
    /// 差这么多以内就算停稳（默认按 0..1 的进度算；像素单位用 `with_rest(PIXEL_REST)`）
    rest: f32,
}

impl Spring {
    pub fn new(initial: f32, params: SpringParams) -> Self {
        Self {
            target: initial,
            x0: 0.0,
            v0: 0.0,
            since: None,
            params,
            rest: SPRING_REST,
        }
    }

    /// 换一个停稳阈值（数值是像素时用，不然要多跑一大截肉眼看不出的尾巴）
    pub fn with_rest(mut self, rest: f32) -> Self {
        self.rest = rest.max(f32::EPSILON);
        self
    }

    /// `t` 秒后相对目标的 (偏移, 速度)
    fn state_at(&self, t: f32) -> (f32, f32) {
        let (x0, v0) = (self.x0, self.v0);
        let w = self.params.omega();
        let z = self.params.zeta();
        if z >= 0.999 {
            let b = v0 + w * x0;
            let e = (-w * t).exp();
            ((x0 + b * t) * e, (v0 - w * t * b) * e)
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * t).exp();
            let (sin, cos) = (wd * t).sin_cos();
            let x = e * (x0 * cos + (v0 + z * w * x0) / wd * sin);
            let v = e * (v0 * cos - (z * w * v0 + w * w * x0) / wd * sin);
            (x, v)
        }
    }

    fn current(&self) -> Option<(f32, f32)> {
        let since = self.since?;
        let (x, v) = self.state_at(since.elapsed().as_secs_f32());
        (x.abs() > self.rest || v.abs() > self.rest * 10.0).then_some((x, v))
    }

    pub fn value(&self) -> f32 {
        self.target + self.current().map_or(0.0, |(x, _)| x)
    }

    pub fn is_moving(&self) -> bool {
        self.current().is_some()
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// 弹向新目标（沿用当前手感）
    pub fn animate_to(&mut self, target: f32) {
        self.animate_to_with(target, self.params);
    }

    /// 换一种手感弹向新目标：从当前实时位置、带着当前速度出发
    pub fn animate_to_with(&mut self, target: f32, params: SpringParams) {
        let (x, v) = self.current().unwrap_or((0.0, 0.0));
        let pos = self.target + x;
        self.params = params;
        self.target = target;
        self.x0 = pos - target;
        self.v0 = v;
        self.since = (self.x0.abs() > self.rest || v.abs() > self.rest * 10.0).then(Instant::now);
    }

    /// 立即停在某个值（手动拖拽调宽时保证 1:1 跟手）
    pub fn jump(&mut self, value: f32) {
        self.target = value;
        self.x0 = 0.0;
        self.v0 = 0.0;
        self.since = None;
    }

    /// 停在当前实时位置（用户手动滚动时立即让出控制权）
    pub fn stop(&mut self) {
        let here = self.value();
        self.jump(here);
    }
}

/// 弹簧从 0 弹到 1 的曲线：返回停稳要多久，以及按 0..1 的时间进度取值的函数（中途可以略超过 1）。
pub fn spring_curve(params: SpringParams) -> (Duration, impl Fn(f32) -> f32 + Clone + 'static) {
    // 归一化的 0→1，差千分之四就算到位：浮层只挪几像素，再往后是看不出的尾巴
    const STEP_REST: f32 = 0.004;
    let mut step = Spring::new(0.0, params);
    step.target = 1.0;
    step.x0 = -1.0;
    let mut settle = 0.0f32;
    while settle < 1.5 {
        let (x, v) = step.state_at(settle);
        if settle > 0.02 && x.abs() <= STEP_REST && v.abs() <= STEP_REST * 10.0 {
            break;
        }
        settle += 0.002;
    }
    let curve = move |t: f32| {
        if t >= 1.0 {
            1.0
        } else {
            1.0 + step.state_at(t.max(0.0) * settle).0
        }
    };
    (Duration::from_secs_f32(settle), curve)
}

/// 一段沿弹簧曲线走的 gpui 动画（给 `with_animation` 用）
pub fn spring_animation(params: SpringParams) -> Animation {
    let (settle, curve) = spring_curve(params);
    Animation::new(settle).with_easing(curve)
}

/// 为任意浮层面板添加轻量淡入 + 上移进入动效。
pub fn animate_popover<E>(el: E, id: impl Into<ElementId>, slide_px: f32) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(
        id,
        spring_animation(SPRING_POPOVER),
        move |el, delta| {
            let offset = (1.0 - delta) * slide_px;
            el.opacity(delta.clamp(0.0, 1.0)).mt(px(offset))
        },
    )
}

/// 为页面或页签内容切换添加淡入 + 8px 上移动效。
pub fn animate_view_enter<E>(el: E, id: impl Into<ElementId>) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(
        id,
        spring_animation(SPRING_ENTER),
        |el, delta| {
            let offset = (1.0 - delta) * 8.0;
            el.opacity(delta.clamp(0.0, 1.0)).mt(px(offset))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(params: SpringParams, from: f32, to: f32) -> (f32, f32) {
        let mut s = Spring::new(from, params);
        s.animate_to(to);
        let (mut peak, mut t) = (from, 0.0f32);
        while t < 3.0 {
            let (x, _) = s.state_at(t);
            peak = peak.max(to + x);
            if x.abs() <= SPRING_REST && t > 0.05 && s.state_at(t).1.abs() <= SPRING_REST * 10.0 {
                break;
            }
            t += 0.001;
        }
        (peak, t)
    }

    #[test]
    fn enter_spring_overshoots_slightly_and_settles_fast() {
        let (peak, t) = settle(SPRING_ENTER, 0.0, 1.0);
        assert!(peak > 1.005 && peak < 1.06, "peak {peak}");
        assert!(t < 0.6, "settle {t}");
    }

    #[test]
    fn leave_spring_never_overshoots() {
        let mut s = Spring::new(1.0, SPRING_LEAVE);
        s.animate_to(0.0);
        for i in 0..2000 {
            assert!(s.state_at(i as f32 * 0.001).0 >= -1e-4);
        }
        assert!(settle(SPRING_LEAVE, 1.0, 0.0).1 < 0.5);
    }

    #[test]
    fn retarget_keeps_position_and_velocity() {
        let mut s = Spring::new(0.0, SPRING_ENTER);
        s.animate_to(1.0);
        s.since = Some(Instant::now() - Duration::from_millis(80));
        let (x, v) = s.current().unwrap();
        let before = 1.0 + x;
        s.animate_to(0.0);
        // 新起点就是刚才的位置，速度原样带过来
        assert!((s.target + s.x0 - before).abs() < 0.02);
        assert!((s.v0 - v).abs() / v.abs().max(1.0) < 0.2);
        // 停住后跳到目标，不再报告运动
        s.jump(0.0);
        assert!(!s.is_moving());
        assert_eq!(s.value(), 0.0);
    }

    #[test]
    fn step_curve_starts_at_zero_ends_exactly_at_one() {
        let (settle, curve) = spring_curve(SPRING_POPOVER);
        assert!(curve(0.0).abs() < 1e-4);
        assert_eq!(curve(1.0), 1.0);
        assert!(settle > Duration::from_millis(150) && settle < Duration::from_millis(600), "{settle:?}");
        // 一路往上走，最多轻轻冲过头一点
        let peak = (0..=100).map(|i| curve(i as f32 / 100.0)).fold(0.0f32, f32::max);
        assert!(peak < 1.03, "peak {peak}");
        assert!(curve(0.25) > 0.5, "起步要跟手");
    }

    #[test]
    fn pixel_spring_rests_quickly_and_stop_holds_position() {
        let mut s = Spring::new(0.0, SPRING_PANEL).with_rest(PIXEL_REST);
        s.animate_to(280.0);
        s.since = Some(Instant::now() - Duration::from_millis(700));
        assert!(!s.is_moving(), "像素弹簧 0.7s 内必须停稳");
        assert_eq!(s.value(), 280.0);
        let mut s = Spring::new(0.0, SPRING_SCROLL).with_rest(PIXEL_REST);
        s.animate_to(-900.0);
        s.since = Some(Instant::now() - Duration::from_millis(60));
        let here = s.value();
        s.stop();
        assert!(!s.is_moving());
        assert!((s.value() - here).abs() < 30.0);
        // 平滑滚动不许冲过头
        let mut s = Spring::new(0.0, SPRING_SCROLL).with_rest(PIXEL_REST);
        s.animate_to(-900.0);
        for i in 0..1500 {
            assert!(s.state_at(i as f32 * 0.001).0 >= -1e-3);
        }
    }
}
