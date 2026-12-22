//! 统一异步图片加载与缓存管线（支持远程 HTTP/HTTPS、相对/绝对本地路径、`file://`、`data:`、SVG 2× 光栅化）：
//! - 远程图片与大图全部在后台线程加载、解码与落盘缓存（`%APPDATA%/Plume/image-cache/`）
//! - 内存中同步保留 `Arc<RenderImage>` 与原始 PNG / RGBA 像素，既可供 GPUI 零延迟渲染，也可供 `Ctrl+C` 一键复制真图片到系统剪贴板
//! - 加载中与加载失败均渲染清晰的矢量提示卡片，彻底告别“图片静默消失”

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use futures::channel::mpsc::UnboundedSender;
use gpui_kit::RenderImage;
use resvg::usvg;

use crate::{platform, storage};

const MAX_MEMORY_IMAGES: usize = 64;
/// 低内存 / 核显设备（≤ 16 GB 或 UMA 核显）更激进的缓存条目与字节上限，压低系统共享显存双份占用。
const LOW_MEM_MAX_MEMORY_IMAGES: usize = 48;
/// 图片解码内存上限（按 CPU BGRA 像素计）：配合列宽按需解码与离屏 GPU 纹理回收，既保持流畅滚动又显著压低常驻工作集。
const MAX_MEMORY_BYTES: usize = 24 * 1024 * 1024;
const LOW_MEM_MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024;

#[inline]
fn active_memory_budget() -> (usize, usize) {
    #[cfg(windows)]
    if platform::is_low_memory_or_uma() {
        return (LOW_MEM_MAX_MEMORY_IMAGES, LOW_MEM_MAX_MEMORY_BYTES);
    }
    (MAX_MEMORY_IMAGES, MAX_MEMORY_BYTES)
}
const MAX_DISK_CACHE_FILES: usize = 200;
/// 仅对极小内联 data: URI（≤ 16KB）在渲染线程同步解码，本地与远程图片全部走后台线程，彻底避免滚动期磁盘/解码阻塞。
pub(super) const SYNC_DATA_URI_MAX_BYTES: usize = 16 * 1024;
/// 光栅图解码尺寸上限：阅读列最宽 984px（普通 704px），1600px 宽即可在 HiDPI 下保持清晰，
/// 同时将 2400×1425 截图的内存占用从 13MB 压到 5.8MB，且布局显示尺寸完全不变。
pub(super) const MAX_DECODE_WIDTH: u32 = 1600;
pub(super) const MAX_DECODE_HEIGHT: u32 = 4096;
pub(super) const MAX_DECODE_PIXELS: u64 = 1600 * 2048;
/// 固定后台图片工作线程池大小，避免加载大量网络图时派生数十个 OS 线程及并发解码峰值内存暴涨。
const MAX_BG_IMAGE_WORKERS: usize = 4;
/// 已解码图片离开虚拟化渲染窗口这么多帧后，先释放它的 GPU 纹理（CPU 像素仍留在缓存里，滚回来时重新上传，
/// 布局尺寸不变、不闪占位卡）。核显（如 Surface 的 Iris Xe）的纹理占的是系统内存，这一步直接省下同等大小的进程内存。
const GPU_IDLE_FRAMES: u64 = 2;

/// 屏幕上需要的光栅图解码宽度（设备像素）：正文列最大逻辑宽 × 窗口缩放，不低于列宽、不超过 [`MAX_DECODE_WIDTH`]。
/// 图片在 TextView 里以像素尺寸作固有布局尺寸并被 `max_w(100%)` 限宽，所以只要解码宽度不小于列宽，排版就与解到 1600px 时完全一样。
static DISPLAY_DECODE_WIDTH: AtomicU32 = AtomicU32::new(MAX_DECODE_WIDTH);

/// 编辑区每帧调用：按当前正文列最大逻辑宽与窗口缩放更新显示解码宽度。
pub fn set_display_column(column_logical_width: f32, scale_factor: f32) {
    let col = if column_logical_width.is_finite() {
        column_logical_width.clamp(1.0, MAX_DECODE_WIDTH as f32)
    } else {
        1.0
    };
    let scale = if scale_factor.is_finite() {
        scale_factor.max(1.0)
    } else {
        1.0
    };
    let min_w = (col.ceil() as u32).min(MAX_DECODE_WIDTH);
    let target = ((col * scale).ceil() as u32).clamp(min_w, MAX_DECODE_WIDTH);
    DISPLAY_DECODE_WIDTH.store(target, Ordering::Relaxed);
    DISPLAY_SCALE.store(scale.to_bits(), Ordering::Relaxed);
}

/// 当前窗口缩放（`set_display_column` 每帧更新），把逻辑显示宽换成设备像素用。
static DISPLAY_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0f32
/// 正文块实际可用的内容宽度（逻辑像素，已扣掉内边距与块手柄区；0 表示未知）。
static CONTENT_WIDTH: AtomicU32 = AtomicU32::new(0);

/// 编辑区每帧调用：登记正文块实际可用的内容宽度（视口比最大列宽窄时，它比最大列宽小）。
pub fn set_content_width(logical_width: f32) {
    let w = if logical_width.is_finite() { logical_width.max(0.0) } else { 0.0 };
    CONTENT_WIDTH.store(w.to_bits(), Ordering::Relaxed);
}

/// 正文块实际可用的内容宽度（逻辑像素）；还没登记时为 `None`。
pub fn content_width() -> Option<f32> {
    let w = f32::from_bits(CONTENT_WIDTH.load(Ordering::Relaxed));
    (w >= 1.0).then_some(w)
}

