//! How often each window may draw while something moves.
//!
//! Animations run at the refresh rate of the display the window is on, up to about
//! [`MAX_FRAME_RATE`]. Windows on displays with different refresh rates are paced separately.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::{
        Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
    },
    UI::WindowsAndMessaging::{
        GW_HWNDPREV, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetLayeredWindowAttributes, GetWindow,
        GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, LAYERED_WINDOW_ATTRIBUTES_FLAGS,
        LWA_COLORKEY, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
        WS_EX_TRANSPARENT, WS_THICKFRAME,
    },
};

use crate::{display::refresh_interval_for_monitor, window::is_window_presentable};

/// Upper limit for frames per second. A faster display gets every second (third, ...) refresh, so
/// frames stay evenly spaced: 360 Hz draws at 180, 480 Hz at 240.
const MAX_FRAME_RATE: f64 = 240.0;

/// How far over the limit a display may be and still get every refresh.
const RATE_TOLERANCE: f64 = 0.1;

/// The gap between frames of a window that is in the background with another window covering all
/// of it.
const COVERED_FRAME_INTERVAL: Duration = Duration::from_micros(33_333);

/// How long the answer to "is this window covered" is reused.
const COVERED_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// Counts display changes, so refresh rates are only read again after one.
static DISPLAY_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Displays were added or removed, or changed mode (such as 120 to 60 Hz on battery).
pub(crate) fn displays_changed() {
    DISPLAY_GENERATION.fetch_add(1, Ordering::Release);
}

pub(crate) fn display_generation() -> u64 {
    DISPLAY_GENERATION.load(Ordering::Acquire)
}

/// The gap between two animation frames on a display that refreshes every `refresh`.
pub(crate) fn frame_interval(refresh: Duration) -> Duration {
    let rate = 1.0 / refresh.as_secs_f64().max(1e-6);
    let every = (rate / MAX_FRAME_RATE - RATE_TOLERANCE).ceil().max(1.0);
    refresh * every as u32
}

/// Whether a window that drew `elapsed` ago may draw at this tick. Ticks come every `tick` with
/// some jitter, so one that is up to half a tick early counts.
pub(crate) fn frame_is_due(elapsed: Duration, interval: Duration, tick: Duration) -> bool {
    elapsed + tick.min(interval) / 2 >= interval
}

/// Whether ticks of the compositor clock can pace frames that are `interval` apart: only if the
/// gap is a whole number of ticks. Otherwise the window is on a display with another rate.
pub(crate) fn clock_fits(interval: Duration, clock: Duration) -> bool {
    let ticks = interval.as_secs_f64() / clock.as_secs_f64().max(1e-6);
    ticks >= 0.97 && (ticks - ticks.round()).abs() <= 0.03 * ticks
}

/// What the vsync thread remembers about one window.
pub(crate) struct WindowPacing {
    raw: isize,
    monitor: HMONITOR,
    generation: u64,
    refresh: Option<Duration>,
    delivered: Option<Instant>,
    covered: bool,
    covered_checked: Option<Instant>,
}

impl WindowPacing {
    pub(crate) fn new(hwnd: HWND) -> Self {
        Self {
            raw: hwnd.0 as isize,
            monitor: HMONITOR::default(),
            generation: 0,
            refresh: None,
            delivered: None,
            covered: false,
            covered_checked: None,
        }
    }

    pub(crate) fn is(&self, hwnd: HWND) -> bool {
        self.raw == hwnd.0 as isize
    }

    /// The gap between animation frames on the display the window is on now. `clock` stands in
    /// for a display that does not report its rate.
    pub(crate) fn interval(&mut self, hwnd: HWND, clock: Duration) -> Duration {
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let generation = display_generation();
        if monitor != self.monitor || generation != self.generation || self.refresh.is_none() {
            self.monitor = monitor;
            self.generation = generation;
            self.refresh = Some(refresh_interval_for_monitor(monitor).unwrap_or(clock));
        }
        frame_interval(self.refresh.unwrap_or(clock))
    }

