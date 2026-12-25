//! 光栅图高质量缩小：可分离 Catmull-Rom（双三次）滤波。
//!
//! `image` 的 `thumbnail` 是盒式平均，缩小后细字发虚；`resize` 虽然滤波好，但会先生成一整张
//! `源宽 × 目标高` 的 f32 中间图（2560×2672 缩到 1160 宽约 49MB）。这里按输出行逐行计算，
//! 只缓存当前输出行要用到的十来行横向结果，额外内存只有几百 KB；直接读 RGB / RGBA 源像素，
//! JPEG 也不必先整张扩成 RGBA。颜色按 alpha 预乘后再滤波，透明边缘不会渗出黑边。
//! 动图每一帧都要过一遍这里，所以内层循环写成编译器能向量化的样子。

use std::collections::VecDeque;

/// 权重先取整到 1/16384 的倍数，和正好凑成 1；这样的权重乘 8 位像素在 f32 里没有误差。
const ONE: i32 = 1 << 14;

/// Catmull-Rom 核（B=0, C=0.5），支撑区间 [-2, 2]。
fn catmull_rom(x: f32) -> f32 {
    let x = x.abs();
    if x < 1.0 {
        (1.5 * x - 2.5) * x * x + 1.0
    } else if x < 2.0 {
        ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
    } else {
        0.0
    }
}

/// 一个方向上每个输出像素取哪些源像素、各占多少权重。
struct Taps {
    /// 第 i 个输出像素的首个源像素下标
    first: Vec<usize>,
    /// 第 i 个输出像素的权重在 `weights` 里的起止
    span: Vec<(usize, usize)>,
    weights: Vec<f32>,
}

impl Taps {
    fn new(src: usize, dst: usize) -> Self {
        let scale = src as f32 / dst as f32;
        // 缩小时核按比例拉宽，相当于先低通再采样，避免摩尔纹与锯齿
        let stretch = scale.max(1.0);
        let support = 2.0 * stretch;
        let mut first = Vec::with_capacity(dst);
        let mut span = Vec::with_capacity(dst);
        let mut weights: Vec<i32> = Vec::with_capacity(dst * (support.ceil() as usize * 2 + 1));
        let mut tmp: Vec<f32> = Vec::new();
        for i in 0..dst {
            let center = (i as f32 + 0.5) * scale;
            let lo = ((center - support).floor().max(0.0)) as usize;
            let hi = ((center + support).ceil() as usize).min(src).max(lo + 1);
            tmp.clear();
            let mut sum = 0.0;
            for j in lo..hi {
                let w = catmull_rom((j as f32 + 0.5 - center) / stretch);
                tmp.push(w);
                sum += w;
            }
            if sum.abs() < f32::EPSILON {
                // 理论上不会发生；退化成取最近的源像素
                tmp.iter_mut().for_each(|w| *w = 0.0);
                let near = ((center as usize).clamp(lo, hi - 1)) - lo;
                tmp[near] = 1.0;
                sum = 1.0;
            }
            let start = weights.len();
            let mut total = 0;
            let mut peak = start;
            for &w in &tmp {
                let q = (w / sum * ONE as f32).round() as i32;
                if q > weights.get(peak).copied().unwrap_or(i32::MIN) {
                    peak = weights.len();
                }
                weights.push(q);
                total += q;
            }
            // 取整误差补到最大的权重上，保证权重和正好为 1，平坦区域颜色不偏
            weights[peak] += ONE - total;
            first.push(lo);
            span.push((start, weights.len()));
        }
        let weights = weights.into_iter().map(|w| w as f32 / ONE as f32).collect();
        Self { first, span, weights }
    }
}

