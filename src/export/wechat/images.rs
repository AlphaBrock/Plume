//! 把图片变成公众号编辑器收得下的样子。
//!
//! 公众号编辑器粘贴时会把 `data:` 图片上传到素材库，网络图片由微信服务器去抓；本机路径它读不到。
//! 素材库只收 PNG、JPEG、GIF、BMP，单张不超过 10 MB，所以 WebP、ICO、SVG 要先转格式，太大的要缩小。

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};

use crate::export::scope::looks_like_svg_bytes;
use crate::media::image_cache::{self, encode_base64};
use crate::whiteboard::WbError;

/// 公众号素材库单张图片的上限
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
/// 超过这个大小的照片重新压缩：全文图片都要经剪贴板一次交给浏览器
const RECOMPRESS_BYTES: usize = 2 * 1024 * 1024;
/// 公众号正文最宽显示 1080 像素，留一倍给点开放大
const MAX_WIDTH: u32 = 2160;
const JPEG_QUALITY: u8 = 88;
/// 矢量图转图片的清晰度
const VECTOR_SCALE: f32 = 2.0;
const VECTOR_MAX_SIDE: f32 = 4096.0;

pub struct Picture {
    pub uri: String,
    /// 矢量图转来的图片按这个宽度显示（像素比显示尺寸密）
    pub display_width: Option<f32>,
}

fn data_uri(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", encode_base64(bytes))
}

/// 图片文件的内容 → `data:` 图片；认不出格式、动图超过上限时返回 `None`
pub fn from_bytes(bytes: &[u8]) -> Option<Picture> {
    if looks_like_svg_bytes(bytes) {
        return from_svg(bytes);
    }
    let format = image::guess_format(bytes).ok()?;
    let plain = |uri| Some(Picture { uri, display_width: None });
    if format == ImageFormat::Gif {
        // 重新压缩会丢掉动画
        return (bytes.len() <= MAX_UPLOAD_BYTES).then(|| Picture { uri: data_uri("image/gif", bytes), display_width: None });
    }
    let accepted = matches!(format, ImageFormat::Png | ImageFormat::Jpeg);
    let width = ImageReader::with_format(Cursor::new(bytes), format).into_dimensions().ok()?.0;
    if accepted && bytes.len() <= RECOMPRESS_BYTES && width <= MAX_WIDTH {
        return plain(data_uri(format.to_mime_type(), bytes));
    }
    let mut decoder = ImageReader::with_format(Cursor::new(bytes), format).into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    if img.width() > MAX_WIDTH {
        img = img.resize(MAX_WIDTH, u32::MAX, image::imageops::FilterType::Triangle);
    }
    // 截图类的 PNG 压成 JPEG 会糊，缩小后不算大就仍用 PNG
    let transparent = img.color().has_alpha() && img.to_rgba8().pixels().any(|p| p.0[3] < 255);
    if format != ImageFormat::Jpeg {
        let rgba = img.to_rgba8();
        let png = image_cache::encode_rgba_to_png(&rgba, rgba.width(), rgba.height()).ok()?;
        if png.len() <= RECOMPRESS_BYTES || transparent {
            return (png.len() <= MAX_UPLOAD_BYTES).then(|| Picture { uri: data_uri("image/png", &png), display_width: None });
        }
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY).encode_image(&img.to_rgb8()).ok()?;
    (jpeg.len() <= MAX_UPLOAD_BYTES).then(|| Picture { uri: data_uri("image/jpeg", &jpeg), display_width: None })
}

/// SVG → 两倍清晰度的 PNG；Excalidraw 的 `.excalidraw.svg` 用白板自己的引擎画，手写字体才对
pub fn from_svg(bytes: &[u8]) -> Option<Picture> {
    if let Some(scene) = crate::media::whiteboard_engine::scene_from_svg(bytes) {
        return from_whiteboard(&scene).ok();
    }
    let tree = image_cache::parse_svg(bytes).ok()?;
    let size = tree.size();
    let scale = VECTOR_SCALE.min(VECTOR_MAX_SIDE / size.width().max(size.height()));
    let mut pixmap = tiny_skia::Pixmap::new((size.width() * scale).ceil() as u32, (size.height() * scale).ceil() as u32)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let mut picture = from_pixmap(pixmap)?;
    picture.display_width = Some(size.width());
    Some(picture)
}

/// 白板 → PNG，浅色、带底色
pub fn from_whiteboard(source: &str) -> Result<Picture, WbError> {
    let pixmap = crate::media::whiteboard_engine::render_pixmap_for_copy(source, false)?;
    let width = pixmap.width() as f32 / 2.0;
    let mut picture = from_pixmap(pixmap).ok_or(WbError::RasterizeFailed)?;
    picture.display_width = Some(width);
    Ok(picture)
}

fn from_pixmap(pixmap: tiny_skia::Pixmap) -> Option<Picture> {
    let (rgba, width, height) = image_cache::demultiply_rgba_pixmap(pixmap);
    let png = image_cache::encode_rgba_to_png_compact(&rgba, width, height).ok()?;
    if width > MAX_WIDTH || png.len() > RECOMPRESS_BYTES {
        return from_bytes(&png);
    }
    Some(Picture { uri: data_uri("image/png", &png), display_width: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(picture: &Picture) -> DynamicImage {
        let (_, data) = picture.uri.split_once(',').unwrap();
        image::load_from_memory(&image_cache::decode_base64_str(data).unwrap()).unwrap()
    }

    #[test]
    fn small_png_is_kept_and_wide_png_is_scaled_down() {
        let small = image_cache::encode_rgba_to_png(&[255, 0, 0, 255], 1, 1).unwrap();
        let picture = from_bytes(&small).unwrap();
        assert_eq!(picture.uri, data_uri("image/png", &small));

        let wide = image_cache::encode_rgba_to_png(&vec![200; 4000 * 10 * 4], 4000, 10).unwrap();
        assert_eq!(decode(&from_bytes(&wide).unwrap()).width(), MAX_WIDTH);
    }

    #[test]
    fn formats_wechat_refuses_are_converted() {
        let img = DynamicImage::new_rgb8(8, 6);
        for format in [ImageFormat::WebP, ImageFormat::Bmp] {
            let mut bytes = Vec::new();
            img.write_to(&mut Cursor::new(&mut bytes), format).unwrap();
            let picture = from_bytes(&bytes).unwrap();
            assert!(picture.uri.starts_with("data:image/png;base64,"), "{format:?}");
            assert_eq!(decode(&picture).height(), 6);
        }
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="20"><rect width="30" height="20"/></svg>"#;
        let picture = from_bytes(svg).unwrap();
        assert_eq!(picture.display_width, Some(30.0));
        assert_eq!(decode(&picture).width(), 60);
        assert!(from_bytes(b"not an image").is_none());
    }
}
