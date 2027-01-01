//! 图片编解码（PNG/光栅图缩放/SVG 2× 光栅化/data: URI 解码与矢量占位图）。

use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use gpui_kit::RenderImage;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, Frame, ImageEncoder, RgbaImage};
use resvg::usvg;
use tiny_skia::{Pixmap, Transform};

use crate::media::image_cache::anim::{self, AnimSource};
use crate::media::image_cache::{
    CachedImage, MAX_DECODE_HEIGHT, MAX_DECODE_PIXELS, MAX_DECODE_WIDTH, percent_decode_utf8,
    system_fontdb,
};
use crate::platform;

fn encode_rgba_to_png_with(
    rgba: &[u8],
    width: u32,
    height: u32,
    compression: CompressionType,
) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "invalid RGBA buffer".to_string())?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err("invalid RGBA buffer".to_string());
    }
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, compression, FilterType::Sub)
        .write_image(rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    encode_rgba_to_png_with(rgba, width, height, CompressionType::Fast)
}

/// 文件导出（如 DOCX）用标准压缩级别编码 PNG，在保持快速编码的同时显著减小文档体积。
pub fn encode_rgba_to_png_compact(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    encode_rgba_to_png_with(rgba, width, height, CompressionType::Default)
}

/// 将 `tiny-skia` 预乘 RGBA 位图原地反预乘为标准 RGBA。
pub fn demultiply_rgba_pixmap(pixmap: Pixmap) -> (Vec<u8>, u32, u32) {
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut rgba = pixmap.take();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let a32 = u32::from(a);
            px[0] = ((u32::from(px[0]) * 255 + a32 / 2) / a32).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + a32 / 2) / a32).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + a32 / 2) / a32).min(255) as u8;
        }
    }
    (rgba, width, height)
}

pub fn rgba_vec_to_render_image(mut rgba: Vec<u8>, width: u32, height: u32) -> Option<Arc<RenderImage>> {
    // GPUI 的 RenderImage 像素格式为 BGRA，原地交换 R/B 通道，零额外整帧拷贝
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let img = RgbaImage::from_raw(width, height, rgba)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(img)])))
}

pub fn rgba_to_render_image(rgba: &[u8], width: u32, height: u32) -> Option<Arc<RenderImage>> {
    rgba_vec_to_render_image(rgba.to_vec(), width, height)
}

pub(super) fn looks_like_svg_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    if lower.starts_with("data:image/svg+xml") || lower.starts_with("image/svg+xml") {
        return true;
    }
    let path_part = lower.split_once('#').map_or(lower.as_str(), |(p, _)| p);
    let path_part = path_part.split_once('?').map_or(path_part, |(p, _)| p);
    path_part.ends_with(".svg") || path_part.ends_with(".svgz")
}

pub(super) fn looks_like_svg(bytes: &[u8], hint: Option<&str>) -> bool {
    // 已知光栅图魔数（PNG/JPEG/GIF/WebP/BMP/ICO）绝不误判为 SVG，避免路径含 "svg" 子串时把真图片当 XML 解析失败
    if image::guess_format(bytes).is_ok() {
        return false;
    }
    if hint.is_some_and(looks_like_svg_uri) {
        return true;
    }
    let prefix = bytes.iter().copied().take(2048).collect::<Vec<_>>();
    let s = String::from_utf8_lossy(&prefix).to_ascii_lowercase();
    s.contains("<svg")
}

/// 判断 SVG 是否包含 `resvg` 无法还原浏览器效果的特性（`@font-face` 内嵌字体、`<foreignObject>`、
/// `<feDisplacementMap>` / `<feTurbulence>` 手绘滤镜等，如 Star History 曲线图）。
pub fn needs_browser_svg_raster(bytes: &[u8], hint: Option<&str>) -> bool {
    if !looks_like_svg(bytes, hint) {
        return false;
    }
    let contains_ci = |needle: &[u8]| {
        bytes
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    };
    contains_ci(b"@font-face")
        || contains_ci(b"<foreignobject")
        || contains_ci(b"<fedisplacementmap")
        || contains_ci(b"<feturbulence")
}

