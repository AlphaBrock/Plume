//! Mermaid 图表渲染：纯 Rust `mermaid-svg 0.7` 出 SVG，`resvg` 按窗口缩放倍率光栅化。
//! 不再借助离屏 WebView2 + 官方 Mermaid JS：省掉 WebView2 进程（实测 6 个子进程约 400MB）、
//! 2.5MB 内嵌脚本和首屏数秒等待；单张图解析排版不到 1ms，光栅化几毫秒，后台线程完成，不落盘缓存。
//!
//! 清晰度：编辑区里的图按卡片实际可用宽度 × 缩放倍率直接光栅化，显示尺寸取「像素数 ÷ 倍率」，
//! 一个纹理像素正好落在一个屏幕像素上。GPU 贴图用线性采样，哪怕只差 1px（798 画成 797）
//! 也会把整张图水平插值一遍，比图太宽再被 GPU 缩小一次更糊。

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::App;

use crate::media::image_cache::{self, CachedImage, fnv1a_64, rasterize_svg_bytes};
use crate::platform;
use crate::media::mermaid_engine::labels::split_labels;
use crate::media::mermaid_engine::{
    DiagramLabel, MAX_DIAGRAM_WIDTH, MERMAID_ENGINE_VERSION, MermaidDiagram, MermaidStatus,
};

/// 内存里最多留多少张图、多少像素字节（按 BGRA 计，GPU 纹理另占约同等大小）。
const MAX_MEMORY_DIAGRAMS: usize = 64;
const MAX_MEMORY_DIAGRAM_BYTES: usize = 16 * 1024 * 1024;
/// 复制图片到剪贴板时用的光栅倍率，与屏幕缩放无关，保证贴到别处够清楚。
const COPY_SCALE: f32 = 2.0;
/// 比可用宽度宽、要缩小的图按 8px 一档取宽度：拖动窗口时不至于每变一像素就重画一张。
const WIDTH_STEP: f32 = 8.0;
const MIN_DIAGRAM_WIDTH: f32 = 160.0;
/// 放大上限：原尺寸的 2 倍；且一张光栅图不超过 8MB（BGRA，GPU 纹理另占同样大小）、单边不超过 3200 像素，
/// 超大图放大也不会一下吃掉几十 MB。
const MAX_ZOOM_OF_NATURAL: f32 = 2.0;
const MAX_ZOOM_RASTER_BYTES: f32 = 8.0 * 1024.0 * 1024.0;
const MAX_RASTER_SIDE: f32 = 3200.0;
/// 记多少张图的原始宽度（只有一个数，不占什么内存）；超出时清掉已完成的。
const MAX_NATURAL_SIZES: usize = 512;
/// 拖动窗口改宽度时，宽度停稳这么久才按新宽度重画（期间先显示上一张），同一张图同时只画一张。
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);
/// 同一张图别的宽度的光栅图这么久没被画过就丢掉（含 GPU 纹理）。同一张图出现在两个宽度不同的卡片里时，
/// 两张每帧都会被画到，不会互相挤掉。
const STALE_VARIANT: Duration = Duration::from_millis(250);

/// 同一张图（源码 + 主题）在同一缩放倍率下的各个宽度归为一组。
type VariantGroup = (u64, u32);

/// 光栅倍率按 0.25 取整并限制在 1～3：同一块屏幕上的图共用一份缓存，窗口在两块屏之间拖动也不会无限出新图。
fn quantize_scale(scale: f32) -> f32 {
    let s = if scale.is_finite() { scale } else { 1.0 };
    ((s.clamp(1.0, 3.0) * 4.0).round() / 4.0).max(1.0)
}

fn source_key(source: &str, dark: bool) -> u64 {
    fnv1a_64(&[MERMAID_ENGINE_VERSION.as_bytes(), &[u8::from(dark)], source.as_bytes()])
}

fn raster_key(source_key: u64, scale: f32, width: f32) -> u64 {
    fnv1a_64(&[
        &source_key.to_le_bytes(),
        &scale.to_bits().to_le_bytes(),
        &width.to_bits().to_le_bytes(),
    ])
}

