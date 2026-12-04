//! 应用图标。窗口图标和可执行文件图标都从同一份 SVG 按实际大小生成，高 DPI 下不会发虚。

use resvg::{tiny_skia, usvg};
use tiny_skia::{Pixmap, Transform};

const SVG: &[u8] = include_bytes!("../../icon.svg");

pub fn render(size: u32) -> Option<Pixmap> {
    let tree = usvg::Tree::from_data(SVG, &usvg::Options::default()).ok()?;
    let mut pixmap = Pixmap::new(size, size)?;
    let scale = size as f32 / tree.size().width();
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_fills_the_requested_size() {
        for size in [16, 20, 24, 32, 64] {
            let pixmap = render(size).unwrap();
            assert_eq!((pixmap.width(), pixmap.height()), (size, size));
            let center = pixmap.pixel(size / 2, size / 2).unwrap();
            assert_eq!(center.alpha(), 255, "{size}");
        }
    }

    #[test]
    fn corners_stay_transparent() {
        assert_eq!(render(64).unwrap().pixel(0, 0).unwrap().alpha(), 0);
    }

    #[test]
    fn empty_size_has_no_icon() {
        assert!(render(0).is_none());
    }
}
