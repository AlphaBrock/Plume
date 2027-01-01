//! 图片元素的内容：把 SVG、PNG、JPEG 变成位图，以及文件里用的 data URL。
//! 复用 Plume 的 `image_cache::system_fontdb()`（共享只读 mmap），不维护第二份系统字体库；
//! 贴入超大位图时按最长边 1600px 温和瘦身，防止内联 Markdown 或 `.excalidraw.svg` 过度膨胀。

use std::io::Cursor;
use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder};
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
/// 照片按拍摄方向转正，位图超过 1600px 时等比缩放（保留透明通道为 PNG，不透明按更小格式编码），并按内容 SHA-256 哈希去重。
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

/// 手机竖着拍的照片像素往往是横着存的，另记一个方向。
fn decoder(data: &[u8]) -> Option<(impl ImageDecoder + '_, Orientation)> {
    let mut decoder = image::ImageReader::new(Cursor::new(data)).with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Some((decoder, orientation))
}

/// 解码并按拍摄方向转正
pub(crate) fn decode_upright(data: &[u8]) -> Option<DynamicImage> {
    let (decoder, orientation) = decoder(data)?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    Some(image)
}

/// 照片要转个方向才是正的（Word 不认 JPEG 里记的方向）：转正后重新存成 JPEG，连同宽高。不用转的返回 None。
pub(crate) fn turned_upright(data: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    const QUALITY: u8 = 92;
    if decoder(data)?.1 == Orientation::NoTransforms {
        return None;
    }
    let image = decode_upright(data)?;
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, QUALITY).encode_image(&image).ok()?;
    Some((out, image.width(), image.height()))
}

fn lies_sideways(orientation: Orientation) -> bool {
    use Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    matches!(orientation, Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH)
}

/// 以前插入的竖拍照片，外框是按没转正的宽高算的，直接转正会被压扁：这样的把宽高对调。
/// 返回 None 时外框不用改。
pub fn upright_box(picture: &Picture, (width, height): (f32, f32)) -> Option<(f32, f32)> {
    /// 方向写在 JPEG 开头的 64KB 里，没有就不必解析
    const EXIF_REACH: usize = 64 * 1024;
    let head = &picture.data[..picture.data.len().min(EXIF_REACH)];
    if !head.starts_with(&[0xff, 0xd8]) || !head.windows(6).any(|window| window == b"Exif\0\0") {
        return None;
    }
    let (decoder, orientation) = decoder(&picture.data)?;
    let (stored_width, stored_height) = decoder.dimensions();
    let near = |a: f32, b: f32| (a / b - 1.).abs() < 0.02;
    let stored = stored_width as f32 / stored_height as f32;
    let old = lies_sideways(orientation) && !near(stored, 1.) && height > 0. && near(width / height, stored);
    old.then_some((height, width))
}

fn maybe_shrink_raster(data: Vec<u8>) -> Vec<u8> {
    let is_raster = data.starts_with(b"\x89PNG")
        || data.starts_with(&[0xff, 0xd8])
        || (data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP");
    if !is_raster {
        return data;
    }
    let Some(((w, h), orientation)) = decoder(&data).map(|(decoder, orientation)| (decoder.dimensions(), orientation)) else {
        return data;
    };
    let fits = w.max(h) <= EMBED_MAX_EDGE;
    if fits && orientation == Orientation::NoTransforms {
        return data;
    }
    let Some(img) = decode_upright(&data) else {
        return data;
    };
    let resized = if fits { img } else { img.resize(EMBED_MAX_EDGE, EMBED_MAX_EDGE, image::imageops::FilterType::Triangle) };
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
    let images = usvg::Options {
        image_href_resolver: crate::media::image_cache::image_resolver(svg_options),
        ..Default::default()
    };
    if !needs_text {
        return images;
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
        ..images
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
    let decoded = decode_upright(&picture.data)?.into_rgba8();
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

/// 位图转正后的像素大小，矢量图是它声明的大小。
pub fn natural_size(picture: &Picture) -> Option<(f32, f32)> {
    if is_vector(picture) {
        return svg_size(&picture.data);
    }
    let (decoder, orientation) = decoder(&picture.data)?;
    let (width, height) = decoder.dimensions();
    let (width, height) = if lies_sideways(orientation) { (height, width) } else { (width, height) };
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

    /// 横着存 60×40、左半红右半蓝，标着要顺时针转 90 度的 JPEG
    fn sideways_photo() -> Vec<u8> {
        let pixels = image::RgbImage::from_fn(60, 40, |x, _| image::Rgb(if x < 30 { [250, 0, 0] } else { [0, 0, 250] }));
        let mut jpg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpg, 95).encode_image(&pixels).unwrap();
        // APP1：TIFF 头加一条方向为 6 的记录
        let exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let mut marked = vec![0xff, 0xd8, 0xff, 0xe1];
        marked.extend((exif.len() as u16 + 2).to_be_bytes());
        marked.extend(exif);
        marked.extend(&jpg[2..]);
        marked
    }

    #[test]
    fn photos_are_turned_upright_when_inserted_and_when_drawn() {
        let upright = |pixmap: &Pixmap| {
            assert_eq!((pixmap.width(), pixmap.height()), (40, 60));
            let (top, bottom) = (pixmap.pixel(20, 5).unwrap(), pixmap.pixel(20, 55).unwrap());
            assert!(top.red() > 200 && top.blue() < 60 && bottom.blue() > 200 && bottom.red() < 60);
        };
        let (inserted, size) = from_bytes(sideways_photo()).unwrap();
        assert_eq!(size, (40., 60.));
        upright(&rasterize(&inserted, 0, 0).unwrap());
        // 已经存在文件里、还带着方向的
        let stored = Picture { id: "a".into(), mime: "image/jpeg".into(), data: Arc::new(sideways_photo()) };
        upright(&rasterize(&stored, 0, 0).unwrap());
        assert_eq!(natural_size(&stored), Some((40., 60.)));
        assert_eq!(upright_box(&stored, (120., 80.)), Some((80., 120.)));
        assert_eq!(upright_box(&stored, (80., 120.)), None);
        assert_eq!(upright_box(&inserted, (120., 80.)), None);
    }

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
