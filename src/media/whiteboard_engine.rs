//! 白板预览异步光栅化与缓存引擎（对齐 `mermaid_engine` 的低消耗架构）：
//! - 后台限流线程池（最多 2 线程）执行 JSON 解析与 `tiny-skia` 光栅化（`bgra: true` 直出，零通道交换）；
//! - 每次任务使用局部 `Renderer`，完成后立即释放形状/字形/图片缓存，阅读态零常驻 CPU 缓存；
//! - 严格双预算（最多 32 张、总 BGRA 像素 ≤ 16 MB），淘汰与关文档时通过 `image_cache::queue_drop_image` 释放 GPU 纹理；
//! - 缓存键纳入 `whiteboard::platform::hand_font_epoch()`，设置中心下载/移除手写字体后自动热重绘。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::{App, RenderImage};
use image::{Frame, RgbaImage};
use tiny_skia::Pixmap;

use crate::media::image_cache::{self, CachedImage, fnv1a_64};
use crate::whiteboard::codec::file;
use crate::whiteboard::core::model;
use crate::whiteboard::{WbError, render};

const WHITEBOARD_ENGINE_VERSION: &str = "plume-wb-v2";
const MAX_MEMORY_BOARDS: usize = 16;
const MAX_MEMORY_BOARD_BYTES: usize = 8 * 1024 * 1024;
const WIDTH_STEP: f32 = 8.0;
const MIN_BOARD_WIDTH: f32 = 160.0;
const DEFAULT_BOARD_WIDTH: f32 = 760.0;
/// 白板在文档里显示的最大高度（逻辑像素）：白板的自然尺寸取决于作画时的缩放倍数，
/// 不像 Mermaid 那样跟字号走，太高的画面按比例收进这个高度，卡片与图床图片观感一致
pub const BOARD_MAX_VIEW_HEIGHT: f32 = 480.0;
/// 高度受限时宽度下限，避免细长白板缩成一条线
const MIN_HEIGHT_BOUND_WIDTH: f32 = 48.0;
const MAX_RASTER_SIDE: f32 = 3200.0;
const MAX_BOARD_PIXELS_BYTES: f32 = 8.0 * 1024.0 * 1024.0;
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);
const STALE_VARIANT: Duration = Duration::from_millis(250);
const MAX_WORKERS: usize = 2;

type VariantGroup = (u64, u32);

#[derive(Clone)]
pub struct WhiteboardDiagram {
    pub cached: Arc<CachedImage>,
    pub width: f32,
    pub height: f32,
}

pub enum WhiteboardStatus {
    Empty,
    Ready(WhiteboardDiagram),
    Rendering,
    Error(WbError),
}

fn quantize_scale(scale: f32) -> f32 {
    let s = if scale.is_finite() { scale } else { 1.0 };
    ((s.clamp(1.0, 3.0) * 4.0).round() / 4.0).max(1.0)
}

/// 计算白板源码内容键（结合深色主题与手写字体版本号），供调用方按 `(block_id, doc.revision)` 缓存以跳过每帧重复哈希。
pub fn compute_source_key(source: &str, dark: bool, font_epoch: u64) -> u64 {
    fnv1a_64(&[
        WHITEBOARD_ENGINE_VERSION.as_bytes(),
        &[u8::from(dark)],
        &font_epoch.to_le_bytes(),
        source.trim().as_bytes(),
    ])
}

fn raster_key(src_key: u64, scale: f32, width: f32) -> u64 {
    fnv1a_64(&[
        &src_key.to_le_bytes(),
        &scale.to_bits().to_le_bytes(),
        &width.to_bits().to_le_bytes(),
    ])
}

/// 白板在卡片里画多宽：先按可用宽度适配（同 Mermaid），再按 [`BOARD_MAX_VIEW_HEIGHT`] 收住高度。
pub fn fit_board(natural_w: f32, natural_h: f32, avail: f32) -> f32 {
    let by_width = fit_width(natural_w, avail);
    if !(natural_w.is_finite() && natural_h.is_finite() && natural_w > 0.0 && natural_h > 0.0) {
        return by_width;
    }
    let by_height = natural_w * BOARD_MAX_VIEW_HEIGHT / natural_h;
    if by_width <= by_height + 0.5 {
        by_width
    } else {
        ((by_height / WIDTH_STEP).floor() * WIDTH_STEP).max(MIN_HEIGHT_BOUND_WIDTH)
    }
}