fn display_scale() -> f32 {
    let s = f32::from_bits(DISPLAY_SCALE.load(Ordering::Relaxed));
    if s.is_finite() { s.max(1.0) } else { 1.0 }
}

/// 逻辑宽度在屏幕上实际占多少设备像素：与 GPUI 布局取整一致（四舍五入，正好 .5 时向零取整），
/// 例如 150% 缩放下 773px → 1159.5 → 1159。解码宽度差一个像素，GPU 也会整张图做亚像素重采样而发虚。
pub(crate) fn device_px(logical_width: f32) -> u32 {
    ((logical_width * display_scale()).abs() - 0.5).ceil().max(1.0) as u32
}

/// 已按显示宽度解码好的光栅图该画多大（逻辑像素）：直接用纹理像素 ÷ 缩放，宽高都一个纹素对一个屏幕像素。
/// 纹理还没换成这个宽度（正在后台重解）、或是 2× 光栅的 SVG 时返回 `None`，照常按算出的尺寸画。
pub fn pixel_exact_size(img: &CachedImage, logical_width: f32) -> Option<(f32, f32)> {
    if img.has_embedded_scene || img.width as f32 > img.logical_width + 0.5 {
        return None;
    }
    if img.width.abs_diff(device_px(logical_width)) > 2 {
        return None;
    }
    let scale = display_scale();
    Some((img.width as f32 / scale, img.height as f32 / scale))
}

/// 当前界面是否为深色模式：供内嵌 Excalidraw 白板数据的 SVG 光栅化时决定是否做 Excalidraw 风格反色。
static DARK_MODE: AtomicBool = AtomicBool::new(false);

pub fn is_dark_mode() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

/// 切换浅/深色主题时刷新标记，并主动失效已缓存的内嵌白板 SVG 以便按新主题重新光栅化。
pub fn set_dark_mode(dark: bool) {
    let prev = DARK_MODE.swap(dark, Ordering::Relaxed);
    if prev != dark {
        let mut invalidated = false;
        if let Ok(mut s) = store().lock() {
            let to_drop: Vec<String> = s
                .entries
                .iter()
                .filter_map(|(k, st)| {
                    st.entry
                        .image()
                        .filter(|img| img.has_embedded_scene)
                        .map(|_| k.clone())
                })
                .collect();
            for key in to_drop {
                if let Some(pos) = s.order.iter().position(|k| k == &key) {
                    s.evict_at(pos);
                } else if let Some(removed) = s.entries.remove(&key) {
                    s.total_bytes = s.total_bytes.saturating_sub(removed.entry.byte_size());
                    if let Some(img) = removed.entry.image() {
                        queue_drop_image(img.render_image.clone());
                    }
                }
                invalidated = true;
            }
        }
        if invalidated {
            notify_ui_refresh();
        }
    }
}

pub(super) fn display_decode_width() -> u32 {
    DISPLAY_DECODE_WIDTH.load(Ordering::Relaxed)
}

/// 解码就绪的图片：仅保留 GPUI 绘制用的 `Arc<RenderImage>`，复制剪贴板时按需转换 RGBA/PNG，
/// 较旧版同时存 3 份像素拷贝直接节省约 65% CPU 内存并消除解码期 PNG 压缩开销。
#[derive(Clone)]
pub struct CachedImage {
    pub render_image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
    /// 逻辑显示宽高（CSS 像素）：普通光栅图等于解码像素尺寸，2× 光栅化的 SVG 为原始矢量逻辑尺寸，
    /// 避免 shields.io 徽章、SVG 按钮等在未显式指定宽高时被放大两倍显示。
    pub logical_width: f32,
    pub logical_height: f32,
    /// 该 SVG 是否内嵌了可编辑的 Excalidraw 白板场景数据（按内容检测，不依赖文件名后缀）。
    pub has_embedded_scene: bool,
}

impl CachedImage {
    #[inline]
    pub fn byte_size(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }

    /// 按需从 `RenderImage` 的 BGRA 帧提取标准 RGBA 字节（仅在复制图片到剪贴板等低频操作时调用）。
    pub fn to_rgba(&self) -> Result<Vec<u8>, String> {
        let bgra = self
            .render_image
            .as_bytes(0)
            .ok_or_else(|| "missing render image frame".to_string())?;
        let mut rgba = bgra.to_vec();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Ok(rgba)
    }

    /// 是否为屏幕显示少解了像素（像素宽小于 1600px 上限下的逻辑宽）。复制、导出要用清晰原图时据此改从源图重解。
    pub fn is_display_reduced(&self) -> bool {
        (self.width as f32) + 0.5 < self.logical_width
    }

    /// 能否确定这张就是原图尺寸：光栅图解码时没碰到编辑区的宽、高、像素上限，且像素没少解
    /// （SVG 按 2× 光栅，像素多于逻辑尺寸，也算够用）。看图弹窗据此决定要不要另解原图。
    pub fn is_original_size(&self) -> bool {
        let below_caps = self.logical_width < MAX_DECODE_WIDTH as f32 - 0.5
            && self.logical_height < MAX_DECODE_HEIGHT as f32 - 0.5
            && (self.logical_width as u64) * (self.logical_height as u64) < MAX_DECODE_PIXELS;
        !self.is_display_reduced() && (below_caps || self.width as f32 > self.logical_width + 0.5)
    }

    /// 按需将当前图像编码为标准 PNG（仅在复制/粘贴转存时调用）。
    pub fn to_png(&self) -> Result<Vec<u8>, String> {
        let rgba = self.to_rgba()?;
        encode_rgba_to_png(&rgba, self.width, self.height)
    }
}

