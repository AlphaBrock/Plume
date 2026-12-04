//! Mermaid 图表渲染入口、磁盘缓存查询与纯 Rust `mermaid-svg` 回退引擎。

use std::borrow::Cow;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::App;

use crate::media::image_cache::{CachedImage, fnv1a_64, rasterize_svg_bytes};
use crate::platform;
use super::*;
use super::worker::run_webview2_worker;

pub fn diagram_cache_key(source: &str, dark: bool) -> u64 {
    fnv1a_64(&[
        MERMAID_VERSION.as_bytes(),
        &[u8::from(dark)],
        source.as_bytes(),
    ])
}

/// 纯 Rust `mermaid-svg 0.7` 同步渲染（首帧即时预览、无 WebView2 环境永久回退、单元测试使用）。
pub fn render_mermaid_fallback_sync(source: &str, dark: bool) -> Result<MermaidDiagram, String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("empty mermaid diagram".to_string());
    }

    let key = diagram_cache_key(trimmed, dark);
    if let Ok(cache) = fallback_cache().lock() {
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
    }

    let result = fallback_svg_text(trimmed, dark).and_then(|svg_text| {
        let (cached, width, height) = rasterize_svg_bytes(svg_text.as_bytes(), MAX_DIAGRAM_WIDTH, 2.0)?;
        Ok(MermaidDiagram {
            cached: Arc::new(cached),
            width,
            height,
        })
    });

    if let Ok(mut cache) = fallback_cache().lock() {
        if cache.len() >= MAX_MEMORY_DIAGRAMS {
            for (_, prev) in cache.drain() {
                if let Ok(diag) = prev {
                    image_cache::queue_drop_image(diag.cached.render_image.clone());
                }
            }
        }
        cache.insert(key, result.clone());
    }
    result
}

/// 纯 Rust `mermaid-svg` 出的 SVG 文本（解析器遇到不支持的写法会 panic，这里兜住）。
fn fallback_svg_text(source: &str, dark: bool) -> Result<String, String> {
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
    .unwrap_or_else(|_| Err("Mermaid fallback parser encountered unsupported syntax".to_string()))
}

pub(super) fn fallback_cache() -> &'static Mutex<HashMap<u64, Result<MermaidDiagram, String>>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Result<MermaidDiagram, String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 导出 HTML 用的 Mermaid SVG：官方 Mermaid 渲染过的（磁盘缓存）优先，没有就用纯 Rust 引擎现出。
pub fn mermaid_svg_for_export(source: &str, dark: bool) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(svg) = read_disk_svg(diagram_cache_key(trimmed, dark)).and_then(|b| String::from_utf8(b).ok()) {
        return Some(svg);
    }
    fallback_svg_text(trimmed, dark).ok()
}


pub(super) fn rasterize_official_svg(svg_bytes: &[u8]) -> Result<MermaidDiagram, String> {
    let (cached, width, height) = rasterize_svg_bytes(svg_bytes, MAX_DIAGRAM_WIDTH, 2.0)?;
    Ok(MermaidDiagram {
        cached: Arc::new(cached),
        width,
        height,
    })
}

/// 获取指定 Mermaid 源码的最佳可用渲染结果，并在后台按需启动官方 Mermaid v11 渲染。
pub fn render_mermaid(source: &str, dark: bool, cx: &mut App) -> MermaidStatus {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return MermaidStatus::Error("empty mermaid diagram".to_string());
    }

    let key = diagram_cache_key(trimmed, dark);

    enum Decision {
        Ready(MermaidDiagram),
        OfficialFailed(String),
        Pending,
        Unavailable,
        SpawnAndPending,
    }

    let decision = ENGINE.with(|state| {
        let mut s = state.borrow_mut();

        if let Some(entry) = s.done.get(&key) {
            return match entry {
                OfficialEntry::Ready(d) => Decision::Ready(d.clone()),
                OfficialEntry::Failed(err) => Decision::OfficialFailed(err.clone()),
            };
        }

        // 先查本地磁盘缓存（已由官方 v11 渲染过的 SVG，秒开！）
        if let Some(svg_bytes) = read_disk_svg(key) {
            if let Ok(diagram) = rasterize_official_svg(&svg_bytes) {
                s.insert(key, OfficialEntry::Ready(diagram.clone()));
                return Decision::Ready(diagram);
            }
        }

        if s.webview2_unavailable || webview2_disabled() {
            return Decision::Unavailable;
        }

        if s.drawing.contains(&key) || s.queue.iter().any(|j| j.key == key) {
            return Decision::Pending;
        }

        if s.enqueue(RenderJob {
            key,
            kind: JobKind::Mermaid {
                source: trimmed.to_string(),
                dark,
            },
        }) {
            Decision::SpawnAndPending
        } else {
            Decision::Pending
        }
    });

    match decision {
        Decision::Ready(diagram) => MermaidStatus::Ready(diagram),
        Decision::SpawnAndPending => {
            cx.spawn(async move |cx| run_webview2_worker(cx).await)
                .detach();
            let preview = render_mermaid_fallback_sync(trimmed, dark).ok();
            MermaidStatus::Rendering { preview }
        }
        Decision::Pending => {
            let preview = render_mermaid_fallback_sync(trimmed, dark).ok();
            MermaidStatus::Rendering { preview }
        }
        Decision::Unavailable => match render_mermaid_fallback_sync(trimmed, dark) {
            Ok(d) => MermaidStatus::Ready(d),
            Err(e) => MermaidStatus::Error(e),
        },
        Decision::OfficialFailed(official_err) => {
            // 某些图表类型在官方 v11 中强制使用 foreignObject（resvg 不支持 HTML 嵌套）时，
            // 自动回退到纯 SVG 的 mermaid-svg 0.7 引擎。
            if official_err.contains("foreignObject") {
                if let Ok(fallback) = render_mermaid_fallback_sync(trimmed, dark) {
                    return MermaidStatus::Ready(fallback);
                }
            }
            MermaidStatus::Error(official_err)
        }
    }
}

/// 获取已缓存的 Mermaid 图片（供“复制图片”按钮写入系统剪贴板）。
pub fn get_cached_mermaid_image(source: &str, dark: bool) -> Option<Arc<CachedImage>> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = diagram_cache_key(trimmed, dark);
    let official = ENGINE.with(|state| {
        if let Some(OfficialEntry::Ready(d)) = state.borrow().done.get(&key) {
            return Some(d.cached.clone());
        }
        None
    });
    if official.is_some() {
        return official;
    }
    render_mermaid_fallback_sync(trimmed, dark)
        .ok()
        .map(|d| d.cached)
}