fn fit_width(natural: f32, avail: f32) -> f32 {
    let avail = if avail.is_finite() {
        avail.max(MIN_BOARD_WIDTH)
    } else {
        DEFAULT_BOARD_WIDTH
    };
    if natural.is_finite() && natural > 0.0 && natural <= avail + 0.5 {
        natural
    } else {
        ((avail / WIDTH_STEP).floor() * WIDTH_STEP).max(MIN_BOARD_WIDTH)
    }
}

#[derive(Clone)]
enum Entry {
    Pending,
    Empty,
    Ready(WhiteboardDiagram),
    Failed(WbError),
}

impl Entry {
    fn byte_size(&self) -> usize {
        match self {
            Entry::Ready(d) => d.cached.byte_size(),
            _ => 0,
        }
    }
}

#[derive(Clone)]
enum Natural {
    Pending,
    Empty,
    /// 自然尺寸 `(宽, 高)`
    Ready(f32, f32),
    Failed(WbError),
}

#[derive(Default)]
struct BoardCache {
    entries: HashMap<u64, Entry>,
    order: VecDeque<u64>,
    total_bytes: usize,
    natural: HashMap<u64, Natural>,
    variants: HashMap<u64, (VariantGroup, Instant)>,
    respawn: HashMap<VariantGroup, (u32, Instant)>,
}

impl BoardCache {
    fn touch(&mut self, key: u64) {
        if let Some(pos) = self.order.iter().position(|k| *k == key)
            && pos + 1 < self.order.len()
            && let Some(k) = self.order.remove(pos)
        {
            self.order.push_back(k);
        }
    }

    fn complete(&mut self, key: u64, entry: Entry) -> bool {
        if !matches!(self.entries.get(&key), Some(Entry::Pending)) {
            if let Entry::Ready(d) = entry {
                image_cache::queue_drop_image(d.cached.render_image.clone());
            }
            return false;
        }
        self.total_bytes = self.total_bytes.saturating_add(entry.byte_size());
        self.entries.insert(key, entry);
        self.touch(key);
        self.evict_to_budget(key);
        true
    }

    fn evict_to_budget(&mut self, keep: u64) {
        while self.order.len() > MAX_MEMORY_BOARDS || self.total_bytes > MAX_MEMORY_BOARD_BYTES {
            let Some(pos) = self
                .order
                .iter()
                .position(|k| *k != keep && !matches!(self.entries.get(k), Some(Entry::Pending)))
            else {
                break;
            };
            if let Some(old) = self.order.remove(pos) {
                self.remove_entry(old);
            }
        }
    }

