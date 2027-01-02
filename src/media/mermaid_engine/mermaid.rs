//! Mermaid 图表渲染：纯 Rust `mermaid-svg 0.8` 出 SVG，`resvg` 按窗口缩放倍率光栅化。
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

use crate::media::image_cache::{self, fnv1a_64, rasterize_svg_bytes};
use crate::platform;
use crate::media::mermaid_engine::labels::split_labels;
use crate::media::mermaid_engine::{
    DiagramLabel, MAX_DIAGRAM_WIDTH, MERMAID_ENGINE_VERSION, MermaidDiagram, MermaidStatus,
};
use crate::media::vector_view::VectorView;
use crate::whiteboard::codec::export::encode_png_rgba;

/// 内存里最多留多少张图、多少像素字节（按 BGRA 计，GPU 纹理另占约同等大小）。
const MAX_MEMORY_DIAGRAMS: usize = 32;
const MAX_MEMORY_DIAGRAM_BYTES: usize = 8 * 1024 * 1024;
/// 比可用宽度宽、要缩小的图按 8px 一档取宽度：拖动窗口时不至于每变一像素就重画一张。
const WIDTH_STEP: f32 = 8.0;
const MIN_DIAGRAM_WIDTH: f32 = 160.0;
/// 记多少张图的原始宽度（只有一个数，不占什么内存）；超出时清掉已完成的。
const MAX_NATURAL_SIZES: usize = 512;
/// 拖动窗口改宽度时，宽度停稳这么久才按新宽度重画（期间先显示上一张），同一张图同时只画一张。
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);
/// 同一张图别的宽度的光栅图这么久没被画过就丢掉（含 GPU 纹理）。同一张图出现在两个宽度不同的卡片里时，
/// 两张每帧都会被画到，不会互相挤掉。
const STALE_VARIANT: Duration = Duration::from_millis(250);
/// 这么久内画过的光栅图算作还在屏幕上，超出内存预算也不挤掉：几张大图同屏时总量超过预算，
/// 挤掉一张它下一帧就重画、画完再挤掉另一张，卡片左上角的「正在渲染图表」会一直闪。
const IN_VIEW: Duration = Duration::from_secs(1);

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

