//! 把元素画到位图上。窗口里的画面和导出的图片用同一套代码，所见即所得。

use std::collections::{HashMap, HashSet};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tiny_skia::{
    FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, PathBuilder, Pattern, Pixmap,
    PixmapPaint, SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::whiteboard::core::layout::{self, TextLayout};

/// 元素自己的坐标（左上角是原点）到屏幕像素：先挪到元素的位置，再绕中心转。
fn element_transform(element: &Element, view: &View) -> Transform {
    let pivot = element.bounds().center() - vec2(element.x, element.y);
    view.transform()
        .pre_translate(element.x, element.y)
        .pre_concat(Transform::from_rotate_at(element.angle.to_degrees(), pivot.x, pivot.y))
}

/// 查找到的字底下的颜色（Open Color 的 yellow 3 和 orange 3），深色界面用暗一些的同色
const FIND_COLOR: Color = Color(0xff, 0xe0, 0x66);
const FIND_CURRENT_COLOR: Color = Color(0xff, 0xa9, 0x4d);
const FIND_COLOR_DARK: Color = Color(0x5c, 0x4d, 0x12);
const FIND_CURRENT_COLOR_DARK: Color = Color(0x8a, 0x4a, 0x14);
/// 编辑文字时选中部分的底色，和系统文本框的选区颜色接近
const SELECTED_TEXT_COLOR: Color = Color(0xb4, 0xd7, 0xff);
const SELECTED_TEXT_COLOR_DARK: Color = Color(0x26, 0x4f, 0x78);
use crate::whiteboard::core::model::{Color, Element, Font, Handle, Kind, Picture, Rect, SELECTION_PADDING, Vec2, handles_beside, vec2};
use crate::whiteboard::render::picture;
use crate::whiteboard::platform;
use crate::whiteboard::render::rough::{self, Op};

/// 字形位图的最大字号。放得再大就拉伸位图，避免占用过多内存
const MAX_TEXT_RASTER: f32 = 256.;
/// 缩放途中每一帧最多花多久画新的字，超过了就先用手头的
const HURRY_TEXT_TIME: Duration = Duration::from_millis(8);
/// 手头的字比要画的大或者小这么多倍以内，缩放途中直接拉伸
const HURRY_STRETCH: f32 = 2.;
/// 缩放途中来不及画的字先画成一条淡色，占住位置
const TEXT_BAR_ALPHA: f32 = 0.2;
const MB: usize = 1024 * 1024;
/// 位图缓存平时最多占多少内存；这一帧正在用的可以超过，但不超过后面那个数
const TEXT_CACHE_BYTES: (usize, usize) = (32 * MB, 128 * MB);
const PICTURE_CACHE_BYTES: (usize, usize) = (96 * MB, 256 * MB);
/// 矢量图按显示大小重新生成位图，最长边不超过这个像素数
const PICTURE_MAX_EDGE: f32 = 4096.;
const PLACEHOLDER_COLOR: Color = Color(0xad, 0xb5, 0xbd);
const ANCHOR_RADIUS: f32 = 4.;
const ANCHOR_ACTIVE_RADIUS: f32 = 5.5;
const ANCHOR_OUTLINE_ALPHA: u8 = 150;
/// 深色模式的底色本来就暗，影子要重这么多倍才看得出来
const DARK_SHADOW: f32 = 3.;
/// 便签影子伸出去的距离
const STICKY_SHADOW_REACH: f32 = 10.;
const SHAPE_CACHE_SLACK: usize = 64;
const HANDLE_SIZE: f32 = 8.;
/// 缩放手柄的圆角
const HANDLE_RADIUS: f32 = 2.;
/// 折线段上的圆点：没固定时边线的透明度，鼠标停着时光晕的大小（相对圆点）和透明度
const SEGMENT_FREE_ALPHA: u8 = 150;
const SEGMENT_HALO: f32 = 2.2;
const SEGMENT_HALO_ALPHA: u8 = 60;
const MARQUEE_FILL_ALPHA: u8 = 24;
const EXPORT_PADDING: f32 = 16.;
const EXPORT_MAX_EDGE: f32 = 8192.;
/// 日期比正文淡一些
const DATE_ALPHA: f32 = 0.55;
const LASSO_FILL_ALPHA: u8 = 18;
/// 激光笔：颜色、最粗处的宽度（屏幕像素）、中间那条亮线占的比例
pub const LASER_COLOR: Color = Color(0xff, 0x3b, 0x30);
pub const LASER_WIDTH: f32 = 6.;
/// 相邻两个采样点之间再插几个点，线才圆滑
const LASER_STEPS: usize = 4;
/// 线随强度变细的快慢，小于 1 时前面大半段都是粗的，只有尾巴收尖
const LASER_TAPER: f32 = 0.6;
pub const CANVAS_BACKGROUND: Color = Color::WHITE;

/// 量过的字的宽高。点中判断、选中框、排版一遍遍量同样的字，每次都问系统的话几千个元素要几十毫秒。
/// 满了就把上一批换掉，还在用的会挪到新的一批里。
#[derive(Default)]
struct MeasureCache {
    epoch: u64,
    recent: MeasuredSizes,
    older: MeasuredSizes,
    count: usize,
}

type MeasuredSizes = HashMap<(i32, Font), HashMap<Box<str>, (i32, i32)>>;

const MEASURE_CACHE_LIMIT: usize = 8192;
/// 更长的字不记，免得占内存
const MEASURE_CACHE_MAX_TEXT: usize = 256;

impl MeasureCache {
    fn size(&mut self, text: &str, pixels: i32, font: Font) -> (i32, i32) {
        // 装上或者删掉手写字体后，同样的字宽度变了
        let epoch = platform::hand_font_epoch();
        if self.epoch != epoch {
            *self = Self { epoch, ..Self::default() };
        }
        let key = (pixels, font);
        if let Some(size) = self.recent.get(&key).and_then(|sizes| sizes.get(text)) {
            return *size;
        }
        let known = self.older.get(&key).and_then(|sizes| sizes.get(text)).copied();
        let size = known.unwrap_or_else(|| platform::measure_text(text, pixels, font));
        if text.len() <= MEASURE_CACHE_MAX_TEXT {
            if self.count >= MEASURE_CACHE_LIMIT {
                self.older = std::mem::take(&mut self.recent);
                self.count = 0;
            }
            self.recent.entry(key).or_default().insert(text.into(), size);
            self.count += 1;
        }
        size
    }
}

/// 界面和后台画底图的线程共用一份
static MEASURED: LazyLock<Mutex<MeasureCache>> = LazyLock::new(Mutex::default);

/// 用系统字体量文字，结果换算成画布单位。
pub fn measure(text: &str, size: f32, font: Font) -> (f32, f32) {
    let pixels = size.round().max(1.);
    let sample = if text.is_empty() { "Ag" } else { text };
    let (width, height) = MEASURED.lock().unwrap_or_else(PoisonError::into_inner).size(sample, pixels as i32, font);
    let ratio = size / pixels;
    (if text.is_empty() { 0. } else { width as f32 * ratio }, height as f32 * ratio)
}

/// 文字的灰度字形，每个像素一个字节，由平台层生成。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TextMask {
    pub width: u32,
    pub height: u32,
    pub coverage: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// 画布原点在屏幕上的偏移（画布单位）
    pub scroll: Vec2,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            scroll: Vec2::default(),
            zoom: 1.,
        }
    }
}

impl Camera {
    pub fn to_scene(self, screen: Vec2) -> Vec2 {
        screen * (1. / self.zoom) - self.scroll
    }

    pub fn to_screen(self, scene: Vec2) -> Vec2 {
        (scene + self.scroll) * self.zoom
    }

    /// 缩放后 anchor（屏幕坐标）下面还是原来那个点。
    pub fn zoomed_at(self, anchor: Vec2, zoom: f32) -> Self {
        let scene = self.to_scene(anchor);
        Self {
            scroll: anchor * (1. / zoom) - scene,
            zoom,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub camera: Camera,
    /// 一个逻辑像素等于多少物理像素
    pub scale: f32,
    pub dark: bool,
    /// GPUI 的图片是 BGRA，画给窗口时直接按这个顺序写，省掉一次整幅转换
    pub bgra: bool,
}

/// Excalidraw 深色模式配色变换：反相 93% 再做 180° 色相旋转，确保深色下白板画布与内嵌 SVG 观感一致。
#[inline]
pub fn invert_excalidraw_dark(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let [rf, gf, bf] = [r, g, b].map(|value| 0.93 - 0.86 * value as f32 / 255.);
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    (
        channel(-0.574 * rf + 1.430 * gf + 0.144 * bf),
        channel(0.426 * rf + 0.430 * gf + 0.144 * bf),
        channel(0.426 * rf + 1.430 * gf - 0.856 * bf),
    )
}

impl View {
    fn factor(&self) -> f32 {
        self.camera.zoom * self.scale
    }

    fn transform(&self) -> Transform {
        let factor = self.factor();
        Transform::from_translate(self.camera.scroll.x, self.camera.scroll.y).post_scale(factor, factor)
    }

    /// 画布坐标到位图像素。
    fn device(&self, point: Vec2) -> Vec2 {
        (point + self.camera.scroll) * self.factor()
    }

    /// 深色模式下颜色的变换与 Excalidraw 相同：反相 93% 再把色相转 180 度，
    /// 这样同一份文件在两边看到的颜色一致。
    pub fn color(&self, color: Color) -> Color {
        let mut color = color;
        if self.dark {
            let (r, g, b) = invert_excalidraw_dark(color.0, color.1, color.2);
            color = Color(r, g, b);
        }
        if self.bgra { Color(color.2, color.1, color.0) } else { color }
    }

    fn paint(&self, color: Color, alpha: f32) -> Paint<'static> {
        let color = self.color(color);
        let mut paint = Paint::default();
        paint.set_color_rgba8(color.0, color.1, color.2, (alpha.clamp(0., 1.) * 255.).round() as u8);
        paint.anti_alias = true;
        paint
    }

    /// 从上到下明暗有变化的颜色。明暗在换成深色模式的颜色以后再算，光总是从上面来。
    fn paper(&self, color: Color, height: f32, light: &[(f32, f32)], alpha: f32) -> Paint<'static> {
        let mut paint = self.paint(color, alpha);
        let color = self.color(color);
        let alpha = (alpha.clamp(0., 1.) * 255.).round() as u8;
        let stops = light
            .iter()
            .map(|(at, amount)| {
                let color = rough::shaded(color, *amount);
                GradientStop::new(*at, tiny_skia::Color::from_rgba8(color.0, color.1, color.2, alpha))
            })
            .collect();
        let (top, bottom) = (tiny_skia::Point::from_xy(0., 0.), tiny_skia::Point::from_xy(0., height));
        if let Some(shader) = LinearGradient::new(top, bottom, stops, SpreadMode::Pad, Transform::identity()) {
            paint.shader = shader;
        }
        paint
    }