/// 适应卡片的宽度（显示全图）：放得下就按原尺寸（不缩放最清楚），放不下就缩到可用宽度（向下取到 8px 一档）。
fn fit_width(natural: f32, avail: f32) -> f32 {
    let avail = if avail.is_finite() { avail.max(MIN_DIAGRAM_WIDTH) } else { MAX_DIAGRAM_WIDTH };
    if natural.is_finite() && natural > 0.0 && natural <= avail + 0.5 {
        natural
    } else {
        ((avail / WIDTH_STEP).floor() * WIDTH_STEP).max(MIN_DIAGRAM_WIDTH)
    }
}

/// 一张图在卡片里的缩放范围 `(全图宽度, 放大上限宽度)`，都是逻辑像素。
pub fn zoom_range(natural_w: f32, natural_h: f32, avail: f32, scale: f32) -> (f32, f32) {
    let fit = fit_width(natural_w, avail);
    let known = |v: f32| v.is_finite() && v > 0.0 && v < f32::MAX / 2.0;
    if !known(natural_w) || !known(natural_h) {
        return (fit, fit);
    }
    let scale = quantize_scale(scale);
    let aspect = natural_h / natural_w;
    let by_side = (MAX_RASTER_SIDE - 1.0) / scale / aspect.max(1.0);
    let by_bytes = (MAX_ZOOM_RASTER_BYTES / 4.0 / aspect).sqrt() / scale;
    let max = (natural_w * MAX_ZOOM_OF_NATURAL).min(by_side).min(by_bytes).floor().max(fit);
    (fit, max)
}

/// 按缩放倍数（相对全图，1 = 全图）算出图在编辑区里画多宽。
pub fn diagram_width(natural_w: f32, natural_h: f32, avail: f32, zoom: f32, scale: f32) -> f32 {
    let (fit, max) = zoom_range(natural_w, natural_h, avail, scale);
    if zoom <= 1.0 { fit } else { (fit * zoom).min(max).round() }
}

/// `mermaid-svg` 关掉 responsive 后根元素写的是固定像素宽高（`width="638" height="488"`），直接读出来，免得为量尺寸多解析一遍。
fn svg_root_attr(svg: &str, name: &str) -> Option<f32> {
    let start = svg.find("<svg")?;
    let tag = &svg[start..start + svg[start..].find('>')?];
    let needle = format!(" {name}=\"");
    let at = tag.find(&needle)? + needle.len();
    let value = &tag[at..at + tag[at..].find('"')?];
    value.trim_end_matches("px").parse::<f32>().ok().filter(|w| w.is_finite() && *w > 0.0)
}

fn svg_root_width(svg: &str) -> Option<f32> {
    svg_root_attr(svg, "width")
}

fn svg_root_size(svg: &str) -> Option<(f32, f32)> {
    svg_root_width(svg).zip(svg_root_attr(svg, "height"))
}

#[derive(Clone)]
enum Entry {
    Pending,
    Ready(MermaidDiagram),
    Failed(String),
}

impl Entry {
    fn byte_size(&self) -> usize {
        match self {
            Entry::Ready(d) => d.cached.byte_size(),
            _ => 0,
        }
    }
}

/// 一张图的原始宽度：知道了才能在 UI 线程同步算出该用哪个宽度的光栅图。
#[derive(Clone)]
enum Natural {
    Pending,
    /// 原始宽、高
    Ready(f32, f32),
    Failed(String),
}

#[derive(Default)]
pub(super) struct DiagramCache {
    entries: HashMap<u64, Entry>,
    order: VecDeque<u64>,
    total_bytes: usize,
    natural: HashMap<u64, Natural>,
    /// 每张光栅图属于哪一组、最近一次被画到的时间
    variants: HashMap<u64, (VariantGroup, Instant)>,
    /// 每组等着重画的宽度、从什么时候起停在这个宽度
    respawn: HashMap<VariantGroup, (u32, Instant)>,
}

/// 编辑区本帧对一张图该做什么。
enum Lookup {
    Done(MermaidStatus),
    /// 第一次画：先量原始宽度
    First,
    /// 已知原始宽度，缺这个宽度的光栅图
    Raster(u64, f32),
    /// 宽度刚变，停稳了再画
    WakeAfter(Duration),
}

impl DiagramCache {
    fn touch(&mut self, key: u64) {
        if let Some(pos) = self.order.iter().position(|k| *k == key)
            && pos + 1 < self.order.len()
            && let Some(k) = self.order.remove(pos)
        {
            self.order.push_back(k);
        }
    }