/// 待释放的 GPUI GPU `SpriteAtlas` 纹理队列：缓存淘汰 `RenderImage` 时登记，在主线程渲染入口统一调用 `window.drop_image`。
fn dropped_image_queue() -> &'static Mutex<Vec<Arc<RenderImage>>> {
    static Q: OnceLock<Mutex<Vec<Arc<RenderImage>>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn queue_drop_image(img: Arc<RenderImage>) {
    if let Ok(mut q) = dropped_image_queue().lock() {
        q.push(img);
    }
}

pub fn drain_dropped_images(window: &mut gpui_kit::Window) {
    let idle = store()
        .lock()
        .map(|mut s| s.take_gpu_releases())
        .unwrap_or_default();
    for img in idle {
        let _ = window.drop_image(img);
    }
    let pending: Vec<Arc<RenderImage>> = match dropped_image_queue().lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => return,
    };
    for img in pending {
        let _ = window.drop_image(img);
    }
}

/// 图片任务排哪一队。联网下载单独一队：几张不响应的远程图能各占一个线程等上几十秒，
/// 和本地图混在一起会让整篇文档的图都转圈。
#[derive(Clone, Copy)]
enum ImageLane {
    Local,
    Network,
}

/// 固定大小后台线程池：多图文档每队仅复用 4 个常驻工作线程，消除每图起线程的栈内存与并发解码峰值。
fn run_bounded_image_job(lane: ImageLane, job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send + 'static>;
    struct Pool {
        queue: Mutex<VecDeque<Job>>,
        cv: Condvar,
    }
    static POOLS: [OnceLock<Arc<Pool>>; 2] = [const { OnceLock::new() }; 2];
    let (slot, name) = match lane {
        ImageLane::Local => (&POOLS[0], "plume-img"),
        ImageLane::Network => (&POOLS[1], "plume-net"),
    };
    let pool = slot.get_or_init(|| {
        let p = Arc::new(Pool {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
        });
        for idx in 0..MAX_BG_IMAGE_WORKERS {
            let worker_pool = p.clone();
            let _ = std::thread::Builder::new()
                .name(format!("{name}-{idx}"))
                .spawn(move || loop {
                    let task = {
                        let mut q = worker_pool
                            .queue
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        while q.is_empty() {
                            q = worker_pool.cv.wait(q).unwrap_or_else(|e| e.into_inner());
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

#[derive(Clone)]
enum CacheEntry {
    Loading,
    /// 重新加载中仍保留上一帧已解码图像，避免图片高度瞬间塌陷为 37px 占位卡而导致文档滚动条莫名上跳。
    Reloading(Arc<CachedImage>),
    Ready(Arc<CachedImage>),
    Failed,
}

impl CacheEntry {
    fn image(&self) -> Option<&Arc<CachedImage>> {
        match self {
            Self::Ready(img) | Self::Reloading(img) => Some(img),
            Self::Loading | Self::Failed => None,
        }
    }

    fn byte_size(&self) -> usize {
        self.image().map_or(0, |img| img.byte_size())
    }
}

#[derive(Clone)]
struct StoredEntry {
    entry: CacheEntry,
    /// 最近一次被渲染帧引用时的帧代际（用于钉住当前视口工作集，杜绝缓存淘汰-重载死循环）。
    last_used_gen: u64,
    /// GPU 纹理是否视为在用；离屏若干帧后置 `false` 并登记释放，再被渲染引用时置回 `true` 并撤销尚未执行的释放。
    gpu_resident: bool,
}

#[derive(Default)]
struct ImageStore {
    entries: HashMap<String, StoredEntry>,
    order: VecDeque<String>,
    total_bytes: usize,
    render_gen: u64,
    disk_pruned: bool,
    /// 离屏待释放 GPU 纹理的缓存键：在主线程 `drain_dropped_images` 时再确认一次仍不在用才真正释放。
    gpu_release_pending: Vec<String>,
    /// 缓存中是否存在至少一张仍标记为常驻 GPU 的图片（切去主页/源码模式后 O(1) 跳过重复遍历）。
    any_gpu_resident: bool,
    /// 按实际显示宽度解码的目标像素宽（`fit_display_width` 登记）：重新加载时直接按它解码，
    /// 也不再被「按最大列宽补解」的逻辑拉回去。值为 `(登记时的帧代际, 像素宽)`。
    fit_widths: HashMap<String, (u64, u32)>,
}

impl ImageStore {
    fn begin_render_frame(&mut self) {
        self.render_gen = self.render_gen.saturating_add(1);
        // 滚离重图区域后即使没有新图加载，也在预算超限时及时回收已离屏的旧图与 GPU 纹理。
        let (max_images, max_bytes) = active_memory_budget();
        if self.total_bytes > max_bytes || self.order.len() > max_images {
            self.evict_to_budget(max_images, max_bytes);
        }
        self.release_idle_gpu_textures();
    }

    /// 滚停静默期调用：立刻释放非最近一帧绘制的离屏 GPU 纹理（不等再滚过 2 帧），保留 CPU 像素供快速滚回。
    fn release_offscreen_gpu_textures_now(&mut self) -> usize {
        if !self.any_gpu_resident {
            return 0;
        }
        let gen_now = self.render_gen;
        let mut released = 0usize;
        let mut still_resident = false;
        for (key, stored) in self.entries.iter_mut() {
            if stored.gpu_resident && stored.entry.image().is_some() {
                if stored.last_used_gen < gen_now {
                    stored.gpu_resident = false;
                    self.gpu_release_pending.push(key.clone());
                    released += 1;
                } else {
                    still_resident = true;
                }
            }
        }
        self.any_gpu_resident = still_resident;
        released
    }

    /// 离开渲染窗口超过 [`GPU_IDLE_FRAMES`] 帧的已解码图片：登记释放 GPU 纹理，CPU 像素保留。
    fn release_idle_gpu_textures(&mut self) {
        if !self.any_gpu_resident {
            return;
        }
        let gen_now = self.render_gen;
        let mut still_resident = false;
        for (key, stored) in self.entries.iter_mut() {
            if stored.gpu_resident && stored.entry.image().is_some() {
                if stored.last_used_gen.saturating_add(GPU_IDLE_FRAMES) < gen_now {
                    stored.gpu_resident = false;
                    self.gpu_release_pending.push(key.clone());
                } else {
                    still_resident = true;
                }
            }
        }
        self.any_gpu_resident = still_resident;
    }

    /// 离开所见即所得画布（切到主页或源码模式）时立即释放全部常驻 GPU 纹理，保留 CPU 像素缓存。
    fn release_all_gpu_textures(&mut self) {
        if !self.any_gpu_resident {
            return;
        }
        for (key, stored) in self.entries.iter_mut() {
            if stored.gpu_resident && stored.entry.image().is_some() {
                stored.gpu_resident = false;
                self.gpu_release_pending.push(key.clone());
            }
        }
        self.any_gpu_resident = false;
    }

    /// 取出仍处于离屏状态的待释放纹理（已被重新引用的自动跳过）。
    fn take_gpu_releases(&mut self) -> Vec<Arc<RenderImage>> {
        if self.gpu_release_pending.is_empty() {
            return Vec::new();
        }
        let pending = std::mem::take(&mut self.gpu_release_pending);
        pending
            .into_iter()
            .filter_map(|key| {
                let stored = self.entries.get(&key)?;
                if stored.gpu_resident {
                    return None;
                }
                stored.entry.image().map(|img| img.render_image.clone())
            })
            .collect()
    }

    fn clear_all(&mut self) {
        for (_, removed) in self.entries.drain() {
            if let Some(img) = removed.entry.image() {
                queue_drop_image(img.render_image.clone());
            }
        }
        self.order.clear();
        self.order.shrink_to_fit();
        self.entries.shrink_to_fit();
        self.fit_widths.clear();
        self.fit_widths.shrink_to_fit();
        self.gpu_release_pending.clear();
        self.gpu_release_pending.shrink_to_fit();
        self.any_gpu_resident = false;
        self.total_bytes = 0;
    }

    fn prune_keeping(&mut self, keep_keys: &HashSet<String>) {
        let mut idx = 0;
        while idx < self.order.len() {
            let key = &self.order[idx];
            if keep_keys.contains(key) {
                idx += 1;
            } else {
                self.evict_at(idx);
            }
        }
        if self.entries.is_empty() || self.entries.capacity() > self.entries.len().max(16) * 4 {
            self.entries.shrink_to_fit();
            self.order.shrink_to_fit();
        }
    }

    fn touch_lru(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key)
            && pos + 1 < self.order.len()
            && let Some(k) = self.order.remove(pos)
        {
            self.order.push_back(k);
        }
    }

    /// 渲染命中时更新真 LRU 顺序与当前帧代际，保证当前可视区图片永远最新且不会被淘汰。
    fn touch_entry(&mut self, key: &str) {
        if let Some(stored) = self.entries.get_mut(key) {
            stored.last_used_gen = self.render_gen;
            stored.gpu_resident = true;
            if stored.entry.image().is_some() {
                self.any_gpu_resident = true;
            }
        }
        self.touch_lru(key);
    }

    fn insert(&mut self, key: String, entry: CacheEntry) {
        let (max_images, max_bytes) = active_memory_budget();
        self.insert_with_budget(key, entry, false, max_images, max_bytes);
    }

    /// 后台解码完成回填：保留 `Loading`/`Reloading` 登记的最近使用帧代际；
    /// 若文档已关闭并清理了缓存槽位，直接放弃回填（返回 `false`），彻底杜绝关文档后在途图片倒灌回内存。
    fn insert_completed(&mut self, key: String, entry: CacheEntry) -> bool {
        if !self.entries.contains_key(&key) {
            return false;
        }
        let (max_images, max_bytes) = active_memory_budget();
        self.insert_with_budget(key, entry, true, max_images, max_bytes);
        true
    }

    fn insert_with_budget(
        &mut self,
        key: String,
        entry: CacheEntry,
        preserve_gen: bool,
        max_images: usize,
        max_bytes: usize,
    ) {
        let new_bytes = entry.byte_size();
        let last_used_gen = if preserve_gen {
            self.entries
                .get(&key)
                .map_or(self.render_gen, |prev| prev.last_used_gen)
        } else {
            self.render_gen
        };
        let has_image = entry.image().is_some();
        let stored = StoredEntry {
            entry,
            last_used_gen,
            gpu_resident: has_image,
        };
        if has_image {
            self.any_gpu_resident = true;
        }
        if let Some(prev) = self.entries.insert(key.clone(), stored) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.entry.byte_size());
            if let Some(old_img) = prev.entry.image() {
                let same_ptr = self
                    .entries
                    .get(&key)
                    .and_then(|s| s.entry.image())
                    .is_some_and(|cur| Arc::ptr_eq(&cur.render_image, &old_img.render_image));
                if !same_ptr {
                    queue_drop_image(old_img.render_image.clone());
                }
            }
            self.touch_lru(&key);
        } else {
            self.order.push_back(key);
        }
        self.total_bytes = self.total_bytes.saturating_add(new_bytes);
        self.evict_to_budget(max_images, max_bytes);
    }

    fn is_pinned(&self, last_used_gen: u64) -> bool {
        // 保留 1 帧宽限窗口（当前帧与上一帧），避免渲染主循环遍历到一半时后台线程误删尚未触摸的同屏图。
        self.render_gen > 0 && last_used_gen >= self.render_gen.saturating_sub(1)
    }

    fn evict_to_budget(&mut self, max_images: usize, max_bytes: usize) {
        // 1. 字节超限时只淘汰非当前帧且确实占用像素内存的条目，绝不淘汰 0 字节的 Loading/Failed
        //    （避免触发重复下载线程或损坏链接无限重试）或当前视口内图片（杜绝淘汰-重测死循环）。
        while self.total_bytes > max_bytes && self.order.len() > 1 {
            let Some(pos) = self.order.iter().position(|k| {
                self.entries.get(k).is_some_and(|s| {
                    !self.is_pinned(s.last_used_gen) && s.entry.byte_size() > 0
                })
            }) else {
                break;
            };
            self.evict_at(pos);
        }

        // 2. 条目数超限时只淘汰非当前帧且非加载中的最久未用条目。
        while self.order.len() > max_images {
            let Some(pos) = self.order.iter().position(|k| {
                self.entries.get(k).is_some_and(|s| {
                    !self.is_pinned(s.last_used_gen)
                        && !matches!(s.entry, CacheEntry::Loading | CacheEntry::Reloading(_))
                })
            }) else {
                break;
            };
            self.evict_at(pos);
        }
    }

    fn evict_at(&mut self, pos: usize) {
        let Some(old) = self.order.remove(pos) else {
            return;
        };
        if let Some(removed) = self.entries.remove(&old) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.entry.byte_size());
            if let Some(img) = removed.entry.image() {
                queue_drop_image(img.render_image.clone());
            }
        }
    }
}

/// 标记编辑器开始新一帧渲染，推进图片缓存活跃帧代际。
pub fn begin_render_frame() {
    if let Ok(mut s) = store().lock() {
        s.begin_render_frame();
        mem_diag::report(&s);
    }
}

/// 设置环境变量 `PLUME_MEM_DIAG=<文件路径>` 后，每秒最多一次把图片缓存占用追加写进该文件，用来区分缓存与其他内存。
mod mem_diag {
    use std::io::Write as _;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    pub(super) fn report(s: &super::ImageStore) {
        static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        static LAST: Mutex<Option<(Instant, usize, usize, usize)>> = Mutex::new(None);
        let Some(path) = PATH
            .get_or_init(|| std::env::var_os("PLUME_MEM_DIAG").map(std::path::PathBuf::from))
            .as_ref()
        else {
            return;
        };
        let ready = s.entries.values().filter(|e| e.entry.image().is_some()).count();
        let gpu = s
            .entries
            .values()
            .filter(|e| e.gpu_resident && e.entry.image().is_some())
            .map(|e| e.entry.byte_size())
            .sum::<usize>();
        let Ok(mut last) = LAST.lock() else { return };
        let now = Instant::now();
        if let Some((t, b, r, g)) = *last
            && ((b, r, g) == (s.total_bytes, ready, gpu) || now.duration_since(t).as_millis() < 1000)
        {
            return;
        }
        *last = Some((now, s.total_bytes, ready, gpu));
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(
                f,
                "images: {} ready / {} entries, cpu {:.1} MB, gpu-resident {:.1} MB, decode width {}px",
                ready,
                s.entries.len(),
                s.total_bytes as f64 / 1048576.0,
                gpu as f64 / 1048576.0,
                super::display_decode_width(),
            );
        }
    }
}

/// 离开所见即所得编辑画布（如切到主页或源码模式）时主动释放已驻留的图片 GPU 纹理（CPU 像素保留，切回即刻重建）。
pub fn release_all_gpu_textures() {
    if let Ok(mut s) = store().lock() {
        s.release_all_gpu_textures();
    }
}

/// 滚动停稳后的静默回收：立刻标记并释放未在最新一帧绘制过的离屏图片 GPU 纹理，返回标记数量。
pub fn release_offscreen_gpu_textures_now() -> usize {
    store()
        .lock()
        .map(|mut s| s.release_offscreen_gpu_textures_now())
        .unwrap_or(0)
}

/// 清空全部内存图片缓存并登记释放 GPU 纹理（关闭最后文档或切回空白主页时调用）。
pub fn clear_memory_cache() {
    if let Ok(mut s) = store().lock() {
        s.clear_all();
    }
    if let Ok(mut q) = pending_browser_svgs().lock() {
        q.clear();
        q.shrink_to_fit();
    }
}

/// 按当前仍打开的文档集合裁剪内存图片缓存：立即回收已关闭文档的图片 CPU 像素与 GPU 纹理。
pub fn prune_memory_cache_keeping(keep_keys: &HashSet<String>) {
    if keep_keys.is_empty() {
        clear_memory_cache();
        return;
    }
    if let Ok(mut s) = store().lock() {
        s.prune_keeping(keep_keys);
    }
    if let Ok(mut q) = pending_browser_svgs().lock() {
        q.retain(|(k, _)| keep_keys.contains(k));
    }
}

/// 生成与内部缓存完全一致的键（供标签关闭时精确判断哪些图片仍被其他打开文档引用）。
pub fn cache_key_for_uri(raw_uri: &str, base_dir: Option<&Path>) -> String {
    let norm = normalize_uri(raw_uri);
    cache_key_for(&norm, base_dir)
}

fn store() -> &'static Mutex<ImageStore> {
    static STORE: OnceLock<Mutex<ImageStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(ImageStore::default()))
}

