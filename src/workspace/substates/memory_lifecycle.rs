//! 动画安全（120fps+）的静默窗口内存生命周期状态机。
//!
//! 所有较重的内存/显存回收动作（`mi_collect(true)`、全堆压缩、`IDXGIDevice3::Trim`、
//! 字形图集回收、工作集裁剪、最小化交换链挂起）均不在动画、滚动或输入帧上同步执行，
//! 而是按三个互不干扰的代数通道（滚动静默 / 文档切关 / 主页失焦最小化）推迟到静默窗口，
//! 且在唤醒瞬间再次核验 `has_active_animations`，确保全局高刷动画零掉帧。

use std::time::{Duration, Instant};

/// 视图切换类 GPUI 动画（`animate_view_dir` / `animate_tab` 等）的保护宽限窗口。
pub(in crate::workspace) const TRANSITION_GRACE: Duration = Duration::from_millis(450);

/// 各类静默回收梯度的默认延迟。
pub(in crate::workspace) const POST_SCROLL_DELAY: Duration = Duration::from_millis(600);
pub(in crate::workspace) const POST_TAB_CLOSE_DELAY: Duration = Duration::from_millis(550);
pub(in crate::workspace) const POST_TAB_SWITCH_DELAY: Duration = Duration::from_millis(1500);
pub(in crate::workspace) const HOME_IDLE_DELAY: Duration = Duration::from_secs(2);
pub(in crate::workspace) const WINDOW_BLUR_DELAY: Duration = Duration::from_secs(12);
pub(in crate::workspace) const WINDOW_MINIMIZE_DELAY: Duration = Duration::from_millis(500);
pub(in crate::workspace) const ANIMATION_DEFER_RETRY: Duration = Duration::from_millis(350);
pub(in crate::workspace) const MAX_ANIMATION_RETRIES: u8 = 6;

