//! Mermaid 图表渲染：纯 Rust `mermaid-svg 0.7` 出 SVG，`resvg` 按窗口缩放倍率光栅化。
//! 不再借助离屏 WebView2 + 官方 Mermaid JS：省掉 WebView2 进程（实测 6 个子进程约 400MB）、
//! 2.5MB 内嵌脚本和首屏数秒等待；单张图解析排版不到 1ms，光栅化几毫秒，后台线程完成，不落盘缓存。

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::App;

use crate::media::image_cache::{self, CachedImage, fnv1a_64, rasterize_svg_bytes};
use crate::platform;
use crate::media::mermaid_engine::{
    MAX_DIAGRAM_WIDTH, MERMAID_ENGINE_VERSION, MermaidDiagram, MermaidStatus,
};

/// 内存里最多留多少张图、多少像素字节（按 BGRA 计，GPU 纹理另占约同等大小）。
const MAX_MEMORY_DIAGRAMS: usize = 64;
const MAX_MEMORY_DIAGRAM_BYTES: usize = 16 * 1024 * 1024;
/// 复制图片到剪贴板时用的光栅倍率，与屏幕缩放无关，保证贴到别处够清楚。
const COPY_SCALE: f32 = 2.0;

/// 光栅倍率按 0.25 取整并限制在 1～3：同一块屏幕上的图共用一份缓存，窗口在两块屏之间拖动也不会无限出新图。
fn quantize_scale(scale: f32) -> f32 {
    let s = if scale.is_finite() { scale } else { 1.0 };
    ((s.clamp(1.0, 3.0) * 4.0).round() / 4.0).max(1.0)
}

fn diagram_key(source: &str, dark: bool, scale: f32) -> u64 {
    fnv1a_64(&[
        MERMAID_ENGINE_VERSION.as_bytes(),
        &[u8::from(dark)],
        &scale.to_bits().to_le_bytes(),
        source.as_bytes(),
    ])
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

#[derive(Default)]
pub(super) struct DiagramCache {
    entries: HashMap<u64, Entry>,
    order: VecDeque<u64>,
    total_bytes: usize,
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

fn rasterize(svg_text: &str, scale: f32) -> Result<MermaidDiagram, String> {
    let (cached, width, height) = rasterize_svg_bytes(svg_text.as_bytes(), MAX_DIAGRAM_WIDTH, scale)?;
    Ok(MermaidDiagram {
        cached: Arc::new(cached),
        width,
        height,
    })
}

/// 同步渲染一张图（不进缓存）：导出、复制图片与单元测试使用。
pub fn render_mermaid_sync(source: &str, dark: bool, scale: f32) -> Result<MermaidDiagram, String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("empty mermaid diagram".to_string());
    }
    native_svg_text(trimmed, dark).and_then(|svg| rasterize(&svg, quantize_scale(scale)))
}

/// 导出 HTML / Word 用的 Mermaid SVG。
pub fn mermaid_svg_for_export(source: &str, dark: bool) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    native_svg_text(trimmed, dark).ok()
}

/// 编辑区渲染入口：内存命中直接返回；未命中登记 `Pending` 并在后台线程解析 + 光栅化，完成后唤醒重绘。
/// 渲染热路径只做一次哈希查找，绝不在 UI 线程解析 Mermaid 或调用 `resvg`。
pub fn render_mermaid(source: &str, dark: bool, scale: f32, cx: &mut App) -> MermaidStatus {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return MermaidStatus::Error("empty mermaid diagram".to_string());
    }
    let scale = quantize_scale(scale);
    let key = diagram_key(trimmed, dark, scale);

    {
        let Ok(mut cache) = diagram_cache().lock() else {
            return MermaidStatus::Error("mermaid cache poisoned".to_string());
        };
        if let Some(entry) = cache.entries.get(&key).cloned() {
            cache.touch(key);
            return match entry {
                Entry::Ready(d) => MermaidStatus::Ready(d),
                Entry::Pending => MermaidStatus::Rendering,
                Entry::Failed(err) => MermaidStatus::Error(err),
            };
        }
        cache.entries.insert(key, Entry::Pending);
        cache.order.push_back(key);
    }

    let src_owned = trimmed.to_string();
    cx.background_executor()
        .spawn(async move {
            let entry = match native_svg_text(&src_owned, dark).and_then(|svg| rasterize(&svg, scale)) {
                Ok(d) => Entry::Ready(d),
                Err(e) => Entry::Failed(e),
            };
            let inserted = diagram_cache()
                .lock()
                .map(|mut c| c.complete(key, entry))
                .unwrap_or(false);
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