/// 解码由 WebView2 光栅化得到的 PNG 字节并绑定逻辑显示尺寸。
pub fn decode_png_with_logical_size(
    png_bytes: &[u8],
    logical_width: f32,
    logical_height: f32,
) -> Result<CachedImage, String> {
    let dyn_img = image::load_from_memory(png_bytes).map_err(|e| e.to_string())?;
    let rgba_img = dyn_img.into_rgba8();
    let (w, h) = (rgba_img.width(), rgba_img.height());
    let render_image = rgba_vec_to_render_image(rgba_img.into_raw(), w, h)
        .ok_or_else(|| "RenderImage failed".to_string())?;
    Ok(CachedImage {
        render_image,
        width: w,
        height: h,
        logical_width: logical_width.max(1.0),
        logical_height: logical_height.max(1.0),
        has_embedded_scene: false,
        is_vector: false,
        animation: None,
    })
}

/// 判断 SVG 是否包含 `<text` 元素：纯路径 SVG（如 mathra 公式与几何图标）完全不需要初始化系统字体库。
pub(super) fn svg_needs_fonts(svg_bytes: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"<text";
    svg_bytes
        .windows(NEEDLE.len())
        .any(|w| w.eq_ignore_ascii_case(NEEDLE))
}

/// 解析 SVG；没有文字的不碰系统字体库。
pub fn parse_svg(svg_bytes: &[u8]) -> Result<usvg::Tree, String> {
    let options = if svg_needs_fonts(svg_bytes) {
        usvg::Options {
            fontdb: system_fontdb().clone(),
            font_family: platform::UI_FONT.to_string(),
            ..Default::default()
        }
    } else {
        usvg::Options::default()
    };
    parse_svg_with(svg_bytes, &options)
}

fn parse_svg_with(svg_bytes: &[u8], options: &usvg::Options<'_>) -> Result<usvg::Tree, String> {
    // usvg 不认 CSS 自定义属性，先把 `var(--x)` 换成实际值，否则对应的填充会变黑
    let resolved = super::resolve_css_vars(svg_bytes);
    usvg::Tree::from_data(&resolved, options).map_err(|e| e.to_string())
}

/// tiny-skia 输出预乘 RGBA，反预乘后直接写出 BGRA（`invert` 时做 Excalidraw 风格反色）
pub fn svg_pixmap_to_render_image(pixmap: &Pixmap, invert: bool) -> Option<Arc<RenderImage>> {
    let mut bgra = Vec::with_capacity(pixmap.data().len());
    for pixel in pixmap.pixels() {
        let c = pixel.demultiply();
        let (r, g, b) = if invert && c.alpha() > 0 {
            crate::whiteboard::render::invert_excalidraw_dark(c.red(), c.green(), c.blue())
        } else {
            (c.red(), c.green(), c.blue())
        };
        bgra.extend_from_slice(&[b, g, r, c.alpha()]);
    }
    let img = RgbaImage::from_raw(pixmap.width(), pixmap.height(), bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(img)])))
}

/// 已经是 BGRA 的预乘位图（白板直接这样画）：GPUI 采样期望非预乘，原地反预乘，半透明描边边缘不发暗
pub fn bgra_pixmap_to_render_image(pixmap: Pixmap) -> Option<Arc<RenderImage>> {
    let (width, height) = (pixmap.width(), pixmap.height());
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
    let img = RgbaImage::from_raw(width, height, raw)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(img)])))
}