    /// 写入一项；只有 `Pending` 槽位还在（未被关文档清掉）时才接受后台完成的结果。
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
        while self.order.len() > MAX_MEMORY_DIAGRAMS || self.total_bytes > MAX_MEMORY_DIAGRAM_BYTES {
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
        self.variants.remove(&key);
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_size());
            if let Entry::Ready(d) = prev {
                image_cache::queue_drop_image(d.cached.render_image.clone());
            }
        }
    }

    pub(super) fn clear(&mut self) {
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

    /// 丢掉同组里别的宽度、且最近没被画到的光栅图。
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

    fn group_in_flight(&self, group: VariantGroup) -> bool {
        self.variants
            .iter()
            .any(|(k, (g, _))| *g == group && matches!(self.entries.get(k), Some(Entry::Pending)))
    }

    fn lookup(&mut self, src_key: u64, scale: f32, avail_width: f32, zoom: f32) -> Lookup {
        let natural = match self.natural.get(&src_key) {
            None => {
                self.natural.insert(src_key, Natural::Pending);
                return Lookup::First;
            }
            Some(Natural::Pending) => return Lookup::Done(MermaidStatus::Rendering),
            Some(Natural::Failed(err)) => return Lookup::Done(MermaidStatus::Error(err.clone())),
            Some(Natural::Ready(w, h)) => (*w, *h),
        };
        let width = diagram_width(natural.0, natural.1, avail_width, zoom, scale);
        let key = raster_key(src_key, scale, width);
        let group = (src_key, scale.to_bits());
        let now = Instant::now();
        if let Some(entry) = self.entries.get(&key).cloned() {
            self.touch(key);
            self.variants.insert(key, (group, now));
            return Lookup::Done(match entry {
                Entry::Ready(d) => {
                    self.drop_stale_variants(key, group, now);
                    MermaidStatus::Ready(d)
                }
                Entry::Pending => MermaidStatus::Rendering,
                Entry::Failed(err) => MermaidStatus::Error(err),
            });
        }
        // 正在画别的宽度：等它画完（完成时会唤醒重绘）再按那时的宽度画，拖动窗口时不排长队
        if self.group_in_flight(group) {
            return Lookup::Done(MermaidStatus::Rendering);
        }
        // 手上已有这张图别的宽度可先显示时，等宽度停稳再画；没有就立即画
        let has_fallback = self
            .variants
            .iter()
            .any(|(k, (g, _))| *g == group && matches!(self.entries.get(k), Some(Entry::Ready(_))));
        if has_fallback {
            match self.respawn.get(&group).copied() {
                Some((w, since)) if w == width.to_bits() => {
                    let held = now.duration_since(since);
                    // 定时器可能比约定早一点点醒：没到时间就再约一次，免得停在旧图上
                    if held < RESIZE_DEBOUNCE {
                        return Lookup::WakeAfter(RESIZE_DEBOUNCE - held);
                    }
                }
                _ => {
                    self.respawn.insert(group, (width.to_bits(), now));
                    return Lookup::WakeAfter(RESIZE_DEBOUNCE);
                }
            }
        }
        self.respawn.remove(&group);
        self.entries.insert(key, Entry::Pending);
        self.order.push_back(key);
        self.variants.insert(key, (group, now));
        Lookup::Raster(key, width)
    }

    /// 第一次画某张图的后台结果：记下原始宽度，顺带收下按当时可用宽度画好的那张光栅图。
    /// 只有 `Pending` 还在（未被关文档清掉）时才接受。
    fn complete_first(&mut self, src_key: u64, scale: f32, natural: Natural, raster: Option<(u64, Entry)>) -> bool {
        if !matches!(self.natural.get(&src_key), Some(Natural::Pending)) {
            if let Some((_, Entry::Ready(d))) = raster {
                image_cache::queue_drop_image(d.cached.render_image.clone());
            }
            return false;
        }
        if self.natural.len() >= MAX_NATURAL_SIZES {
            self.natural.retain(|_, n| matches!(n, Natural::Pending));
        }
        self.natural.insert(src_key, natural);
        if let Some((key, entry)) = raster {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.entries.entry(key) {
                slot.insert(Entry::Pending);
                self.order.push_back(key);
            }
            self.variants.insert(key, ((src_key, scale.to_bits()), Instant::now()));
            self.complete(key, entry);
        }
        true
    }
}

