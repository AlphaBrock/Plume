use std::{
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::FrameRequestSource;
use gpui_util::ResultExt;

use crate::frame_pacing::display_generation;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
    System::{
        Performance::QueryPerformanceFrequency,
        Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE,
            SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
        },
    },
};

static QPC_TICKS_PER_SECOND: LazyLock<u64> = LazyLock::new(|| {
    let mut frequency = 0;
    // On systems that run Windows XP or later, the function will always succeed and
    // will thus never return zero.
    unsafe { QueryPerformanceFrequency(&mut frequency).unwrap() };
    frequency as u64
});

/// Frame demand from every window, which parks the vsync thread while no window wants a frame.
///
/// The vsync thread used to invalidate every window on every vsync, so an idle window still took
/// one `WM_PAINT` per refresh (180 a second on a 180 Hz display) only for GPUI to find nothing to
/// draw. Windows now ask for a frame through [`request_vsync_frame`]: GPUI's core calls it through
/// `frame_waker` when the window becomes dirty or still has demand after a frame, and through
/// `schedule_frame` when it defers a throttled frame.
static FRAME_DEMAND: FrameDemand = FrameDemand {
    pending: Mutex::new(false),
    wake: Condvar::new(),
};

struct FrameDemand {
    pending: Mutex<bool>,
    wake: Condvar,
}

/// Asks for one `WM_PAINT` for the window that owns `requested`, at the next vsync.
pub(crate) fn request_vsync_frame(requested: &AtomicBool) {
    requested.store(true, Ordering::Release);
    let mut pending = FRAME_DEMAND
        .pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !*pending {
        *pending = true;
        FRAME_DEMAND.wake.notify_all();
    }
}

/// Builds the callback GPUI's core uses to ask for a frame for one window.
pub(crate) fn frame_waker(requested: &Arc<AtomicBool>) -> std::rc::Rc<dyn Fn()> {
    let requested = requested.clone();
    std::rc::Rc::new(move || request_vsync_frame(&requested))
}

/// Marks demand as pending again without waking anyone: the vsync thread held a requested frame
/// back and comes round for it at the next vsync.
pub(crate) fn rearm_frame_demand() {
    *FRAME_DEMAND
        .pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
}

/// Blocks until some window asks for a frame, or until `timeout` passes. Returns whether a frame
/// was asked for, and clears the request: the caller then takes each window's own flag.
pub(crate) fn wait_for_frame_demand(timeout: Duration) -> bool {
    let pending = FRAME_DEMAND
        .pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut pending, _) = FRAME_DEMAND
        .wake
        .wait_timeout_while(pending, timeout, |pending| !*pending)
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    std::mem::take(&mut *pending)
}

const VSYNC_INTERVAL_THRESHOLD: Duration = Duration::from_millis(1);
const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_micros(16_666); // ~60Hz

pub(crate) struct VSyncProvider {
    /// One refresh of the compositor clock.
    interval: Duration,
    /// The display configuration `interval` was read under.
    generation: u64,
    /// The last tick of [`Self::wait_for_interval`].
    last_tick: Option<Instant>,
    f: Box<dyn Fn() -> bool>,
    /// High-resolution timer for the fallback wait: `Sleep` rounds up to the 15.6 ms system
    /// tick unless someone raised the timer resolution, which turned a 5.5 ms wait into up to
    /// 15.6 ms of input latency.
    timer: Option<HANDLE>,
}

impl Drop for VSyncProvider {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            unsafe { CloseHandle(timer).log_err() };
        }
    }
}

impl VSyncProvider {
    pub(crate) fn new() -> Self {
        let generation = display_generation();
        let interval = read_dwm_interval();
        let f = Box::new(|| unsafe { DwmFlush().is_ok() });
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .context("Failed to create a high-resolution timer")
        .log_err();
        Self { interval, generation, last_tick: None, f, timer }
    }

    /// One refresh of the compositor clock. Read again after a display change: the refresh rate
    /// can change while the app runs.
    pub(crate) fn interval(&mut self) -> Duration {
        let generation = display_generation();
        if generation != self.generation {
            self.generation = generation;
            self.interval = read_dwm_interval();
        }
        self.interval
    }

    /// Waits for the next tick of a clock that ticks every `interval`, for a window on a display
    /// that does not refresh together with the compositor clock.
    pub(crate) fn wait_for_interval(&mut self, interval: Duration) -> FrameRequestSource {
        let now = Instant::now();
        let due = self.last_tick.map_or(now + interval, |tick| tick + interval);
        if due > now {
            self.sleep((due - now).min(interval));
        }
        self.last_tick = Some(due.max(now));
        FrameRequestSource::LocalSchedule
    }

    fn sleep(&self, duration: Duration) {
        if let Some(timer) = self.timer {
            // Relative due time, in 100 ns units.
            let due = -((duration.as_nanos() / 100) as i64);
            if unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }.is_ok() {
                unsafe { WaitForSingleObject(timer, INFINITE) };
                return;
            }
        }
        std::thread::sleep(duration);
    }

    pub(crate) fn wait_for_vsync(&self) -> FrameRequestSource {
        let vsync_start = Instant::now();
        let wait_succeeded = (self.f)();
        let elapsed = vsync_start.elapsed();
        // DwmFlush and DCompositionWaitForCompositorClock returns very early
        // instead of waiting until vblank when the monitor goes to sleep or is
        // unplugged (nothing to present due to desktop occlusion). We use 1ms as
        // a threshold for the duration of the wait functions and fallback to
        // Sleep() if it returns before that. This could happen during normal
        // operation for the first call after the vsync thread becomes non-idle,
        // but it shouldn't happen often.
        if !wait_succeeded || elapsed < VSYNC_INTERVAL_THRESHOLD {
            log::trace!("VSyncProvider::wait_for_vsync() took less time than expected");
            self.sleep(self.interval);
            FrameRequestSource::LocalSchedule
        } else {
            FrameRequestSource::NativeCallback
        }
    }
}

fn read_dwm_interval() -> Duration {
    get_dwm_interval()
        .context("Failed to get DWM interval")
        .log_err()
        .unwrap_or(DEFAULT_VSYNC_INTERVAL)
}

fn get_dwm_interval() -> Result<Duration> {
    let mut timing_info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing_info) }?;
    let interval = retrieve_duration(timing_info.qpcRefreshPeriod, *QPC_TICKS_PER_SECOND);
    // Check for interval values that are impossibly low. A 29 microsecond
    // interval was seen (from a qpcRefreshPeriod of 60).
    if interval < VSYNC_INTERVAL_THRESHOLD {
        Ok(retrieve_duration(
            timing_info.rateRefresh.uiDenominator as u64,
            timing_info.rateRefresh.uiNumerator as u64,
        ))
    } else {
        Ok(interval)
    }
}

#[inline]
fn retrieve_duration(counts: u64, ticks_per_second: u64) -> Duration {
    let ticks_per_microsecond = ticks_per_second / 1_000_000;
    Duration::from_micros(counts / ticks_per_microsecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_compositor_wait_reports_native_callback() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            generation: 0,
            last_tick: None,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                true
            }),
            timer: None,
        };

        assert_eq!(
            provider.wait_for_vsync(),
            FrameRequestSource::NativeCallback
        );
    }

    #[test]
    fn failed_compositor_wait_reports_local_schedule_even_after_threshold() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            generation: 0,
            last_tick: None,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                false
            }),
            timer: None,
        };

        assert_eq!(provider.wait_for_vsync(), FrameRequestSource::LocalSchedule);
    }
}
