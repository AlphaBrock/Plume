//! 把画布编码成图片文件。

use std::path::{Path, PathBuf};

use image::{ExtendedColorType, ImageEncoder, ImageResult, codecs::png::PngEncoder};
use tiny_skia::Pixmap;

/// PNG 文件头加上第一个块（IHDR）一共多长，分辨率写在它后面
const PNG_HEADER: usize = 33;

/// 同 `encode_png`，并写明印出来多少 dpi，排版软件按它定大小。
pub fn encode_png_at(pixmap: &Pixmap, dpi: f32) -> ImageResult<Vec<u8>> {
    let mut bytes = encode_png(pixmap)?;
    // pHYs：横竖每米多少像素，单位 1 是米
    let per_metre = (dpi / 0.0254).round() as u32;
    let mut body = b"pHYs".to_vec();
    body.extend(per_metre.to_be_bytes());
    body.extend(per_metre.to_be_bytes());
    body.push(1);
    let mut chunk = (body.len() as u32 - 4).to_be_bytes().to_vec();
    chunk.extend(&body);
    chunk.extend(crc32(&body).to_be_bytes());
    bytes.splice(PNG_HEADER..PNG_HEADER, chunk);
    Ok(bytes)
}

/// PNG 每个块末尾的校验值
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| if crc & 1 == 1 { crc >> 1 ^ 0xedb8_8320 } else { crc >> 1 })
    })
}

pub fn encode_png(pixmap: &Pixmap) -> ImageResult<Vec<u8>> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        pixmap.data(),
        pixmap.width(),
        pixmap.height(),
        ExtendedColorType::Rgba8,
    )?;
    Ok(bytes)
}

/// 保存框允许任意文件名，扩展名不对时补上。`excalidraw.svg` 这样的双扩展名，以 `.svg` 结尾就算对。
pub fn with_extension(path: &Path, extension: &str) -> PathBuf {
    let last = extension.rsplit('.').next().unwrap_or(extension);
    let matches = path.extension().is_some_and(|current| current.eq_ignore_ascii_case(last));
    if matches {
        return path.to_path_buf();
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(extension);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_is_added_only_when_missing() {
        assert_eq!(with_extension(Path::new("a/board"), "png"), PathBuf::from("a/board.png"));
        assert_eq!(with_extension(Path::new("a/board.PNG"), "png"), PathBuf::from("a/board.PNG"));
        assert_eq!(with_extension(Path::new("a/v1.2"), "excalidraw"), PathBuf::from("a/v1.2.excalidraw"));
        assert_eq!(with_extension(Path::new("a/v1.2"), "excalidraw.svg"), PathBuf::from("a/v1.2.excalidraw.svg"));
        assert_eq!(with_extension(Path::new("a/b.SVG"), "excalidraw.svg"), PathBuf::from("a/b.SVG"));
    }

    #[test]
    fn the_resolution_is_written_right_after_the_header() {
        let png = encode_png_at(&Pixmap::new(2, 2).unwrap(), 300.).unwrap();
        assert_eq!(&png[PNG_HEADER + 4..PNG_HEADER + 8], b"pHYs");
        assert_eq!(png[PNG_HEADER + 8..PNG_HEADER + 12], 11811u32.to_be_bytes());
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
        // 校验值不对时读不出来
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 2);
    }

    #[test]
    fn png_starts_with_the_signature() {
        let pixmap = Pixmap::new(2, 2).unwrap();
        assert_eq!(&encode_png(&pixmap).unwrap()[..4], b"\x89PNG");
    }
}
