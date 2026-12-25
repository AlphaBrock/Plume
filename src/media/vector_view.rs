//! 图片查看器里的矢量图（SVG、Mermaid、白板）：先画一张全图垫底，放大后只把看得见的那一块
//! 按屏幕像素重画一遍。每次最多画一屏大小，不随放大倍数涨内存。

use std::sync::Arc;

use gpui_kit::RenderImage;
use resvg::usvg;
use tiny_skia::{Pixmap, Transform};

use crate::media::image_cache::{self, CachedImage};
use crate::whiteboard::codec::file;
use crate::whiteboard::core::model::{Element, Kind, Rect};
use crate::whiteboard::{WbError, render};

/// 全图垫底的清晰度，受单边长度和总大小限制
const OVERVIEW_SCALE: f32 = 2.0;
const OVERVIEW_MAX_SIDE: f32 = 3200.0;
const OVERVIEW_MAX_BYTES: f32 = 8.0 * 1024.0 * 1024.0;
/// 一块最多这么宽、这么高（4K 屏全屏也够）
const REGION_MAX_SIDE: u32 = 8192;

pub struct VectorView {
    source: Source,
    size: (f32, f32),
}

enum Source {
    Svg {
        tree: Box<usvg::Tree>,
        /// 深色模式下按 Excalidraw 的办法反色（内嵌白板的 SVG）
        invert: bool,
        has_scene: bool,
    },
    Board {
        elements: Vec<Element>,
        area: Rect,
        dark: bool,
    },
}

impl VectorView {
    /// `dark` 时内嵌了白板的 SVG 反色显示，和编辑区里一样；其他 SVG 保持原色。
    pub fn svg(bytes: &[u8], dark: bool) -> Result<Self, String> {
        let tree = image_cache::parse_svg(bytes)?;
        let size = (tree.size().width().max(1.0), tree.size().height().max(1.0));
        let has_scene = crate::whiteboard::codec::svg_embed::has_embedded_scene(bytes);
        Ok(Self { source: Source::Svg { tree: Box::new(tree), invert: dark && has_scene, has_scene }, size })
    }

    pub fn board(scene: &str, dark: bool) -> Result<Self, WbError> {
        let mut elements = file::load(scene.trim()).ok_or(WbError::InvalidData)?.elements;
        elements.retain(|element| element.kind != Kind::Comment);
        let area = render::export_area(&elements.iter().collect::<Vec<_>>()).ok_or(WbError::EmptyCanvas)?;
        let size = (area.w.max(1.0), area.h.max(1.0));
        Ok(Self { source: Source::Board { elements, area, dark }, size })
    }

