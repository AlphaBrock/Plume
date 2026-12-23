//! 底图：不在改的元素全画在一张位图上。镜头移动时先把手头这张挪过去、拉伸，每一帧只要显卡贴一次图，
//! 元素再多也跟得上屏幕刷新；按新镜头重画放到后台线程，画好了再换上。停下来之后再补清楚照片和字。
//! 重画好之前，底图够不到的地方先露出垫在下面的草图：一张盖住全部内容的小图，和镜头无关，内容不变就不用重画。

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, ContentMask, Context, Corners, Pixels, RenderImage, Task, Window, point, px, size};
use image::{Frame, RgbaImage};
use rustc_hash::FxHasher;
use tiny_skia::Pixmap;

use crate::media::image_cache;
use crate::whiteboard::core::model::{Color, Element, Rect, vec2};
use crate::whiteboard::platform;
use crate::whiteboard::render::{Camera, Renderer, View, decode_photo};

use super::WhiteboardSession;

/// 镜头一直在动时，两次后台重画至少隔多久。画面靠挪动底图跟手，这里只决定新露出来的地方多快补上
const FOLLOW_INTERVAL: Duration = Duration::from_millis(16);
/// 停下来多久后把图片和字重画清楚
const SHARPEN_DELAY: Duration = Duration::from_millis(120);
/// 草图最多这么多像素，占 3 MB
const SKETCH_PIXELS: f32 = 768. * 1024.;
/// 草图在内容四周多留的边（画布单位），线宽、影子和名称会超出元素的范围
const SKETCH_MARGIN: f32 = 40.;

/// 底图的样子除了镜头以外由什么决定
#[derive(Clone, Copy, PartialEq)]
pub(super) struct BaseLook {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub dark: bool,
    pub background: Color,
}

impl BaseLook {
    fn view(&self, camera: Camera) -> View {
        View { camera, scale: self.scale, dark: self.dark, bgra: true }
    }

    /// 元素或者外观变了，这个值就变；镜头不算在内
    pub(super) fn key<'a>(&self, elements: impl Iterator<Item = &'a Element>) -> u64 {
        let mut hasher = FxHasher::default();
        (self.width, self.height, self.scale.to_bits(), self.dark, self.background).hash(&mut hasher);
        platform::hand_font_epoch().hash(&mut hasher);
        for element in elements {
            element.hash_all(&mut hasher);
        }
        hasher.finish()
    }
}

/// 画好的底图
pub(super) struct Base {
    key: u64,
    camera: Camera,
    pub(super) image: Arc<RenderImage>,
    /// 里面有图片或者字是拉伸的，停下来要重画清楚
    stretched: bool,
}

impl Base {
    /// 镜头移到 `camera` 后，这张图该贴在画布 `canvas` 的哪里
    fn placed(&self, canvas: Bounds<Pixels>, camera: Camera, scale: f32) -> Bounds<Pixels> {
        let ratio = camera.zoom / self.camera.zoom;
        let mut shift = (camera.scroll - self.camera.scroll) * camera.zoom;
        if ratio == 1. {
            // 只是平移时对齐到整数像素，字和细线不会发虚
            shift = vec2((shift.x * scale).round(), (shift.y * scale).round()) * (1. / scale);
        }
        Bounds::new(
            point(canvas.origin.x + px(shift.x), canvas.origin.y + px(shift.y)),
            size(canvas.size.width * ratio, canvas.size.height * ratio),
        )
    }
}