    fn remove_entry(&mut self, key: u64) {
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
        }
        self.variants.remove(&key);
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_size());
            if let Entry::Ready(d) = prev {
                image_cache::queue_drop_image(d.cached.render_image.clone());
            }
        }
    }

    fn clear(&mut self) {
        for (_, entry) in self.entries.drain() {
            if let Entry::Ready(d) = entry {
                image_cache::queue_drop_image(d.cached.render_image.clone());
            }
        }
        self.order.clear();
        self.order.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
        self.natural = HashMap::new();
        self.variants = HashMap::new();
        self.respawn = HashMap::new();
    }

    fn prune_keeping(&mut self, keep_src_keys: &std::collections::HashSet<u64>) {
        let drop_keys: Vec<u64> = self
            .entries
            .keys()
            .copied()
            .filter(|k| {
                self.variants
                    .get(k)
                    .is_none_or(|((src_key, _), _)| !keep_src_keys.contains(src_key))
            })
            .collect();
        for key in drop_keys {
            self.remove_entry(key);
        }
        self.natural.retain(|k, _| keep_src_keys.contains(k));
        self.respawn
            .retain(|(src_key, _), _| keep_src_keys.contains(src_key));
        if self.entries.capacity() > self.entries.len().max(8) * 4 {
            self.entries.shrink_to_fit();
            self.order.shrink_to_fit();
        }
    }

    fn drop_stale_variants(&mut self, keep: u64, group: VariantGroup, now: Instant) {
        let stale: Vec<u64> = self
            .variants
            .iter()
            .filter(|(k, (g, used))| {
                **k != keep
                    && *g == group
                    && now.duration_since(*used) > STALE_VARIANT
                    && !matches!(self.entries.get(*k), Some(Entry::Pending))
            })
            .map(|(k, _)| *k)
            .collect();
        for key in stale {
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
            self.remove_entry(key);
        }
    }

    fn fallback_ready(&mut self, group: VariantGroup, now: Instant) -> Option<WhiteboardDiagram> {
        let key = self
            .variants
            .iter()
            .filter(|(k, (g, _))| *g == group && matches!(self.entries.get(*k), Some(Entry::Ready(_))))
            .max_by_key(|(_, (_, used))| *used)
            .map(|(k, _)| *k)?;
        if let Some((_, used)) = self.variants.get_mut(&key) {
            *used = now;
        }
        self.touch(key);
        match self.entries.get(&key) {
            Some(Entry::Ready(d)) => Some(d.clone()),
            _ => None,
        }
    }
}

fn cache() -> &'static Mutex<BoardCache> {
    static CACHE: OnceLock<Mutex<BoardCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoardCache::default()))
}

fn run_bounded_job(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send + 'static>;
    struct Pool {
        queue: Mutex<VecDeque<Job>>,
        cv: Condvar,
    }
    static POOL: OnceLock<Arc<Pool>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let p = Arc::new(Pool {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
        });
        for idx in 0..MAX_WORKERS {
            let worker = p.clone();
            let _ = std::thread::Builder::new()
                .name(format!("plume-wb-{idx}"))
                .spawn(move || loop {
                    let task = {
                        let mut q = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
                        while q.is_empty() {
                            q = worker.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        q.pop_front()
                    };
                    if let Some(f) = task {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                    }
                });
        }
        p
    });
    if let Ok(mut q) = pool.queue.lock() {
        q.push_back(Box::new(job));
        pool.cv.notify_one();
    }
}

/// 关闭全部文档回主页或安装/卸载手写字体后调用：清空内存缓存并释放 GPU 纹理。
pub fn clear_memory_caches() {
    if let Ok(mut c) = cache().lock() {
        c.clear();
    }
}

/// 按当前活动/保留文档引用的白板源码键精确裁剪内存缓存。
pub fn prune_memory_caches_keeping(keep_src_keys: &std::collections::HashSet<u64>) {
    if let Ok(mut c) = cache().lock() {
        if keep_src_keys.is_empty() {
            c.clear();
        } else {
            c.prune_keeping(keep_src_keys);
        }
    }
}

/// 栅格化好的卡片，连同场景本来的宽高（逻辑像素）。
type RasterizedBoard = (WhiteboardDiagram, (f32, f32));

fn rasterize_board(
    source: &str,
    dark: bool,
    scale: f32,
    avail_w: f32,
) -> Result<Option<RasterizedBoard>, WbError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let loaded = file::load(trimmed).ok_or(WbError::InvalidData)?;
    let refs = drawn(&loaded);
    let Some(area) = render::export_area(&refs) else {
        return Ok(None);
    };
    let natural_w = area.w.max(1.0);
    let natural_h = area.h.max(1.0);
    let target_w = fit_board(natural_w, natural_h, avail_w);
    let mut render_scale = (target_w / natural_w) * scale;
    // 双重约束：最大单边 3200px 且单张图像素 ≤ 8MB
    let max_by_side = MAX_RASTER_SIDE / natural_w.max(natural_h);
    let max_by_bytes = (MAX_BOARD_PIXELS_BYTES / 4.0 / (natural_w * natural_h)).sqrt();
    render_scale = render_scale.min(max_by_side).min(max_by_bytes).max(0.05);

    let cached = Arc::new(draw_transparent(&refs, render_scale, scale, dark)?);
    let diagram = WhiteboardDiagram {
        width: cached.logical_width,
        height: cached.logical_height,
        cached,
    };
    Ok(Some((diagram, (natural_w, natural_h))))
}

