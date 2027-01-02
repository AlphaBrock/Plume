//! 把画布编码成图片文件。

use std::path::{Path, PathBuf};

use image::{ExtendedColorType, ImageEncoder, ImageResult, codecs::png::PngEncoder};
use tiny_skia::Pixmap;

pub fn encode_png(pixmap: &Pixmap) -> ImageResult<Vec<u8>> {
    encode_png_rgba(pixmap.data(), pixmap.width(), pixmap.height())
}

pub fn encode_png_rgba(rgba: &[u8], width: u32, height: u32) -> ImageResult<Vec<u8>> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(rgba, width, height, ExtendedColorType::Rgba8)?;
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

pub fn write_png(path: &Path, pixmap: &Pixmap) -> Result<(), String> {
    let bytes = encode_png(pixmap).map_err(|error| error.to_string())?;
    crate::storage::fileio::write_atomic(path, &bytes).map_err(|error| error.to_string())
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
    fn png_starts_with_the_signature() {
        let pixmap = Pixmap::new(2, 2).unwrap();
        assert_eq!(&encode_png(&pixmap).unwrap()[..4], b"\x89PNG");
    }
}
