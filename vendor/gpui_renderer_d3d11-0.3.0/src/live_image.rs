//! Plume patch: images whose pixels change while they are on screen, such as animated GIFs.
//!
//! GPUI plays animations by keeping every decoded frame in memory, giving each its own atlas tile,
//! and drawing the whole view again at the refresh rate of the display. A [`LiveImage`] keeps one
//! frame and one tile. Publishing a frame writes over the pixels of that tile and presents the
//! scene that is already on screen again, so no view is rendered or laid out.
//!
//! The scene also tells whether the image can be seen: sprites that are clipped away, scrolled out
//! or on a page that is not showing are not in it.

use std::sync::{
    Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use gpui::ImageId;

/// Asks a window to present its scene again. Callable from any thread.
pub type RequestPresent = Arc<dyn Fn() + Send + Sync>;

static REGISTRY: LazyLock<Mutex<Vec<(ImageId, Weak<LiveImage>)>>> = LazyLock::new(Mutex::default);
/// Length of the registry, so windows without animations skip the lock.
static REGISTERED: AtomicUsize = AtomicUsize::new(0);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Pixels {
    /// BGRA, as large as the image. Empty until the first frame is published.
    bgra: Vec<u8>,
    /// Counts published frames.
    serial: u64,
}

/// A window that shows the image.
struct Shown {
    hwnd: isize,
    /// The frame its tile holds.
    uploaded: u64,
    request_present: RequestPresent,
}

/// The changing pixels of a [`gpui::RenderImage`]. The image itself keeps its first frame and is painted
/// as usual.
pub struct LiveImage {
    image_id: ImageId,
    pixels: Mutex<Pixels>,
    shown: Mutex<Vec<Shown>>,
    wake_on_draw: AtomicBool,
    on_shown: Box<dyn Fn() + Send + Sync>,
}

impl LiveImage {
    /// Makes an image live for as long as the result is kept. `on_shown` runs on the thread
    /// that draws, each time the image comes into view.
    pub fn new(image_id: ImageId, on_shown: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        let live = Arc::new(Self {
            image_id,
            pixels: Mutex::default(),
            shown: Mutex::default(),
            wake_on_draw: AtomicBool::new(false),
            on_shown: Box::new(on_shown),
        });
        let mut registry = lock(&REGISTRY);
        registry.push((live.image_id, Arc::downgrade(&live)));
        REGISTERED.store(registry.len(), Ordering::Release);
        live
    }

    /// Puts the next frame on screen and returns the buffer of the one before it. The pixels are
    /// BGRA; a frame of another size than the image is not drawn.
    pub fn publish(&self, bgra: Vec<u8>) -> Vec<u8> {
        let previous = {
            let mut pixels = lock(&self.pixels);
            pixels.serial += 1;
            std::mem::replace(&mut pixels.bgra, bgra)
        };
        for window in lock(&self.shown).iter() {
            (window.request_present)();
        }
        previous
    }

    /// A copy of the frame on screen, if one has been published.
    pub fn frame(&self) -> Option<Vec<u8>> {
        let pixels = lock(&self.pixels);
        (pixels.serial > 0).then(|| pixels.bgra.clone())
    }

    /// The windows whose last drawn scene has the image in it.
    pub fn windows(&self) -> Vec<isize> {
        lock(&self.shown).iter().map(|window| window.hwnd).collect()
    }

    /// Runs `on_shown` the next time a window that shows the image draws. A minimized window keeps
    /// its last scene and draws again when it is restored.
    pub fn wake_on_next_draw(&self) {
        self.wake_on_draw.store(true, Ordering::Release);
    }

    pub(crate) fn image_id(&self) -> ImageId {
        self.image_id
    }

    /// Hands the published pixels to `upload`, if there are any.
    pub(crate) fn with_pixels(&self, upload: impl FnOnce(&[u8])) {
        let pixels = lock(&self.pixels);
        if pixels.serial > 0 {
            upload(&pixels.bgra);
        }
    }

    /// A window is about to draw a scene that has the image in it: uploads the newest frame if the
    /// window's tile holds another.
    pub(crate) fn drawn_in(
        &self,
        hwnd: isize,
        request_present: &RequestPresent,
        upload: impl FnOnce(&[u8]),
    ) {
        let appeared = {
            let mut shown = lock(&self.shown);
            let appeared = !shown.iter().any(|window| window.hwnd == hwnd);
            if appeared {
                shown.push(Shown {
                    hwnd,
                    uploaded: 0,
                    request_present: request_present.clone(),
                });
            }
            let pixels = lock(&self.pixels);
            if let Some(window) = shown.iter_mut().find(|window| window.hwnd == hwnd)
                && window.uploaded != pixels.serial
            {
                upload(&pixels.bgra);
                window.uploaded = pixels.serial;
            }
            appeared
        };
        if self.wake_on_draw.swap(false, Ordering::AcqRel) || appeared {
            (self.on_shown)();
        }
    }

    /// The window drew a scene without the image, or is gone.
    pub(crate) fn left(&self, hwnd: isize) {
        lock(&self.shown).retain(|window| window.hwnd != hwnd);
    }
}

impl Drop for LiveImage {
    fn drop(&mut self) {
        let mut registry = lock(&REGISTRY);
        registry.retain(|(_, live)| live.strong_count() > 0);
        REGISTERED.store(registry.len(), Ordering::Release);
    }
}

/// Every live image. Costs one atomic load while there are none.
pub(crate) fn all() -> Vec<Arc<LiveImage>> {
    if REGISTERED.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    lock(&REGISTRY)
        .iter()
        .filter_map(|(_, live)| live.upgrade())
        .collect()
}

pub(crate) fn find(image_id: ImageId) -> Option<Arc<LiveImage>> {
    if REGISTERED.load(Ordering::Acquire) == 0 {
        return None;
    }
    lock(&REGISTRY)
        .iter()
        .find(|(id, _)| *id == image_id)
        .and_then(|(_, live)| live.upgrade())
}