/// 按 `render_scale` 把场景画成透明底、非预乘 BGRA 的图；逻辑尺寸 = 像素 / `scale`。
/// 局部 Renderer 用完即弃，阅读态不常驻任何形状/字形/图片缓存。
/// 不铺画布底色：卡片自身的画布底色透出来，不会在卡片里浮出一块白底
fn draw_transparent(
    refs: &[&model::Element],
    render_scale: f32,
    scale: f32,
    dark: bool,
) -> Result<CachedImage, WbError> {
    let mut renderer = render::Renderer::default();
    let pixmap = render::export_bgra(&mut renderer, refs, render_scale, false, dark)
        .ok_or(WbError::RasterizeFailed)?;
    drop(renderer);

    let px_w = pixmap.width();
    let px_h = pixmap.height();
    // tiny-skia 透明底是预乘 BGRA，GPUI 采样期望非预乘：原地反预乘，半透明描边边缘不发暗
    let mut raw = pixmap.take();
    for pixel in raw.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a > 0 && a < 255 {
            let a32 = u32::from(a);
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + a32 / 2) / a32).min(255) as u8;
            }
        }
    }
    let img = RgbaImage::from_raw(px_w, px_h, raw).ok_or(WbError::RasterizeFailed)?;
    Ok(CachedImage {
        render_image: Arc::new(RenderImage::new(vec![Frame::new(img)])),
        width: px_w,
        height: px_h,
        logical_width: (px_w as f32 / scale).max(1.0),
        logical_height: (px_h as f32 / scale).max(1.0),
        has_embedded_scene: false,
    })
}

/// 场景里要画的元素：评论只在编辑器里浮在画布上，不画进预览，也不撑大预览范围
fn drawn(loaded: &file::Loaded) -> Vec<&model::Element> {
    loaded
        .elements
        .iter()
        .filter(|element| element.kind != model::Kind::Comment)
        .collect()
}

/// 图片查看器用的高清图：按场景本来的大小（100% = 作画时的大小）画 2 倍清晰度，
/// 受单边 3200px、单张 8MB 的同一套上限约束。调用方拥有返回的纹理，用完自己释放。
pub fn render_board_for_viewer(source: &str, dark: bool) -> Result<CachedImage, WbError> {
    let loaded = file::load(source.trim()).ok_or(WbError::InvalidData)?;
    let refs = drawn(&loaded);
    let area = render::export_area(&refs).ok_or(WbError::EmptyCanvas)?;
    let (natural_w, natural_h) = (area.w.max(1.0), area.h.max(1.0));
    let max_by_side = MAX_RASTER_SIDE / natural_w.max(natural_h);
    let max_by_bytes = (MAX_BOARD_PIXELS_BYTES / 4.0 / (natural_w * natural_h)).sqrt();
    let render_scale = 2.0f32.min(max_by_side).min(max_by_bytes).max(0.05);
    // 逻辑尺寸按实际倍率折回场景原尺寸：受上限约束时图糊一点，但大小不变
    draw_transparent(&refs, render_scale, render_scale, dark)
}

/// 从 `.excalidraw.svg` 里取出能完整画出来的场景 JSON：没有内嵌场景、解析失败、为空，
/// 或含有 Plume 不认识而会被丢掉的元素（别的工具画的）时返回 `None`，调用方照旧按图片显示。
pub fn scene_from_svg(svg_bytes: &[u8]) -> Option<String> {
    let json = crate::whiteboard::codec::svg_embed::extract_scene_json(svg_bytes)?;
    let loaded = file::load(json.trim())?;
    (loaded.skipped == 0 && !drawn(&loaded).is_empty()).then_some(json)
}

