//! 实时语音电平可视化与录音呼吸灯（行内听写胶囊与会议模式双轨控制条共用）：
//! - 对数 dBFS 感知映射（-52 dBFS..=-16 dBFS），让正常口语电平清晰跳动而非贴底静止；
//! - 快起缓落包络 + 5 格滚动频谱历史；
//! - 监听态使用原生 GPUI `with_animation(...).repeat()` 交错周期波形，零主线程重排开销，
//!   静音时保持克制活体呼吸基线、人声到达时自然跃升，暂停/空闲自动静止，并完整遵守 `reduce_motion`。

use std::time::Duration;

use gpui_kit::component::h_flex;
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, IntoElement, ParentElement, Styled, div,
    pulsating_between, px,
};

use crate::ui::theme::Palette;

/// 5 格波形的中心加权频谱轮廓（中间略高、两侧渐收，呈现自然声波形态）。
const BAR_SHAPE: [f32; 5] = [0.58, 0.88, 1.0, 0.86, 0.62];
/// 互质近似周期（ms），避免 5 条柱子同步机械往复，呈现有机声纹律动。
const BAR_PERIODS_MS: [u64; 5] = [740, 580, 500, 640, 820];
/// 各条初始相位偏移（弧度）。
const BAR_PHASES: [f32; 5] = [0.2, 1.45, 2.75, 3.95, 5.15];

/// 将原始 PCM RMS（0.0..=1.0）按对数 dBFS 曲线映射到人眼感知友好的 0.0..=1.0 电平。
pub(in crate::workspace) fn rms_to_visual_level(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0012 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 52.0) / 36.0).clamp(0.0, 1.0).powf(0.85)
}

/// 单通道音频电平包络与 5 格滚动历史（纯数据结构，不依赖 GPUI）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::workspace) struct AudioLevelMeter {
    pub envelope: f32,
    pub history: [f32; 5],
}

impl AudioLevelMeter {
    /// 推入一帧新 RMS 电平（约 22 Hz），返回 UI 是否有必要重绘。
    pub fn push_rms(&mut self, rms: f32) -> bool {
        let target = rms_to_visual_level(rms);
        let prev = self.envelope;
        let next = if target > self.envelope {
            // 快起：开口首帧立刻响应
            self.envelope + (target - self.envelope) * 0.68
        } else {
            // 缓落：停顿后顺滑回落不生硬断崖
            let decayed = self.envelope * 0.78;
            if decayed < 0.01 { 0.0 } else { decayed }
        };
        self.envelope = next;
        self.history.rotate_left(1);
        self.history[4] = next;
        (next - prev).abs() > 0.012 || (next == 0.0 && prev != 0.0) || next > 0.02
    }

    pub fn reset(&mut self) {
        self.envelope = 0.0;
        self.history = [0.0; 5];
    }

    /// 当前通道是否检测到活跃人声（用于点亮对应麦克风/扬声器图标）。
    pub fn is_speaking(&self) -> bool {
        self.envelope > 0.14
    }

    /// 返回 5 格中心对称的实时能量分布（0.0..=1.0）。
    pub fn bar_energies(&self) -> [f32; 5] {
        let h = self.history;
        let raw = [h[1], h[3], h[4], h[2], h[0]];
        std::array::from_fn(|i| (raw[i] * BAR_SHAPE[i]).clamp(0.0, 1.0))
    }
}