pub(super) fn diagram_cache() -> &'static Mutex<DiagramCache> {
    static CACHE: OnceLock<Mutex<DiagramCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DiagramCache::default()))
}

/// `mermaid-svg` 出的 SVG 文本（解析器遇到不支持的写法会 panic，这里兜住）。
fn native_svg_text(source: &str, dark: bool) -> Result<String, String> {
    let src_owned = source.to_string();
    catch_unwind(AssertUnwindSafe(move || {
        let mut theme = if dark {
            mermaid_svg::Theme::dark()
        } else {
            mermaid_svg::Theme::default_theme()
        };
        theme.font_family = Cow::Borrowed(platform::UI_FONT);
        theme.responsive = false;
        mermaid_svg::render_with(&src_owned, &theme).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Mermaid parser encountered unsupported syntax".to_string()))
}

/// 光栅化成 `max_width` 以内；显示尺寸取「像素数 ÷ 倍率」，让纹理像素与屏幕像素一一对应。
/// 只有超大图被 3200px 边长上限压低了倍率时才退回逻辑尺寸（此时本来就要缩放）。
fn rasterize(svg_text: &str, max_width: f32, scale: f32) -> Result<MermaidDiagram, String> {
    let (cached, logical_w, logical_h) = rasterize_svg_bytes(svg_text.as_bytes(), max_width, scale)?;
    let (exact_w, exact_h) = (cached.width as f32 / scale, cached.height as f32 / scale);
    let pixel_exact = (exact_w - logical_w).abs() <= 1.0 / scale + 0.01
        && (exact_h - logical_h).abs() <= 1.0 / scale + 0.01;
    let (width, height) = if pixel_exact { (exact_w, exact_h) } else { (logical_w, logical_h) };
    Ok(MermaidDiagram {
        cached: Arc::new(cached),
        width,
        height,
        natural_width: svg_root_width(svg_text).unwrap_or(logical_w),
        natural_height: svg_root_attr(svg_text, "height").unwrap_or(logical_h),
        labels: Arc::from(Vec::new()),
    })
}

/// 编辑区用：文字从 SVG 里拆出来交给 GPUI 原生绘制，位图里只剩图形；拆不了就整张按位图画。
fn rasterize_with_labels(svg_text: &str, max_width: f32, scale: f32) -> Result<MermaidDiagram, String> {
    let split = svg_root_width(svg_text).zip(split_labels(svg_text));
    let Some((natural, (stripped, labels))) = split else {
        return rasterize(svg_text, max_width, scale);
    };
    let mut diagram = rasterize(&stripped, max_width, scale)?;
    // SVG 单位 → 显示逻辑像素，与光栅化时 resvg 用的比例一致（像素宽 ÷ 原宽 ÷ 倍率）
    let k = diagram.width / natural;
    let labels: Vec<DiagramLabel> = labels
        .into_iter()
        .map(|l| DiagramLabel {
            x: l.x * k,
            baseline: l.baseline * k,
            size: l.size * k,
            ..l
        })
        .collect();
    diagram.labels = Arc::from(labels);
    Ok(diagram)
}

/// 同步渲染一张图（不进缓存）：导出、复制图片与单元测试使用。
pub fn render_mermaid_sync(source: &str, dark: bool, scale: f32) -> Result<MermaidDiagram, String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("empty mermaid diagram".to_string());
    }
    native_svg_text(trimmed, dark).and_then(|svg| rasterize(&svg, MAX_DIAGRAM_WIDTH, quantize_scale(scale)))
}

/// 导出 HTML / Word 用的 Mermaid SVG。
pub fn mermaid_svg_for_export(source: &str, dark: bool) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    native_svg_text(trimmed, dark).ok()
}