    /// 界面颜色（选中框、手柄）不随深色模式反相。
    fn ui_paint(&self, color: Color, alpha: u8) -> Paint<'static> {
        let color = if self.bgra { Color(color.2, color.1, color.0) } else { color };
        let mut paint = Paint::default();
        paint.set_color_rgba8(color.0, color.1, color.2, alpha);
        paint.anti_alias = true;
        paint
    }

    pub fn clear(&self, target: &mut Pixmap) {
        let color = self.color(CANVAS_BACKGROUND);
        target.fill(tiny_skia::Color::from_rgba8(color.0, color.1, color.2, 255));
    }

    /// 用指定的主题纸面色清空底图（按 `self.bgra` 自动排布通道，不做二次深色反相）。
    pub fn clear_color(&self, target: &mut Pixmap, color: Color) {
        let c = if self.bgra { Color(color.2, color.1, color.0) } else { color };
        target.fill(tiny_skia::Color::from_rgba8(c.0, c.1, c.2, 255));
    }

    /// 位图范围对应的画布区域，用来跳过看不见的元素。
    fn visible(&self, width: u32, height: u32) -> Rect {
        let factor = self.factor();
        Rect {
            x: -self.camera.scroll.x,
            y: -self.camera.scroll.y,
            w: width as f32 / factor,
            h: height as f32 / factor,
        }
    }
}

fn on_screen(element: &Element, visible: Rect) -> bool {
    footprint(element).expanded(element.style.stroke_width * 4.).intersects(visible)
}

/// 画布上这么大的字按多大的字号生成位图。
fn raster_size(font_size: f32, view: &View) -> i32 {
    (font_size * view.factor()).round().clamp(1., MAX_TEXT_RASTER) as i32
}

fn round_stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }
}

/// 键是内容、字号、字体、颜色。
type TextKey = (String, i32, Font, Color);

/// 键是图片 id、位图宽高、是否深色、是否 BGRA。
type PictureCacheKey = (String, u32, u32, bool, bool);

struct CachedPixmap {
    /// 解码失败的是 None，也记下来，不用每帧重试
    pixmap: Option<Arc<Pixmap>>,
    /// 最近一次用到是第几次取用、第几帧
    used: u64,
    frame: u64,
    /// 最近一次画出来有多宽（像素），同一帧画了几处时是最宽的那处
    shown: u32,
    /// 存的是缩小过的
    reduced: bool,
}

impl CachedPixmap {
    fn bytes(&self) -> usize {
        // 小字的位图只有几十字节，条目本身也要算上
        128 + self.pixmap.as_ref().map_or(0, |pixmap| pixmap.data().len())
    }
}

/// 按占用的内存算大小的位图缓存，满了先扔最久没用的。
struct PixmapCache<K> {
    entries: HashMap<K, CachedPixmap>,
    bytes: usize,
    clock: u64,
    frame: u64,
    limits: (usize, usize),
}

impl<K: Clone + Eq + Hash> PixmapCache<K> {
    fn new(limits: (usize, usize)) -> Self {
        Self { entries: HashMap::new(), bytes: 0, clock: 0, frame: 0, limits }
    }

    /// 缩小过的那份不够大时当作没有，要重新生成。
    fn get(&mut self, key: &K, shown: u32) -> Option<Option<Arc<Pixmap>>> {
        let entry = self.entries.get_mut(key)?;
        let shown = if entry.frame == self.frame { shown.max(entry.shown) } else { shown };
        if entry.reduced && entry.pixmap.as_ref().is_some_and(|pixmap| pixmap.width() < shown) {
            return None;
        }
        self.clock += 1;
        (entry.used, entry.frame, entry.shown) = (self.clock, self.frame, shown);
        Some(entry.pixmap.clone())
    }

    /// 不管够不够大都拿来用，并记下要画多宽，后面按这个大小补。
    fn get_any_size(&mut self, key: &K, shown: u32) -> Option<Option<Arc<Pixmap>>> {
        let entry = self.entries.get_mut(key)?;
        let shown = if entry.frame == self.frame { shown.max(entry.shown) } else { shown };
        self.clock += 1;
        (entry.used, entry.frame, entry.shown) = (self.clock, self.frame, shown);
        Some(entry.pixmap.clone())
    }

    fn insert(&mut self, key: K, pixmap: Option<Arc<Pixmap>>, shown: u32) {
        self.clock += 1;
        let entry = CachedPixmap { pixmap, used: self.clock, frame: self.frame, shown, reduced: false };
        self.bytes += entry.bytes();
        if let Some(old) = self.entries.insert(key, entry) {
            self.bytes -= old.bytes();
        }
        if self.bytes > self.limits.0 {
            self.make_room();
        }
    }

    fn make_room(&mut self) {
        let mut oldest: Vec<(u64, K)> = self.entries.iter().map(|(key, entry)| (entry.used, key.clone())).collect();
        oldest.sort_unstable_by_key(|(used, _)| *used);
        // 刚放进来的那个留着
        oldest.pop();
        for (_, key) in oldest {
            // 腾出四分之一再停，不然接下来每放一个都要再排一遍
            if self.bytes <= self.limits.0 / 4 * 3 {
                break;
            }
            let current = self.entries[&key].frame == self.frame;
            if !current || self.bytes > self.limits.1 {
                self.bytes -= self.entries.remove(&key).map_or(0, |entry| entry.bytes());
            }
        }
    }
}

/// 照片只解码一次，画的时候再缩放，也不随深色模式换颜色，所以键里没有大小。
fn photo_key(picture: &Picture, view: &View) -> PictureCacheKey {
    (picture.id.clone(), 0, 0, false, view.bgra)
}

/// 按原来的大小解码照片。
pub fn decode_photo(picture: &Picture, view: &View) -> Option<Pixmap> {
    render_picture(picture, 0, 0, view)
}

/// 把图片变成位图，颜色按 `view` 排好。
fn render_picture(picture: &Picture, width: u32, height: u32, view: &View) -> Option<Pixmap> {
    // 矢量图大多是图表，深色模式下和其他元素一样换颜色；照片不换
    let tone = View { dark: view.dark && picture::is_vector(picture), ..*view };
    let mut pixmap = picture::rasterize(picture, width, height)?;
    if tone.dark || tone.bgra {
        for pixel in pixmap.data_mut().as_chunks_mut::<4>().0.iter_mut() {
            let alpha = pixel[3] as u32;
            if alpha == 0 {
                continue;
            }
            let plain = |value: u8| (value as u32 * 255 / alpha).min(255) as u8;
            let color = tone.color(Color(plain(pixel[0]), plain(pixel[1]), plain(pixel[2])));
            let scaled = |value: u8| (value as u32 * alpha / 255) as u8;
            pixel[..3].copy_from_slice(&[scaled(color.0), scaled(color.1), scaled(color.2)]);
        }
    }
    Some(pixmap)
}

/// 缩到一半大小，直到再缩就比画出来的还小。
fn halved(pixmap: &Pixmap, shown: u32) -> Option<Pixmap> {
    let mut small: Option<Pixmap> = None;
    loop {
        let from = small.as_ref().unwrap_or(pixmap);
        let (width, height) = (from.width() / 2, from.height() / 2);
        if width < shown.max(1) || height == 0 {
            return small;
        }
        let stride = from.width() as usize * 4;
        let source = from.data();
        let mut next = Pixmap::new(width, height)?;
        for (index, pixel) in next.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (index % width as usize, index / width as usize);
            let at = y * 2 * stride + x * 8;
            for (channel, value) in pixel.iter_mut().enumerate() {
                let at = at + channel;
                let sum = source[at] as u32 + source[at + 4] as u32 + source[at + stride] as u32 + source[at + stride + 4] as u32;
                *value = (sum / 4) as u8;
            }
        }
        small = Some(next);
    }
}

pub struct Renderer {
    shapes: HashMap<String, (u64, Arc<Vec<Op>>)>,
    layouts: HashMap<String, (u64, Arc<TextLayout>)>,
    texts: PixmapCache<TextKey>,
    /// 每段字最近一次画的字号，缩放途中靠它找手头已有的那份
    text_sizes: HashMap<(String, Font, Color), i32>,
    /// 这一帧画新的字已经花了多久
    text_time: Duration,
    pictures: PixmapCache<PictureCacheKey>,
    /// 正在缩放：矢量图和字先拉伸手头已有的位图，停下来再按新大小画清楚
    pub hurry: bool,
    /// 照片缩小过、现在不够大时先拉伸，由调用方在后台解码好再换上；导出这类只画一次的不开
    pub defer_photos: bool,
    /// 这一帧有图片或者字是拉伸的
    pub stretched: bool,
    /// 正在画草图，见 [`Renderer::sketch`]
    sketching: bool,
}

impl Default for Renderer {
    fn default() -> Self {
        Self {
            shapes: HashMap::new(),
            layouts: HashMap::new(),
            texts: PixmapCache::new(TEXT_CACHE_BYTES),
            text_sizes: HashMap::new(),
            text_time: Duration::ZERO,
            pictures: PixmapCache::new(PICTURE_CACHE_BYTES),
            hurry: false,
            defer_photos: false,
            stretched: false,
            sketching: false,
        }
    }
}

impl Renderer {
    /// 开始画新的一帧。只有没在这一帧用到的位图才会被优先清掉。
    pub fn begin_frame(&mut self, hurry: bool) {
        self.texts.frame += 1;
        self.pictures.frame += 1;
        self.hurry = hurry;
        self.stretched = false;
        self.text_time = Duration::ZERO;
    }

    fn shape(&mut self, element: &Element) -> Arc<Vec<Op>> {
        let mut hasher = DefaultHasher::new();
        element.hash_shape(&mut hasher);
        let key = hasher.finish();
        if let Some((cached, ops)) = self.shapes.get(&element.id)
            && *cached == key
        {
            return ops.clone();
        }
        let ops = Arc::new(rough::ops(element));
        self.shapes.insert(element.id.clone(), (key, ops.clone()));
        ops
    }