pub fn mermaid_source_key(source: &str, dark: bool) -> u64 {
    source_key(source, dark)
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

/// 图在编辑区里画多宽（逻辑像素）：卡片里始终显示全图，放大看交给图片查看器。
pub fn diagram_width(natural_w: f32, avail: f32) -> f32 {
    fit_width(natural_w, avail)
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
    /// 原始宽度
    Ready(f32),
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

    /// 超出条数或字节预算时，从最久没用的开始丢；屏幕上的（[`IN_VIEW`] 内画过）一张不丢，预算只回收滚走的图。
    fn evict_to_budget(&mut self, keep: u64) {
        let now = Instant::now();
        while self.order.len() > MAX_MEMORY_DIAGRAMS || self.total_bytes > MAX_MEMORY_DIAGRAM_BYTES {
            let in_view = |k: &u64| {
                self.variants
                    .get(k)
                    .is_some_and(|(_, used)| now.duration_since(*used) < IN_VIEW)
            };
            let Some(pos) = self.order.iter().position(|k| {
                *k != keep && !matches!(self.entries.get(k), Some(Entry::Pending)) && !in_view(k)
            }) else {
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

    pub(super) fn prune_keeping(&mut self, keep_src_keys: &std::collections::HashSet<u64>) {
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
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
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

    fn lookup(&mut self, src_key: u64, scale: f32, avail_width: f32) -> Lookup {
        let natural = match self.natural.get(&src_key) {
            None => {
                self.natural.insert(src_key, Natural::Pending);
                return Lookup::First;
            }
            Some(Natural::Pending) => return Lookup::Done(MermaidStatus::Rendering),
            Some(Natural::Failed(err)) => return Lookup::Done(MermaidStatus::Error(err.clone())),
            Some(Natural::Ready(w)) => *w,
        };
        let width = diagram_width(natural, avail_width);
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

/// 同步渲染一张图（不进缓存）：单元测试使用。
#[cfg(test)]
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

/// 编辑区渲染入口：`avail_width` 是卡片里图表可用的逻辑宽度。内存命中直接返回；未命中登记 `Pending`，
/// 在后台线程解析 + 光栅化，完成后唤醒重绘。渲染热路径只做哈希查找，绝不在 UI 线程解析 Mermaid 或调用 `resvg`。
pub fn render_mermaid(source: &str, dark: bool, scale: f32, avail_width: f32, cx: &mut App) -> MermaidStatus {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return MermaidStatus::Error("empty mermaid diagram".to_string());
    }
    let scale = quantize_scale(scale);
    let src_key = source_key(trimmed, dark);

    let lookup = match diagram_cache().lock() {
        Ok(mut cache) => cache.lookup(src_key, scale, avail_width),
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
                // 已知原始宽度、只差这个宽度的光栅图（窗口宽度或屏幕缩放变了）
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
                            // 读不出原始宽度时按「放不下」处理，宽度固定为可用宽度那一档
                            let nw = svg_root_width(&svg).unwrap_or(f32::MAX);
                            let width = diagram_width(nw, avail_width);
                            let entry = match rasterize_with_labels(&svg, width, scale) {
                                Ok(d) => Entry::Ready(d),
                                Err(e) => Entry::Failed(e),
                            };
                            (Natural::Ready(nw), Some((raster_key(src_key, scale, width), entry)))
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

/// 复制图片到剪贴板用：按 SVG 原尺寸高倍光栅化（不受编辑区 760px 宽或查看器 8MB 垫底图限制），
/// 直接产出非预乘 RGBA 像素，不创建 GPU 纹理也不占缓存。
pub fn render_mermaid_for_copy(source: &str, dark: bool) -> Result<(Vec<u8>, u32, u32), String> {
    mermaid_for_viewer(source, dark)?.render_for_copy()
}

/// 存成图片文件的格式
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiagramFile {
    Svg,
    Png { scale: f32, transparent: bool },
}

impl DiagramFile {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png { .. } => "png",
        }
    }
}

/// 图表存成文件的内容。固定用浅色配色，放进别的文档里颜色不随 Plume 主题变。
/// 第二项：图太大、PNG 没能用上选的倍数时，实际用的倍数。
pub fn mermaid_file(source: &str, format: DiagramFile) -> Result<(Vec<u8>, Option<f32>), String> {
    let svg = native_svg_text(source.trim(), false)?;
    let DiagramFile::Png { scale, transparent } = format else {
        return Ok((svg.into_bytes(), None));
    };
    let view = VectorView::svg(svg.as_bytes(), false)?;
    let (rgba, width, height) = view.render_at(scale, (!transparent).then_some([0xff; 3]))?;
    let png = encode_png_rgba(&rgba, width, height).map_err(|e| e.to_string())?;
    let used = width as f32 / view.size().0;
    Ok((png, (used < scale * 0.99).then_some(used)))
}

/// 图片查看器用：矢量图，以 SVG 原尺寸为逻辑尺寸（不像卡片那样压到 760px 宽），放大多少都清楚。
/// 深色主题的 Mermaid SVG 画布透明且前景偏浅，复制到剪贴板时预填深色底，避免 CF_DIB 白底混色发虚。
pub fn mermaid_for_viewer(source: &str, dark: bool) -> Result<VectorView, String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("empty mermaid diagram".to_string());
    }
    let copy_bg = dark.then_some([0x1d, 0x1d, 0x1f]);
    VectorView::svg_with_copy_bg(native_svg_text(trimmed, dark)?.as_bytes(), false, copy_bg)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagram_width_fits_the_card_without_gpu_scaling() {
        // 放得下按原尺寸；放不下缩到可用宽度并取 8px 一档
        assert_eq!(diagram_width(638.0, 674.0), 638.0);
        assert_eq!(diagram_width(958.0, 674.0), 672.0);
        assert_eq!(diagram_width(958.0, 90.0), MIN_DIAGRAM_WIDTH);
        assert_eq!(diagram_width(f32::MAX, 674.0), 672.0);
        assert_eq!(svg_root_width(r#"<svg xmlns="x" width="638" height="488">"#), Some(638.0));
        assert_eq!(svg_root_width(r#"<svg width="100%">"#), None);
    }

    impl DiagramCache {
        fn lookup1(&mut self, src: u64, avail: f32) -> Lookup {
            self.lookup(src, 1.0, avail)
        }
    }

    #[test]
    fn diagram_files_keep_the_chosen_scale_and_background() {
        let code = "flowchart LR\n  A --> B";
        let (svg, _) = mermaid_file(code, DiagramFile::Svg).unwrap();
        let natural = svg_root_width(std::str::from_utf8(&svg).unwrap()).unwrap();
        for (scale, transparent) in [(1.0, false), (3.0, true)] {
            let (png, reduced) = mermaid_file(code, DiagramFile::Png { scale, transparent }).unwrap();
            let image = image::load_from_memory(&png).unwrap().into_rgba8();
            assert_eq!(image.width(), (natural * scale).ceil() as u32);
            assert_eq!(image.get_pixel(0, 0).0[3], if transparent { 0 } else { 255 });
            assert_eq!(reduced, None);
        }
        // 太宽的图会降低倍数，并告诉用户实际用了多少
        let wide = format!("flowchart LR\n{}", (0..120).map(|i| format!("  n{i}[Step number {i}] --> n{}\n", i + 1)).collect::<String>());
        let (png, reduced) = mermaid_file(&wide, DiagramFile::Png { scale: 3.0, transparent: false }).unwrap();
        assert!(reduced.is_some_and(|scale| scale < 3.0));
        assert!(image::load_from_memory(&png).unwrap().width() <= 16384);
        assert!(mermaid_file("not a diagram", DiagramFile::Svg).is_err());
    }

    #[test]
    fn resizing_keeps_one_width_per_diagram_and_waits_for_it_to_settle() {
        let mut cache = DiagramCache::default();
        let src = 42;
        let group = (src, 1.0f32.to_bits());
        cache.natural.insert(src, Natural::Ready(900.0));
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
    fn diagrams_on_screen_stay_cached_past_the_byte_budget() {
        let mut cache = DiagramCache::default();
        // 1400×1000 BGRA 约 5.6MB：两张同屏就超过 8MB 预算
        let big = || {
            let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1400" height="1000"/>"#;
            Entry::Ready(rasterize(svg, 1400.0, 1.0).unwrap())
        };
        for src in [1u64, 2, 3] {
            cache.natural.insert(src, Natural::Ready(1400.0));
        }
        // 先画好：光栅化慢（并行跑测试时可能超过 1 秒），不能夹在两次查缓存之间，否则第一张已经算滚走了
        let (first, second, third) = (big(), big(), big());
        let Lookup::Raster(k1, _) = cache.lookup1(1, 1400.0) else { panic!("first diagram rasters") };
        assert!(cache.complete(k1, first));
        let Lookup::Raster(k2, _) = cache.lookup1(2, 1400.0) else { panic!("second diagram rasters") };
        assert!(cache.complete(k2, second));
        // 两张都在屏幕上：谁也不能被挤掉，否则会轮流重画、一直闪「正在渲染」
        assert!(matches!(cache.lookup1(1, 1400.0), Lookup::Done(MermaidStatus::Ready(_))));
        assert!(matches!(cache.lookup1(2, 1400.0), Lookup::Done(MermaidStatus::Ready(_))));
        // 早就滚走的那张给新图让位
        cache.variants.get_mut(&k1).unwrap().1 = Instant::now() - Duration::from_secs(5);
        let Lookup::Raster(k3, _) = cache.lookup1(3, 1400.0) else { panic!("third diagram rasters") };
        assert!(cache.complete(k3, third));
        assert!(!cache.entries.contains_key(&k1), "off-screen diagram dropped");
        assert!(cache.entries.contains_key(&k2) && cache.entries.contains_key(&k3));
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

    #[test]
    fn wide_mermaid_copy_renders_at_natural_size_without_760px_cap() {
        let wide_src = "flowchart LR\n  A[请求入口服务] --> B[鉴权网关模块] --> C[业务编排中心] --> D[订单核心处理] --> E[库存扣减服务] --> F[消息队列投递] --> G[异步归档存储]";
        let svg = native_svg_text(wide_src, false).unwrap();
        let natural_w = svg_root_width(&svg).unwrap();
        assert!(natural_w > MAX_DIAGRAM_WIDTH, "test diagram must exceed 760px: {natural_w}");

        let (rgba, w, h) = render_mermaid_for_copy(wide_src, false).unwrap();
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
        // 不能再被压到 760 * 2 = 1520px，至少应达到原尺寸的 2.5 倍以上
        assert!(
            w as f32 >= natural_w * 2.5,
            "copied width {w} should scale from natural width {natural_w}, not 760px cap"
        );

        // 深色模式下复制 Mermaid 应预填不透明深色画布底（#1d1d1f），避免在 CF_DIB 白底上看不清浅色文字与箭头
        let (dark_rgba, dw, dh) = render_mermaid_for_copy(wide_src, true).unwrap();
        assert_eq!(dark_rgba.len(), (dw as usize) * (dh as usize) * 4);
        assert_eq!(&dark_rgba[0..4], &[0x1d, 0x1d, 0x1f, 255]);
    }
}
