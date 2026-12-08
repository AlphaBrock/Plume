//! 编辑器等比缩放倍率、触控板捏合累积量与右上角缩放浮条状态。

use crate::workspace::ops::scroll::{
    EDITOR_ZOOM_DEFAULT, EDITOR_ZOOM_MAX, EDITOR_ZOOM_MIN, clamp_zoom, extract_zoom_steps,
};

pub(in crate::workspace) struct ZoomState {
    /// 编辑器实时等比缩放倍率（默认 `1.0` = 100%，范围 `0.50..=2.00`，独立于设置里的基准字号）
    pub(in crate::workspace) factor: f32,
    /// 触控板双指缩放累积增量（平滑步进缩放倍率）
    pub(in crate::workspace) pinch_accum: f32,
    /// 右上角编辑器缩放浮条（显示当前百分比与 − / + / Reset）
    pub(in crate::workspace) hud_visible: bool,
    pub(in crate::workspace) hud_hovered: bool,
    pub(in crate::workspace) hud_anim_epoch: u64,
    pub(in crate::workspace) hud_timer_epoch: u64,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self {
            factor: EDITOR_ZOOM_DEFAULT,
            pinch_accum: 0.0,
            hud_visible: false,
            hud_hovered: false,
            hud_anim_epoch: 1,
            hud_timer_epoch: 0,
        }
    }
}

impl ZoomState {
    /// 夹紧到合法范围后的当前倍率
    pub(in crate::workspace) fn factor(&self) -> f32 {
        self.factor.clamp(EDITOR_ZOOM_MIN, EDITOR_ZOOM_MAX)
    }

    /// 把一次原始增量累进捏合/细滚余量，返回凑满 `quantum` 的整步增量
    pub(in crate::workspace) fn accumulate(&mut self, raw_delta: f32, quantum: f32) -> f32 {
        let (step, rem) = extract_zoom_steps(self.pinch_accum, raw_delta, quantum);
        self.pinch_accum = rem;
        step
    }

    pub(in crate::workspace) fn reset_accum(&mut self) {
        self.pinch_accum = 0.0;
    }

    /// 设新倍率（先夹紧）。变化不到 0.5% 时不动并返回 `None`，否则返回 `新/旧` 比例
    pub(in crate::workspace) fn set_factor(&mut self, next_zoom: f32) -> Option<f32> {
        let old_z = self.factor();
        let new_z = clamp_zoom(next_zoom);
        if (new_z - old_z).abs() >= 0.005 {
            self.factor = new_z;
            Some(new_z / old_z)
        } else {
            None
        }
    }

    /// 显示浮条；从隐藏变为显示时换动画版本号重播入场动画
    pub(in crate::workspace) fn show_hud(&mut self) {
        if !self.hud_visible {
            self.hud_visible = true;
            self.hud_anim_epoch = self.hud_anim_epoch.wrapping_add(1);
        }
    }

    /// 开一轮新的自动隐藏计时，返回这一轮的版本号（之前排的计时随之作废）
    pub(in crate::workspace) fn next_hide_timer(&mut self) -> u64 {
        self.hud_timer_epoch = self.hud_timer_epoch.wrapping_add(1);
        self.hud_timer_epoch
    }

    /// 计时到点：仍是最新一轮且鼠标没停在浮条上才收起，返回是否收起了
    pub(in crate::workspace) fn hide_if_timer_current(&mut self, epoch: u64) -> bool {
        if self.hud_timer_epoch == epoch && !self.hud_hovered {
            self.hud_visible = false;
            true
        } else {
            false
        }
    }

    pub(in crate::workspace) fn hide_hud(&mut self) {
        self.hud_visible = false;
        self.hud_hovered = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_factor_clamps_and_reports_ratio() {
        let mut z = ZoomState::default();
        assert_eq!(z.factor(), 1.0);
        let ratio = z.set_factor(1.2).unwrap();
        assert!((ratio - 1.2).abs() < 1e-4);
        assert!(z.set_factor(1.202).is_none(), "不到 0.5% 的变化不算");
        assert!((z.factor - 1.2).abs() < 1e-4);
        z.set_factor(9.0);
        assert_eq!(z.factor(), EDITOR_ZOOM_MAX);
        z.set_factor(0.0);
        assert_eq!(z.factor(), EDITOR_ZOOM_MIN);
    }

    #[test]
    fn accumulate_carries_remainder_until_reset() {
        let mut z = ZoomState::default();
        assert_eq!(z.accumulate(0.03, 0.05), 0.0);
        assert!((z.accumulate(0.035, 0.05) - 0.05).abs() < 1e-4);
        assert!((z.pinch_accum - 0.015).abs() < 1e-4);
        z.reset_accum();
        assert_eq!(z.pinch_accum, 0.0);
    }

    #[test]
    fn hud_epochs_and_auto_hide() {
        let mut z = ZoomState::default();
        z.show_hud();
        assert!(z.hud_visible);
        assert_eq!(z.hud_anim_epoch, 2);
        z.show_hud();
        assert_eq!(z.hud_anim_epoch, 2, "已显示时不重播动画");

        let stale = z.next_hide_timer();
        let current = z.next_hide_timer();
        assert!(!z.hide_if_timer_current(stale), "旧计时作废");
        assert!(z.hud_visible);

        z.hud_hovered = true;
        assert!(!z.hide_if_timer_current(current), "悬停时不收起");
        z.hud_hovered = false;
        assert!(z.hide_if_timer_current(current));
        assert!(!z.hud_visible);

        z.show_hud();
        z.hud_hovered = true;
        z.hide_hud();
        assert!(!z.hud_visible && !z.hud_hovered);
    }
}