    /// 排版要反复量文字，按内容缓存。
    fn layout(&mut self, element: &Element) -> Arc<TextLayout> {
        let mut hasher = DefaultHasher::new();
        (element.kind, &element.text).hash(&mut hasher);
        for value in [element.width, element.height, element.style.font_size] {
            value.to_bits().hash(&mut hasher);
        }
        (element.style.stroke, element.style.font, element.text_color).hash(&mut hasher);
        (element.style.align, element.style.vertical_align).hash(&mut hasher);
        // 连线上的字跟着线走：两头没动、线换了一条路时大小一样，字也得跟着挪
        if element.kind.is_linear() {
            element.label_at.to_bits().hash(&mut hasher);
            for point in &element.points {
                (point.x.to_bits(), point.y.to_bits()).hash(&mut hasher);
            }
        }
        let key = hasher.finish();
        if let Some((cached, layout)) = self.layouts.get(&element.id)
            && *cached == key
        {
            return layout.clone();
        }
        let layout = Arc::new(layout::layout(element, measure));
        self.layouts.insert(element.id.clone(), (key, layout.clone()));
        layout
    }

    /// 删除的元素不再占缓存。
    pub fn trim(&mut self, elements: &[Element]) {
        if self.shapes.len().max(self.layouts.len()) > elements.len() + SHAPE_CACHE_SLACK {
            let kept: HashSet<&str> = elements.iter().map(|element| element.id.as_str()).collect();
            self.shapes.retain(|id, _| kept.contains(id.as_str()));
            self.layouts.retain(|id, _| kept.contains(id.as_str()));
        }
    }

    /// 画一张很小的草图里的元素：字一律画成淡色的条（缩得太小会糊成黑块），图片只用手头已有的位图，
    /// 没有就留个框。不解码，也不占缓存。
    pub fn sketch(&mut self, target: &mut Pixmap, element: &Element, view: &View) {
        self.sketching = true;
        self.draw(target, element, view, 1.);
        self.sketching = false;
    }

    fn picture(&mut self, picture: &Picture, width: u32, height: u32, view: &View) -> Option<Arc<Pixmap>> {
        let vector = picture::is_vector(picture);
        if self.sketching {
            // 不经过 get：它会记下画出来多宽，草图这么小，照片会被当成够清楚而不再补
            let same = |key: &&PictureCacheKey| key.0 == picture.id && (key.3, key.4) == (view.dark && vector, view.bgra);
            let largest = self.pictures.entries.keys().filter(same).max_by_key(|key| key.1)?;
            return self.pictures.entries[largest].pixmap.clone();
        }
        let shown = width;
        // 位图只解码一次，画的时候再缩放
        let (width, height) = if vector { (width, height) } else { (0, 0) };
        let dark = view.dark && vector;
        let key = (picture.id.clone(), width, height, dark, view.bgra);
        if let Some(cached) = self.pictures.get(&key, shown) {
            return cached;
        }
        if !vector
            && self.defer_photos
            && let Some(cached) = self.pictures.get_any_size(&key, shown)
        {
            self.stretched = true;
            return cached;
        }
        if vector && self.hurry {
            let same = |other: &&PictureCacheKey| other.0 == key.0 && (other.3, other.4) == (key.3, key.4);
            let nearest = self.pictures.entries.keys().filter(same).max_by_key(|other| other.1).cloned();
            if let Some(cached) = nearest.and_then(|other| self.pictures.get(&other, shown)) {
                self.stretched = true;
                return cached;
            }
        }
        if !vector {
            self.shrink_pictures();
        }
        let pixmap = render_picture(picture, width, height, view).map(Arc::new);
        self.pictures.insert(key, pixmap.clone(), shown);
        pixmap
    }

    /// 上一帧看得见、因为缩小过而被拉伸的照片，连同要画多宽。解码用 [`decode_photo`]，可以放到别的线程。
    pub fn photos_to_decode(&self, elements: &[Element], view: &View, (width, height): (u32, u32)) -> Vec<(Picture, u32)> {
        let visible = view.visible(width, height);
        let mut seen = HashSet::new();
        elements
            .iter()
            .filter(|element| element.kind == Kind::Image && on_screen(element, visible))
            .filter_map(|element| element.picture.as_ref())
            .filter(|picture| !picture::is_vector(picture) && seen.insert(picture.id.as_str()))
            .filter_map(|picture| {
                let entry = self.pictures.entries.get(&photo_key(picture, view))?;
                let small = entry.reduced && entry.pixmap.as_ref().is_some_and(|pixmap| pixmap.width() < entry.shown);
                small.then(|| (picture.clone(), entry.shown))
            })
            .collect()
    }

    /// 换上解码好的照片。
    pub fn put_photo(&mut self, picture: &Picture, pixmap: Option<Pixmap>, shown: u32, view: &View) {
        self.shrink_pictures();
        self.pictures.insert(photo_key(picture, view), pixmap.map(Arc::new), shown);
    }

    /// 照片一多就把它们缩到画出来够用的大小，免得一屏缩略图占几百兆，也免得放不下的每帧重新解码。
    fn shrink_pictures(&mut self) {
        if self.pictures.bytes <= PICTURE_CACHE_BYTES.0 / 2 {
            return;
        }
        for (key, entry) in &mut self.pictures.entries {
            let Some(small) = entry.pixmap.as_ref().filter(|_| key.1 == 0).and_then(|pixmap| halved(pixmap, entry.shown)) else {
                continue;
            };
            self.pictures.bytes -= entry.bytes();
            entry.pixmap = Some(Arc::new(small));
            self.pictures.bytes += entry.bytes();
            entry.reduced = true;
        }
    }

    fn text(&mut self, text: &str, size: i32, font: Font, color: Color) -> Arc<Pixmap> {
        let key = (text.to_string(), size, font, color);
        if let Some(Some(pixmap)) = self.texts.get(&key, 0) {
            return pixmap;
        }
        let started = Instant::now();
        let pixmap = Arc::new(tint(&platform::render_text(text, size, font), color));
        self.texts.insert(key, Some(pixmap.clone()), 0);
        self.text_sizes.insert((text.to_string(), font, color), size);
        // 位图早被清掉的字不用再记着字号
        if self.text_sizes.len() > self.texts.entries.len() * 2 + SHAPE_CACHE_SLACK {
            let texts = &self.texts.entries;
            self.text_sizes.retain(|(text, font, color), size| texts.contains_key(&(text.clone(), *size, *font, *color)));
        }
        self.text_time += started.elapsed();
        pixmap
    }

    /// 缩放途中用的字：大小合适的现成就用，差得不多的拿来拉伸，其余的在时间用完之前画新的。
    /// 返回位图和它的字号，时间用完了手头又没有时返回 None。
    fn hurried_text(&mut self, text: &str, size: i32, font: Font, color: Color) -> Option<(Arc<Pixmap>, i32)> {
        if let Some(Some(pixmap)) = self.texts.get(&(text.to_string(), size, font, color), 0) {
            return Some((pixmap, size));
        }
        let late = self.text_time >= HURRY_TEXT_TIME;
        let known = self.text_sizes.get(&(text.to_string(), font, color)).copied().filter(|known| {
            let ratio = size as f32 / *known as f32;
            late || (1. / HURRY_STRETCH..=HURRY_STRETCH).contains(&ratio)
        });
        if let Some(known) = known
            && let Some(Some(pixmap)) = self.texts.get(&(text.to_string(), known, font, color), 0)
        {
            self.stretched = true;
            return Some((pixmap, known));
        }
        if late {
            self.stretched = true;
            return None;
        }
        Some((self.text(text, size, font, color), size))
    }

    /// fade 小于 1 时元素变淡，橡皮擦划过还没松手的元素这样显示。
    pub fn draw(&mut self, target: &mut Pixmap, element: &Element, view: &View, fade: f32) {
        if !on_screen(element, view.visible(target.width(), target.height())) {
            return;
        }
        let alpha = element.style.opacity as f32 / 100. * fade;
        let transform = element_transform(element, view);
        if element.kind == Kind::Image {
            self.draw_picture(target, element, view, transform, alpha);
            return;
        }
        // 连线上写了字：线在字那里断开
        let gap = (element.kind.is_linear() && !element.text.is_empty()).then(|| {
            let area = layout::label_box(element, &self.layout(element), measure);
            Gap::new(target, tiny_skia::Rect::from_xywh(area.x - element.x, area.y - element.y, area.w, area.h)?, transform)
        });
        let gap = gap.flatten();
        for op in self.shape(element).iter() {
            match op {
                Op::Fill { path, color, alpha: own } => {
                    target.fill_path(path, &view.paint(*color, alpha * own), FillRule::Winding, transform, None);
                }
                Op::Stroke { path, color, width, dash } => {
                    let mut stroke = round_stroke(*width);
                    stroke.dash = dash.and_then(|(on, off)| StrokeDash::new(vec![on, off], 0.));
                    target.stroke_path(path, &view.paint(*color, alpha), &stroke, transform, None);
                }
                Op::Shadow { path, alpha: own } => {
                    let own = if view.dark { own * DARK_SHADOW } else { *own };
                    let shadow = view.ui_paint(Color(0, 0, 0), (alpha * own * 255.).round() as u8);
                    target.fill_path(path, &shadow, FillRule::Winding, transform, None);
                }
                Op::Paper { path, color, height, light } => {
                    let paper = view.paper(*color, *height, light, alpha);
                    target.fill_path(path, &paper, FillRule::Winding, transform, None);
                }
            }
        }
        if let Some(gap) = gap {
            gap.restore(target);
        }
        // 评论不画在画布上
        if element.kind != Kind::Comment {
            self.draw_text(target, element, view, transform, alpha, None);
        }
        if element.kind == Kind::Sticky {
            self.draw_date(target, element, view, transform, alpha);
        }
    }

    /// 一行文字。face 是字体、字号和画布上的颜色（还没按深色模式换算），
    /// origin 是这一行左上角相对元素 x、y 的位置。
    #[allow(clippy::too_many_arguments)]
    fn draw_line(
        &mut self,
        target: &mut Pixmap,
        element: &Element,
        content: &str,
        (font, font_size, color): (Font, f32, Color),
        origin: Vec2,
        view: &View,
        transform: Transform,
        alpha: f32,
        mask: Option<&Mask>,
    ) {
        let content = content.trim_end();
        if content.is_empty() {
            return;
        }
        let factor = view.factor();
        let wanted = font_size * factor;
        let size = raster_size(font_size, view);
        let shown = if self.sketching {
            None
        } else if self.hurry {
            self.hurried_text(content, size, font, view.color(color))
        } else {
            Some((self.text(content, size, font, view.color(color)), size))
        };
        let Some((pixmap, size)) = shown else {
            let (width, height) = measure(content, font_size, font);
            if let Some(bar) = tiny_skia::Rect::from_xywh(origin.x, origin.y + height * 0.3, width, height * 0.4) {
                target.fill_rect(bar, &view.paint(color, alpha * TEXT_BAR_ALPHA), transform, mask);
            }
            return;
        };
        let stretch = wanted / size as f32;
        let exact = element.angle == 0. && (stretch - 1.).abs() < 0.02;
        let (transform, quality) = if exact {
            // 没有旋转和拉伸时对齐到整数像素，字不会发虚
            let origin = view.device(vec2(element.x, element.y) + origin);
            (Transform::from_translate(origin.x.round(), origin.y.round()), FilterQuality::Nearest)
        } else {
            let placed = transform.pre_translate(origin.x, origin.y);
            (placed.pre_scale(stretch / factor, stretch / factor), FilterQuality::Bilinear)
        };
        let paint = PixmapPaint {
            opacity: alpha,
            quality,
            ..Default::default()
        };
        target.draw_pixmap(0, 0, pixmap.as_ref().as_ref(), &paint, transform, mask);
    }