fn refresh_channel() -> &'static Mutex<Option<UnboundedSender<()>>> {
    static TX: OnceLock<Mutex<Option<UnboundedSender<()>>>> = OnceLock::new();
    TX.get_or_init(|| Mutex::new(None))
}

/// 注册工作区 UI 刷新通知通道：后台图片或图表完成解码后立即唤醒主线程重绘。
pub fn register_refresh_sender(tx: UnboundedSender<()>) {
    if let Ok(mut slot) = refresh_channel().lock() {
        *slot = Some(tx);
    }
}

/// 每次异步内容（图片、Mermaid、公式）出图后加一。含这类内容的块量过的高度跟着失效。
static REFRESH_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn refresh_epoch() -> u64 {
    REFRESH_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn notify_ui_refresh() {
    REFRESH_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(slot) = refresh_channel().lock()
        && let Some(tx) = slot.as_ref()
    {
        let _ = tx.unbounded_send(());
    }
}

/// 按需加载 SVG `<text>` 渲染用的精简系统字体库：
/// Windows 下仅装载核心 UI / 中日韩 / 徽章 / 等宽字体文件（约 10 个，耗时 < 5ms），
/// 避免 `load_system_fonts()` 全盘扫描 400–600 个系统字体并常驻大量字体索引元数据；
/// 仅当一个都找不到（或非 Windows 平台）时才回退全量扫描。
pub fn system_fontdb() -> &'static Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        #[cfg(windows)]
        {
            let dir = std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
                .join("Fonts");
            for name in [
                "msyh.ttc",
                "msyhbd.ttc",
                "segoeui.ttf",
                "segoeuib.ttf",
                "verdana.ttf",
                "verdanab.ttf",
                "arial.ttf",
                "arialbd.ttf",
                "consola.ttf",
                "consolab.ttf",
                "simhei.ttf",
            ] {
                let path = dir.join(name);
                if path.is_file() {
                    let _ = db.load_font_file(&path);
                }
            }
            // 将精简系统字体转为持久只读共享内存映射（零私有堆内存开销），
            // 避免 usvg 每解析一个字形都反复 open/read/mmap 20MB 级 msyh.ttc 导致 Mermaid/SVG 渲染耗时飙升至秒级。
            let loaded_ids: Vec<_> = db.faces().map(|f| f.id).collect();
            for id in loaded_ids {
                // SAFETY: C:\Windows\Fonts 下的核心系统字体由操作系统只读保护，进程生命周期内不会被截断修改。
                unsafe {
                    let _ = db.make_shared_face_data(id);
                }
            }
        }
        if db.is_empty() {
            db.load_system_fonts();
        }
        db.set_sans_serif_family(platform::UI_FONT);
        db.set_monospace_family("Consolas");
        Arc::new(db)
    })
}