/// 盖住全部内容的草图
pub(super) struct Sketch {
    key: u64,
    area: Rect,
    pub(super) image: Arc<RenderImage>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Work {
    /// 有内容在画面外，还没有对得上的草图。移动途中马上画，停着时不急
    Sketch { moving: bool },
    /// 镜头动了：按新镜头重画，来不及画清楚的先拉伸
    Follow,
    /// 停下来了：照片和字都画清楚
    Sharpen,
}

enum Drawn {
    Base(Base),
    Sketch(Sketch),
}

/// 后台正在画的底图或者草图。丢掉它就是取消
pub(super) struct BaseJob {
    work: Work,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for BaseJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct Request {
    work: Work,
    key: u64,
    look: BaseLook,
    camera: Camera,
    hurry: bool,
    /// 全部内容的范围
    extent: Option<Rect>,
    elements: Arc<Vec<Element>>,
    renderer: Arc<Mutex<Renderer>>,
    cancel: Arc<AtomicBool>,
}

impl Request {
    /// 在后台线程上画。取消了返回 None
    fn run(self) -> Option<Drawn> {
        if let Work::Sketch { .. } = self.work {
            return self.sketch().map(Drawn::Sketch);
        }
        let view = self.look.view(self.camera);
        let area = (self.look.width, self.look.height);
        if self.work == Work::Sharpen {
            // 解码一张照片可能要几百毫秒，这期间不占着渲染器；一张一张来，不同时占着好几张原图的内存
            let photos = lock(&self.renderer).photos_to_decode(&self.elements, &view, area);
            for (picture, shown) in photos {
                if self.cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let pixmap = decode_photo(&picture, &view);
                lock(&self.renderer).put_photo(&picture, pixmap, shown, &view);
            }
        }
        let mut renderer = lock(&self.renderer);
        renderer.begin_frame(self.hurry);
        renderer.defer_photos = self.work == Work::Follow;
        draw_base(&mut renderer, self.elements.iter(), self.key, &self.look, self.camera, &self.cancel).map(Drawn::Base)
    }