/// 同步生成用于剪贴板复制的 2× 高清 RGBA 位图（仅在用户点击「复制图片」时调用）。
pub fn render_pixmap_for_copy(source: &str, dark: bool) -> Result<Pixmap, WbError> {
    let loaded = file::load(source.trim()).ok_or(WbError::InvalidData)?;
    // 评论只在编辑器里浮在画布上，不画进预览，也不撑大预览范围
    let refs: Vec<&model::Element> = loaded
        .elements
        .iter()
        .filter(|element| element.kind != model::Kind::Comment)
        .collect();
    let mut renderer = render::Renderer::default();
    render::export_toned(&mut renderer, &refs, 2.0, true, dark).ok_or(WbError::EmptyCanvas)
}

enum Lookup {
    Done(WhiteboardStatus),
    Spawn {
        src_key: u64,
        key: u64,
        target_w: f32,
        fallback: Option<WhiteboardDiagram>,
    },
    WakeAfter {
        delay: Duration,
        fallback: Option<WhiteboardDiagram>,
    },
}

/// 编辑区渲染白板卡片时调用：复用调用方缓存的 `src_key`，命中缓存零开销返回，未命中投递后台线程池光栅化并在完成后刷新界面。
pub fn render_whiteboard_with_key(
    src_key: u64,
    source: &str,
    dark: bool,
    scale: f32,
    avail_w: f32,
    cx: &mut App,
) -> WhiteboardStatus {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return WhiteboardStatus::Empty;
    }
    let scale = quantize_scale(scale);
    let group: VariantGroup = (src_key, scale.to_bits());
    let now = Instant::now();

    let lookup = {
        let Ok(mut c) = cache().lock() else {
            return WhiteboardStatus::Rendering;
        };
        let nat = c.natural.get(&src_key).cloned();
        match nat {
            Some(Natural::Empty) => Lookup::Done(WhiteboardStatus::Empty),
            Some(Natural::Failed(err)) => Lookup::Done(WhiteboardStatus::Error(err)),
            Some(Natural::Ready(nw, nh)) => {
                let target_w = fit_board(nw, nh, avail_w);
                let key = raster_key(src_key, scale, target_w);
                if let Some(entry) = c.entries.get(&key).cloned() {
                    if let Some((_, used)) = c.variants.get_mut(&key) {
                        *used = now;
                    }
                    c.touch(key);
                    c.drop_stale_variants(key, group, now);
                    match entry {
                        Entry::Ready(d) => Lookup::Done(WhiteboardStatus::Ready(d)),
                        Entry::Empty => Lookup::Done(WhiteboardStatus::Empty),
                        Entry::Failed(e) => Lookup::Done(WhiteboardStatus::Error(e)),
                        Entry::Pending => match c.fallback_ready(group, now) {
                            Some(d) => Lookup::Done(WhiteboardStatus::Ready(d)),
                            None => Lookup::Done(WhiteboardStatus::Rendering),
                        },
                    }
                } else {
                    let fallback = c.fallback_ready(group, now);
                    // 已有旧宽度可用图时做 150ms 防抖，避免拖拽窗口连续重画
                    if fallback.is_some() {
                        let w_bits = target_w.to_bits();
                        let ready_to_spawn = match c.respawn.get(&group).copied() {
                            Some((prev_w, since)) if prev_w == w_bits => {
                                let elapsed = now.duration_since(since);
                                if elapsed >= RESIZE_DEBOUNCE {
                                    true
                                } else {
                                    return match fallback {
                                        Some(d) => {
                                            schedule_wake(RESIZE_DEBOUNCE - elapsed, cx);
                                            WhiteboardStatus::Ready(d)
                                        }
                                        None => WhiteboardStatus::Rendering,
                                    };
                                }
                            }
                            _ => {
                                c.respawn.insert(group, (w_bits, now));
                                false
                            }
                        };
                        if !ready_to_spawn {
                            Lookup::WakeAfter {
                                delay: RESIZE_DEBOUNCE,
                                fallback,
                            }
                        } else {
                            c.respawn.remove(&group);
                            c.entries.insert(key, Entry::Pending);
                            c.order.push_back(key);
                            c.variants.insert(key, (group, now));
                            Lookup::Spawn {
                                src_key,
                                key,
                                target_w,
                                fallback,
                            }
                        }
                    } else {
                        c.entries.insert(key, Entry::Pending);
                        c.order.push_back(key);
                        c.variants.insert(key, (group, now));
                        Lookup::Spawn {
                            src_key,
                            key,
                            target_w,
                            fallback: None,
                        }
                    }
                }
            }
            Some(Natural::Pending) => Lookup::Done(WhiteboardStatus::Rendering),
            None => {
                let target_w = fit_width(DEFAULT_BOARD_WIDTH + 1.0, avail_w);
                let key = raster_key(src_key, scale, target_w);
                c.natural.insert(src_key, Natural::Pending);
                c.entries.insert(key, Entry::Pending);
                c.order.push_back(key);
                c.variants.insert(key, (group, now));
                Lookup::Spawn {
                    src_key,
                    key,
                    target_w,
                    fallback: None,
                }
            }
        }
    };

    match lookup {
        Lookup::Done(status) => status,
        Lookup::WakeAfter { delay, fallback } => {
            schedule_wake(delay, cx);
            match fallback {
                Some(d) => WhiteboardStatus::Ready(d),
                None => WhiteboardStatus::Rendering,
            }
        }
        Lookup::Spawn {
            src_key,
            key,
            target_w,
            fallback,
        } => {
            let owned = trimmed.to_string();
            run_bounded_job(move || {
                let result = rasterize_board(&owned, dark, scale, target_w);
                if let Ok(mut c) = cache().lock() {
                    match result {
                        Ok(None) => {
                            c.natural.insert(src_key, Natural::Empty);
                            c.complete(key, Entry::Empty);
                        }
                        Ok(Some((diagram, (nw, nh)))) => {
                            c.natural.insert(src_key, Natural::Ready(nw, nh));
                            // 若首次按估算宽度画出来，且实际 fit_board 与 key 不同，用实际 key 也登记一份免重复画
                            let exact_w = fit_board(nw, nh, target_w);
                            let exact_key = raster_key(src_key, scale, exact_w);
                            if exact_key != key {
                                c.entries.insert(exact_key, Entry::Pending);
                                c.order.push_back(exact_key);
                                c.variants.insert(exact_key, ((src_key, scale.to_bits()), Instant::now()));
                                c.complete(exact_key, Entry::Ready(diagram.clone()));
                                c.remove_entry(key);
                            } else {
                                c.complete(key, Entry::Ready(diagram));
                            }
                        }
                        Err(err) => {
                            c.natural.insert(src_key, Natural::Failed(err.clone()));
                            c.complete(key, Entry::Failed(err));
                        }
                    }
                }
                image_cache::notify_ui_refresh();
            });
            match fallback {
                Some(d) => WhiteboardStatus::Ready(d),
                None => WhiteboardStatus::Rendering,
            }
        }
    }
}

fn schedule_wake(delay: Duration, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        image_cache::notify_ui_refresh();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_board_caps_height_without_upscaling() {
        // 放得下：原尺寸
        assert_eq!(fit_board(300.0, 200.0, 700.0), 300.0);
        // 太宽：按可用宽度
        assert_eq!(fit_board(1600.0, 400.0, 700.0), 696.0);
        // 太高：按最大高度收，宽度 = 1000 * 480 / 1000
        let w = fit_board(1000.0, 1000.0, 700.0);
        assert!(w <= 480.0 && w > 470.0, "{w}");
        // 细长白板不缩成一条线
        assert!(fit_board(20.0, 20000.0, 700.0) >= MIN_HEIGHT_BOUND_WIDTH);
    }

    #[test]
    fn remove_entry_also_removes_key_from_lru_order() {
        let mut c = BoardCache::default();
        c.entries.insert(1, Entry::Empty);
        c.order.push_back(1);
        c.entries.insert(2, Entry::Empty);
        c.order.push_back(2);
        c.remove_entry(1);
        assert!(!c.entries.contains_key(&1));
        assert!(!c.order.contains(&1));
        assert_eq!(c.order.len(), 1);
    }
}