    /// 文字元素的内容、形状和便签里的文字、画框的名称，一行一张字形位图。
    fn draw_text(&mut self, target: &mut Pixmap, element: &Element, view: &View, transform: Transform, alpha: f32, mask: Option<&Mask>) {
        if element.text.is_empty() {
            return;
        }
        let layout = self.layout(element);
        let face = (layout.font, layout.font_size, layout.color);
        for line in &layout.lines {
            let content = &element.text[line.range.clone()];
            self.draw_line(target, element, content, face, line.origin, view, transform, alpha, mask);
        }
    }

    /// 便签右下角和评论卡片里的日期。
    fn draw_date(&mut self, target: &mut Pixmap, element: &Element, view: &View, transform: Transform, alpha: f32) {
        let Some(origin) = layout::date_origin(element, measure) else {
            return;
        };
        let color = match element.kind {
            Kind::Sticky => element.style.stroke,
            _ => Color::BLACK,
        };
        let face = (element.style.font, layout::DATE_SIZE, color);
        self.draw_line(target, element, &element.date, face, origin, view, transform, alpha * DATE_ALPHA, None);
    }

    /// 套索圈出来的范围：虚线描边，里面淡淡地填一层。
    pub fn draw_lasso(&self, target: &mut Pixmap, points: &[Vec2], view: &View, accent: Color) {
        let points: Vec<Vec2> = points.iter().map(|point| view.device(*point)).collect();
        let Some(path) = polygon_path(&points) else {
            return;
        };
        let fill = view.ui_paint(accent, LASSO_FILL_ALPHA);
        target.fill_path(&path, &fill, FillRule::EvenOdd, Transform::identity(), None);
        let mut stroke = round_stroke(1.5 * view.scale);
        stroke.dash = StrokeDash::new(vec![5. * view.scale, 4. * view.scale], 0.);
        target.stroke_path(&path, &view.ui_paint(accent, 255), &stroke, Transform::identity(), None);
    }

