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

const WHITEBOARD_ENGINE_VERSION: &str = "plume-wb-v1";
const MAX_MEMORY_BOARDS: usize = 32;
const MAX_MEMORY_BOARD_BYTES: usize = 16 * 1024 * 1024;
const WIDTH_STEP: f32 = 8.0;
const MIN_BOARD_WIDTH: f32 = 160.0;
const DEFAULT_BOARD_WIDTH: f32 = 760.0;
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
    Ready(f32),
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

fn rasterize_board(
    source: &str,
    dark: bool,
    scale: f32,
    avail_w: f32,
) -> Result<Option<(WhiteboardDiagram, f32)>, WbError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let loaded = file::load(trimmed).ok_or(WbError::InvalidData)?;
    let refs: Vec<&model::Element> = loaded.elements.iter().collect();
    let Some(area) = render::export_area(&refs) else {
        return Ok(None);
    };
    let natural_w = area.w.max(1.0);
    let natural_h = area.h.max(1.0);
    let target_w = fit_width(natural_w, avail_w);
    let mut render_scale = (target_w / natural_w) * scale;
    // 双重约束：最大单边 3200px 且单张图像素 ≤ 8MB
    let max_by_side = MAX_RASTER_SIDE / natural_w.max(natural_h);
    let max_by_bytes = (MAX_BOARD_PIXELS_BYTES / 4.0 / (natural_w * natural_h)).sqrt();
    render_scale = render_scale.min(max_by_side).min(max_by_bytes).max(0.05);

    // 局部 Renderer 用完即弃，阅读态不常驻任何形状/字形/图片缓存
    let mut renderer = render::Renderer::default();
    let pixmap = render::export_bgra(&mut renderer, &refs, render_scale, true, dark)
        .ok_or(WbError::RasterizeFailed)?;
    drop(renderer);

    let px_w = pixmap.width();
    let px_h = pixmap.height();
    let disp_w = (px_w as f32 / scale).max(1.0);
    let disp_h = (px_h as f32 / scale).max(1.0);
    let img = RgbaImage::from_raw(px_w, px_h, pixmap.take()).ok_or(WbError::RasterizeFailed)?;
    let render_image = Arc::new(RenderImage::new(vec![Frame::new(img)]));
    let cached = Arc::new(CachedImage {
        render_image,
        width: px_w,
        height: px_h,
        logical_width: disp_w,
        logical_height: disp_h,
        has_embedded_scene: false,
    });
    let diagram = WhiteboardDiagram {
        cached,
        width: disp_w,
        height: disp_h,
    };
    Ok(Some((diagram, natural_w)))
}

/// 同步生成用于剪贴板复制的 2× 高清 RGBA 位图（仅在用户点击「复制图片」时调用）。
pub fn render_pixmap_for_copy(source: &str, dark: bool) -> Result<Pixmap, WbError> {
    let loaded = file::load(source.trim()).ok_or(WbError::InvalidData)?;
    let refs: Vec<&model::Element> = loaded.elements.iter().collect();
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
            Some(Natural::Ready(nw)) => {
                let target_w = fit_width(nw, avail_w);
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
                        Ok(Some((diagram, nw))) => {
                            c.natural.insert(src_key, Natural::Ready(nw));
                            // 若首次按估算宽度画出来，且实际 fit_width 与 key 不同，用实际 key 也登记一份免重复画
                            let exact_w = fit_width(nw, target_w);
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
