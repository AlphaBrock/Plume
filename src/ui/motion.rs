//! 轻量动效工具：
//! - 缓动曲线 `ease_out`（cubic-bezier(0.2, 0.8, 0.2, 1.0)）：起步干脆、收尾顺滑
//! - `Tween`：连续值插值（用于侧栏开合宽度、格式栏展开高度等，支持中途打断无缝反向）
//! - `popover_enter` / `page_enter`：为浮层菜单、查找卡片与页面切换提供统一进入动画

use std::time::{Duration, Instant};

use gpui_kit::component::animation::cubic_bezier;
use gpui_kit::{Animation, AnimationExt, ElementId, IntoElement, Styled, px};

/// 侧栏开合动效时长（220ms，兼顾顺滑与干脆）
pub const SIDEBAR_DURATION: Duration = Duration::from_millis(220);
/// 浮层与弹出卡片进入时长（140ms）
pub const POPOVER_DURATION: Duration = Duration::from_millis(140);
/// 页面切换与抽屉展开时长（180ms）
pub const VIEW_DURATION: Duration = Duration::from_millis(180);
/// 大纲标题点击平滑滚动时长（340ms，先快后慢缓停）
pub const SCROLL_DURATION: Duration = Duration::from_millis(340);

/// cubic-bezier(0.2, 0.8, 0.2, 1.0)：复用 `gpui-kit` 内置 `cubic_bezier`，起步快、收尾柔和
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.2, 0.8, 0.2, 1.0)(t)
}

/// 连续数值缓动器（支持目标随时变化，中途打断从当前视觉值平滑接续，绝不回跳）。
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    since: Option<Instant>,
    duration: Duration,
}

impl Tween {
    pub fn new(initial: f32, duration: Duration) -> Self {
        Self {
            from: initial,
            to: initial,
            since: None,
            duration,
        }
    }

    pub fn value(&self) -> f32 {
        match self.since {
            Some(since) => {
                let raw = since.elapsed().as_secs_f32() / self.duration.as_secs_f32().max(0.001);
                if raw >= 1.0 {
                    self.to
                } else {
                    let t = ease_out(raw);
                    self.from + (self.to - self.from) * t
                }
            }
            None => self.to,
        }
    }

    pub fn is_moving(&self) -> bool {
        self.since
            .is_some_and(|since| since.elapsed() < self.duration)
    }

    /// 动画过渡到新目标值；若当前正在运动，则以当前实时插值位置作为新起点。
    pub fn animate_to(&mut self, target: f32) {
        if (target - self.to).abs() < 0.05 {
            return;
        }
        self.from = self.value();
        self.to = target;
        self.since = Some(Instant::now());
    }

    /// 立即跳到指定值（用于手动拖拽调宽时保证 1:1 跟手零延迟）。
    pub fn jump(&mut self, value: f32) {
        self.from = value;
        self.to = value;
        self.since = None;
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// 动画进行中微调目标值而不重置缓动进度（用于虚拟化列表排版后修正精确目标位置）。
    pub fn retarget_keep_progress(&mut self, new_target: f32) {
        self.to = new_target;
    }

    /// 立即停在当前实时值（用于用户手动滚动时立即让出控制权）。
    pub fn stop(&mut self) {
        let cur = self.value();
        self.jump(cur);
    }
}

/// 为任意浮层面板添加轻量淡入 + 上移进入动效。
pub fn animate_popover<E>(el: E, id: impl Into<ElementId>, slide_px: f32) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(
        id,
        Animation::new(POPOVER_DURATION).with_easing(ease_out),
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
        Animation::new(VIEW_DURATION).with_easing(ease_out),
        |el, delta| {
            let offset = (1.0 - delta) * 8.0;
            el.opacity(delta.clamp(0.0, 1.0)).mt(px(offset))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_is_fast_start_slow_finish() {
        assert!((ease_out(0.0) - 0.0).abs() < 1e-4);
        assert!((ease_out(1.0) - 1.0).abs() < 1e-4);
        // 先快后慢：前一半时间应完成超过 70% 的位移
        assert!(ease_out(0.5) > 0.7);
        assert!(ease_out(0.25) < ease_out(0.5));
        assert!(ease_out(0.5) < ease_out(0.75));
    }

    #[test]
    fn tween_retarget_and_stop_are_consistent() {
        let mut tw = Tween::new(0.0, Duration::from_millis(200));
        tw.jump(-100.0);
        tw.animate_to(-500.0);
        assert!(tw.is_moving());
        assert_eq!(tw.target(), -500.0);
        tw.retarget_keep_progress(-620.0);
        assert_eq!(tw.target(), -620.0);
        assert!(tw.is_moving());
        tw.stop();
        assert!(!tw.is_moving());
        let stopped = tw.value();
        assert!(stopped.is_finite());
        assert!(stopped <= -100.0 && stopped >= -620.0);
    }
}
