//! 图片元素的内容：把 SVG、PNG、JPEG 变成位图，以及文件里用的 data URL。
//! 复用 Plume 的 `image_cache::system_fontdb()`（共享只读 mmap），不维护第二份系统字体库；
//! 贴入超大位图时按最长边 1600px 温和瘦身，防止内联 Markdown 或 `.excalidraw.svg` 过度膨胀。

use std::io::Cursor;
use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use resvg::usvg;
use tiny_skia::{Pixmap, Transform};

use crate::whiteboard::core::model::Picture;
use crate::whiteboard::platform;

pub const SVG_MIME: &str = "image/svg+xml";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 再大的图片不收：整张图要存进白板数据里
const MAX_BYTES: usize = 20 * 1024 * 1024;
/// 贴入白板的位图长边统一限制在 1600px 以内，控制跨设备分享体积与解码峰值内存
const EMBED_MAX_EDGE: u32 = 1600;
const EMBED_JPEG_QUALITY: u8 = 85;

/// 把一个图片文件的内容变成画布上能用的图片，连同它本来的宽高。认 PNG、JPEG、WebP 和 SVG。
/// 位图超过 1600px 时等比缩放（保留透明通道为 PNG，不透明按更小格式编码），并按内容 SHA-256 哈希去重。
pub fn from_bytes(data: Vec<u8>) -> Option<(Picture, (f32, f32))> {
    if data.is_empty() || data.len() > MAX_BYTES {
        return None;
    }
    let data = maybe_shrink_raster(data);
    let mime = if data.starts_with(b"\x89PNG") {
        "image/png"
    } else if data.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else {
        SVG_MIME
    };
    let digest = crate::platform::updater::sha256_hex(&data);
    let picture = Picture {
        id: digest[..32].to_string(),
        mime: mime.into(),
        data: Arc::new(data),
    };
    let size = natural_size(&picture).filter(|(width, height)| *width >= 1. && *height >= 1.)?;
    Some((picture, size))
}

fn maybe_shrink_raster(data: Vec<u8>) -> Vec<u8> {
    let is_raster = data.starts_with(b"\x89PNG")
        || data.starts_with(&[0xff, 0xd8])
        || (data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP");
    if !is_raster {
        return data;
    }
    let Ok(reader) = image::ImageReader::new(Cursor::new(data.as_slice())).with_guessed_format() else {
        return data;
    };
    let Ok((w, h)) = reader.into_dimensions() else {
        return data;
    };
    if w.max(h) <= EMBED_MAX_EDGE {
        return data;
    }
    let Ok(img) = image::load_from_memory(&data) else {
        return data;
    };
    let resized = img.resize(EMBED_MAX_EDGE, EMBED_MAX_EDGE, image::imageops::FilterType::Triangle);
    let has_transparency = resized.color().has_alpha()
        && resized.to_rgba8().pixels().any(|p| p[3] < 255);
    if has_transparency {
        let mut png = Vec::new();
        if resized.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).is_ok() {
            return png;
        }
        return data;
    }
    let rgb = resized.to_rgb8();
    let mut jpg = Vec::new();
    let jpg_ok = JpegEncoder::new_with_quality(&mut jpg, EMBED_JPEG_QUALITY)
        .encode_image(&rgb)
        .is_ok();
    let mut png = Vec::new();
    let png_ok = resized
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .is_ok();
    match (jpg_ok, png_ok) {
        (true, true) => {
            if jpg.len() <= png.len() {
                jpg
            } else {
                png
            }
        }
        (true, false) => jpg,
        (false, true) => png,
        (false, false) => data,
    }
}

pub fn is_vector(picture: &Picture) -> bool {
    picture.mime == SVG_MIME
}

/// 复用 Plume 的共享只读 `system_fontdb()`；若需渲染含手写体文字的 SVG 且本地装有小赖字体，
/// 则按需用轻量临时 fontdb（仅包含共享系统字体 + 手写体文件 mmap），绝不常驻 22MB 私有内存。
fn svg_options(data: &[u8]) -> usvg::Options<'static> {
    let needs_text = data.windows(5).any(|w| w.eq_ignore_ascii_case(b"<text"));
    if !needs_text {
        return usvg::Options::default();
    }
    let needs_hand = data.windows(platform::HAND_FONT.len()).any(|w| w == platform::HAND_FONT.as_bytes());
    let fontdb = if needs_hand
        && let Some(hand_path) = platform::hand_font_installed_path()
    {
        let mut db = usvg::fontdb::Database::clone(crate::media::image_cache::system_fontdb());
        if db.load_font_file(&hand_path).is_ok() {
            let ids: Vec<_> = db.faces().map(|f| f.id).collect();
            for id in ids {
                unsafe {
                    let _ = db.make_shared_face_data(id);
                }
            }
        }
        Arc::new(db)
    } else {
        crate::media::image_cache::system_fontdb().clone()
    };
    usvg::Options {
        fontdb,
        font_family: platform::UI_FONT.to_string(),
        ..Default::default()
    }
}