/// 当字形/单色图集超过 1 页 Subpixel (4MB) + 1 页 Monochrome (1MB) + 余量时，
/// 认为因阅读过大量中文字体/多字号代码文档而膨胀，可在静默窗口回收。
pub(in crate::workspace) const OVERGROWN_GLYPH_ATLAS_BYTES: usize = 6 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ReclaimLane {
    Scroll,
    Document,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ReclaimTier {
    /// 滚动停稳 600ms：释放尾部离屏 GPU 纹理 + 轻量 DXGI Trim + 非强制 mimalloc 回收（不碰字形图集与工作集）。
    PostScroll,
    /// 关闭标签 550ms：清残留 GPU 纹理、压缩堆、`IDXGIDevice3::Trim`、膨胀字形图集与缓冲收缩。
    PostTabClose,
    /// 切换标签 1.5s：裁剪已切走后台标签的媒体缓存、清未用源码编辑器、压缩堆与 DXGI Trim。
    PostTabSwitch,
    /// 停留主页 3s：释放全部可重建媒体缓存、休眠全部干净后台标签、收缩 GPU，若无真实打开文档则裁剪工作集。
    HomeIdle,
    /// 窗口失焦 12s：释放 GPU 纹理、休眠全部干净后台标签、释放高亮引擎、收缩 GPU 与裁剪工作集。
    WindowBlur,
    /// 窗口最小化 500ms：释放全部可重建媒体、休眠干净后台标签、挂起 1×1 交换链与字形图集、压缩堆并裁剪工作集。
    WindowMinimize,
}

impl ReclaimTier {
    pub(in crate::workspace) fn lane(self) -> ReclaimLane {
        match self {
            Self::PostScroll => ReclaimLane::Scroll,
            Self::PostTabClose | Self::PostTabSwitch => ReclaimLane::Document,
            Self::HomeIdle | Self::WindowBlur | Self::WindowMinimize => ReclaimLane::Idle,
        }
    }

    pub(in crate::workspace) fn default_delay(self) -> Duration {
        match self {
            Self::PostScroll => POST_SCROLL_DELAY,
            Self::PostTabClose => POST_TAB_CLOSE_DELAY,
            Self::PostTabSwitch => POST_TAB_SWITCH_DELAY,
            Self::HomeIdle => HOME_IDLE_DELAY,
            Self::WindowBlur => WINDOW_BLUR_DELAY,
            Self::WindowMinimize => WINDOW_MINIMIZE_DELAY,
        }
    }
}

/// 工作区各过渡动画版本签名，用于 O(1) 感知 GPUI `with_animation` 过渡触发。
pub(in crate::workspace) type AnimEpochSig = (u64, u64, u64, u64, u64);

pub(in crate::workspace) struct MemoryLifecycleState {
    scroll_gen: u64,
    doc_gen: u64,
    idle_gen: u64,
    last_scroll_y: Option<f32>,
    pub(in crate::workspace) scroll_timer_running: bool,
    pub(in crate::workspace) last_scroll_at: Option<Instant>,
    last_epoch_sig: AnimEpochSig,
    last_transition_at: Option<Instant>,
    pub(in crate::workspace) window_visible: bool,
    pub(in crate::workspace) window_active: bool,
    pub(in crate::workspace) home_idle_trimmed: bool,
    pub(in crate::workspace) blur_trimmed: bool,
    pub(in crate::workspace) minimize_suspended: bool,
}

impl MemoryLifecycleState {
    pub(in crate::workspace) fn new(initial_sig: AnimEpochSig) -> Self {
        Self {
            scroll_gen: 0,
            doc_gen: 0,
            idle_gen: 0,
            last_scroll_y: None,
            scroll_timer_running: false,
            last_scroll_at: None,
            last_epoch_sig: initial_sig,
            last_transition_at: None,
            window_visible: true,
            window_active: true,
            home_idle_trimmed: false,
            blur_trimmed: false,
            minimize_suspended: false,
        }
    }

    /// 登记某条通道的新任务代数（自动作废该通道上所有尚未触发的旧计时器）。
    pub(in crate::workspace) fn arm(&mut self, tier: ReclaimTier) -> u64 {
        match tier.lane() {
            ReclaimLane::Scroll => {
                self.scroll_gen = self.scroll_gen.wrapping_add(1);
                self.scroll_gen
            }
            ReclaimLane::Document => {
                self.doc_gen = self.doc_gen.wrapping_add(1);
                self.doc_gen
            }
            ReclaimLane::Idle => {
                self.idle_gen = self.idle_gen.wrapping_add(1);
                self.idle_gen
            }
        }
    }

    /// 校验定时器唤醒时是否仍是该通道的最新代数。
    pub(in crate::workspace) fn is_current(&self, tier: ReclaimTier, epoch: u64) -> bool {
        match tier.lane() {
            ReclaimLane::Scroll => self.scroll_gen == epoch,
            ReclaimLane::Document => self.doc_gen == epoch,
            ReclaimLane::Idle => self.idle_gen == epoch,
        }
    }

    /// 取消空闲通道上的挂起回收任务（如回到编辑态、窗口重新激活/恢复可见）。
    pub(in crate::workspace) fn cancel_idle(&mut self) {
        self.idle_gen = self.idle_gen.wrapping_add(1);
    }

    /// 取消滚动通道上的挂起回收任务（如离开编辑画布或切换文档）。
    pub(in crate::workspace) fn cancel_scroll(&mut self) {
        self.scroll_gen = self.scroll_gen.wrapping_add(1);
        self.scroll_timer_running = false;
        self.last_scroll_y = None;
        self.last_scroll_at = None;
    }

    /// 渲染帧 O(1) 采样视图过渡版本号：有变化即刷新 450ms 过渡宽限期。
    pub(in crate::workspace) fn observe_anim_epochs(&mut self, sig: AnimEpochSig, now: Instant) {
        if sig != self.last_epoch_sig {
            self.last_epoch_sig = sig;
            self.last_transition_at = Some(now);
        }
    }

    /// 渲染帧 O(1) 采样滚动偏移：发生变化时刷新最近滚动时间戳；仅当尚未启动合并计时器时返回 `Some(gen)`，
    /// 保证连续 120fps 滚动期间零重复派生 async 任务。
    pub(in crate::workspace) fn observe_scroll_y(&mut self, scroll_y: f32, now: Instant) -> Option<u64> {
        let changed = self
            .last_scroll_y
            .is_some_and(|prev| (prev - scroll_y).abs() > 0.5);
        self.last_scroll_y = Some(scroll_y);
        if !changed {
            return None;
        }
        self.last_scroll_at = Some(now);
        if self.scroll_timer_running {
            return None;
        }
        self.scroll_timer_running = true;
        Some(self.arm(ReclaimTier::PostScroll))
    }

    /// 当前是否处于视图切换动画保护宽限期内。
    pub(in crate::workspace) fn in_transition_grace(&self, now: Instant) -> bool {
        self.last_transition_at
            .is_some_and(|t| now.saturating_duration_since(t) < TRANSITION_GRACE)
    }

    /// 是否刚在 200ms 内发生过用户滚动（用于压低大文档首测批量，保障高刷滚轮零掉帧）。
    pub(in crate::workspace) fn is_scrolling_recently(&self, now: Instant) -> bool {
        self.last_scroll_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(200))
    }

    /// 进入主页或关闭最后文档回主页：允许后续主页静默回收重新生效。
    pub(in crate::workspace) fn note_entered_home(&mut self) {
        self.home_idle_trimmed = false;
        self.cancel_scroll();
    }

    /// 离开主页回到文档编辑态：取消未触发的主页静默回收。
    pub(in crate::workspace) fn note_left_home(&mut self) {
        self.home_idle_trimmed = false;
        self.cancel_idle();
    }

    /// 窗口激活状态变化：激活时取消失焦计时器并重置标记；失焦时重置 `blur_trimmed` 以便武装 12s 计时器。
    pub(in crate::workspace) fn note_window_active(&mut self, active: bool) {
        self.window_active = active;
        if active {
            self.blur_trimmed = false;
            self.minimize_suspended = false;
            self.cancel_idle();
        } else {
            self.blur_trimmed = false;
        }
    }

    /// 窗口可见性变化：恢复可见时取消最小化挂起；隐藏时重置标记以便武装 500ms 最小化挂起。
    pub(in crate::workspace) fn note_window_visible(&mut self, visible: bool) {
        self.window_visible = visible;
        if visible {
            self.minimize_suspended = false;
            self.cancel_idle();
        } else {
            self.minimize_suspended = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_are_isolated_and_cancel_stale_generations() {
        let mut st = MemoryLifecycleState::new((1, 0, 1, 1, 1));
        let close_gen = st.arm(ReclaimTier::PostTabClose);
        let idle_gen = st.arm(ReclaimTier::HomeIdle);
        let scroll_gen = st.arm(ReclaimTier::PostScroll);

        // 三条通道互不覆盖
        assert!(st.is_current(ReclaimTier::PostTabClose, close_gen));
        assert!(st.is_current(ReclaimTier::HomeIdle, idle_gen));
        assert!(st.is_current(ReclaimTier::PostScroll, scroll_gen));

        // 同一通道重排会立即作废旧代数，不影响其它通道
        let switch_gen = st.arm(ReclaimTier::PostTabSwitch);
        assert!(!st.is_current(ReclaimTier::PostTabClose, close_gen));
        assert!(st.is_current(ReclaimTier::PostTabSwitch, switch_gen));
        assert!(st.is_current(ReclaimTier::HomeIdle, idle_gen));

        // 回到编辑态仅取消空闲通道
        st.note_left_home();
        assert!(!st.is_current(ReclaimTier::HomeIdle, idle_gen));
        assert!(st.is_current(ReclaimTier::PostTabSwitch, switch_gen));
    }

    #[test]
    fn transition_grace_tracks_epoch_changes_and_expires() {
        let t0 = Instant::now();
        let mut st = MemoryLifecycleState::new((1, 0, 1, 1, 1));
        assert!(!st.in_transition_grace(t0));

        st.observe_anim_epochs((1, 0, 1, 1, 1), t0);
        assert!(!st.in_transition_grace(t0));

        st.observe_anim_epochs((2, 0, 1, 1, 1), t0);
        assert!(st.in_transition_grace(t0 + Duration::from_millis(200)));
        assert!(!st.in_transition_grace(t0 + TRANSITION_GRACE + Duration::from_millis(1)));
    }

    #[test]
    fn scroll_observer_ignores_first_sample_and_coalesces_active_scroll() {
        let t0 = Instant::now();
        let mut st = MemoryLifecycleState::new((1, 0, 1, 1, 1));
        assert!(st.observe_scroll_y(0.0, t0).is_none());
        assert!(st.observe_scroll_y(0.2, t0).is_none());
        let first_gen = st.observe_scroll_y(-120.0, t0);
        assert!(first_gen.is_some(), "first real scroll starts a single coalesced timer");
        assert!(
            st.observe_scroll_y(-240.0, t0 + Duration::from_millis(8)).is_none(),
            "subsequent 120fps scroll frames must not spawn extra tasks"
        );
        assert_eq!(st.last_scroll_at, Some(t0 + Duration::from_millis(8)));
    }
}