    fn sketch(&self) -> Option<Sketch> {
        let area = self.extent?.expanded(SKETCH_MARGIN);
        let zoom = (SKETCH_PIXELS / (area.w * area.h)).sqrt().min(1.);
        let side = |length: f32| (length * zoom).round().clamp(1., 8192.) as u32;
        let mut pixmap = Pixmap::new(side(area.w), side(area.h))?;
        let camera = Camera { scroll: vec2(-area.x, -area.y), zoom };
        let view = View { scale: 1., ..self.look.view(camera) };
        view.clear_color(&mut pixmap, self.look.background);
        let mut renderer = lock(&self.renderer);
        for element in self.elements.iter() {
            if self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            renderer.sketch(&mut pixmap, element, &view);
        }
        drop(renderer);
        Some(Sketch { key: self.key, area, image: render_image(pixmap)? })
    }
}

fn render_image(pixmap: Pixmap) -> Option<Arc<RenderImage>> {
    let image = RgbaImage::from_raw(pixmap.width(), pixmap.height(), pixmap.take())?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

/// `inner` 是不是整个落在 `outer` 里，差不到半个像素也算
fn covers(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    let slack = px(0.5);
    outer.left() <= inner.left() + slack
        && outer.top() <= inner.top() + slack
        && outer.right() >= inner.right() - slack
        && outer.bottom() >= inner.bottom() - slack
}

/// 把底图贴上去。只有落在画布四角上的角才是圆的，移动途中露在画布里面的边是直的
pub(super) fn paint_base(canvas: Bounds<Pixels>, area: Bounds<Pixels>, radius: Pixels, image: Arc<RenderImage>, window: &mut Window) {
    let slack = px(0.5);
    let (left, right) = (area.left() <= canvas.left() + slack, area.right() >= canvas.right() - slack);
    let (top, bottom) = (area.top() <= canvas.top() + slack, area.bottom() >= canvas.bottom() - slack);
    let corner = |on: bool| if on { radius } else { px(0.) };
    let corners = Corners {
        top_left: corner(left && top),
        top_right: corner(right && top),
        bottom_right: corner(right && bottom),
        bottom_left: corner(left && bottom),
    };
    let _ = window.paint_image(canvas, area, corners, image, 0, false);
}

/// 把草图垫在底图下面。它放大得厉害，直接让 `paint_image` 裁剪会对齐到草图自己的像素，移动时一跳一跳，所以用蒙版裁；
/// 蒙版只能是矩形，分三块让开四个圆角
pub(super) fn paint_sketch(canvas: Bounds<Pixels>, area: Bounds<Pixels>, radius: Pixels, image: Arc<RenderImage>, window: &mut Window) {
    let tall = Bounds::from_corners(
        point(canvas.left() + radius, canvas.top()),
        point(canvas.right() - radius, canvas.bottom()),
    );
    let side = |x: Pixels| Bounds::new(point(x, canvas.top() + radius), size(radius, canvas.size.height - radius * 2.));
    for part in [tall, side(canvas.left()), side(canvas.right() - radius)] {
        window.with_content_mask(Some(ContentMask { bounds: part }), |window| {
            let _ = window.paint_image(area, area, Corners::default(), image.clone(), 0, false);
        });
    }
}

/// 拿到渲染器。在界面线程上先把 `base_job` 置空叫停后台，就最多等它画完手上那一个元素
pub(super) fn lock(renderer: &Mutex<Renderer>) -> MutexGuard<'_, Renderer> {
    renderer.lock().unwrap_or_else(PoisonError::into_inner)
}

fn draw_base<'a>(
    renderer: &mut Renderer,
    elements: impl Iterator<Item = &'a Element>,
    key: u64,
    look: &BaseLook,
    camera: Camera,
    cancel: &AtomicBool,
) -> Option<Base> {
    let view = look.view(camera);
    let mut pixmap = Pixmap::new(look.width, look.height)?;
    view.clear_color(&mut pixmap, look.background);
    for element in elements {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        renderer.draw(&mut pixmap, element, &view, 1.);
    }
    Some(Base {
        key,
        camera,
        image: render_image(pixmap)?,
        stretched: renderer.stretched,
    })
}

impl WhiteboardSession {
    /// 这一帧的底图和它贴在哪里。元素变了当场重画；只是镜头动了就挪动手头这张，由 [`Self::follow_camera`] 在后台重画
    pub(super) fn base_image(&mut self, canvas: Bounds<Pixels>, look: BaseLook) -> Option<(Arc<RenderImage>, Bounds<Pixels>)> {
        let camera = self.editor.camera;
        let active = self.editor.active();
        let key = look.key(self.editor.elements.iter().filter(|el| !active.contains(el.id.as_str())));
        if let Some(base) = &self.base
            && base.key == key
            // 拖着元素时移动镜头仍当场重画：拖的可能是照片，后台占着渲染器的话，活动层就得重新解码它
            && (base.camera == camera || active.is_empty() || self.editor.editing.is_some())
        {
            return Some((base.image.clone(), base.placed(canvas, camera, look.scale)));
        }
        // 上一张还没补清楚，或者在缩放：先用拉伸的，不然一动就要把字全部重画
        let hurry = self.base.as_ref().is_some_and(|base| base.stretched || base.camera.zoom != camera.zoom);
        self.base_job = None;
        self.base_elements = None;
        let mut renderer = lock(&self.renderer);
        renderer.begin_frame(hurry);
        renderer.defer_photos = true;
        let still = self.editor.elements.iter().filter(|el| !active.contains(el.id.as_str()));
        let base = draw_base(&mut renderer, still, key, &look, camera, &AtomicBool::new(false))?;
        renderer.trim(&self.editor.elements);
        drop(renderer);
        let image = base.image.clone();
        self.put_base(base);
        Some((image, canvas))
    }

    fn put_base(&mut self, base: Base) {
        self.base_drawn = Instant::now();
        if let Some(old) = self.base.replace(base) {
            image_cache::queue_drop_image(old.image);
        }
    }

    /// 底图够不到整个画布时垫在下面的草图，和它贴在哪里
    pub(super) fn backdrop(&self, canvas: Bounds<Pixels>, base_area: Bounds<Pixels>) -> Option<(Arc<RenderImage>, Bounds<Pixels>)> {
        let sketch = self.sketch.as_ref().filter(|_| !covers(base_area, canvas))?;
        let camera = self.editor.camera;
        let origin = camera.to_screen(vec2(sketch.area.x, sketch.area.y));
        let area = Bounds::new(
            point(canvas.origin.x + px(origin.x), canvas.origin.y + px(origin.y)),
            size(px(sketch.area.w * camera.zoom), px(sketch.area.h * camera.zoom)),
        );
        Some((sketch.image.clone(), area))
    }

