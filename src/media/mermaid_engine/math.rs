//! MathJax 数学公式渲染、尺寸解析、按色光栅化与磁盘缓存。

use std::sync::Arc;

use gpui_kit::{App, Hsla, Rgba};

use crate::media::image_cache::{self, fnv1a_64, rasterize_svg_bytes};
use super::*;
use super::worker::run_webview2_worker;

pub fn math_cache_key(tex: &str, display: bool) -> u64 {
    fnv1a_64(&[
        b"math",
        MATHJAX_VERSION.as_bytes(),
        &[u8::from(display)],
        tex.as_bytes(),
    ])
}

/// 从 SVG 根元素上取驱动页写进去的尺寸属性。
fn svg_attr_f32(svg: &str, name: &str) -> Option<f32> {
    let head = &svg[..svg.find('>')?];
    let at = head.find(&format!(" {name}=\""))? + name.len() + 3;
    let rest = &head[at..];
    rest[..rest.find('"')?].parse().ok()
}

pub(super) fn math_svg_from(svg: String) -> Option<MathSvg> {
    Some(MathSvg {
        width_em: svg_attr_f32(&svg, "data-plume-w")?,
        height_em: svg_attr_f32(&svg, "data-plume-h")?,
        depth_em: svg_attr_f32(&svg, "data-plume-d")?,
        svg,
    })
}

fn read_disk_math(key: u64) -> Option<MathSvg> {
    let bytes = std::fs::read(cache_dir_named("math-cache")?.join(format!("{key:016x}.svg"))).ok()?;
    math_svg_from(String::from_utf8(bytes).ok()?)
}

pub(super) fn take_math_disk_prune_flag() -> bool {
    ENGINE.with(|e| !std::mem::replace(&mut e.borrow_mut().math_disk_pruned, true))
}

pub(super) fn write_disk_math_with_prune(key: u64, svg: &MathSvg, prune: bool) {
    let Some(dir) = cache_dir_named("math-cache") else {
        return;
    };
    write_disk_file(&dir, key, svg.svg.as_bytes(), prune.then_some(MAX_DISK_FORMULAS));
}

fn hex_color(color: Hsla) -> String {
    let c = Rgba::from(color);
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

/// 把公式 SVG 按字号和颜色画成图（SVG 按 16px 字号排的，这里整体缩放）。
pub(super) fn rasterize_math(svg: &MathSvg, font_px: f32, color: Hsla, scale: f32) -> Result<MathImage, String> {
    let colored = svg.svg.replace("currentColor", &hex_color(color));
    let em = font_px * MATH_SCALE;
    let zoom = em / 16.0;
    let (cached, w16, h16) = rasterize_svg_bytes(colored.as_bytes(), f32::MAX, zoom * scale.max(1.0))?;
    let height = h16 * zoom;
    Ok(MathImage {
        cached: Arc::new(cached),
        width: w16 * zoom,
        height,
        baseline: height - svg.depth_em * em,
    })
}

/// 取一条公式的图：缓存里有就直接给，没有就放到后台线程查磁盘缓存/光栅化或排进 MathJax 队列。
/// 渲染热路径只做纯内存哈希查找，绝不在 UI 线程同步读盘或调用 `resvg` 光栅化。
pub fn render_math(tex: &str, display: bool, font_px: f32, color: Hsla, scale: f32, cx: &mut App) -> MathStatus {
    let tex = tex.trim();
    if tex.is_empty() {
        return MathStatus::Failed("empty formula".to_string());
    }
    let key = math_cache_key(tex, display);
    let raster_key = (key, font_px.to_bits(), u32::from_be_bytes(hex_rgba(color)), scale.to_bits());

    enum Decision {
        Done(MathStatus),
        RasterizeInBg(Arc<MathSvg>),
        LoadDiskOrEnqueue,
    }
    let decision = ENGINE.with(|state| {
        let mut s = state.borrow_mut();
        if let Some(img) = s.math_rasters.get(&raster_key) {
            return Decision::Done(MathStatus::Ready(img.clone()));
        }
        match s.math_done.get(&key).cloned() {
            Some(Ok(svg)) => {
                if s.math_rasterizing.insert(raster_key) {
                    return Decision::RasterizeInBg(svg);
                }
                return Decision::Done(MathStatus::Pending);
            }
            Some(Err(err)) => return Decision::Done(MathStatus::Failed(err)),
            None => {}
        }
        if s.math_disk_loading.contains(&key)
            || s.drawing.contains(&key)
            || s.queue.iter().any(|j| j.key == key)
        {
            return Decision::Done(MathStatus::Pending);
        }
        if s.webview2_unavailable || webview2_disabled() {
            return Decision::Done(MathStatus::Unavailable);
        }
        s.math_disk_loading.insert(key);
        Decision::LoadDiskOrEnqueue
    });

    match decision {
        Decision::Done(status) => status,
        Decision::RasterizeInBg(svg) => {
            cx.spawn(async move |cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { rasterize_math(&svg, font_px, color, scale) })
                    .await;
                ENGINE.with(|state| {
                    let mut s = state.borrow_mut();
                    s.math_rasterizing.remove(&raster_key);
                    match res {
                        Ok(img) => {
                            if s.math_rasters.len() >= MAX_MATH_RASTERS {
                                for (_, prev) in s.math_rasters.drain() {
                                    image_cache::queue_drop_image(prev.cached.render_image.clone());
                                }
                            }
                            s.math_rasters.insert(raster_key, Arc::new(img));
                        }
                        Err(err) => {
                            s.insert_math(key, Err(err));
                        }
                    }
                });
                image_cache::notify_ui_refresh();
            })
            .detach();
            MathStatus::Pending
        }
        Decision::LoadDiskOrEnqueue => {
            let tex_owned = tex.to_string();
            cx.spawn(async move |cx| {
                // 后台线程一次性完成磁盘缓存查询与 `resvg` 光栅化，彻底不阻塞 UI 线程
                let disk_hit = cx
                    .background_executor()
                    .spawn(async move {
                        let svg = Arc::new(read_disk_math(key)?);
                        let raster = rasterize_math(&svg, font_px, color, scale);
                        Some((svg, raster))
                    })
                    .await;

                if let Some((svg, raster)) = disk_hit {
                    ENGINE.with(|state| {
                        let mut s = state.borrow_mut();
                        s.math_disk_loading.remove(&key);
                        s.insert_math(key, Ok(svg));
                        match raster {
                            Ok(img) => {
                                if s.math_rasters.len() >= MAX_MATH_RASTERS {
                                    for (_, prev) in s.math_rasters.drain() {
                                        image_cache::queue_drop_image(prev.cached.render_image.clone());
                                    }
                                }
                                s.math_rasters.insert(raster_key, Arc::new(img));
                            }
                            Err(err) => s.insert_math(key, Err(err)),
                        }
                    });
                    image_cache::notify_ui_refresh();
                    return;
                }

                let should_spawn = ENGINE.with(|state| {
                    let mut s = state.borrow_mut();
                    s.math_disk_loading.remove(&key);
                    if s.webview2_unavailable || webview2_disabled() {
                        return false;
                    }
                    if s.math_done.contains_key(&key)
                        || s.drawing.contains(&key)
                        || s.queue.iter().any(|j| j.key == key)
                    {
                        return false;
                    }
                    s.enqueue(RenderJob {
                        key,
                        kind: JobKind::Math {
                            tex: tex_owned,
                            display,
                        },
                    })
                });
                if should_spawn {
                    run_webview2_worker(cx).await;
                }
            })
            .detach();
            MathStatus::Pending
        }
    }
}

