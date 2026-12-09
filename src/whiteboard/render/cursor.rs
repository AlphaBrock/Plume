//! 画笔、油漆桶、激光笔、橡皮擦在画布上的鼠标指针：用工具栏上同一个图标画成指针，
//! 黑色线条外面描一圈白边，在深色、浅色和各种颜色的图形上都看得清。
//! 热点（真正起作用的那一点）放在笔尖、颜料滴、箭头尖和橡皮的擦面上。

use resvg::{tiny_skia, usvg};
use tiny_skia::{Pixmap, Transform};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolCursor {
    Pencil,
    Bucket,
    Laser,
    Eraser,
}

/// 图标在 24×24 的坐标里，指针图按 32 像素一个单位缩放（100% 缩放时图标正好 24 像素，不发虚），
/// 左上留出白边的位置。
const ICON_GRID: f32 = 24.;
const CURSOR_GRID: f32 = 32.;
const INSET: f32 = 2.;
const HALO_WIDTH: f32 = 5.;
const LINE_WIDTH: f32 = 2.;

impl ToolCursor {
    #[cfg(test)]
    pub const ALL: [ToolCursor; 4] = [ToolCursor::Pencil, ToolCursor::Bucket, ToolCursor::Laser, ToolCursor::Eraser];

    fn icon_path(self) -> &'static str {
        match self {
            ToolCursor::Pencil => "icons/pencil.svg",
            ToolCursor::Bucket => "icons/paint-bucket.svg",
            ToolCursor::Laser => "icons/mouse-pointer-click.svg",
            ToolCursor::Eraser => "icons/eraser.svg",
        }
    }

    fn icon_svg(self) -> Option<String> {
        let bytes = gpui_kit::AssetSource::load(&gpui_kit::assets::AllAssets, self.icon_path()).ok()??;
        String::from_utf8(bytes.into_owned()).ok()
    }

    /// 左右翻过来画。油漆桶图标的颜料往右下倒，指针习惯上往左下倒（热点在左边，和其余指针一样）。
    fn mirrored(self) -> bool {
        self == ToolCursor::Bucket
    }

    /// 热点在图标坐标里的位置（翻转之前）。
    fn hotspot(self) -> (f32, f32) {
        match self {
            // 笔尖
            ToolCursor::Pencil => (2.4, 21.6),
            // 桶口滴下来的那滴颜料的底部
            ToolCursor::Bucket => (20., 21.6),
            // 箭头尖
            ToolCursor::Laser => (9.3, 9.3),
            // 贴着纸的那条擦面的中间
            ToolCursor::Eraser => (4.6, 18.4),
        }
    }
}

/// 图标 SVG 里 <svg> 标签中间的图形。
fn shapes(svg: &str) -> &str {
    let start = svg.find("<svg").and_then(|open| svg[open..].find('>').map(|end| open + end + 1)).unwrap_or(0);
    let end = svg.rfind("</svg>").unwrap_or(svg.len());
    &svg[start..end]
}

/// 边长 size 像素的指针图（预乘的 RGBA）和热点位置。
pub fn render(cursor: ToolCursor, size: u32) -> Option<(Pixmap, (u32, u32))> {
    let icon = cursor.icon_svg()?;
    let inner = shapes(&icon);
    let flip = if cursor.mirrored() { format!("translate({ICON_GRID} 0) scale(-1 1)") } else { "translate(0 0)".to_string() };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{ICON_GRID}" height="{ICON_GRID}" viewBox="0 0 {ICON_GRID} {ICON_GRID}" fill="none" stroke-linecap="round" stroke-linejoin="round"><g transform="{flip}"><g stroke="#ffffff" stroke-width="{HALO_WIDTH}">{inner}</g><g stroke="#000000" stroke-width="{LINE_WIDTH}">{inner}</g></g></svg>"##
    );
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).ok()?;
    let mut pixmap = Pixmap::new(size, size)?;
    let scale = size as f32 / CURSOR_GRID;
    let transform = Transform::from_translate(INSET, INSET).post_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let (x, y) = cursor.hotspot();
    let x = if cursor.mirrored() { ICON_GRID - x } else { x };
    let spot = |value: f32| (((value + INSET) * scale).round() as u32).min(size - 1);
    Some((pixmap, (spot(x), spot(y))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cursor_renders_at_common_sizes() {
        for cursor in ToolCursor::ALL {
            for size in [32, 48, 64] {
                let (pixmap, (x, y)) = render(cursor, size).unwrap();
                assert_eq!((pixmap.width(), pixmap.height()), (size, size));
                assert!(x < size && y < size, "{cursor:?} {size}");
                // 右下角是透明的，指针不是一块方块
                assert_eq!(pixmap.pixel(size - 1, size - 1).unwrap().alpha(), 0, "{cursor:?} {size}");
            }
        }
    }

    #[test]
    fn hotspot_sits_on_the_drawn_tip() {
        for cursor in ToolCursor::ALL {
            let (pixmap, (x, y)) = render(cursor, 32).unwrap();
            // 热点两像素以内有黑色的线条
            let near_line = (x.saturating_sub(2)..=x + 2).any(|column| {
                (y.saturating_sub(2)..=y + 2).any(|row| {
                    pixmap.pixel(column, row).is_some_and(|pixel| pixel.alpha() > 200 && pixel.red() < 80)
                })
            });
            assert!(near_line, "{cursor:?} at {x},{y}");
        }
    }

    #[test]
    fn bucket_pours_to_the_lower_left() {
        let (_, (x, y)) = render(ToolCursor::Bucket, 32).unwrap();
        assert!(x < 16 && y > 16, "{x},{y}");
    }

    #[test]
    fn lines_have_a_white_halo() {
        let (pixmap, _) = render(ToolCursor::Eraser, 32).unwrap();
        let white = pixmap.pixels().iter().filter(|pixel| pixel.alpha() == 255 && pixel.red() > 240).count();
        let black = pixmap.pixels().iter().filter(|pixel| pixel.alpha() == 255 && pixel.red() < 20).count();
        assert!(white > 20 && black > 20, "white {white} black {black}");
    }
}