fn rasterize_svg_with_options(
    svg_bytes: &[u8],
    max_width: f32,
    scale: f32,
    options: &usvg::Options<'_>,
    apply_dark_scene_invert: bool,
) -> Result<(CachedImage, f32, f32), String> {
    let tree = parse_svg_with(svg_bytes, options)?;
    let raw_w = tree.size().width().max(1.0);
    let raw_h = tree.size().height().max(1.0);
    let fit = if raw_w > max_width {
        max_width / raw_w
    } else {
        1.0
    };
    let logical_w = (raw_w * fit).max(1.0);
    let logical_h = (raw_h * fit).max(1.0);
    // 等比限制最大光栅边长 3200px，避免超长/超宽 SVG 单轴截断造成比例失真
    let max_dim_scale = (3200.0 / logical_w).min(3200.0 / logical_h);
    let eff_scale = scale.min(max_dim_scale).max(0.01);
    let px_w = ((logical_w * eff_scale).round() as u32).clamp(1, 3200);
    let px_h = ((logical_h * eff_scale).round() as u32).clamp(1, 3200);
    let mut pixmap = Pixmap::new(px_w, px_h).ok_or_else(|| "invalid svg dimensions".to_string())?;
    let sx = px_w as f32 / raw_w;
    let sy = px_h as f32 / raw_h;
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

    let has_embedded_scene = crate::whiteboard::codec::svg_embed::has_embedded_scene(svg_bytes);
    let invert_dark = apply_dark_scene_invert && has_embedded_scene;
    let render_image =
        svg_pixmap_to_render_image(&pixmap, invert_dark).ok_or_else(|| "RenderImage failed".to_string())?;
    Ok((
        CachedImage {
            render_image,
            width: px_w,
            height: px_h,
            logical_width: logical_w,
            logical_height: logical_h,
            has_embedded_scene,
            is_vector: true,
            animation: None,
        },
        logical_w,
        logical_h,
    ))
}

/// 光栅化纯路径 SVG（如 `mathra` 输出的公式 SVG）：绝不触碰 `system_fontdb()`，零字体扫描开销。
pub fn rasterize_path_svg_bytes(
    svg_bytes: &[u8],
    max_width: f32,
    scale: f32,
) -> Result<(CachedImage, f32, f32), String> {
    let options = usvg::Options::default();
    rasterize_svg_with_options(svg_bytes, max_width, scale, &options, false)
}

/// 使用 `resvg` 将 SVG 字节流光栅化为高清 `CachedImage`（始终保持浅色原色，供 DOCX 导出与图标使用）。
pub fn rasterize_svg_bytes(
    svg_bytes: &[u8],
    max_width: f32,
    scale: f32,
) -> Result<(CachedImage, f32, f32), String> {
    rasterize_svg_bytes_inner(svg_bytes, max_width, scale, false)
}

/// 编辑区显示用 SVG 光栅化：深色模式下对内嵌 Excalidraw 场景数据的 SVG 做 Excalidraw 风格反色。
pub fn rasterize_svg_bytes_for_display(
    svg_bytes: &[u8],
    max_width: f32,
    scale: f32,
) -> Result<(CachedImage, f32, f32), String> {
    rasterize_svg_bytes_inner(svg_bytes, max_width, scale, crate::media::image_cache::is_dark_mode())
}

fn rasterize_svg_bytes_inner(
    svg_bytes: &[u8],
    max_width: f32,
    scale: f32,
    apply_dark_scene_invert: bool,
) -> Result<(CachedImage, f32, f32), String> {
    if !svg_needs_fonts(svg_bytes) {
        let options = usvg::Options::default();
        return rasterize_svg_with_options(
            svg_bytes,
            max_width,
            scale,
            &options,
            apply_dark_scene_invert,
        );
    }
    let options = usvg::Options {
        fontdb: system_fontdb().clone(),
        font_family: platform::UI_FONT.to_string(),
        ..Default::default()
    };
    rasterize_svg_with_options(
        svg_bytes,
        max_width,
        scale,
        &options,
        apply_dark_scene_invert,
    )
}

/// 按编辑区清晰度与像素预算计算光栅图的目标解码尺寸：
/// - 普通阅读列 704px、宽屏 984px，宽度上限 1600px 在 HiDPI 下仍保持锐利且显示宽度与原图一致；
/// - 同时限制高度与总像素数，防止超长或超高分辨率截图单张占用数十 MB。
pub(super) fn scaled_decode_dims(width: u32, height: u32) -> Option<(u32, u32)> {
    scaled_decode_dims_max(width, height, MAX_DECODE_WIDTH)
}