    /// 垫底的全图。逻辑尺寸是图本来的大小，超出限制时只是糊一点。
    pub fn overview(&self) -> Result<CachedImage, String> {
        let (w, h) = self.size;
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err("invalid image size".to_string());
        }
        let scale = OVERVIEW_SCALE
            .min(OVERVIEW_MAX_SIDE / w.max(h))
            .min((OVERVIEW_MAX_BYTES / 4.0 / (w * h)).sqrt());
        if !scale.is_finite() || scale <= 0.0 {
            return Err("invalid image size".to_string());
        }
        let width = ((w * scale).ceil() as u32).clamp(1, REGION_MAX_SIDE);
        let height = ((h * scale).ceil() as u32).clamp(1, REGION_MAX_SIDE);
        Ok(CachedImage {
            render_image: self.region((0.0, 0.0), scale, width, height)?,
            width,
            height,
            logical_width: width as f32 / scale,
            logical_height: height as f32 / scale,
            has_embedded_scene: matches!(self.source, Source::Svg { has_scene: true, .. }),
            animation: None,
        })
    }

    /// 从 `origin`（图本来的坐标）开始画 `width` × `height` 个像素，`scale` 是图里一个单位占几个像素。
    pub fn region(&self, origin: (f32, f32), scale: f32, width: u32, height: u32) -> Result<Arc<RenderImage>, String> {
        let failed = || "invalid image size".to_string();
        let (width, height) = (width.clamp(1, REGION_MAX_SIDE), height.clamp(1, REGION_MAX_SIDE));
        match &self.source {
            Source::Svg { tree, invert, .. } => {
                let mut pixmap = Pixmap::new(width, height).ok_or_else(failed)?;
                let place = Transform::from_row(scale, 0.0, 0.0, scale, -origin.0 * scale, -origin.1 * scale);
                resvg::render(tree, place, &mut pixmap.as_mut());
                image_cache::svg_pixmap_to_render_image(&pixmap, *invert).ok_or_else(failed)
            }
            Source::Board { elements, area, dark } => {
                let from = Rect { x: area.x + origin.0, y: area.y + origin.1, ..*area };
                let pixmap = render::export_region_bgra(elements, from, scale, (width, height), *dark).ok_or_else(failed)?;
                image_cache::bgra_pixmap_to_render_image(pixmap).ok_or_else(failed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8000" height="400"><rect x="6000" y="100" width="1" height="200" fill="red"/></svg>"#;

    fn alpha(image: &RenderImage, width: usize, x: usize, y: usize) -> u8 {
        image.as_bytes(0).unwrap()[(y * width + x) * 4 + 3]
    }

    #[test]
    fn a_wide_picture_is_blurry_as_a_whole_but_sharp_up_close() {
        let view = VectorView::svg(SVG.as_bytes(), false).unwrap();
        let whole = view.overview().unwrap();
        assert!((whole.logical_width - 8000.0).abs() < 4.0, "{}", whole.logical_width);
        assert!(whole.width <= 3201 && whole.byte_size() <= 9 * 1024 * 1024);
        // 全图里一个单位宽的线不到半个像素，糊成一片淡的
        let row = |image: &RenderImage, width: usize, y: usize| (0..width).map(|x| alpha(image, width, x, y)).max().unwrap();
        assert!(row(&whole.render_image, whole.width as usize, whole.height as usize / 2) < 200);
        // 放大 4 倍只画那一块：线正好 4 个像素宽，边是干净的
        let close = view.region((5990.0, 150.0), 4.0, 100, 50).unwrap();
        let solid: Vec<usize> = (0..100).filter(|x| alpha(&close, 100, *x, 25) > 0).collect();
        assert_eq!(solid, vec![40, 41, 42, 43]);
        assert!(solid.iter().all(|x| alpha(&close, 100, *x, 25) == 255));
    }

    #[test]
    fn a_piece_of_a_board_matches_the_same_piece_of_the_whole() {
        let scene = r##"{"type":"excalidraw","elements":[
            {"id":"a","type":"rectangle","x":100,"y":50,"width":300,"height":120,"seed":3,"backgroundColor":"#ff0000","fillStyle":"solid","roughness":0},
            {"id":"b","type":"rectangle","x":600,"y":400,"width":80,"height":60,"seed":4,"roughness":0}]}"##;
        let view = VectorView::board(scene, false).unwrap();
        let (w, h) = ((view.size.0 * 2.0) as u32, (view.size.1 * 2.0) as u32);
        let whole = view.region((0.0, 0.0), 2.0, w, h).unwrap();
        let piece = view.region((100.0, 40.0), 2.0, 160, 90).unwrap();
        let (whole, piece) = (whole.as_bytes(0).unwrap(), piece.as_bytes(0).unwrap());
        for y in 0..90usize {
            let start = ((y + 80) * w as usize + 200) * 4;
            assert_eq!(whole[start..start + 160 * 4], piece[y * 160 * 4..(y + 1) * 160 * 4], "row {y}");
        }
        assert!(matches!(VectorView::board("{}", false), Err(WbError::InvalidData | WbError::EmptyCanvas)));
    }

    #[test]
    fn huge_svg_overview_stays_within_memory_budget_without_cropping() {
        let huge = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000000" height="1000000"><rect x="0" y="0" width="1000000" height="1000000" fill="blue"/></svg>"#;
        let view = VectorView::svg(huge.as_bytes(), false).unwrap();
        let img = view.overview().unwrap();
        assert!(img.width <= OVERVIEW_MAX_SIDE as u32 + 1, "width={} exceeded cap", img.width);
        assert!(img.height <= OVERVIEW_MAX_SIDE as u32 + 1, "height={} exceeded cap", img.height);
        let bytes = img.width as u64 * img.height as u64 * 4;
        assert!(bytes <= (OVERVIEW_MAX_BYTES as u64) + 64 * 1024, "overview memory spike: {bytes} bytes");
        assert!((img.logical_width - 1_000_000.0).abs() < 2_000.0);
        assert!((img.logical_height - 1_000_000.0).abs() < 2_000.0);
    }
}