pub fn parse_svg(data: &[u8]) -> Option<usvg::Tree> {
    // usvg 不认 CSS 自定义属性，先把 `var(--x)` 换成实际值，否则对应的填充会变黑
    let data = crate::media::image_cache::resolve_css_vars(data);
    usvg::Tree::from_data(&data, &svg_options(&data)).ok()
}

/// SVG 自己声明的宽高。
pub fn svg_size(data: &[u8]) -> Option<(f32, f32)> {
    let size = parse_svg(data)?.size();
    Some((size.width(), size.height()))
}

/// 把 SVG 画成指定像素大小的位图，铺满整张图。
pub fn render_svg(data: &[u8], width: u32, height: u32) -> Option<Pixmap> {
    let tree = parse_svg(data)?;
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    let size = tree.size();
    let scale = Transform::from_scale(
        pixmap.width() as f32 / size.width(),
        pixmap.height() as f32 / size.height(),
    );
    resvg::render(&tree, scale, &mut pixmap.as_mut());
    Some(pixmap)
}

/// 预乘的 RGBA 位图。矢量图按给的像素大小生成，位图用它本来的大小。内容坏了时返回 None。
pub fn rasterize(picture: &Picture, width: u32, height: u32) -> Option<Pixmap> {
    if is_vector(picture) {
        return render_svg(&picture.data, width, height);
    }
    let decoded = image::load_from_memory(&picture.data).ok()?.into_rgba8();
    let mut pixmap = Pixmap::new(decoded.width().max(1), decoded.height().max(1))?;
    for (target, source) in pixmap
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(decoded.as_chunks::<4>().0)
    {
        let alpha = source[3] as u32;
        let scaled = |value: u8| (value as u32 * alpha / 255) as u8;
        target.copy_from_slice(&[scaled(source[0]), scaled(source[1]), scaled(source[2]), source[3]]);
    }
    Some(pixmap)
}

/// 位图本来的像素大小，矢量图是它声明的大小。
pub fn natural_size(picture: &Picture) -> Option<(f32, f32)> {
    if is_vector(picture) {
        return svg_size(&picture.data);
    }
    let reader = image::ImageReader::new(Cursor::new(picture.data.as_slice()))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    Some((width as f32, height as f32))
}

pub fn encode_base64(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let group = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for index in 0..4 {
            if index <= chunk.len() {
                text.push(BASE64[(group >> (18 - index * 6) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// 忽略空白，遇到不认识的字符返回 None。
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(text.len() / 4 * 3);
    let (mut group, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let value = BASE64.iter().position(|candidate| *candidate == byte)? as u32;
        group = group << 6 | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            data.push((group >> bits) as u8);
        }
    }
    Some(data)
}

pub fn data_url(picture: &Picture) -> String {
    format!("data:{};base64,{}", picture.mime, encode_base64(&picture.data))
}

/// 只认 base64 的 data URL，这也是 Excalidraw 文件里唯一会出现的写法。
pub fn from_data_url(id: &str, url: &str) -> Option<Picture> {
    let (header, body) = url.strip_prefix("data:")?.split_once(',')?;
    let mime = header.strip_suffix(";base64")?;
    Some(Picture {
        id: id.to_string(),
        mime: mime.to_string(),
        data: Arc::new(decode_base64(body)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_transparent_png_resizes_to_1600_preserving_png_and_deduplicates() {
        let mut rgba = image::RgbaImage::from_pixel(2000, 1000, image::Rgba([20, 120, 220, 128]));
        rgba.put_pixel(0, 0, image::Rgba([255, 0, 0, 0]));
        let mut raw = Vec::new();
        rgba.write_to(&mut Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        let (p1, (w, h)) = from_bytes(raw.clone()).unwrap();
        let (p2, _) = from_bytes(raw).unwrap();
        assert_eq!(p1.mime, "image/png");
        assert!((w - 1600.).abs() < 1. && (h - 800.).abs() < 1.);
        assert_eq!(p1.id, p2.id);
    }
}