    /// 激光笔的轨迹：像画笔一样连成一条实心的线，越旧的地方越细，到头收成一个尖。
    /// 每个点带一个 0 到 1 的强度，刚画的是 1。
    pub fn draw_laser(&self, target: &mut Pixmap, trail: &[(Vec2, f32)], view: &View) {
        let trail: Vec<(Vec2, f32)> = trail.iter().map(|(point, strength)| (view.device(*point), *strength)).collect();
        let (dots, joins) = laser_shape(&trail, LASER_WIDTH * view.scale);
        let paint = view.ui_paint(LASER_COLOR, 255);
        let mut circles = PathBuilder::new();
        for (center, radius) in &dots {
            circles.push_circle(center.x, center.y, *radius);
        }
        if let Some(path) = circles.finish() {
            target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        for corners in &joins {
            if let Some(path) = polygon_path(corners) {
                target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
    }

    fn draw_picture(&mut self, target: &mut Pixmap, element: &Element, view: &View, transform: Transform, alpha: f32) {
        let factor = view.factor();
        // 裁剪过的图片：整张图按没裁剪时的大小准备，只画露出来的那一块
        let crop = element.crop.unwrap_or(Rect { x: 0., y: 0., w: 1., h: 1. });
        let whole = vec2(element.width / crop.w, element.height / crop.h);
        let longest = (whole.x.max(whole.y) * factor).max(1.);
        let shrink = (PICTURE_MAX_EDGE / longest).min(1.);
        let pixels = |extent: f32| (extent * factor * shrink).round().max(1.) as u32;
        let pixmap = element
            .picture
            .as_ref()
            .and_then(|picture| self.picture(picture, pixels(whole.x), pixels(whole.y), view));
        let Some(pixmap) = pixmap else {
            // 解码不了的图片画一个带对角线的框，位置和大小还在
            let (w, h) = (element.width, element.height);
            let mut builder = PathBuilder::new();
            if let Some(rect) = tiny_skia::Rect::from_xywh(0., 0., w, h) {
                builder.push_rect(rect);
            }
            builder.move_to(0., 0.);
            builder.line_to(w, h);
            if let Some(path) = builder.finish() {
                target.stroke_path(&path, &view.paint(PLACEHOLDER_COLOR, alpha), &round_stroke(1.), transform, None);
            }
            return;
        };
        let transform = match element.flip {
            (false, false) => transform,
            (x, y) => {
                let side = |flipped: bool, extent: f32| if flipped { (extent, -1.) } else { (0., 1.) };
                let ((left, across), (top, down)) = (side(x, element.width), side(y, element.height));
                transform.pre_translate(left, top).pre_scale(across, down)
            }
        };
        let scale = (whole.x / pixmap.width() as f32, whole.y / pixmap.height() as f32);
        if element.crop.is_some() {
            let placed = Transform::from_row(scale.0, 0., 0., scale.1, -crop.x * whole.x, -crop.y * whole.y);
            let paint = Paint {
                shader: Pattern::new(pixmap.as_ref().as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, alpha, placed),
                ..Default::default()
            };
            if let Some(shown) = tiny_skia::Rect::from_xywh(0., 0., element.width, element.height) {
                target.fill_rect(shown, &paint, transform, None);
            }
            return;
        }
        let paint = PixmapPaint {
            opacity: alpha,
            quality: FilterQuality::Bilinear,
            ..Default::default()
        };
        target.draw_pixmap(0, 0, pixmap.as_ref().as_ref(), &paint, transform.pre_scale(scale.0, scale.1), None);
    }

    /// 连线靠近一个形状时的定位标识：描出形状的轮廓，四边中点各一个圆点，
    /// 连线会落在 active 这个点上。
    pub fn draw_anchors(&self, target: &mut Pixmap, element: &Element, active: Option<Vec2>, view: &View, accent: Color) {
        let origin = vec2(element.x, element.y);
        let center = element.center();
        let outline: Vec<Vec2> = if element.kind.is_shape() || element.kind == Kind::Sticky {
            element.outline().into_iter().map(|point| point + origin).collect()
        } else {
            element.bounds().corners().to_vec()
        };
        let outline: Vec<Vec2> = outline
            .into_iter()
            .map(|point| view.device(point.rotated_around(center, element.angle)))
            .collect();
        if let Some(path) = polygon_path(&outline) {
            let paint = view.ui_paint(accent, ANCHOR_OUTLINE_ALPHA);
            target.stroke_path(&path, &paint, &round_stroke(2. * view.scale), Transform::identity(), None);
        }
        let stroke = round_stroke(1.5 * view.scale);
        let mut dot = |point: Vec2, radius: f32, fill: Color| {
            let point = view.device(point);
            let mut builder = PathBuilder::new();
            builder.push_circle(point.x, point.y, radius * view.scale);
            if let Some(path) = builder.finish() {
                target.fill_path(&path, &view.ui_paint(fill, 255), FillRule::Winding, Transform::identity(), None);
                target.stroke_path(&path, &view.ui_paint(accent, 255), &stroke, Transform::identity(), None);
            }
        };
        for anchor in element.anchors() {
            dot(anchor, ANCHOR_RADIUS, Color::WHITE);
        }
        if let Some(active) = active {
            dot(active, ANCHOR_ACTIVE_RADIUS, accent);
        }
    }

    /// 选中框。只选一个时带手柄，hovered 是鼠标停着的那个手柄。
    pub fn draw_selection(&self, target: &mut Pixmap, element: &Element, view: &View, accent: Color, with_handles: bool, hovered: Option<Handle>) {
        let zoom = view.camera.zoom;
        let two_points = element.kind.is_linear() && element.points.len() == 2;
        let outline = view.ui_paint(accent, 255);
        let stroke = round_stroke(view.scale);
        // 两点的线平时只画端点上的手柄；锁定时没有手柄，画个框才看得出选中了
        if !two_points || element.locked {
            let frame = element.bounds().expanded(SELECTION_PADDING / zoom);
            let center = frame.center();
            let place = |corner: Vec2| view.device(corner.rotated_around(center, element.angle));
            let corners = frame.corners().map(|corner| if element.angle == 0. { crisp(place(corner)) } else { place(corner) });
            if let Some(path) = polygon_path(&corners) {
                target.stroke_path(&path, &outline, &stroke, Transform::identity(), None);
            }
        }
        if !with_handles {
            return;
        }
        // 取整：中心在像素中间，边也就落在像素中间，1 像素的描边不发虚
        let half = (HANDLE_SIZE * view.scale / 2.).round();
        // 手柄里面填画布的底色，深色界面下不会是一块块刺眼的白
        let fill = view.ui_paint(view.color(CANVAS_BACKGROUND), 255);
        let label = (element.kind.is_linear() && !element.text.is_empty()).then(|| layout::label_box(element, &layout::layout(element, measure), measure));
        for (handle, position) in handles_beside(element, zoom, label) {
            let center = crisp(view.device(position));
            let mut builder = PathBuilder::new();
            match handle {
                // 圆角小方块，比直角的柔和
                Handle::Resize(..) => push_rounded_square(&mut builder, center, half, HANDLE_RADIUS * view.scale),
                Handle::Rotate | Handle::Point(_) => builder.push_circle(center.x, center.y, half),
                Handle::Segment(index, _) => {
                    Self::draw_segment_handle(target, center, half, element.fixed.contains(&index), hovered == Some(handle), view, accent);
                    continue;
                }
                Handle::Insert(_) => {
                    Self::draw_segment_handle(target, center, half, false, hovered == Some(handle), view, accent);
                    continue;
                }
            }
            let Some(path) = builder.finish() else {
                continue;
            };
            // 手柄跟着元素一起转
            let turn = Transform::from_rotate_at(element.angle.to_degrees(), center.x, center.y);
            target.fill_path(&path, &fill, FillRule::Winding, turn, None);
            target.stroke_path(&path, &outline, &stroke, turn, None);
        }
    }

    /// 折线段中间的圆点：没固定的淡一些，固定了的实心；鼠标停在上面时外面多一圈光晕。
    fn draw_segment_handle(target: &mut Pixmap, center: Vec2, radius: f32, fixed: bool, hovered: bool, view: &View, accent: Color) {
        let circle = |radius: f32| {
            let mut builder = PathBuilder::new();
            builder.push_circle(center.x, center.y, radius);
            builder.finish()
        };
        if hovered
            && let Some(path) = circle(radius * SEGMENT_HALO)
        {
            target.fill_path(&path, &view.ui_paint(accent, SEGMENT_HALO_ALPHA), FillRule::Winding, Transform::identity(), None);
        }
        let Some(path) = circle(radius) else {
            return;
        };
        let (fill, outline) = if fixed {
            (view.ui_paint(accent, 255), view.ui_paint(accent, 255))
        } else {
            (view.ui_paint(view.color(CANVAS_BACKGROUND), 255), view.ui_paint(accent, SEGMENT_FREE_ALPHA))
        };
        target.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
        target.stroke_path(&path, &outline, &round_stroke(view.scale), Transform::identity(), None);
    }

    /// 查找到的字底下铺一层颜色，像荧光笔：quads 是每一块的四个角（画布坐标）。
    /// 先铺颜色，再把元素的字重画在上面，只画在颜色范围里，别处的字不会描两遍变粗。
    /// current 是当前那一个，用橙色，其余用黄色。
    pub fn draw_highlights(&mut self, target: &mut Pixmap, element: &Element, quads: &[[Vec2; 4]], view: &View, current: bool) {
        let color = match (view.dark, current) {
            (false, false) => FIND_COLOR,
            (false, true) => FIND_CURRENT_COLOR,
            (true, false) => FIND_COLOR_DARK,
            (true, true) => FIND_CURRENT_COLOR_DARK,
        };
        self.draw_text_marks(target, element, quads, view, color);
    }

    /// 编辑文字时选中的部分：铺上选区底色，字重新画在上面。
    pub fn draw_text_selection(&mut self, target: &mut Pixmap, element: &Element, quads: &[[Vec2; 4]], view: &View) {
        let color = if view.dark { SELECTED_TEXT_COLOR_DARK } else { SELECTED_TEXT_COLOR };
        self.draw_text_marks(target, element, quads, view, color);
    }

    /// 在 quads 盖住的地方铺不透明的 color，再把这些地方的字重画一遍，字不会被底色盖住。
    fn draw_text_marks(&mut self, target: &mut Pixmap, element: &Element, quads: &[[Vec2; 4]], view: &View, color: Color) {
        let paths: Vec<_> = quads.iter().filter_map(|quad| polygon_path(&quad.map(|corner| view.device(corner)))).collect();
        for path in &paths {
            target.fill_path(path, &view.ui_paint(color, 255), FillRule::Winding, Transform::identity(), None);
        }
        let join = |a: tiny_skia::Rect, b: tiny_skia::Rect| {
            tiny_skia::Rect::from_ltrb(a.left().min(b.left()), a.top().min(b.top()), a.right().max(b.right()), a.bottom().max(b.bottom())).unwrap_or(a)
        };
        let covered = paths.iter().map(tiny_skia::Path::bounds).reduce(join);
        let Some(area) = covered.and_then(|bounds| PixelArea::covering(target, bounds)).filter(|_| element.kind != Kind::Comment) else {
            return;
        };
        // 只开颜色那么大的一小块来画字
        let (Some(mut words), Some(mut mask)) = (Pixmap::new(area.w, area.h), Mask::new(area.w, area.h)) else {
            return;
        };
        for path in &paths {
            mask.fill_path(path, FillRule::Winding, true, Transform::from_translate(-(area.x as f32), -(area.y as f32)));
        }
        let corner = vec2(area.x as f32, area.y as f32) * (1. / view.factor());
        let near = View { camera: Camera { scroll: view.camera.scroll - corner, ..view.camera }, ..*view };
        let alpha = element.style.opacity as f32 / 100.;
        self.draw_text(&mut words, element, &near, element_transform(element, &near), alpha, Some(&mask));
        target.draw_pixmap(area.x as i32, area.y as i32, words.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }

    /// 框选的矩形，或者多选时围住全部元素的虚线框。
    pub fn draw_frame(&self, target: &mut Pixmap, frame: Rect, view: &View, accent: Color, filled: bool) {
        let corners = frame.corners().map(|corner| crisp(view.device(corner)));
        let Some(path) = polygon_path(&corners) else {
            return;
        };
        let mut stroke = round_stroke(view.scale);
        if filled {
            let fill = view.ui_paint(accent, MARQUEE_FILL_ALPHA);
            target.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
        } else {
            stroke.dash = StrokeDash::new(vec![4. * view.scale, 4. * view.scale], 0.);
        }
        target.stroke_path(&path, &view.ui_paint(accent, 255), &stroke, Transform::identity(), None);
    }

    /// 文字光标。from 和 to 是画布坐标。
    pub fn draw_caret(&self, target: &mut Pixmap, from: Vec2, to: Vec2, view: &View, color: Color) {
        let (from, to) = (view.device(from), view.device(to));
        let mut builder = PathBuilder::new();
        builder.move_to(from.x, from.y);
        builder.line_to(to.x, to.y);
        if let Some(path) = builder.finish() {
            let stroke = Stroke {
                width: (1.5 * view.scale).max(1.),
                ..Default::default()
            };
            target.stroke_path(&path, &view.paint(color, 1.), &stroke, Transform::identity(), None);
        }
    }
}

/// 位图里的一块，单位是像素。
#[derive(Clone, Copy)]
struct PixelArea {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl PixelArea {
    /// 盖住 bounds 的那些像素，超出位图的不算；全在外面时是 None。
    fn covering(target: &Pixmap, bounds: tiny_skia::Rect) -> Option<Self> {
        let edge = |value: f32, limit: u32| value.clamp(0., limit as f32) as u32;
        let (x, y) = (edge(bounds.left().floor(), target.width()), edge(bounds.top().floor(), target.height()));
        let (right, bottom) = (edge(bounds.right().ceil(), target.width()), edge(bounds.bottom().ceil(), target.height()));
        (right > x && bottom > y).then(|| Self { x, y, w: right - x, h: bottom - y })
    }

    /// 每一行在位图数据里的范围。
    fn rows(self, target: &Pixmap) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
        let width = target.width() as usize;
        (self.y..self.y + self.h).map(move |y| {
            let start = (y as usize * width + self.x as usize) * 4;
            start..start + self.w as usize * 4
        })
    }
}

/// 连线在字那里断开：先记下字底下原来的画面，画完线再把那一块还原。
/// 只动字那么大的一块，不用给每条线准备一张整屏的遮罩。
struct Gap {
    area: PixelArea,
    mask: Mask,
    backdrop: Vec<u8>,
}

impl Gap {
    fn new(target: &Pixmap, label: tiny_skia::Rect, transform: Transform) -> Option<Self> {
        let path = PathBuilder::from_rect(label).transform(transform)?;
        let area = PixelArea::covering(target, path.bounds())?;
        let mut mask = Mask::new(area.w, area.h)?;
        mask.fill_path(&path, FillRule::Winding, true, Transform::from_translate(-(area.x as f32), -(area.y as f32)));
        let mut backdrop = Vec::with_capacity(area.w as usize * area.h as usize * 4);
        for row in area.rows(target) {
            backdrop.extend_from_slice(&target.data()[row]);
        }
        Some(Self { area, mask, backdrop })
    }

    fn restore(self, target: &mut Pixmap) {
        let old = self.backdrop.as_chunks::<4>().0;
        let mut pixels = old.iter().zip(self.mask.data());
        for row in self.area.rows(target) {
            for (pixel, (old, coverage)) in target.data_mut()[row].as_chunks_mut::<4>().0.iter_mut().zip(&mut pixels) {
                let coverage = *coverage as u32;
                for (value, old) in pixel.iter_mut().zip(old) {
                    *value = ((*old as u32 * coverage + *value as u32 * (255 - coverage) + 127) / 255) as u8;
                }
            }
        }
    }
}

/// 一像素宽的线画在像素中心才不会糊成两行。
/// 以 center 为中心、边长 half 的两倍、圆角半径 radius 的方块。
fn push_rounded_square(builder: &mut PathBuilder, center: Vec2, half: f32, radius: f32) {
    let radius = radius.min(half);
    let (left, top, right, bottom) = (center.x - half, center.y - half, center.x + half, center.y + half);
    // 四分之一圆用三次曲线逼近
    let k = radius * 0.552_284_8;
    builder.move_to(left + radius, top);
    builder.line_to(right - radius, top);
    builder.cubic_to(right - radius + k, top, right, top + radius - k, right, top + radius);
    builder.line_to(right, bottom - radius);
    builder.cubic_to(right, bottom - radius + k, right - radius + k, bottom, right - radius, bottom);
    builder.line_to(left + radius, bottom);
    builder.cubic_to(left + radius - k, bottom, left, bottom - radius + k, left, bottom - radius);
    builder.line_to(left, top + radius);
    builder.cubic_to(left, top + radius - k, left + radius - k, top, left + radius, top);
    builder.close();
}

fn crisp(point: Vec2) -> Vec2 {
    vec2(point.x.floor() + 0.5, point.y.floor() + 0.5)
}

fn polygon_path(points: &[Vec2]) -> Option<tiny_skia::Path> {
    let mut builder = PathBuilder::new();
    let first = points.first()?;
    builder.move_to(first.x, first.y);
    for point in &points[1..] {
        builder.line_to(point.x, point.y);
    }
    builder.close();
    builder.finish()
}

/// 把灰度字形染成预乘的彩色位图。
fn tint(mask: &TextMask, color: Color) -> Pixmap {
    let mut pixmap = Pixmap::new(mask.width.max(1), mask.height.max(1)).expect("size is at least one pixel");
    if mask.coverage.len() == pixmap.data().len() / 4 {
        for (pixel, coverage) in pixmap.data_mut().as_chunks_mut::<4>().0.iter_mut().zip(&mask.coverage) {
            let scaled = |value: u8| (value as u32 * *coverage as u32 / 255) as u8;
            pixel.copy_from_slice(&[scaled(color.0), scaled(color.1), scaled(color.2), *coverage]);
        }
    }
    pixmap
}

/// 一个元素画出来占的范围，包括画框上方的名称和便签的影子。
pub fn footprint(element: &Element) -> Rect {
    let area = element.aabb();
    match element.kind {
        Kind::Frame => area.union(element.label_area()),
        Kind::Sticky => area.expanded(STICKY_SHADOW_REACH),
        Kind::Image => area,
        Kind::Comment => area.expanded(1.),
        kind if kind.is_linear() && !element.text.is_empty() => {
            let label = layout::label_box(element, &layout::layout(element, measure), measure);
            area.expanded(element.style.stroke_width).union(label)
        }
        _ => area.expanded(element.style.stroke_width),
    }
}

/// 所有元素在画布上占的范围。
pub fn extent<'a>(elements: impl IntoIterator<Item = &'a Element>) -> Option<Rect> {
    elements.into_iter().map(footprint).reduce(Rect::union)
}

/// 导出时画面的范围，四周留边。
pub fn export_area(elements: &[&Element]) -> Option<Rect> {
    Some(extent(elements.iter().copied())?.expanded(EXPORT_PADDING))
}

/// 导出图片：浅色、RGBA，四周留边。background 为 false 时底是透明的。画布为空时返回 None。
pub fn export(renderer: &mut Renderer, elements: &[&Element], scale: f32, background: bool) -> Option<Pixmap> {
    export_toned(renderer, elements, scale, background, false)
}

/// 同 `export`，`dark` 时按深色主题的颜色画（首页深色下的缩略图）
pub fn export_toned(renderer: &mut Renderer, elements: &[&Element], scale: f32, background: bool, dark: bool) -> Option<Pixmap> {
    export_with_format(renderer, elements, scale, background, dark, false)
}

/// 直接输出 BGRA 通道顺序的预乘位图，供 GPUI `RenderImage` 零拷贝使用（省掉整帧通道交换）。
pub fn export_bgra(renderer: &mut Renderer, elements: &[&Element], scale: f32, background: bool, dark: bool) -> Option<Pixmap> {
    export_with_format(renderer, elements, scale, background, dark, true)
}

/// 只画一块：`from` 的左上角对着图片的左上角，`scale` 是画布上一个单位占几个像素，`size` 是图片的像素宽高。
/// 透明底、BGRA 预乘。
pub fn export_region_bgra(elements: &[Element], from: Rect, scale: f32, size: (u32, u32), dark: bool) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(size.0, size.1)?;
    let camera = Camera { scroll: vec2(-from.x, -from.y), zoom: 1. };
    let view = View { camera, scale, dark, bgra: true };
    let mut renderer = Renderer::default();
    for element in elements {
        renderer.draw(&mut pixmap, element, &view, 1.);
    }
    Some(pixmap)
}

/// 导出时真正用的倍率：画布太大时压低，免得图片大到存不下。
fn export_scale(area: Rect, scale: f32) -> f32 {
    scale.min(EXPORT_MAX_EDGE / area.w.max(area.h))
}

/// 按 scale 导出这块范围，图片有多少像素宽、多少像素高。
pub fn export_size(area: Rect, scale: f32) -> (u32, u32) {
    let scale = export_scale(area, scale);
    let pixels = |length: f32| (length * scale).ceil().clamp(1., EXPORT_MAX_EDGE) as u32;
    (pixels(area.w), pixels(area.h))
}

/// 同 `export`，只画 `area` 这一块。
pub fn export_page(renderer: &mut Renderer, elements: &[&Element], area: Rect, scale: f32, background: bool) -> Option<Pixmap> {
    export_area_with_format(renderer, elements, area, scale, background, false, false)
}

fn export_with_format(
    renderer: &mut Renderer,
    elements: &[&Element],
    scale: f32,
    background: bool,
    dark: bool,
    bgra: bool,
) -> Option<Pixmap> {
    export_area_with_format(renderer, elements, export_area(elements)?, scale, background, dark, bgra)
}

fn export_area_with_format(
    renderer: &mut Renderer,
    elements: &[&Element],
    area: Rect,
    scale: f32,
    background: bool,
    dark: bool,
    bgra: bool,
) -> Option<Pixmap> {
    let (width, height) = export_size(area, scale);
    let scale = export_scale(area, scale);
    let mut pixmap = Pixmap::new(width, height)?;
    let view = View {
        camera: Camera {
            scroll: vec2(-area.x, -area.y),
            zoom: 1.,
        },
        scale,
        dark,
        bgra,
    };
    if background {
        view.clear(&mut pixmap);
    }
    for element in elements {
        renderer.draw(&mut pixmap, element, &view, 1.);
    }
    Some(pixmap)
}

/// 激光轨迹的形状：`trail` 是一笔的采样点（已换成要画的坐标）和各点的浓淡（1 最新、0 消失），`width` 是最新处的粗细。
/// 先和画笔一样把采样点磨圆（每个点当控制点，线从相邻两点的中间穿过），越旧越细；
/// 返回每个采样点一个圆（拐弯处和两头补圆）和相邻两圆之间连起来的梯形。白板画进位图，演示模式交给 GPUI 画矢量
pub fn laser_shape(trail: &[(Vec2, f32)], width: f32) -> (Vec<(Vec2, f32)>, Vec<[Vec2; 4]>) {
    let trail: Vec<(Vec2, f32)> = trail.iter().copied().filter(|(_, strength)| *strength > 0.).collect();
    let Some(&(first, strength)) = trail.first() else {
        return (Vec::new(), Vec::new());
    };
    let mut samples = vec![(first, strength)];
    for index in 1..trail.len().saturating_sub(1) {
        let (from, control, to) = (trail[index - 1], trail[index], trail[index + 1]);
        let (enter, leave) = (from.0.lerp(control.0, 0.5), control.0.lerp(to.0, 0.5));
        for step in 1..=LASER_STEPS {
            let t = step as f32 / LASER_STEPS as f32;
            let point = enter.lerp(control.0, t).lerp(control.0.lerp(leave, t), t);
            let strength = (from.1 + control.1) / 2. * (1. - t) + (control.1 + to.1) / 2. * t;
            samples.push((point, strength));
        }
    }
    if let [.., last] = trail.as_slice() {
        samples.push(*last);
    }
    let half = |strength: f32| width / 2. * strength.clamp(0., 1.).powf(LASER_TAPER);
    let dots = samples.iter().map(|(point, strength)| (*point, half(*strength).max(0.05))).collect();
    let mut joins = Vec::with_capacity(samples.len());
    for pair in samples.windows(2) {
        let ((from, a), (to, b)) = (pair[0], pair[1]);
        let along = to - from;
        let length = along.length();
        if length <= 0. {
            continue;
        }
        let normal = vec2(-along.y, along.x) * (1. / length);
        joins.push([from + normal * half(a), to + normal * half(b), to - normal * half(b), from - normal * half(a)]);
    }
    (dots, joins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::tests::element;
    use crate::whiteboard::core::model::{FillStyle, StrokeStyle};

    const LIGHT: View = View {
        camera: Camera {
            scroll: Vec2 { x: 0., y: 0. },
            zoom: 1.,
        },
        scale: 1.,
        dark: false,
        bgra: false,
    };

    fn pixel(pixmap: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let color = pixmap.pixel(x, y).unwrap();
        [color.red(), color.green(), color.blue(), color.alpha()]
    }

    fn canvas(view: &View) -> Pixmap {
        let mut pixmap = Pixmap::new(200, 120).unwrap();
        view.clear(&mut pixmap);
        pixmap
    }

    fn clean(kind: Kind, x: f32, y: f32, w: f32, h: f32) -> Element {
        let mut shape = element(kind, x, y, w, h);
        shape.style.roughness = 0;
        shape.style.round = false;
        shape
    }

    #[test]
    fn pictures_show_the_cropped_part_and_can_be_flipped() {
        // 左半红、右半蓝
        let halves = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="20" height="20" fill="#f00"/><rect x="20" width="20" height="20" fill="#00f"/></svg>"##;
        let mut image = element(Kind::Image, 20., 20., 80., 40.);
        image.picture = picture::from_bytes(halves.as_bytes().to_vec()).map(|(picture, _)| picture);
        let sides = |image: &Element| {
            let mut pixmap = canvas(&LIGHT);
            let mut renderer = Renderer::default();
            renderer.begin_frame(false);
            renderer.draw(&mut pixmap, image, &LIGHT, 1.);
            [pixel(&pixmap, 30, 40), pixel(&pixmap, 90, 40)]
        };
        let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        assert_eq!(sides(&image), [red, blue]);
        image.flip = (true, false);
        assert_eq!(sides(&image), [blue, red]);
        image.crop = Some(Rect { x: 0.5, y: 0., w: 0.5, h: 1. });
        assert_eq!(sides(&image), [blue, blue]);
    }

    #[test]
    fn the_gap_for_a_label_leaves_what_was_behind_the_line() {
        // 透明底和有底色时，字那一块都和没画线时一模一样；离字远的地方线还在
        let mut line = Element::new(Kind::Arrow, "l".into(), 1, crate::whiteboard::core::model::Style { opacity: 60, ..Default::default() }, vec2(20., 60.));
        line.points = vec![vec2(0., 0.), vec2(300., 0.)];
        line.refresh_size();
        line.text = "Yes".into();
        for scale in [1., 1.5] {
            let view = View { camera: Camera::default(), scale, dark: false, bgra: false };
            for fill in [tiny_skia::Color::TRANSPARENT, tiny_skia::Color::from_rgba8(90, 160, 220, 255)] {
                let mut before = Pixmap::new(520, 180).unwrap();
                before.fill(fill);
                let mut after = before.clone();
                Renderer::default().draw(&mut after, &line, &view, 1.);
                let label = layout::label_box(&line, &layout::layout(&line, measure), measure);
                let y = (60. * scale) as u32;
                let left = (label.x * scale).ceil() as u32 + 1;
                assert_eq!(after.pixel(left, y), before.pixel(left, y));
                assert_ne!(after.pixel((60. * scale) as u32, y), before.pixel((60. * scale) as u32, y));
            }
        }
    }

    #[test]
    fn pixmap_cache_stays_within_its_budget_but_keeps_what_the_frame_uses() {
        let pixmap = || Some(Arc::new(Pixmap::new(16, 16).unwrap()));
        let one = 128 + 16 * 16 * 4;
        let mut cache = PixmapCache::new((one * 4, one * 8));
        for n in 0..4 {
            cache.insert(n, pixmap(), 0);
        }
        // 新的一帧用到了 0，挤掉的是没用到的
        cache.frame += 1;
        assert!(cache.get(&0, 0).is_some());
        cache.insert(4, pixmap(), 0);
        assert!(cache.get(&0, 0).is_some() && cache.get(&4, 0).is_some());
        assert!(cache.get(&1, 0).is_none());
        // 一帧里要用的比平时的上限多，先都留着
        cache.frame += 1;
        for n in 10..17 {
            cache.insert(n, pixmap(), 0);
        }
        assert!((10..17).all(|n| cache.get(&n, 0).is_some()));
        // 再多也不超过硬上限
        for n in 20..60 {
            cache.insert(n, pixmap(), 0);
            assert!(cache.bytes <= one * 8, "{}", cache.bytes);
        }
        assert_eq!(cache.bytes, cache.entries.values().map(CachedPixmap::bytes).sum::<usize>());
    }

    #[test]
    fn halving_stops_before_the_picture_gets_smaller_than_shown() {
        let mut big = Pixmap::new(400, 200).unwrap();
        big.fill(tiny_skia::Color::from_rgba8(200, 100, 50, 255));
        let small = halved(&big, 90).unwrap();
        assert_eq!((small.width(), small.height()), (100, 50));
        assert_eq!(small.pixel(99, 49), big.pixel(0, 0));
        assert!(halved(&big, 201).is_none());
        // 缩小过的那份不够大了，要重新解码
        let mut cache = PixmapCache::new(PICTURE_CACHE_BYTES);
        cache.insert(1, Some(Arc::new(small)), 90);
        cache.entries.get_mut(&1).unwrap().reduced = true;
        assert!(cache.get(&1, 100).is_some());
        assert!(cache.get(&1, 101).is_none());
    }

    #[test]
    fn measured_sizes_match_the_system_after_the_cache_turns_over() {
        for n in 0..MEASURE_CACHE_LIMIT + 10 {
            measure(&n.to_string(), 20., Font::Normal);
        }
        for text in ["0", "8200", "中文 mixed"] {
            for _ in 0..2 {
                let (width, height) = platform::measure_text(text, 20, Font::Normal);
                assert_eq!(measure(text, 20., Font::Normal), (width as f32, height as f32));
            }
        }
    }

    #[test]
    fn camera_round_trips_and_zooms_around_the_anchor() {
        let camera = Camera {
            scroll: vec2(30., -10.),
            zoom: 2.,
        };
        let point = vec2(12., 34.);
        assert_eq!(camera.to_scene(camera.to_screen(point)), point);
        let anchor = vec2(100., 80.);
        let zoomed = camera.zoomed_at(anchor, 0.5);
        let (before, after) = (camera.to_scene(anchor), zoomed.to_scene(anchor));
        assert!((before - after).length() < 0.001);
    }

    #[test]
    fn dark_mode_matches_the_excalidraw_filter() {
        let dark = View { dark: true, ..LIGHT };
        assert_eq!(dark.color(Color::WHITE), Color(0x12, 0x12, 0x12));
        let stroke = dark.color(Color::BLACK);
        assert!(stroke.0 > 200 && stroke.1 > 200 && stroke.2 > 200);
        assert_eq!(LIGHT.color(Color(1, 2, 3)), Color(1, 2, 3));
        let swapped = View { bgra: true, ..LIGHT };
        assert_eq!(swapped.color(Color(1, 2, 3)), Color(3, 2, 1));
    }

    #[test]
    fn outline_is_drawn_and_the_inside_stays_empty() {
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw(&mut pixmap, &clean(Kind::Rectangle, 20., 20., 100., 60.), &LIGHT, 1.);
        assert_eq!(pixel(&pixmap, 20, 50), [0x1e, 0x1e, 0x1e, 255]);
        assert_eq!(pixel(&pixmap, 70, 50), [255, 255, 255, 255]);
    }

    #[test]
    fn solid_fill_covers_the_inside() {
        let mut shape = clean(Kind::Ellipse, 20., 20., 100., 60.);
        shape.style.background = Some(Color(0xff, 0xc9, 0xc9));
        shape.style.fill = FillStyle::Solid;
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw(&mut pixmap, &shape, &LIGHT, 1.);
        assert_eq!(pixel(&pixmap, 70, 50), [0xff, 0xc9, 0xc9, 255]);
        assert_eq!(pixel(&pixmap, 22, 22), [255, 255, 255, 255]);
    }

    #[test]
    fn opacity_blends_with_the_background() {
        let mut shape = clean(Kind::Rectangle, 20., 20., 100., 60.);
        shape.style.background = Some(Color(0, 0, 0));
        shape.style.fill = FillStyle::Solid;
        shape.style.opacity = 50;
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw(&mut pixmap, &shape, &LIGHT, 1.);
        let [red, ..] = pixel(&pixmap, 70, 50);
        assert!((120..=135).contains(&red), "{red}");
    }

    #[test]
    fn zoom_and_scroll_move_the_drawing() {
        let view = View {
            camera: Camera {
                scroll: vec2(10., 0.),
                zoom: 2.,
            },
            ..LIGHT
        };
        let mut line = clean(Kind::Line, 0., 20., 50., 0.);
        line.style.stroke_width = 4.;
        let mut pixmap = canvas(&view);
        Renderer::default().draw(&mut pixmap, &line, &view, 1.);
        // (0..50, 20) 在屏幕上是 (20..120, 40)
        assert_eq!(pixel(&pixmap, 70, 40), [0x1e, 0x1e, 0x1e, 255]);
        assert_eq!(pixel(&pixmap, 150, 40), [255, 255, 255, 255]);
    }

    #[test]
    fn rotation_turns_the_drawing_around_its_center() {
        let mut line = clean(Kind::Line, 20., 60., 100., 0.);
        line.style.stroke_width = 4.;
        line.angle = std::f32::consts::FRAC_PI_2;
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw(&mut pixmap, &line, &LIGHT, 1.);
        assert_eq!(pixel(&pixmap, 70, 20), [0x1e, 0x1e, 0x1e, 255]);
        assert_eq!(pixel(&pixmap, 30, 60), [255, 255, 255, 255]);
    }

    #[test]
    fn dashed_lines_have_gaps() {
        let mut line = clean(Kind::Line, 10., 60., 180., 0.);
        line.style.stroke_style = StrokeStyle::Dashed;
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw(&mut pixmap, &line, &LIGHT, 1.);
        let row: Vec<bool> = (10..190).map(|x| pixel(&pixmap, x, 60)[0] < 128).collect();
        assert!(row.iter().any(|dark| *dark) && row.iter().any(|dark| !*dark));
    }

    #[test]
    fn text_is_drawn_in_the_stroke_color() {
        let mut text = element(Kind::Text, 10., 10., 0., 0.);
        text.text = "画布 Abc".into();
        text.style.font_size = 40.;
        text.style.stroke = Color(0xe0, 0x31, 0x31);
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw(&mut pixmap, &text, &LIGHT, 1.);
        let reddest = pixmap.pixels().iter().filter(|pixel| pixel.red() > 200 && pixel.green() < 80).count();
        assert!(reddest > 50, "{reddest}");
    }

    #[test]
    fn layout_cache_notices_a_font_change() {
        let mut renderer = Renderer::default();
        let mut note = element(Kind::Sticky, 0., 0., 200., 200.);
        note.text = "abc".into();
        assert_eq!(renderer.layout(&note).font, Font::Hand);
        note.style.font = Font::Normal;
        assert_eq!(renderer.layout(&note).font, Font::Normal);
        note.text_color = Some(Color(1, 2, 3));
        assert_eq!(renderer.layout(&note).color, Color(1, 2, 3));
        // 折线换了一条路，大小没变，线上的字跟着挪到新的中间
        let mut line = element(Kind::Arrow, 0., 0., 100., 100.);
        line.text = "x".into();
        line.points = vec![vec2(0., 0.), vec2(0., 20.), vec2(100., 20.), vec2(100., 100.)];
        let before = renderer.layout(&line).lines[0].origin;
        line.points = vec![vec2(0., 0.), vec2(0., 80.), vec2(100., 80.), vec2(100., 100.)];
        assert_ne!(renderer.layout(&line).lines[0].origin.y, before.y);
    }

    #[test]
    fn zooming_stretches_text_until_the_sharp_one_is_drawn() {
        let labelled = |id: usize| {
            let mut element = clean(Kind::Rectangle, 10. + id as f32 * 30., 10., 28., 40.);
            (element.id, element.text) = (format!("e{id}"), format!("字{id}"));
            element
        };
        let elements: Vec<Element> = (0..3).map(labelled).collect();
        let draw = |renderer: &mut Renderer, view: &View, hurry: bool| {
            let mut target = canvas(view);
            renderer.begin_frame(hurry);
            for element in &elements {
                renderer.draw(&mut target, element, view, 1.);
            }
            target
        };
        let near = View { camera: Camera { zoom: 0.8, ..LIGHT.camera }, ..LIGHT };
        let mut renderer = Renderer::default();
        draw(&mut renderer, &LIGHT, false);
        let drawn = renderer.texts.entries.len();
        // 缩放途中拿原来的字拉伸，不画新的
        draw(&mut renderer, &near, true);
        assert!(renderer.stretched);
        assert_eq!(renderer.texts.entries.len(), drawn);

        // 停下来画清楚的，和直接画一样
        let sharp = draw(&mut renderer, &near, false);
        assert!(!renderer.stretched);
        assert_eq!(sharp.data(), draw(&mut Renderer::default(), &near, false).data());
    }

    #[test]
    fn a_sketch_leaves_the_caches_alone() {
        let mut element = clean(Kind::Text, 0., 0., 90., 30.);
        element.text = "字 text".into();
        let view = View { camera: Camera::default(), scale: 1., dark: false, bgra: false };
        let mut renderer = Renderer::default();
        let mut target = canvas(&view);
        let blank = target.clone();
        renderer.sketch(&mut target, &element, &view);
        assert_ne!(target.data(), blank.data(), "字要占个位置");
        assert!(renderer.texts.entries.is_empty() && !renderer.stretched);
    }

    #[test]
    fn a_reduced_photo_is_stretched_until_the_sharp_one_is_decoded() {
        let mut png = Vec::new();
        let pixels = image::RgbaImage::from_fn(64, 64, |x, y| image::Rgba([x as u8 * 4, y as u8 * 4, 90, 255]));
        image::DynamicImage::from(pixels).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let mut photo = clean(Kind::Image, 0., 0., 16., 16.);
        photo.picture = picture::from_bytes(png).map(|(picture, _)| picture);
        let elements = [photo];
        let draw = |renderer: &mut Renderer, view: &View, defer: bool| {
            let mut target = canvas(view);
            renderer.begin_frame(false);
            renderer.defer_photos = defer;
            renderer.draw(&mut target, &elements[0], view, 1.);
            target
        };
        let near = View { camera: Camera { zoom: 3., ..LIGHT.camera }, ..LIGHT };
        let size = (canvas(&near).width(), canvas(&near).height());
        let mut renderer = Renderer::default();
        draw(&mut renderer, &LIGHT, true);
        assert!(!renderer.stretched);
        // 照片多的时候缩到够用的大小
        let entry = renderer.pictures.entries.values_mut().next().unwrap();
        entry.pixmap = halved(entry.pixmap.as_ref().unwrap(), 16).map(Arc::new);
        entry.reduced = true;
        assert!(renderer.photos_to_decode(&elements, &LIGHT, size).is_empty());

        // 放大后先拉伸小的，不在这一帧里解码
        draw(&mut renderer, &near, true);
        assert!(renderer.stretched);
        let waiting = renderer.photos_to_decode(&elements, &near, size);
        assert_eq!(waiting.iter().map(|(_, shown)| *shown).collect::<Vec<_>>(), [48]);
        for (picture, shown) in waiting {
            let pixmap = decode_photo(&picture, &near);
            renderer.put_photo(&picture, pixmap, shown, &near);
        }
        let sharp = draw(&mut renderer, &near, true);
        assert!(!renderer.stretched && renderer.photos_to_decode(&elements, &near, size).is_empty());
        assert_eq!(sharp.data(), draw(&mut Renderer::default(), &near, false).data());
    }

    #[test]
    fn text_that_does_not_fit_in_the_time_of_a_frame_is_held_by_a_bar() {
        let mut element = clean(Kind::Text, 10., 10., 60., 30.);
        element.text = "占位".into();
        let mut renderer = Renderer::default();
        let mut target = canvas(&LIGHT);
        renderer.begin_frame(true);
        renderer.text_time = HURRY_TEXT_TIME;
        renderer.draw(&mut target, &element, &LIGHT, 1.);
        assert!(renderer.stretched && renderer.texts.entries.is_empty());
        assert_ne!(target.data(), canvas(&LIGHT).data());
        // 下一帧时间够了就画真的
        renderer.begin_frame(true);
        renderer.draw(&mut target, &element, &LIGHT, 1.);
        assert!(!renderer.stretched && renderer.texts.entries.len() == 1);
    }

    #[test]
    fn sticky_date_is_drawn_in_the_bottom_right() {
        let count = |date: &str| {
            let mut note = element(Kind::Sticky, 10., 10., 180., 100.);
            note.style.background = Some(Color::WHITE);
            note.style.stroke = Color(0xe0, 0x31, 0x31);
            note.date = date.into();
            let mut pixmap = canvas(&LIGHT);
            Renderer::default().draw(&mut pixmap, &note, &LIGHT, 1.);
            // 日期是淡的红色，只看右下那一块
            let reddish = |x: u32, y: u32| {
                let [red, green, _, _] = pixel(&pixmap, x, y);
                red > 200 && green < 200
            };
            (100..170).flat_map(|x| (85..110).map(move |y| (x, y))).filter(|(x, y)| reddish(*x, *y)).count()
        };
        assert_eq!(count(""), 0);
        assert!(count("2026-11-11") > 20);
    }

    #[test]
    fn a_sticky_looks_like_paper_and_stays_inside_its_footprint() {
        for dark in [false, true] {
            let view = View { dark, ..LIGHT };
            let mut note = element(Kind::Sticky, 30., 20., 120., 70.);
            note.style.background = Some(Color(0xa5, 0xd8, 0xff));
            let mut pixmap = canvas(&view);
            let empty = pixmap.clone();
            Renderer::default().draw(&mut pixmap, &note, &view, 1.);
            let light = |x: u32, y: u32| pixel(&pixmap, x, y)[..3].iter().map(|value| *value as u32).sum::<u32>();
            // 上边的胶条最暗，中间是选的颜色，下面翘起来的地方亮一些
            assert!(light(90, 22) < light(90, 50) && light(90, 50) < light(90, 82), "dark: {dark}");
            let paper = view.color(Color(0xa5, 0xd8, 0xff));
            assert_eq!(pixel(&pixmap, 90, 50)[..3], [paper.0, paper.1, paper.2]);
            // 影子露在两个角下面，比底色暗，不管是不是深色模式
            assert!(light(34, 90) < empty.pixels()[0].red() as u32 * 3, "dark: {dark}");
            // 重画的时候只清 footprint 这一块，影子不能伸到外面
            let area = footprint(&note);
            for (index, (drawn, before)) in pixmap.pixels().iter().zip(empty.pixels()).enumerate() {
                let (x, y) = (index as u32 % pixmap.width(), index as u32 / pixmap.width());
                let inside = area.contains(vec2(x as f32 + 0.5, y as f32 + 0.5));
                assert!(inside || drawn == before, "{x} {y}");
            }
        }
    }

    #[test]
    fn lasso_and_laser_draw_over_the_canvas() {
        let accent = Color(0x2f, 0x6f, 0xed);
        let renderer = Renderer::default();
        let mut pixmap = canvas(&LIGHT);
        renderer.draw_lasso(&mut pixmap, &[vec2(20., 20.), vec2(120., 20.), vec2(120., 100.), vec2(20., 100.)], &LIGHT, accent);
        // 里面淡淡地填了一层
        let inside = pixel(&pixmap, 70, 60);
        assert!(inside[0] < 250 && inside[0] > 200 && inside[2] > 250, "{inside:?}");
        let mut pixmap = canvas(&LIGHT);
        renderer.draw_laser(&mut pixmap, &[(vec2(20., 60.), 0.2), (vec2(100., 60.), 1.), (vec2(180., 60.), 1.)], &LIGHT);
        // 一条实心的红线，中间没有别的颜色；新的那一段比旧的粗
        assert_eq!(pixel(&pixmap, 140, 60), [255, 59, 48, 255]);
        assert_eq!(pixel(&pixmap, 140, 58), [255, 59, 48, 255]);
        assert_eq!(pixel(&pixmap, 60, 60), [255, 59, 48, 255]);
        assert_eq!(pixel(&pixmap, 60, 57), [255, 255, 255, 255]);
        // 已经消失的点不画
        let mut pixmap = canvas(&LIGHT);
        renderer.draw_laser(&mut pixmap, &[(vec2(20., 60.), 0.), (vec2(100., 60.), 0.)], &LIGHT);
        assert_eq!(pixel(&pixmap, 60, 60), [255, 255, 255, 255]);
    }

    #[test]
    fn bgra_output_swaps_red_and_blue() {
        let view = View { bgra: true, ..LIGHT };
        let mut shape = clean(Kind::Rectangle, 20., 20., 100., 60.);
        shape.style.background = Some(Color(0xff, 0x00, 0x00));
        shape.style.fill = FillStyle::Solid;
        let mut pixmap = canvas(&view);
        Renderer::default().draw(&mut pixmap, &shape, &view, 1.);
        assert_eq!(pixel(&pixmap, 70, 50), [0x00, 0x00, 0xff, 255]);
    }

    #[test]
    fn elements_outside_the_view_are_skipped() {
        let mut renderer = Renderer::default();
        let mut pixmap = canvas(&LIGHT);
        renderer.draw(&mut pixmap, &clean(Kind::Rectangle, 1000., 1000., 50., 50.), &LIGHT, 1.);
        assert!(renderer.shapes.is_empty());
    }

    #[test]
    fn shape_cache_is_reused_until_the_shape_changes() {
        let mut renderer = Renderer::default();
        let mut shape = clean(Kind::Rectangle, 0., 0., 50., 50.);
        let first = renderer.shape(&shape);
        shape.translate(vec2(5., 5.));
        assert!(Arc::ptr_eq(&first, &renderer.shape(&shape)));
        shape.width = 60.;
        assert!(!Arc::ptr_eq(&first, &renderer.shape(&shape)));
        renderer.trim(&[]);
        assert_eq!(renderer.shapes.len(), 1);
    }

    #[test]
    fn export_fits_the_content_with_padding() {
        let shape = clean(Kind::Rectangle, 100., 200., 50., 30.);
        let pixmap = export(&mut Renderer::default(), &[&shape], 2., true).unwrap();
        let margin = (EXPORT_PADDING + shape.style.stroke_width) * 2.;
        assert_eq!(pixmap.width(), ((50. + margin) * 2.) as u32);
        assert_eq!(pixmap.height(), ((30. + margin) * 2.) as u32);
        assert_eq!(pixel(&pixmap, 0, 0), [255, 255, 255, 255]);
        assert!(export(&mut Renderer::default(), &[], 2., true).is_none());
    }

    #[test]
    fn selection_frame_and_handles_use_the_accent_color() {
        let accent = Color(0x2f, 0x6f, 0xed);
        let shape = clean(Kind::Rectangle, 40., 30., 100., 60.);
        let mut pixmap = canvas(&LIGHT);
        Renderer::default().draw_selection(&mut pixmap, &shape, &LIGHT, accent, true, None);
        // 框线在元素外 8 像素处；角上的手柄中间是白的，边是清楚的 1 像素
        assert_eq!(pixel(&pixmap, 60, 22), [0x2f, 0x6f, 0xed, 255]);
        assert_eq!(pixel(&pixmap, 32, 22), [255, 255, 255, 255]);
        assert_eq!(pixel(&pixmap, 28, 22), [0x2f, 0x6f, 0xed, 255]);
    }

    #[test]
    fn damaged_sizes_do_not_make_enormous_images() {
        let mut tall = element(Kind::Ellipse, 0., 0., 100., 1e30);
        let shown = [&tall];
        let (width, height) = export_size(export_area(&shown).unwrap(), 3.);
        assert!(width >= 1 && height as f32 <= EXPORT_MAX_EDGE);
        tall.height = 3e6;
        tall.style.background = Some(Color(1, 2, 3));
        let image = export(&mut Renderer::default(), &[&tall], 1., true).unwrap();
        assert!(image.height() as f32 <= EXPORT_MAX_EDGE);
    }

    #[test]
    fn export_size_matches_the_image_even_for_huge_boards() {
        let far = [clean(Kind::Rectangle, 0., 0., 10., 10.), clean(Kind::Rectangle, 30_000., 100., 10., 10.)];
        let shown: Vec<&Element> = far.iter().collect();
        let size = export_size(export_area(&shown).unwrap(), 3.);
        assert!(size.0 <= 8193, "{size:?}");
        let pixmap = export(&mut Renderer::default(), &shown, 3., true).unwrap();
        assert_eq!(size, (pixmap.width(), pixmap.height()));
    }
}
