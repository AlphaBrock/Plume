//! 上传中盖在图片上的模糊小图。GPUI 的图片着色器没有模糊，所以在后台把已解码的图缩小、模糊、压暗，
//! 显示时再拉伸到原图大小。每张不超过 256×256，内存和显存各约 256 KB，传完就释放。

use std::sync::Arc;

use gpui_kit::RenderImage;

use super::decode::rgba_vec_to_render_image;
use super::CachedImage;

/// 小图固定这么宽。高度不低于 64：再小就会和图标挤进同一张共享纹理，边缘渗色、释放也不及时
/// （见 `vendor/gpui_renderer_d3d11` 的 `is_plume_dedicated_polychrome_size`）
const THUMB_W: usize = 256;
const THUMB_MIN_H: usize = 64;
const THUMB_MAX_H: usize = 256;
/// 盒式模糊的半径和遍数，三遍接近高斯模糊
const BLUR_RADIUS: usize = 3;
const BLUR_PASSES: usize = 3;
/// 压暗后的亮度
const DIM: f32 = 0.78;

pub struct BlurredThumb {
    pub image: Arc<RenderImage>,
    /// 原图有透明部分：盖上去之前要先垫一层纸色，不然清晰的原图会透出来
    pub translucent: bool,
}

pub fn blurred_thumb(img: &CachedImage) -> Option<BlurredThumb> {
    let bgra = img.render_image.as_bytes(0)?;
    let (w, h, rgba) = blur_bgra(bgra, img.width as usize, img.height as usize)?;
    let translucent = rgba.as_chunks::<4>().0.iter().any(|p| p[3] < 250);
    let image = rgba_vec_to_render_image(rgba, w as u32, h as u32)?;
    Some(BlurredThumb { image, translucent })
}

/// 返回 `(宽, 高, RGBA)`。颜色按透明度预乘后再平均，透明边缘不会渗出黑边
fn blur_bgra(src: &[u8], sw: usize, sh: usize) -> Option<(usize, usize, Vec<u8>)> {
    if sw == 0 || sh == 0 || src.len() < sw * sh * 4 {
        return None;
    }
    let (dw, dh) = (THUMB_W, (THUMB_W * sh / sw).clamp(THUMB_MIN_H, THUMB_MAX_H));
    let mut px = vec![[0f32; 4]; dw * dh];
    for y in 0..dh {
        let y0 = y * sh / dh;
        let y1 = ((y + 1) * sh / dh).max(y0 + 1);
        for x in 0..dw {
            let x0 = x * sw / dw;
            let x1 = ((x + 1) * sw / dw).max(x0 + 1);
            // 大图每格最多取 4×4 个点，之后还要模糊，看不出差别
            let (step_x, step_y) = ((x1 - x0).div_ceil(4), (y1 - y0).div_ceil(4));
            let (mut sum, mut n) = ([0f32; 4], 0f32);
            for sy in (y0..y1).step_by(step_y) {
                for sx in (x0..x1).step_by(step_x) {
                    let p = &src[(sy * sw + sx) * 4..][..4];
                    let a = f32::from(p[3]) / 255.0;
                    sum[0] += f32::from(p[2]) * a;
                    sum[1] += f32::from(p[1]) * a;
                    sum[2] += f32::from(p[0]) * a;
                    sum[3] += a;
                    n += 1.0;
                }
            }
            px[y * dw + x] = sum.map(|v| v / n);
        }
    }
    let mut tmp = px.clone();
    for _ in 0..BLUR_PASSES {
        box_blur(&px, &mut tmp, dh, dw, dw, 1);
        box_blur(&tmp, &mut px, dw, dh, 1, dw);
    }
    let mut out = Vec::with_capacity(px.len() * 4);
    for [r, g, b, a] in px {
        let k = if a > 0.001 { DIM / a } else { 0.0 };
        out.extend([r * k, g * k, b * k, a * 255.0].map(|v| v.round().clamp(0.0, 255.0) as u8));
    }
    Some((dw, dh, out))
}

/// 沿一个方向做一遍盒式模糊：`lines` 条线，每条 `len` 个像素，线与线相隔 `line_step`，线内相隔 `step`。
/// 超出边缘的部分用边上的像素补，边缘不会变暗
fn box_blur(src: &[[f32; 4]], dst: &mut [[f32; 4]], lines: usize, len: usize, line_step: usize, step: usize) {
    let r = BLUR_RADIUS as isize;
    let norm = 1.0 / (2 * r + 1) as f32;
    for line in 0..lines {
        let at = |i: isize| src[line * line_step + i.clamp(0, len as isize - 1) as usize * step];
        let mut sum = [0f32; 4];
        for i in -r..=r {
            let p = at(i);
            (0..4).for_each(|c| sum[c] += p[c]);
        }
        for i in 0..len as isize {
            dst[line * line_step + i as usize * step] = sum.map(|v| v * norm);
            let (add, sub) = (at(i + r + 1), at(i - r));
            (0..4).for_each(|c| sum[c] += add[c] - sub[c]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, bgra: [u8; 4]) -> Vec<u8> {
        bgra.repeat(w * h)
    }

    #[test]
    fn thumb_keeps_a_size_that_gets_its_own_texture() {
        for (w, h) in [(1600, 900), (20, 20), (4000, 30), (30, 4000), (1, 1)] {
            let (tw, th, px) = blur_bgra(&solid(w, h, [10, 20, 30, 255]), w, h).unwrap();
            assert_eq!(tw, 256);
            assert!((64..=256).contains(&th), "{w}x{h} -> {th}");
            assert_eq!(px.len(), tw * th * 4);
        }
        assert!(blur_bgra(&[0; 8], 100, 100).is_none());
        assert!(blur_bgra(&[], 0, 0).is_none());
    }

    #[test]
    fn solid_colour_stays_even_and_is_only_dimmed() {
        let (_, _, px) = blur_bgra(&solid(300, 200, [50, 100, 200, 255]), 300, 200).unwrap();
        for p in px.as_chunks::<4>().0 {
            assert_eq!(p[3], 255);
            for (got, want) in p[..3].iter().zip([156.0, 78.0, 39.0f32]) {
                assert!((f32::from(*got) - want).abs() <= 1.0, "{p:?}");
            }
        }
    }

    #[test]
    fn edges_get_softer_and_transparent_parts_keep_their_colour() {
        // 左半边不透明的红，右半边全透明（颜色是黑）
        let (w, h) = (256, 128);
        let mut src = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                src.extend(if x < w / 2 { [0, 0, 255, 255] } else { [0, 0, 0, 0] });
            }
        }
        let (tw, _, px) = blur_bgra(&src, w, h).unwrap();
        let row = &px.as_chunks::<4>().0[..tw];
        assert_eq!((row[0][3], row[tw - 1][3]), (255, 0));
        let edge = row[tw / 2];
        assert!((60..200).contains(&edge[3]), "{edge:?}");
        // 半透明处仍是红的，没有混进黑色
        assert!((i32::from(edge[0]) - 199).abs() <= 2, "{edge:?}");
    }
}