/// 编辑区渲染入口：`avail_width` 是卡片里图表可用的逻辑宽度，`zoom` 是相对全图的放大倍数（1 = 全图）。内存命中直接返回；未命中登记 `Pending`，
/// 在后台线程解析 + 光栅化，完成后唤醒重绘。渲染热路径只做哈希查找，绝不在 UI 线程解析 Mermaid 或调用 `resvg`。
pub fn render_mermaid(source: &str, dark: bool, scale: f32, avail_width: f32, zoom: f32, cx: &mut App) -> MermaidStatus {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return MermaidStatus::Error("empty mermaid diagram".to_string());
    }
    let scale = quantize_scale(scale);
    let src_key = source_key(trimmed, dark);

    let lookup = match diagram_cache().lock() {
        Ok(mut cache) => cache.lookup(src_key, scale, avail_width, zoom),
        Err(_) => return MermaidStatus::Error("mermaid cache poisoned".to_string()),
    };
    let raster_job = match lookup {
        Lookup::Done(status) => return status,
        Lookup::WakeAfter(delay) => {
            let timer = cx.background_executor().timer(delay);
            cx.background_executor()
                .spawn(async move {
                    timer.await;
                    image_cache::notify_ui_refresh();
                })
                .detach();
            return MermaidStatus::Rendering;
        }
        Lookup::First => None,
        Lookup::Raster(key, width) => Some((key, width)),
    };

    let src_owned = trimmed.to_string();
    cx.background_executor()
        .spawn(async move {
            let svg = native_svg_text(&src_owned, dark);
            let inserted = match raster_job {
                // 已知原始宽度、只差这个宽度的光栅图（窗口宽度或缩放变了）
                Some((key, width)) => {
                    let entry = match svg.and_then(|svg| rasterize_with_labels(&svg, width, scale)) {
                        Ok(d) => Entry::Ready(d),
                        Err(e) => Entry::Failed(e),
                    };
                    diagram_cache().lock().map(|mut c| c.complete(key, entry)).unwrap_or(false)
                }
                // 第一次画：顺带量出原始宽度
                None => {
                    let (natural, raster) = match svg {
                        Ok(svg) => {
                            // 读不出原始尺寸时按「放不下、不能放大」处理，宽度固定为可用宽度那一档
                            let (nw, nh) = svg_root_size(&svg).unwrap_or((f32::MAX, f32::MAX));
                            let width = diagram_width(nw, nh, avail_width, zoom, scale);
                            let entry = match rasterize_with_labels(&svg, width, scale) {
                                Ok(d) => Entry::Ready(d),
                                Err(e) => Entry::Failed(e),
                            };
                            (Natural::Ready(nw, nh), Some((raster_key(src_key, scale, width), entry)))
                        }
                        Err(e) => (Natural::Failed(e), None),
                    };
                    diagram_cache()
                        .lock()
                        .map(|mut c| c.complete_first(src_key, scale, natural, raster))
                        .unwrap_or(false)
                }
            };
            if inserted {
                image_cache::notify_ui_refresh();
            }
        })
        .detach();
    MermaidStatus::Rendering
}