/// 稳定的 64 位 FNV-1a 哈希（跨进程/跨版本一致，适合磁盘缓存文件名）。
pub fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in parts {
        for &b in *part {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// 完整 UTF-8 百分号解码（兼容中文文件名 `%E6%88%AA%E5%9B%BE.png` 与 `%20` 空格）。
pub fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn normalize_uri(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    }
}

pub fn is_remote_uri(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://")
}

/// 不分大小写去掉 ASCII 前缀。按字节下标直接切（`s[..7]`）会在中文路径上切到字符中间而 panic
fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// 拦截 UNC 网络路径（`\\server\share`、`//server/share`，两种斜杠混写也算）、Windows 设备/扩展路径
/// （`\\?\`、`\\.\`）以及指向远端主机的 `file://<host>/...`，避免渲染 Markdown 图片/音视频时触发零点击 SMB/NTLM 外连。
/// 只检查文档里写的地址：文档自己就在网络共享上时，拼好的完整路径当然以 `\\` 开头，不能拿来检查。
fn is_blocked_local_image_ref(clean: &str) -> bool {
    let trimmed = clean.trim();
    if trimmed.starts_with(['/', '\\']) && trimmed[1..].starts_with(['/', '\\']) {
        return true;
    }
    if let Some(after) = strip_ascii_prefix(trimmed, "file://") {
        if let Some(rest) = after.strip_prefix('/') {
            // `file:///...`：剥离一个 `/` 后若仍是 UNC/设备路径（如 `file://///host/share` 或 `file:///\\host\share`）同样拦截
            return rest.starts_with('/') || rest.starts_with('\\');
        }
        if let Some(rest) = strip_ascii_prefix(after, "localhost/") {
            return rest.starts_with('/') || rest.starts_with('\\');
        }
        // 兼容历史写法 `file://C:/...` 或 `file://C:\...`（盘符紧跟冒号与分隔符）
        let bytes = after.as_bytes();
        let is_drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\');
        return !is_drive;
    }
    false
}

/// 解析本地图片路径：支持 `file:///C:/...`、`file://C:/...`、UTF-8 `%XX` 编码、绝对路径以及相对当前文档目录的路径。
pub fn resolve_local_image_path(raw_uri: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() || is_remote_uri(&norm) || norm.starts_with("data:") {
        return None;
    }

    // 先在百分号解码之前剥离 URL 的 `#fragment` 与 `?query`，避免 `C%23/a.png` 解码出 `#` 后被误截断；
    // 同时对带字面量 `#` 的未编码本地路径保留回退检测。
    let stripped_raw = norm.split_once('#').map_or(norm.as_str(), |(p, _)| p);
    let stripped_raw = stripped_raw.split_once('?').map_or(stripped_raw, |(p, _)| p);
    let primary = percent_decode_utf8(stripped_raw);
    let fallback = percent_decode_utf8(&norm);

    let try_resolve = |clean: &str| -> Option<PathBuf> {
        if is_blocked_local_image_ref(clean) {
            return None;
        }
        let stripped_file = strip_ascii_prefix(clean, "file:///")
            .or_else(|| strip_ascii_prefix(clean, "file://localhost/"))
            .or_else(|| strip_ascii_prefix(clean, "file://"));

        if let Some(file_part) = stripped_file {
            if is_blocked_local_image_ref(file_part) {
                return None;
            }
            let candidate = PathBuf::from(file_part);
            if candidate.is_file() {
                return Some(candidate);
            }
            if let Some(win_path) = file_part.strip_prefix('/') {
                if is_blocked_local_image_ref(win_path) {
                    return None;
                }
                let c2 = PathBuf::from(win_path);
                if c2.is_file() {
                    return Some(c2);
                }
            }
            return None;
        }

        let candidate = PathBuf::from(clean);
        if candidate.is_absolute() && candidate.is_file() {
            return Some(candidate);
        }

        if let Some(dir) = base_dir {
            let joined = dir.join(clean);
            if joined.is_file() {
                return Some(joined);
            }
            let native = clean.replace('/', std::path::MAIN_SEPARATOR_STR);
            let joined_native = dir.join(native);
            if joined_native.is_file() {
                return Some(joined_native);
            }
        }
        None
    };

    try_resolve(&primary).or_else(|| (fallback != primary).then(|| try_resolve(&fallback)).flatten())
}

/// 纯字符串缓存键：渲染热路径命中时不触发 `Path::is_file()` 系统调用。
fn cache_key_for(norm_uri: &str, base_dir: Option<&Path>) -> String {
    if is_remote_uri(norm_uri) || norm_uri.starts_with("data:") {
        norm_uri.to_string()
    } else if let Some(dir) = base_dir {
        format!("rel:{}|{}", dir.to_string_lossy().to_lowercase(), norm_uri)
    } else {
        format!("raw:{}", norm_uri.to_lowercase())
    }
}

fn disk_cache_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = storage::data_dir()?.join("image-cache");
        let _ = std::fs::create_dir_all(&dir);
        Some(dir)
    })
    .clone()
}