    /// Whether the window may draw now. The first frame after a pause always may.
    pub(crate) fn is_due(&mut self, hwnd: HWND, now: Instant, clock: Duration, tick: Duration) -> bool {
        let Some(delivered) = self.delivered else {
            return true;
        };
        let mut interval = self.interval(hwnd, clock);
        let elapsed = now.saturating_duration_since(delivered);
        if elapsed < COVERED_FRAME_INTERVAL && self.is_covered(hwnd, now) {
            interval = interval.max(COVERED_FRAME_INTERVAL);
        }
        frame_is_due(elapsed, interval, tick)
    }

    pub(crate) fn delivered(&mut self, now: Instant) {
        self.delivered = Some(now);
    }

    fn is_covered(&mut self, hwnd: HWND, now: Instant) -> bool {
        if unsafe { GetForegroundWindow() } == hwnd {
            self.covered_checked = None;
            return false;
        }
        if self
            .covered_checked
            .is_none_or(|at| now.saturating_duration_since(at) >= COVERED_CHECK_INTERVAL)
        {
            self.covered = is_covered(hwnd, false);
            self.covered_checked = Some(now);
        }
        self.covered
    }
}

/// Plume patch: whether anyone can see a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowSight {
    OnScreen,
    /// One opaque window in front hides all of it, or it is on another virtual desktop. Nothing
    /// tells when that ends.
    Covered,
    /// Minimized, hidden or closed. It draws again when it comes back.
    Hidden,
}

/// Plume patch: see [`WindowSight`]. `hwnd` is a raw window handle; callable from any thread.
pub fn window_sight(hwnd: isize) -> WindowSight {
    let hwnd = HWND(hwnd as _);
    if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
        WindowSight::Hidden
    } else if !is_window_presentable(hwnd)
        || (unsafe { GetForegroundWindow() } != hwnd && is_covered(hwnd, true))
    {
        WindowSight::Covered
    } else {
        WindowSight::OnScreen
    }
}

/// Whether one opaque window in front hides all of `hwnd`. Click-through and see-through windows
/// do not count, so an overlay across the screen never slows down what is visible behind it.
/// `trust_apps` takes app windows that may be see-through as opaque: see [`is_app_window`].
fn is_covered(hwnd: HWND, trust_apps: bool) -> bool {
    let Some(area) = frame_bounds(hwnd) else {
        return false;
    };
    let mut above = hwnd;
    // The order can change while walking it, so the walk is bounded.
    for _ in 0..1024 {
        let Ok(next) = (unsafe { GetWindow(above, GW_HWNDPREV) }) else {
            return false;
        };
        above = next;
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(above, &mut rect) }.is_err() || !contains(&rect, &area) {
            continue;
        }
        if !is_see_through(above, trust_apps)
            && is_window_presentable(above)
            && frame_bounds(above).is_some_and(|bounds| contains(&bounds, &area))
        {
            return true;
        }
    }
    false
}

/// Whether these styles are those of a normal app window: a title bar, resizable borders and a
/// place in the taskbar. Browsers and other apps that draw with DirectComposition look like this,
/// panels and overlays of the system do not.
fn is_app_window(style: u32, ex_style: u32) -> bool {
    let frame = WS_CAPTION.0 | WS_THICKFRAME.0;
    style & frame == frame && ex_style & WS_EX_TOOLWINDOW.0 == 0
}

fn is_see_through(hwnd: HWND, trust_apps: bool) -> bool {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if style & WS_EX_TRANSPARENT.0 != 0 {
        return true;
    }
    // Windows without a redirection bitmap may be see-through too, and nothing tells: the host of
    // the emoji panel covers the whole screen that way, but so do browsers.
    if style & WS_EX_NOREDIRECTIONBITMAP.0 != 0
        && !(trust_apps && is_app_window(unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32, style))
    {
        return true;
    }
    if style & WS_EX_LAYERED.0 == 0 {
        return false;
    }
    // Some apps make their main window layered but fully opaque. The call fails for windows with
    // an alpha value per pixel.
    let mut alpha = 0u8;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS::default();
    unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) }.is_err()
        || alpha != u8::MAX
        || flags.contains(LWA_COLORKEY)
}