/// 同 [`scaled_decode_dims`]，但宽度上限取 `max_width`（不超过 [`MAX_DECODE_WIDTH`]）。
pub(super) fn scaled_decode_dims_max(width: u32, height: u32, max_width: u32) -> Option<(u32, u32)> {
    let max_width = max_width.clamp(1, MAX_DECODE_WIDTH);
    let mut scale = 1.0f64;
    if width > max_width {
        scale = scale.min(f64::from(max_width) / f64::from(width));
    }
    if height > MAX_DECODE_HEIGHT {
        scale = scale.min(f64::from(MAX_DECODE_HEIGHT) / f64::from(height));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_DECODE_PIXELS {
        scale = scale.min((MAX_DECODE_PIXELS as f64 / pixels as f64).sqrt());
    }
    if scale >= 1.0 {
        return None;
    }
    let tw = ((f64::from(width) * scale).round() as u32).max(1);
    let th = ((f64::from(height) * scale).round() as u32).max(1);
    Some((tw, th))
}

/// 把解好的图缩到 `target`（为 `None` 时不缩）并转成 RGBA。
///
/// 8 位 RGB / RGBA 用 Catmull-Rom 高质量缩小（细字比 `thumbnail` 的盒式平均清楚，且不像 `resize` 那样要整张 f32 中间图）；
/// 其他像素格式（灰度、16 位等）照旧用 `thumbnail_exact`。用 exact 保证像素宽正好等于目标宽
/// （`thumbnail` 按高度取整后宽度可能少几像素，低于列宽会让图片固有宽度变窄）。
fn shrink_to_rgba(dyn_img: image::DynamicImage, target: Option<(u32, u32)>) -> RgbaImage {
    let Some((tw, th)) = target else {
        return dyn_img.into_rgba8();
    };
    let (sw, sh) = (dyn_img.width(), dyn_img.height());
    let shrunk = match &dyn_img {
        image::DynamicImage::ImageRgb8(img) => super::resample::downscale(img.as_raw(), 3, sw, sh, tw, th),
        image::DynamicImage::ImageRgba8(img) => super::resample::downscale(img.as_raw(), 4, sw, sh, tw, th),
        _ => None,
    };
    match shrunk.and_then(|px| RgbaImage::from_raw(tw, th, px)) {
        Some(img) => img,
        None => dyn_img.thumbnail_exact(tw, th).into_rgba8(),
    }
}

/// 将任意支持的图片字节流（PNG/JPEG/GIF/WebP/BMP/ICO/SVG）解码为 `CachedImage`（宽度上限 1600px，
/// 供粘贴、导出、复制等需要清晰原图的场合）。
pub fn decode_image_bytes(bytes: &[u8], hint: Option<&str>) -> Result<CachedImage, String> {
    decode_image_bytes_max(bytes, hint, MAX_DECODE_WIDTH)
}

/// 后台工作线程同时进行的解码数：每张 2400×1425 截图解码瞬间要 13.7MB 全尺寸缓冲，
/// 下载仍可 4 路并行，低内存/核显设备将解码收窄到 1 路（高配独显 2 路），把 4K 解码瞬时峰值压半。
/// 只在后台线程的解码处取（`fetch::decode_bytes_with_svg_upgrade` 与异步 data: 大图），粘贴、视频封面、同步 data: 小图等调用方不排队。
const MAX_CONCURRENT_DECODES: usize = 2;

#[inline]
fn max_concurrent_decodes() -> usize {
    #[cfg(windows)]
    if platform::is_low_memory_or_uma() {
        return 1;
    }
    MAX_CONCURRENT_DECODES
}

pub(super) struct DecodePermit;

impl DecodePermit {
    fn slots() -> &'static (std::sync::Mutex<usize>, std::sync::Condvar) {
        static SLOTS: OnceLock<(std::sync::Mutex<usize>, std::sync::Condvar)> = OnceLock::new();
        SLOTS.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
    }

    pub(super) fn acquire() -> Self {
        let (lock, cv) = Self::slots();
        let limit = max_concurrent_decodes();
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *busy >= limit {
            busy = cv.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy += 1;
        DecodePermit
    }
}

impl Drop for DecodePermit {
    fn drop(&mut self) {
        let (lock, cv) = Self::slots();
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        *busy = busy.saturating_sub(1);
        cv.notify_one();
    }
}

/// 按显示所需宽度解码光栅图：像素宽度不超过 `max_width`，但 `logical_width/height` 仍按 1600px 上限的原图尺寸给出，
/// 这样 HTML 卡片、Word 导出算出的显示尺寸与以前完全一致，只是屏幕上少存了用不到的像素。
pub(super) fn decode_image_bytes_max(
    bytes: &[u8],
    hint: Option<&str>,
    max_width: u32,
) -> Result<CachedImage, String> {
    if bytes.is_empty() {
        return Err("empty image data".to_string());
    }
    if looks_like_svg(bytes, hint) {
        let (img, _, _) = rasterize_svg_bytes_for_display(bytes, 760.0, 2.0)?;
        return Ok(img);
    }

    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    let dyn_img = reader.decode().map_err(|e| e.to_string())?;
    let (src_w, src_h) = (dyn_img.width(), dyn_img.height());
    // 逻辑尺寸沿用 1600px 上限的结果（与旧版布局一致），像素只解到显示需要的宽度
    let (logical_w, logical_h) = scaled_decode_dims(src_w, src_h).unwrap_or((src_w, src_h));
    // 一次从原图缩到目标尺寸，并尽早释放全尺寸缓冲；像素宽正好等于目标宽
    let rgba_img = shrink_to_rgba(dyn_img, scaled_decode_dims_max(src_w, src_h, max_width));
    let (w, h) = (rgba_img.width(), rgba_img.height());
    let render_image = rgba_vec_to_render_image(rgba_img.into_raw(), w, h)
        .ok_or_else(|| "RenderImage failed".to_string())?;

    Ok(CachedImage {
        render_image,
        width: w,
        height: h,
        logical_width: logical_w as f32,
        logical_height: logical_h as f32,
        has_embedded_scene: false,
        is_vector: false,
        animation: None,
    })
}

pub fn decode_base64_str(input: &str) -> Option<Vec<u8>> {
    decode_base64(input)
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub(super) fn decode_data_uri(uri: &str) -> Result<CachedImage, String> {
    decode_data_uri_max(uri, MAX_DECODE_WIDTH)
}

pub(super) fn decode_data_uri_max(uri: &str, max_width: u32) -> Result<CachedImage, String> {
    let (bytes, mime) = data_uri_bytes(uri)?;
    let img = decode_image_bytes_max(&bytes, Some(&mime), max_width)?;
    Ok(if anim::is_animated(&bytes) { img.animated_from(AnimSource::Bytes(bytes.into())) } else { img })
}

/// 取出 data: URI 里的图片字节与 MIME 类型
pub(super) fn data_uri_bytes(uri: &str) -> Result<(Vec<u8>, String), String> {
    let rest = uri.strip_prefix("data:").ok_or("not a data URI")?;
    let (meta, payload) = rest.split_once(',').ok_or("malformed data URI")?;
    let is_base64 = meta
        .split(';')
        .any(|p| p.trim().eq_ignore_ascii_case("base64"));
    let mime = meta.split(';').next().unwrap_or("").trim();
    let bytes = if is_base64 {
        decode_base64(payload).ok_or("invalid base64 image")?
    } else {
        percent_decode_utf8(payload).into_bytes()
    };
    Ok((bytes, mime.to_string()))
}

/// 看图弹窗用的原图长边上限与像素上限：一般截图、照片按原尺寸解码；超大图缩到 4096px / 1200 万像素以内
/// （约 46MB，弹窗关闭即释放），不让一张图吃掉上百 MB。
pub(super) const VIEWER_MAX_SIDE: u32 = 4096;
pub(super) const VIEWER_MAX_PIXELS: u64 = 12_000_000;

/// 按看图弹窗的上限计算解码尺寸，`None` 表示按原尺寸解码
pub(super) fn viewer_decode_dims(width: u32, height: u32) -> Option<(u32, u32)> {
    let mut scale = 1.0f64;
    let long = width.max(height);
    if long > VIEWER_MAX_SIDE {
        scale = f64::from(VIEWER_MAX_SIDE) / f64::from(long);
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > VIEWER_MAX_PIXELS {
        scale = scale.min((VIEWER_MAX_PIXELS as f64 / pixels as f64).sqrt());
    }
    if scale >= 1.0 {
        return None;
    }
    Some((((f64::from(width) * scale).round() as u32).max(1), ((f64::from(height) * scale).round() as u32).max(1)))
}

fn decode_raster_rgba_viewer(bytes: &[u8], hint: Option<&str>) -> Option<Result<(RgbaImage, u32, u32), String>> {
    if bytes.is_empty() {
        return Some(Err("empty image data".to_string()));
    }
    if looks_like_svg(bytes, hint) {
        return None;
    }
    Some((|| {
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16_384);
        limits.max_image_height = Some(16_384);
        limits.max_alloc = Some(192 * 1024 * 1024);
        reader.limits(limits);
        let dyn_img = reader.decode().map_err(|e| e.to_string())?;
        let (src_w, src_h) = (dyn_img.width(), dyn_img.height());
        let rgba_img = shrink_to_rgba(dyn_img, viewer_decode_dims(src_w, src_h));
        Ok((rgba_img, src_w, src_h))
    })())
}

/// 看图弹窗用的光栅图解码：不受编辑区 1600px 上限约束，逻辑尺寸即原图像素尺寸（超过上限时像素缩小、逻辑尺寸不变）。
/// SVG 返回 `None`，由调用方按矢量图处理。
pub(super) fn decode_image_bytes_viewer(bytes: &[u8], hint: Option<&str>) -> Option<Result<CachedImage, String>> {
    let (rgba_img, src_w, src_h) = match decode_raster_rgba_viewer(bytes, hint)? {
        Ok(res) => res,
        Err(err) => return Some(Err(err)),
    };
    let (w, h) = (rgba_img.width(), rgba_img.height());
    let Some(render_image) = rgba_vec_to_render_image(rgba_img.into_raw(), w, h) else {
        return Some(Err("RenderImage failed".to_string()));
    };
    Some(Ok(CachedImage {
        render_image,
        width: w,
        height: h,
        logical_width: src_w as f32,
        logical_height: src_h as f32,
        has_embedded_scene: false,
        is_vector: false,
        animation: None,
    }))
}

/// 非预乘 RGBA 像素、宽、高
type RgbaPixels = (Vec<u8>, u32, u32);

/// 复制图片用的光栅图解码：直接输出非预乘 RGBA（受看图弹窗同套上限保护），省去创建 GPU `RenderImage`。
/// SVG 返回 `None`，由调用方按矢量图高倍光栅化。
pub(super) fn decode_raster_rgba_for_copy(
    bytes: &[u8],
    hint: Option<&str>,
) -> Option<Result<RgbaPixels, String>> {
    decode_raster_rgba_viewer(bytes, hint).map(|res| {
        res.map(|(rgba_img, _, _)| {
            let (w, h) = (rgba_img.width(), rgba_img.height());
            (rgba_img.into_raw(), w, h)
        })
    })
}

fn render_badge_svg(svg: &str, w: u32, h: u32) -> Arc<RenderImage> {
    let options = if svg_needs_fonts(svg.as_bytes()) {
        usvg::Options {
            fontdb: system_fontdb().clone(),
            font_family: platform::UI_FONT.to_string(),
            ..Default::default()
        }
    } else {
        usvg::Options::default()
    };
    let resolved = super::resolve_css_vars(svg.as_bytes());
    if let Ok(tree) = usvg::Tree::from_data(&resolved, &options)
        && let Some(mut pixmap) = Pixmap::new(w, h)
    {
        let sx = w as f32 / tree.size().width().max(1.0);
        let sy = h as f32 / tree.size().height().max(1.0);
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for pixel in pixmap.pixels() {
            let c = pixel.demultiply();
            rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }
        if let Some(img) = rgba_to_render_image(&rgba, w, h) {
            return img;
        }
    }
    let rgba = vec![235u8; (w as usize) * (h as usize) * 4];
    rgba_to_render_image(&rgba, w, h).expect("fallback badge")
}

/// 兜底用「图片加载中」极简中性骨架占位图（可见编辑器图片优先走原生 GPUI `Skeleton` + `Spinner` 原子节点；
/// 质数尺寸确保真实图片就绪后必触发布局更新）。
pub(super) fn loading_placeholder_image(dark: bool, is_zh: bool) -> Arc<RenderImage> {
    static LIGHT_ZH: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static LIGHT_EN: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static DARK_ZH: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static DARK_EN: OnceLock<Arc<RenderImage>> = OnceLock::new();

    let slot = match (dark, is_zh) {
        (false, true) => &LIGHT_ZH,
        (false, false) => &LIGHT_EN,
        (true, true) => &DARK_ZH,
        (true, false) => &DARK_EN,
    };
    slot.get_or_init(|| {
        let (w, h) = (199u32, 113u32);
        let (bg, border, fg) = if dark {
            ("#23252a", "#30333b", "#717886")
        } else {
            ("#f4f4f5", "#e4e4e7", "#a1a1aa")
        };
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
  <rect x="0.5" y="0.5" width="{bw}" height="{bh}" rx="10" fill="{bg}" stroke="{border}" stroke-width="1"/>
  <rect x="{ix}" y="{iy}" width="20" height="16" rx="3" fill="none" stroke="{fg}" stroke-width="1.5"/>
  <circle cx="{px}" cy="{py}" r="1.6" fill="{fg}"/>
  <path d="M{m1x} {m1y} L{m2x} {m2y} L{m3x} {m3y}" fill="none" stroke="{fg}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##,
            bw = w - 1,
            bh = h - 1,
            ix = cx - 10.0,
            iy = cy - 8.0,
            px = cx - 4.5,
            py = cy - 2.5,
            m1x = cx - 8.0,
            m1y = cy + 6.0,
            m2x = cx + 1.5,
            m2y = cy - 1.0,
            m3x = cx + 8.5,
            m3y = cy + 6.0,
        );
        render_badge_svg(&svg, w, h)
    })
    .clone()
}

/// 兜底用「图片加载失败」中性静音卡片占位图（可见编辑器图片优先走原生 GPUI 矢量卡片）。
pub(super) fn error_placeholder_image(dark: bool, is_zh: bool) -> Arc<RenderImage> {
    static LIGHT_ZH: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static LIGHT_EN: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static DARK_ZH: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static DARK_EN: OnceLock<Arc<RenderImage>> = OnceLock::new();

    let slot = match (dark, is_zh) {
        (false, true) => &LIGHT_ZH,
        (false, false) => &LIGHT_EN,
        (true, true) => &DARK_ZH,
        (true, false) => &DARK_EN,
    };
    slot.get_or_init(|| {
        let (w, h) = (197u32, 109u32);
        let (bg, border, fg) = if dark {
            ("#222428", "#32353d", "#717886")
        } else {
            ("#f4f4f5", "#e4e4e7", "#71717a")
        };
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
  <rect x="0.5" y="0.5" width="{bw}" height="{bh}" rx="10" fill="{bg}" stroke="{border}" stroke-width="1"/>
  <rect x="{ix}" y="{iy}" width="20" height="16" rx="3" fill="none" stroke="{fg}" stroke-width="1.5"/>
  <line x1="{lx1}" y1="{ly1}" x2="{lx2}" y2="{ly2}" stroke="{fg}" stroke-width="1.5" stroke-linecap="round"/>
</svg>"##,
            bw = w - 1,
            bh = h - 1,
            ix = cx - 10.0,
            iy = cy - 8.0,
            lx1 = cx - 11.0,
            ly1 = cy - 9.0,
            lx2 = cx + 11.0,
            ly2 = cy + 9.0,
        );
        render_badge_svg(&svg, w, h)
    })
    .clone()
}