fn disk_cache_path(url: &str) -> Option<PathBuf> {
    let hash = fnv1a_64(&[b"img-v1", url.as_bytes()]);
    Some(disk_cache_dir()?.join(format!("{hash:016x}.bin")))
}

fn next_cache_tmp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn write_disk_cache(url: &str, bytes: &[u8]) {
    let Some(path) = disk_cache_path(url) else {
        return;
    };
    let tmp = path.with_extension(format!("{}.{}.part", std::process::id(), next_cache_tmp_seq()));
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    let should_prune = store()
        .lock()
        .map(|mut s| !std::mem::replace(&mut s.disk_pruned, true))
        .unwrap_or(false);
    if should_prune
        && let Some(dir) = disk_cache_dir()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        let mut files: Vec<_> = entries
            .flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if files.len() > MAX_DISK_CACHE_FILES {
            files.sort();
            let drop_n = files.len() - MAX_DISK_CACHE_FILES * 3 / 4;
            for (_, p) in &files[..drop_n] {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}


fn svg_browser_cache_path(svg_bytes: &[u8]) -> Option<PathBuf> {
    let hash = fnv1a_64(&[b"svgr-v1", svg_bytes]);
    Some(disk_cache_dir()?.join(format!("svgr-v1-{hash:016x}.bin")))
}

pub(super) fn read_svg_browser_cache(svg_bytes: &[u8]) -> Option<CachedImage> {
    let path = svg_browser_cache_path(svg_bytes)?;
    let raw = std::fs::read(&path).ok()?;
    if raw.len() <= 8 {
        return None;
    }
    let lw = f32::from_le_bytes(raw[0..4].try_into().ok()?);
    let lh = f32::from_le_bytes(raw[4..8].try_into().ok()?);
    if !(lw.is_finite() && lh.is_finite() && lw > 0.0 && lh > 0.0) {
        return None;
    }
    match decode_png_with_logical_size(&raw[8..], lw, lh) {
        Ok(mut img) => {
            img.has_embedded_scene = crate::whiteboard::codec::svg_embed::has_embedded_scene(svg_bytes);
            Some(img)
        }
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            None
        }
    }
}

pub(super) fn write_svg_browser_cache(svg_bytes: &[u8], png_bytes: &[u8], logical_w: f32, logical_h: f32) {
    let Some(path) = svg_browser_cache_path(svg_bytes) else {
        return;
    };
    let mut buf = Vec::with_capacity(8 + png_bytes.len());
    buf.extend_from_slice(&logical_w.to_le_bytes());
    buf.extend_from_slice(&logical_h.to_le_bytes());
    buf.extend_from_slice(png_bytes);
    let tmp = path.with_extension(format!("{}.{}.part", std::process::id(), next_cache_tmp_seq()));
    if std::fs::write(&tmp, &buf).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// 待由离屏 WebView2 升级光栅化的复杂 SVG 队列（含缓存键与原始 SVG 字节）。
fn pending_browser_svgs() -> &'static Mutex<Vec<(String, Vec<u8>)>> {
    type SvgQueue = Mutex<Vec<(String, Vec<u8>)>>;
    static Q: OnceLock<SvgQueue> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn queue_browser_svg_upgrade(cache_key: String, svg_bytes: Vec<u8>) {
    if let Ok(mut q) = pending_browser_svgs().lock()
        && !q.iter().any(|(k, _)| k == &cache_key)
    {
        q.push((cache_key, svg_bytes));
    }
}

pub fn take_browser_svg_upgrades() -> Vec<(String, Vec<u8>)> {
    match pending_browser_svgs().lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => Vec::new(),
    }
}

/// 离屏 WebView2 完成复杂 SVG 高保真渲染后调用：写盘缓存并无缝替换内存中的 `resvg` 初版预览。
pub fn upgrade_browser_svg(
    cache_key: &str,
    svg_bytes: &[u8],
    png_bytes: &[u8],
    logical_w: f32,
    logical_h: f32,
) -> Result<(), String> {
    let mut img = decode_png_with_logical_size(png_bytes, logical_w, logical_h)?;
    img.has_embedded_scene = crate::whiteboard::codec::svg_embed::has_embedded_scene(svg_bytes);
    write_svg_browser_cache(svg_bytes, png_bytes, logical_w, logical_h);
    if let Ok(mut s) = store().lock()
        && s.insert_completed(cache_key.to_string(), CacheEntry::Ready(Arc::new(img)))
    {
        notify_ui_refresh();
    }
    Ok(())
}

mod css_vars;
mod decode;
mod fetch;
mod resample;

pub(crate) use css_vars::resolve_css_vars;

pub use decode::{
    bgra_pixmap_to_render_image, decode_base64_str, decode_image_bytes, decode_png_with_logical_size, encode_base64,
    encode_rgba_to_png, parse_svg, rasterize_path_svg_bytes, rasterize_svg_bytes,
    rasterize_svg_bytes_for_display, svg_pixmap_to_render_image,
};
pub use fetch::{
    ImageLookup, cached_image_has_embedded_scene, cached_image_is_full, fit_display_width,
    get_cached_image,
    is_image_loading_or_reloading, load_image_full, load_image_original, lookup_image_or_load,
    read_source_bytes, reload_image, resolve_image_source, seed_cached_image,
};

#[cfg(test)]
mod unc_security_tests {
    use super::*;

    #[test]
    fn stuck_downloads_do_not_block_local_images() {
        // 占满联网那一队
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = Arc::new(Mutex::new(hold));
        for _ in 0..MAX_BG_IMAGE_WORKERS {
            let hold = hold.clone();
            run_bounded_image_job(ImageLane::Network, move || {
                let _ = hold.lock().unwrap().recv();
            });
        }
        let (tx, rx) = std::sync::mpsc::channel();
        run_bounded_image_job(ImageLane::Local, move || tx.send(()).unwrap());
        let done = rx.recv_timeout(std::time::Duration::from_secs(10));
        drop(release);
        assert!(done.is_ok());
    }

    #[test]
    fn blocks_unc_device_and_remote_file_uris() {
        for bad in [
            r"\\attacker\share\pic.png",
            r"%5C%5Cattacker%5Cshare%5Cpic.png",
            r"\\?\UNC\attacker\share\pic.png",
            r"\\.\pipe\something",
            "file://attacker/share/pic.png",
            "FILE://10.0.0.1/share/pic.png",
            "file://///attacker/share/pic.png",
            r"file:///\\attacker\share\pic.png",
            r"/\attacker/share/pic.png",
            r"\/attacker/share/pic.png",
            r"file:////\attacker/share/pic.png",
        ] {
            assert!(
                is_blocked_local_image_ref(&percent_decode_utf8(bad)),
                "must block dangerous ref: {bad}"
            );
            assert!(
                resolve_local_image_path(bad, None).is_none(),
                "resolve_local_image_path must reject: {bad}"
            );
        }
        assert!(!is_blocked_local_image_ref("file:///C:/notes/a.png"));
        assert!(!is_blocked_local_image_ref("file://C:/notes/a.png"));
        assert!(!is_blocked_local_image_ref("file://localhost/C:/notes/a.png"));
        assert!(!is_blocked_local_image_ref("assets/a.png"));
    }

    /// 前缀长度（7、8、10、17 字节）正好落在汉字中间时不能 panic，而且要找得到图
    #[test]
    fn chinese_names_and_folders_resolve() {
        let root = std::env::temp_dir().join(format!("plume-cjk-img-{}", std::process::id()));
        for folder in ["笔记", "a笔记", "ab笔记"] {
            let dir = root.join(folder);
            std::fs::create_dir_all(dir.join("images")).unwrap();
            for name in ["a.png", "图片一二.png", "架构图.png", "视频一二.mp4", "images/图.png", "images/架构图.png", "屏幕截图 2026.png"] {
                std::fs::write(dir.join(name), b"x").unwrap();
                assert_eq!(resolve_local_image_path(name, Some(&dir)), Some(dir.join(name)), "{name}");
                let uri = format!("FILE:///{}", dir.join(name).to_string_lossy().replace('\\', "/"));
                assert!(resolve_local_image_path(&uri, None).is_some_and(|p| p.is_file()), "{uri}");
            }
        }
        // 每种前缀在每个字节位置都碰上汉字
        for pad in 0..20 {
            for lead in ["", "file://", "file:///", "file://localhost/"] {
                let uri = format!("{lead}{}图片.png", "a".repeat(pad));
                assert_eq!(resolve_local_image_path(&uri, Some(Path::new(r"D:\笔记\项目"))), None, "{uri}");
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 文档在网络共享上：旁边的图片要能显示，文档里直接写的网络地址照样拦
    #[cfg(windows)]
    #[test]
    fn documents_on_a_network_share_find_their_own_images() {
        let dir = std::env::temp_dir().join(format!("plume-unc-img-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("images")).unwrap();
        std::fs::write(dir.join("images/图.png"), b"x").unwrap();
        // `\\?\` 开头的本机路径和网络共享一样以两个反斜杠开头，不需要真的共享
        let shared = PathBuf::from(format!(r"\\?\{}", dir.display()));
        assert!(resolve_local_image_path("images/图.png", Some(&shared)).is_some());
        assert_eq!(resolve_local_image_path(r"\\attacker\share\pic.png", Some(&shared)), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