/// 复制图片按钮用：固定 2× 现画一张高清图（几毫秒），不占缓存。
pub fn get_cached_mermaid_image(source: &str, dark: bool) -> Option<Arc<CachedImage>> {
    render_mermaid_sync(source, dark, COPY_SCALE).ok().map(|d| d.cached)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagram_width_fits_the_card_without_gpu_scaling() {
        // 放得下按原尺寸；放不下缩到可用宽度并取 8px 一档
        // 全图：放得下按原尺寸；放不下缩到可用宽度并取 8px 一档
        assert_eq!(diagram_width(638.0, 488.0, 674.0, 1.0, 1.25), 638.0);
        assert_eq!(diagram_width(958.0, 560.0, 674.0, 1.0, 1.25), 672.0);
        assert_eq!(diagram_width(958.0, 560.0, 90.0, 1.0, 1.25), MIN_DIAGRAM_WIDTH);
        assert_eq!(diagram_width(f32::MAX, f32::MAX, 674.0, 3.0, 1.25), 672.0);
        // 放大相对全图；上限是原尺寸 2 倍
        assert_eq!(diagram_width(958.0, 560.0, 674.0, 1.25, 1.25), 840.0);
        assert_eq!(diagram_width(638.0, 488.0, 674.0, 10.0, 1.0), 1276.0);
        // 958×560 在 125% 下放到 2 倍要 9.4MB，超过 8MB 预算，上限收在预算内
        let big = diagram_width(958.0, 560.0, 674.0, 10.0, 1.25);
        assert!(big < 1916.0 && big * 1.25 * (big * 560.0 / 958.0) * 1.25 * 4.0 <= MAX_ZOOM_RASTER_BYTES + 1.0, "{big}");
        // 又高又大的图：全图本身就超出放大预算，不再允许放大
        assert_eq!(zoom_range(1200.0, 4000.0, 674.0, 2.0), (672.0, 672.0));
        // 细高的图放大受单边 3200px 限制
        let (_, tall_max) = zoom_range(300.0, 1500.0, 674.0, 1.0);
        assert!(tall_max * 5.0 <= MAX_RASTER_SIDE && tall_max > 300.0, "{tall_max}");
        assert_eq!(svg_root_size(r#"<svg xmlns="x" width="638" height="488">"#), Some((638.0, 488.0)));
        assert_eq!(svg_root_width(r#"<svg xmlns="x" width="638" height="488">"#), Some(638.0));
        assert_eq!(svg_root_width(r#"<svg width="100%">"#), None);
    }

    impl DiagramCache {
        fn lookup1(&mut self, src: u64, avail: f32) -> Lookup {
            self.lookup(src, 1.0, avail, 1.0)
        }
    }

    #[test]
    fn resizing_keeps_one_width_per_diagram_and_waits_for_it_to_settle() {
        let mut cache = DiagramCache::default();
        let src = 42;
        let group = (src, 1.0f32.to_bits());
        cache.natural.insert(src, Natural::Ready(900.0, 600.0));
        let dummy = || {
            let d = rasterize(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#, 10.0, 1.0).unwrap();
            Entry::Ready(d)
        };
        // 还没有任何一张：立即画
        let Lookup::Raster(k1, w1) = cache.lookup1(src, 860.0) else { panic!("first width rasters") };
        assert_eq!(w1, 856.0);
        // 第一张还在画：换宽度先不起新任务
        assert!(matches!(cache.lookup1(src, 800.0), Lookup::Done(MermaidStatus::Rendering)));
        assert!(cache.complete(k1, dummy()));
        // 有旧图可先显示：宽度一变先约好停稳后再看，拖动中每次变宽度都重新计时，不起任务
        assert!(matches!(cache.lookup1(src, 800.0), Lookup::WakeAfter(_)));
        assert!(matches!(cache.lookup1(src, 800.0), Lookup::WakeAfter(d) if d <= RESIZE_DEBOUNCE));
        assert!(matches!(cache.lookup1(src, 780.0), Lookup::WakeAfter(_)));
        assert!(!cache.entries.values().any(|e| matches!(e, Entry::Pending)), "no task while the width keeps changing");
        // 停稳够久才画；旧宽度一段时间没被画到，新图一用上就丢掉
        let past = Instant::now() - Duration::from_secs(1);
        cache.respawn.insert(group, (776.0f32.to_bits(), past)); // 780 取 8px 一档是 776
        cache.variants.insert(k1, (group, past));
        let Lookup::Raster(k2, _) = cache.lookup1(src, 780.0) else { panic!("settled width rasters") };
        assert!(cache.complete(k2, dummy()));
        assert!(matches!(cache.lookup1(src, 780.0), Lookup::Done(MermaidStatus::Ready(_))));
        assert!(!cache.entries.contains_key(&k1), "stale width dropped");
        assert_eq!(cache.order.len(), 1);
    }

    #[test]
    fn display_size_maps_one_texture_pixel_to_one_screen_pixel() {
        let svg = native_svg_text("sequenceDiagram\n  用户->>前端: 点击登录\n  前端-->>用户: 跳转首页", false).unwrap();
        let natural = svg_root_width(&svg).unwrap();
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            for max_w in [natural, natural * 0.7] {
                let d = rasterize(&svg, max_w, scale).unwrap();
                // 显示尺寸 × 倍率必须正好是纹理像素数，否则 GPU 线性采样会把整张图插值糊掉
                assert!((d.width * scale - d.cached.width as f32).abs() < 1e-3, "scale {scale}: {} vs {}", d.width * scale, d.cached.width);
                assert!((d.height * scale - d.cached.height as f32).abs() < 1e-3);
                assert!(d.width <= max_w + 1.0 / scale);
            }
        }
    }
}
