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

/// 获取指定 Mermaid 源码的最佳可用渲染结果，并在后台按需读取磁盘缓存、渲染预览及启动官方 Mermaid v11 渲染。
/// 渲染热路径只做纯内存哈希查找，绝不在 UI 线程同步读盘、解析 Mermaid 或调用 `resvg` 光栅化。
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
        StartBgLoad,
    }

    let decision = ENGINE.with(|state| {
        let mut s = state.borrow_mut();

        if let Some(entry) = s.done.get(&key) {
            return match entry {
                OfficialEntry::Ready(d) => Decision::Ready(d.clone()),
                OfficialEntry::Failed(err) => Decision::OfficialFailed(err.clone()),
            };
        }

        if s.mermaid_bg_loading.contains(&key)
            || s.drawing.contains(&key)
            || s.queue.iter().any(|j| j.key == key)
        {
            return Decision::Pending;
        }

        s.mermaid_bg_loading.insert(key);
        Decision::StartBgLoad
    });

    let cached_fallback = || -> Option<MermaidDiagram> {
        fallback_cache()
            .lock()
            .ok()
            .and_then(|c| c.get(&key).and_then(|r| r.as_ref().ok().cloned()))
    };

    match decision {
        Decision::Ready(diagram) => MermaidStatus::Ready(diagram),
        Decision::Pending => MermaidStatus::Rendering {
            preview: cached_fallback(),
        },
        Decision::StartBgLoad => {
            let src_owned = trimmed.to_string();
            let preview = cached_fallback();
            cx.spawn(async move |cx| {
                // 1. 后台线程优先查磁盘缓存并光栅化（秒开且零阻塞主线程）
                let disk_hit = cx
                    .background_executor()
                    .spawn(async move {
                        let svg_bytes = read_disk_svg(key)?;
                        rasterize_official_svg(&svg_bytes).ok()
                    })
                    .await;
                if let Some(diagram) = disk_hit {
                    ENGINE.with(|state| {
                        let mut s = state.borrow_mut();
                        s.mermaid_bg_loading.remove(&key);
                        s.insert(key, OfficialEntry::Ready(diagram));
                    });
                    image_cache::notify_ui_refresh();
                    return;
                }

                // 2. 磁盘未命中：在后台线程生成纯 Rust 即时预览图
                let src_fb = src_owned.clone();
                let fb_res = cx
                    .background_executor()
                    .spawn(async move { render_mermaid_fallback_sync(&src_fb, dark) })
                    .await;

                let (unavailable, should_spawn_worker) = ENGINE.with(|state| {
                    let mut s = state.borrow_mut();
                    s.mermaid_bg_loading.remove(&key);
                    if s.done.contains_key(&key) {
                        return (false, false);
                    }
                    if s.webview2_unavailable || webview2_disabled() {
                        match fb_res {
                            Ok(d) => s.insert(key, OfficialEntry::Ready(d)),
                            Err(e) => s.insert(key, OfficialEntry::Failed(e)),
                        }
                        return (true, false);
                    }
                    if s.drawing.contains(&key) || s.queue.iter().any(|j| j.key == key) {
                        return (false, false);
                    }
                    let spawn = s.enqueue(RenderJob {
                        key,
                        kind: JobKind::Mermaid {
                            source: src_owned,
                            dark,
                        },
                    });
                    (false, spawn)
                });
                let _ = unavailable;
                image_cache::notify_ui_refresh();
                if should_spawn_worker {
                    run_webview2_worker(cx).await;
                }
            })
            .detach();
            MermaidStatus::Rendering { preview }
        }
        Decision::OfficialFailed(official_err) => {
            if official_err.contains("foreignObject") {
                if let Some(fallback) = cached_fallback() {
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