    fn drop_sketch(&mut self) {
        if let Some(old) = self.sketch.take() {
            image_cache::queue_drop_image(old.image);
        }
    }

    /// 有没有内容在画面外面。全在里面时，移动露出来的本来就是空的，不用草图
    fn reaches_outside(&mut self, key: u64) -> bool {
        if self.extent.is_none_or(|(known, _)| known != key) {
            let active = self.editor.active();
            let still = self.editor.elements.iter().filter(|el| !active.contains(el.id.as_str()));
            self.extent = Some((key, still.map(Element::aabb).reduce(Rect::union)));
        }
        let Some((_, Some(extent))) = self.extent else {
            return false;
        };
        let camera = self.editor.camera;
        let low = camera.to_screen(vec2(extent.x, extent.y));
        let high = camera.to_screen(vec2(extent.right(), extent.bottom()));
        low.x < 0. || low.y < 0. || high.x > self.size.x || high.y > self.size.y
    }

    /// 底图跟不上镜头或者不够清楚时，在后台重画一张。每一帧画完底图后调用
    pub(super) fn follow_camera(&mut self, look: BaseLook, cx: &mut Context<Self>) {
        let Some(base) = &self.base else {
            return;
        };
        let (key, moving, stretched) = (base.key, base.camera != self.editor.camera, base.stretched);
        let outside = self.reaches_outside(key);
        let work = if outside && self.sketch.as_ref().is_none_or(|sketch| sketch.key != key) {
            Some(Work::Sketch { moving })
        } else if moving {
            Some(Work::Follow)
        } else {
            if !outside {
                self.drop_sketch();
            }
            stretched.then_some(Work::Sharpen)
        };
        // 正拖着元素时不补：拖的可能是照片，活动层要用渲染器里解码好的那份，等松手再说
        let dragging = !self.editor.active().is_empty() && self.editor.editing.is_none();
        let Some(work) = work.filter(|_| moving || !dragging) else {
            self.base_job = None;
            self.base_elements = None;
            return;
        };
        // 移动途中开始画的草图，停下来以后接着画完
        let same = |job: &BaseJob| job.work == work || (job.work == Work::Sketch { moving: true } && work == Work::Sketch { moving: false });
        if self.base_job.as_ref().is_some_and(same) {
            return;
        }
        let wait = match work {
            Work::Follow => FOLLOW_INTERVAL.saturating_sub(self.base_drawn.elapsed()),
            Work::Sketch { moving: true } => Duration::ZERO,
            Work::Sketch { moving: false } | Work::Sharpen => SHARPEN_DELAY,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let Ok(Some(request)) = this.update(cx, |this, _| this.base_request(work, look, stop)) else {
                return;
            };
            let drawn = cx.background_executor().spawn(async move { request.run() }).await;
            let _ = this.update(cx, |this, cx| {
                match drawn {
                    Some(Drawn::Base(base)) => this.put_base(base),
                    Some(Drawn::Sketch(sketch)) => {
                        this.drop_sketch();
                        this.sketch = Some(sketch);
                    }
                    None => return,
                }
                this.base_job = None;
                cx.notify();
            });
        });
        self.base_job = Some(BaseJob { work, cancel, _task: task });
    }