/// 把 `channels`（3 = RGB，4 = RGBA）通道、`src_w × src_h` 的 8 位像素缩小到 `dst_w × dst_h`，返回 RGBA。
/// 只用于缩小（目标不大于源）；尺寸为 0 或通道数不支持时返回 `None`，由调用方退回原来的缩放方式。
pub(super) fn downscale(
    src: &[u8],
    channels: usize,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    if !(channels == 3 || channels == 4)
        || sw == 0
        || sh == 0
        || dw == 0
        || dh == 0
        || src.len() < sw * sh * channels
    {
        return None;
    }
    let xt = Taps::new(sw, dw);
    let yt = Taps::new(sh, dh);

    // 一行源像素横向滤波，`out` 里每个像素 4 个值：预乘的 R、G、B，以及 A，范围都是 0..=255
    let mut line = vec![[0f32; 4]; sw];
    let mut horizontal = |row: usize, out: &mut [[f32; 4]]| {
        let src = &src[row * sw * channels..(row + 1) * sw * channels];
        if channels == 3 {
            for (px, &[r, g, b]) in line.iter_mut().zip(src.as_chunks().0) {
                *px = [f32::from(r), f32::from(g), f32::from(b), 255.0];
            }
        } else {
            for (px, &[r, g, b, a]) in line.iter_mut().zip(src.as_chunks().0) {
                let alpha = f32::from(a);
                let k = alpha / 255.0;
                *px = [f32::from(r) * k, f32::from(g) * k, f32::from(b) * k, alpha];
            }
        }
        for (px, (&first, &(a, b))) in out.iter_mut().zip(xt.first.iter().zip(&xt.span)) {
            let weights = &xt.weights[a..b];
            let mut sum = [0f32; 4];
            for (p, &w) in line[first..first + weights.len()].iter().zip(weights) {
                for (sum, &p) in sum.iter_mut().zip(p) {
                    *sum += w * p;
                }
            }
            *px = sum;
        }
    };

    let mut out = vec![0u8; dw * dh * 4];
    let mut sums = vec![0f32; dw * 4];
    // 只缓存当前输出行用得到的横向结果；输出行往下走时源行区间单调后移
    let mut rows: VecDeque<(usize, Vec<[f32; 4]>)> = VecDeque::new();
    let mut spare = Vec::new();
    for (y, dst_row) in out.chunks_exact_mut(dw * 4).enumerate() {
        let (a, b) = yt.span[y];
        let lo = yt.first[y];
        let hi = lo + (b - a);
        while rows.front().is_some_and(|(r, _)| *r < lo) {
            spare.extend(rows.pop_front().map(|(_, row)| row));
        }
        let mut next = rows.back().map_or(lo, |(r, _)| r + 1);
        while next < hi {
            let mut row = spare.pop().unwrap_or_else(|| vec![[0f32; 4]; dw]);
            horizontal(next, &mut row);
            rows.push_back((next, row));
            next += 1;
        }
        sums.fill(0.0);
        for ((_, row), &w) in rows.iter().zip(&yt.weights[a..b]) {
            for (sum, &v) in sums.iter_mut().zip(row.as_flattened()) {
                *sum += w * v;
            }
        }
        for (px, &[r, g, b, al]) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(sums.as_chunks().0) {
            // 转成 u8 时超出范围的值会停在 0 或 255
            let alpha = (al + 0.5) as u8;
            if alpha == 0 {
                continue;
            }
            let k = if alpha == 255 { 1.0 } else { 255.0 / al };
            *px = [(r * k + 0.5) as u8, (g * k + 0.5) as u8, (b * k + 0.5) as u8, alpha];
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_color_stays_exact_and_alpha_edges_do_not_darken() {
        // 纯色缩小后颜色不变（权重和正好为 1）
        let src: Vec<u8> = [200u8, 100, 50].repeat(37 * 23);
        let out = downscale(&src, 3, 37, 23, 11, 7).unwrap();
        assert_eq!(out.len(), 11 * 7 * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [200, 100, 50, 255]));

        // 半透明区域与全透明区域相邻：预乘滤波后可见像素不会被透明像素的黑色拉暗
        let mut rgba = Vec::new();
        for _y in 0..16 {
            for x in 0..16 {
                rgba.extend_from_slice(if x < 8 { &[255, 0, 0, 255] } else { &[0, 0, 0, 0] });
            }
        }
        let out = downscale(&rgba, 4, 16, 16, 5, 5).unwrap();
        for p in out.as_chunks::<4>().0.iter().filter(|p| p[3] > 0) {
            assert!(p[0] >= 250 && p[1] <= 2 && p[2] <= 2, "{p:?}");
        }
    }

    #[test]
    fn odd_sizes_and_extreme_ratios_produce_exact_dimensions() {
        for &(sw, sh, dw, dh) in &[(1u32, 1u32, 1u32, 1u32), (7, 3, 1, 1), (2560, 3, 1159, 1), (5, 400, 2, 9), (1001, 777, 1000, 776)] {
            let src: Vec<u8> = (0..sw * sh * 4).map(|i| (i % 251) as u8).collect();
            let out = downscale(&src, 4, sw, sh, dw, dh).unwrap();
            assert_eq!(out.len(), (dw * dh * 4) as usize, "{sw}x{sh} -> {dw}x{dh}");
        }
        assert!(downscale(&[0; 12], 2, 2, 2, 1, 1).is_none());
        assert!(downscale(&[0; 3], 3, 2, 2, 1, 1).is_none());
    }
}