/// Where the window is on screen, without its invisible resize borders.
fn frame_bounds(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(rect)
}

fn contains(outer: &RECT, inner: &RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hz(rate: f64) -> Duration {
        Duration::from_secs_f64(1.0 / rate)
    }

    /// Frames per second a window on a `display` Hz screen gets from an endless animation when
    /// ticks arrive at `clock` Hz, each up to `jitter` of a tick early or late.
    fn delivered_rate(display: f64, clock: f64, jitter: f64) -> f64 {
        let interval = frame_interval(hz(display));
        let tick = if clock_fits(interval, hz(clock)) { hz(clock) } else { interval };
        let ticks = 20_000;
        let mut last: Option<f64> = None;
        let mut frames = 0;
        for n in 0..ticks {
            let wobble = [0.0, 1.0, -1.0, 0.5, -0.5][n % 5] * jitter;
            let now = (n as f64 + 1.0 + wobble) * tick.as_secs_f64();
            if last.is_none_or(|at| frame_is_due(Duration::from_secs_f64(now - at), interval, tick)) {
                last = Some(now);
                frames += 1;
            }
        }
        f64::from(frames) / (ticks as f64 * tick.as_secs_f64())
    }

    #[test]
    fn app_windows_are_told_from_panels_and_overlays() {
        // Like Edge, an Electron app, the host of the emoji panel and a shell overlay.
        assert!(is_app_window(0x16cf_0000, 0x0020_0100));
        assert!(is_app_window(0x16cf_0000, 0x0028_0100));
        assert!(!is_app_window(0x9400_0000, 0x0020_0000));
        assert!(!is_app_window(0x9400_0000, 0x0820_0080));
        assert!(!is_app_window(0x16cf_0000, WS_EX_TOOLWINDOW.0));
    }

    #[test]
    fn every_display_runs_at_its_full_rate_up_to_the_limit() {
        for (display, expected) in [
            (30.0, 30.0),
            (59.94, 59.94),
            (60.0, 60.0),
            (75.0, 75.0),
            (120.0, 120.0),
            (144.0, 144.0),
            (165.0, 165.0),
            (180.0, 180.0),
            (240.0, 240.0),
            (280.0, 140.0),
            (360.0, 180.0),
            (480.0, 240.0),
            (500.0, 250.0),
        ] {
            for jitter in [0.0, 0.1, 0.2] {
                let rate = delivered_rate(display, display, jitter);
                assert!(
                    (rate - expected).abs() < expected * 0.01,
                    "{display} Hz with jitter {jitter}: {rate:.1} fps, expected {expected}"
                );
            }
        }
    }

    #[test]
    fn a_window_follows_its_own_display_when_the_clock_belongs_to_another() {
        for (display, clock) in [(60.0, 180.0), (180.0, 60.0), (144.0, 60.0), (60.0, 144.0), (120.0, 240.0)] {
            let rate = delivered_rate(display, clock, 0.1);
            assert!(
                (rate - display).abs() < display * 0.01,
                "{display} Hz window, {clock} Hz clock: {rate:.1} fps"
            );
        }
    }

    #[test]
    fn a_rate_reported_as_a_whole_number_still_fits_the_clock() {
        // Windows reports 59.94 Hz as 59.
        assert!(clock_fits(frame_interval(hz(59.0)), hz(59.94)));
        assert!(!clock_fits(frame_interval(hz(180.0)), hz(60.0)));
        assert!(!clock_fits(frame_interval(hz(60.0)), hz(144.0)));
    }
}