    fn base_request(&mut self, work: Work, look: BaseLook, cancel: Arc<AtomicBool>) -> Option<Request> {
        let base = self.base.as_ref()?;
        let camera = self.editor.camera;
        let elements = match &self.base_elements {
            Some(elements) => elements.clone(),
            None => {
                let active = self.editor.active();
                let still = self.editor.elements.iter().filter(|el| !active.contains(el.id.as_str()));
                Arc::new(still.cloned().collect())
            }
        };
        self.base_elements = Some(elements.clone());
        Some(Request {
            work,
            key: base.key,
            look,
            camera,
            hurry: work == Work::Follow && (base.stretched || base.camera.zoom != camera.zoom),
            extent: self.extent.and_then(|(_, extent)| extent),
            elements,
            renderer: self.renderer.clone(),
            cancel,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::Kind;

    const LOOK: BaseLook = BaseLook { width: 200, height: 100, scale: 1., dark: false, background: Color::WHITE };

    fn canvas() -> Bounds<Pixels> {
        Bounds::new(point(px(10.), px(20.)), size(px(200.), px(100.)))
    }

    fn base(camera: Camera) -> Base {
        draw_base(&mut Renderer::default(), [].iter(), 0, &LOOK, camera, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn a_moved_base_puts_every_point_where_the_new_camera_shows_it() {
        let old = Camera { scroll: vec2(30., -12.), zoom: 0.8 };
        for new in [
            Camera { scroll: vec2(55., 8.), zoom: 0.8 },
            Camera { scroll: vec2(30., -12.), zoom: 1.6 },
            old.zoomed_at(vec2(150., 40.), 0.3),
        ] {
            let placed = base(old).placed(canvas(), new, 1.);
            let ratio = f32::from(placed.size.width) / 200.;
            for scene in [vec2(0., 0.), vec2(120., 77.)] {
                let before = old.to_screen(scene);
                let shown = vec2(
                    f32::from(placed.origin.x) - 10. + before.x * ratio,
                    f32::from(placed.origin.y) - 20. + before.y * ratio,
                );
                // 平移会对齐到整数像素，差不到一个像素
                assert!((shown - new.to_screen(scene)).length() < 0.8, "{new:?} {scene:?}: {shown:?}");
            }
        }
    }

    #[test]
    fn the_key_notices_elements_and_looks_but_not_their_absence_of_change() {
        let mut element = Element::new(Kind::Rectangle, "a".into(), 1, Default::default(), vec2(0., 0.));
        let key = LOOK.key([&element].into_iter());
        assert_eq!(LOOK.key([&element].into_iter()), key);
        assert_ne!(BaseLook { dark: true, ..LOOK }.key([&element].into_iter()), key);
        assert_ne!(LOOK.key([].into_iter()), key);
        element.x += 1.;
        assert_ne!(LOOK.key([&element].into_iter()), key);
    }

    #[test]
    fn a_sketch_covers_far_away_content_within_its_budget() {
        let far = |id: &str, x: f32, y: f32| {
            let mut element = Element::new(Kind::Rectangle, id.into(), 1, Default::default(), vec2(x, y));
            (element.width, element.height) = (4000., 3000.);
            element.style.stroke_width = 40.;
            element
        };
        let elements = vec![far("a", -9000., -500.), far("b", 30000., 8000.)];
        let request = Request {
            work: Work::Sketch { moving: true },
            key: 7,
            look: LOOK,
            camera: Camera::default(),
            hurry: false,
            extent: elements.iter().map(Element::aabb).reduce(Rect::union),
            elements: Arc::new(elements),
            renderer: Arc::default(),
            cancel: Arc::default(),
        };
        let Some(Drawn::Sketch(sketch)) = request.run() else {
            panic!("没有画出草图")
        };
        let drawn = sketch.image.size(0);
        let (width, height) = (drawn.width.0 as usize, drawn.height.0 as usize);
        assert!((width * height) as f32 <= SKETCH_PIXELS * 1.01, "{width}x{height}");
        let inked = |from: usize, to: usize| {
            let bytes = sketch.image.as_bytes(0).unwrap();
            (0..height).any(|y| (from..to).any(|x| bytes[(y * width + x) * 4] < 200))
        };
        assert!(inked(0, width / 4) && inked(width * 3 / 4, width), "两头的元素都要在里面");
        assert!(!inked(width / 2 - 20, width / 2 + 20));
    }

    #[test]
    fn a_cancelled_drawing_is_thrown_away() {
        let element = Element::new(Kind::Rectangle, "a".into(), 1, Default::default(), vec2(0., 0.));
        let draw = |cancelled| {
            let cancel = AtomicBool::new(cancelled);
            draw_base(&mut Renderer::default(), [&element].into_iter(), 0, &LOOK, Camera::default(), &cancel)
        };
        assert!(draw(true).is_none());
        assert!(draw(false).is_some());
    }
}