fn hex_rgba(color: Hsla) -> [u8; 4] {
    let c = Rgba::from(color);
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [b(c.r), b(c.g), b(c.b), b(c.a)]
}

/// 导出 HTML 用的公式 SVG：取已出过图的（内存或磁盘缓存），宽高换成 em、颜色留 currentColor 跟随网页文字；
/// 行内公式按深度往下对齐基线。没出过图返回 None（导出里保留源码）。
pub fn math_svg_for_export(tex: &str, display: bool) -> Option<String> {
    let tex = tex.trim();
    let key = math_cache_key(tex, display);
    let svg = ENGINE.with(|s| match s.borrow().math_done.get(&key) {
        Some(Ok(svg)) => Some(svg.clone()),
        _ => None,
    });
    let svg = match svg {
        Some(svg) => svg,
        None => Arc::new(read_disk_math(key)?),
    };
    let head_end = svg.svg.find('>')?;
    let mut head = svg.svg[..head_end].to_string();
    for name in ["width", "height", "style"] {
        let needle = format!(" {name}=\"");
        if let Some(at) = head.find(&needle) {
            if let Some(len) = head[at + needle.len()..].find('"') {
                head.replace_range(at..at + needle.len() + len + 1, "");
            }
        }
    }
    let em = |v: f32| format!("{:.3}em", v * MATH_SCALE);
    head.push_str(&format!(" width=\"{}\" height=\"{}\"", em(svg.width_em), em(svg.height_em)));
    if !display {
        head.push_str(&format!(" style=\"vertical-align:-{}\"", em(svg.depth_em)));
    }
    Some(format!("{head}{}", &svg.svg[head_end..]))
}


/// 驱动页一批公式的回答：JSON 数组，每项是 {svg} 或 {err}。
pub(super) fn parse_math_batch(json: &str, n: usize) -> Vec<Result<MathSvg, String>> {
    let items: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
    (0..n)
        .map(|i| match items.get(i) {
            Some(item) => {
                if let Some(svg) = item.get("svg").and_then(|v| v.as_str()) {
                    math_svg_from(svg.to_string()).ok_or_else(|| "MathJax output has no size".to_string())
                } else {
                    Err(item
                        .get("err")
                        .and_then(|v| v.as_str())
                        .unwrap_or("MathJax error")
                        .to_string())
                }
            }
            None => Err("MathJax returned too few results".to_string()),
        })
        .collect()
}