/// 渲染 5 格动态实时音频均衡器。
/// - `active && !reduce_motion`：原生 GPUI 交错周期动画 + 实时语音能量叠加，活体灵动；
/// - `active && reduce_motion`：无空闲波动，仅展示干净的电平柱高；
/// - `!active`（暂停/未录音）：零动画开销，静置微灰圆点。
pub(in crate::workspace) fn render_audio_meter(
    id: &'static str,
    meter: &AudioLevelMeter,
    active: bool,
    reduce_motion: bool,
    pal: Palette,
) -> AnyElement {
    let energies = meter.bar_energies();
    let accent = pal.accent;
    let idle_col = pal.text_dimmed.opacity(0.35);

    h_flex()
        .items_center()
        .gap(px(3.))
        .h(px(20.))
        .children((0..5usize).map(move |i| {
            let energy = energies[i];
            let shape = BAR_SHAPE[i];
            if !active {
                div()
                    .w(px(3.))
                    .h(px(4.))
                    .rounded_full()
                    .bg(idle_col)
                    .into_any_element()
            } else if reduce_motion {
                let h = (4.5 + energy * 15.0).clamp(4.5, 20.0);
                let alpha = (0.55 + energy * 0.45).clamp(0.55, 1.0);
                div()
                    .w(px(3.))
                    .h(px(h))
                    .rounded_full()
                    .bg(accent.opacity(alpha))
                    .into_any_element()
            } else {
                let phase = BAR_PHASES[i];
                let period = Duration::from_millis(BAR_PERIODS_MS[i]);
                div()
                    .w(px(3.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(accent.opacity(0.80))
                    .with_animation((id, i), Animation::new(period).repeat(), move |el, t| {
                        let tau = std::f32::consts::TAU;
                        let wave = (t * tau + phase).sin() * 0.5 + 0.5;
                        let harmonic = (t * tau * 2.0 - phase * 0.7).sin() * 0.5 + 0.5;
                        let organic = wave * 0.72 + harmonic * 0.28;
                        // 监听态清晰活体呼吸基线（4.5..11.5px）+ 实时人声跃升（最高 20px）
                        let base_h = 4.5 + (3.0 + 4.0 * shape) * organic;
                        let voice_boost = energy * (7.0 + 5.5 * organic);
                        let h = (base_h + voice_boost).clamp(4.5, 20.0);
                        let alpha = (0.58 + 0.22 * organic + energy * 0.35).clamp(0.58, 1.0);
                        el.h(px(h)).bg(accent.opacity(alpha))
                    })
                    .into_any_element()
            }
        }))
        .into_any_element()
}

/// 渲染超紧凑 3 格流式输入指示波（用于实时逐字稿卡片页头，无多余文字占位）。
pub(in crate::workspace) fn render_mini_stream_wave(
    id: &'static str,
    reduce_motion: bool,
    pal: Palette,
) -> AnyElement {
    const PERIODS: [u64; 3] = [620, 480, 700];
    const PHASES: [f32; 3] = [0.3, 2.1, 4.0];
    let accent = pal.accent;
    h_flex()
        .items_center()
        .gap(px(2.))
        .h(px(12.))
        .children((0..3usize).map(move |i| {
            if reduce_motion {
                div()
                    .w(px(2.))
                    .h(px(if i == 1 { 9. } else { 5. }))
                    .rounded_full()
                    .bg(accent.opacity(0.65))
                    .into_any_element()
            } else {
                let phase = PHASES[i];
                let period = Duration::from_millis(PERIODS[i]);
                div()
                    .w(px(2.))
                    .h(px(5.))
                    .rounded_full()
                    .bg(accent.opacity(0.75))
                    .with_animation((id, i), Animation::new(period).repeat(), move |el, t| {
                        let wave = (t * std::f32::consts::TAU + phase).sin() * 0.5 + 0.5;
                        let h = 3.5 + 7.5 * wave;
                        el.h(px(h)).bg(accent.opacity(0.45 + 0.45 * wave))
                    })
                    .into_any_element()
            }
        }))
        .into_any_element()
}

/// 渲染克制的录音呼吸指示点（活跃录音时外圈柔和呼吸脉冲，遵循 `reduce_motion`）。
pub(in crate::workspace) fn render_live_dot(
    id: &'static str,
    active: bool,
    paused: bool,
    reduce_motion: bool,
    pal: Palette,
) -> AnyElement {
    let core_col = if active {
        pal.accent
    } else if paused {
        pal.text_dimmed
    } else {
        pal.border
    };
    let mut wrap = div()
        .relative()
        .flex_none()
        .size(px(14.))
        .flex()
        .items_center()
        .justify_center();

    if active {
        let halo: AnyElement = if reduce_motion {
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .bg(pal.accent.opacity(0.18))
                .into_any_element()
        } else {
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .bg(pal.accent.opacity(0.28))
                .with_animation(
                    (id, 0usize),
                    Animation::new(Duration::from_millis(1450))
                        .repeat()
                        .with_easing(pulsating_between(0.10, 0.36)),
                    move |el, alpha| el.bg(pal.accent.opacity(alpha)),
                )
                .into_any_element()
        };
        wrap = wrap.child(halo);
    }

    wrap.child(div().size(px(7.)).rounded_full().bg(core_col))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perceptual_rms_curve_makes_normal_speech_vivid() {
        assert_eq!(rms_to_visual_level(0.0), 0.0);
        assert_eq!(rms_to_visual_level(0.001), 0.0);
        // 轻声（~0.006）已有可见跳动，正常口语（~0.025）过半，响亮人声趋近 1.0
        assert!(rms_to_visual_level(0.006) > 0.20);
        assert!(rms_to_visual_level(0.025) > 0.50);
        assert!(rms_to_visual_level(0.16) >= 0.99);
    }

    #[test]
    fn meter_attacks_fast_and_decays_smoothly() {
        let mut m = AudioLevelMeter::default();
        assert!(!m.is_speaking());
        assert!(m.push_rms(0.05));
        assert!(m.is_speaking());
        let peak = m.envelope;
        // 声音骤停后不会一帧归零，而是平滑衰减
        assert!(m.push_rms(0.0));
        assert!(m.envelope > 0.0 && m.envelope < peak);
        for _ in 0..30 {
            m.push_rms(0.0);
        }
        assert_eq!(m.envelope, 0.0);
        assert!(!m.is_speaking());
    }
}
