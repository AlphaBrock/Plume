//! 有状态流式重采样与 PCM 解码：将任意采样率/声道数/位深的实时音频流无接缝地转为 `tinyasr` 要求的
//! 16 kHz 单声道 `f32`（`[-1.0, 1.0]`）。
//!
//! 与 `tinyasr::lid::resample`（面向整段 30s 音频的无状态窗口化 Sinc 重采样）不同，实时 WASAPI 每次
//! 仅回调 10–20 ms 音频块；若逐块调用无状态重采样会在块边界产生滤波截断爆音。本模块在块间维护
//! FIR 历史窗口与分数相位累加器，保证流式分块输出与整段单次处理几乎逐样本一致。

#![allow(dead_code)]

use std::f64::consts::PI;

/// `tinyasr` 要求的固定采样率（16 kHz）。
pub const TARGET_SAMPLE_RATE: u32 = tinyasr::SAMPLE_RATE;

/// 原始交错 PCM 采样格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    F32,
    I16,
    I24,
    I32,
}

/// 将一段交错字节流解码为单声道 `f32`（写入 `out`）并返回该块的 RMS 电平（`0.0..=1.0`）。
pub fn decode_interleaved_to_mono(
    raw: &[u8],
    format: SampleFormat,
    channels: u16,
    out: &mut Vec<f32>,
) -> f32 {
    let ch = channels.max(1) as usize;
    let bps = match format {
        SampleFormat::F32 | SampleFormat::I32 => 4,
        SampleFormat::I24 => 3,
        SampleFormat::I16 => 2,
    };
    let frame_bytes = ch * bps;
    if frame_bytes == 0 || raw.len() < frame_bytes {
        out.clear();
        return 0.0;
    }
    let frames = raw.len() / frame_bytes;
    out.clear();
    out.reserve(frames);

    let inv_ch = 1.0 / ch as f32;
    let mut sum_sq = 0.0f64;

    for frame in raw[..frames * frame_bytes].chunks_exact(frame_bytes) {
        let mut acc = 0.0f32;
        for sample_bytes in frame.chunks_exact(bps) {
            let v = match format {
                SampleFormat::F32 => {
                    let x = f32::from_le_bytes([
                        sample_bytes[0],
                        sample_bytes[1],
                        sample_bytes[2],
                        sample_bytes[3],
                    ]);
                    if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 }
                }
                SampleFormat::I16 => {
                    let s = i16::from_le_bytes([sample_bytes[0], sample_bytes[1]]);
                    f32::from(s) / 32768.0
                }
                SampleFormat::I24 => {
                    // 小端 24-bit 有符号整数，左移 8 位符号扩展到 i32
                    let s = i32::from_le_bytes([0, sample_bytes[0], sample_bytes[1], sample_bytes[2]]) >> 8;
                    (s as f32) / 8_388_608.0
                }
                SampleFormat::I32 => {
                    let s = i32::from_le_bytes([
                        sample_bytes[0],
                        sample_bytes[1],
                        sample_bytes[2],
                        sample_bytes[3],
                    ]);
                    (s as f32) / 2_147_483_648.0
                }
            };
            acc += v;
        }
        let mono = (acc * inv_ch).clamp(-1.0, 1.0);
        sum_sq += f64::from(mono) * f64::from(mono);
        out.push(mono);
    }

    if frames == 0 {
        0.0
    } else {
        (sum_sq / frames as f64).sqrt().min(1.0) as f32
    }
}

/// 计算单声道 `f32` 块的 RMS 电平（`0.0..=1.0`）。
pub fn rms_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum_sq / samples.len() as f64).sqrt().min(1.0) as f32
}

/// 有状态单声道流式重采样器（任意输入采样率 → 16 kHz）。
///
/// 使用 Hann 窗抗混叠 Sinc FIR 核（8 个过零点半宽），并在内部保留 `2 * half_taps` 的滑动历史缓冲，
/// 支持 8 kHz（蓝牙 HFP 上采样）、16 kHz（零开销直通）、22.05/24/32/44.1/48/96 kHz（下采样）。
pub struct StreamResampler {
    in_rate: u32,
    out_rate: u32,
    /// 输入步进比：`in_rate / out_rate`
    step: f64,
    /// 相对输入 Nyquist 的低通截止频率（`min(1.0, out_rate / in_rate) * 0.92`）
    cutoff: f64,
    /// 滤波器单侧半宽（输入样本数）
    half_taps: usize,
    /// 尚未消费完的输入历史缓冲（包含左侧上下文）
    buf: Vec<f32>,
    /// 下一个待生成输出样本对应的 `buf` 中浮点位置
    pos: f64,
    /// 复用交错解码临时缓冲
    mono_scratch: Vec<f32>,
}

impl StreamResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Result<Self, &'static str> {
        if !(8_000..=384_000).contains(&in_rate) || !(8_000..=192_000).contains(&out_rate) {
            return Err("unsupported audio sample rate");
        }
        let step = f64::from(in_rate) / f64::from(out_rate);
        // 留 8% 过渡带避免接近奈奎斯特频率的混叠泄露
        let cutoff = (f64::from(out_rate) / f64::from(in_rate)).min(1.0) * 0.92;
        let half_taps = if in_rate == out_rate {
            0
        } else {
            (8.0 / cutoff).ceil().clamp(8.0, 96.0) as usize
        };
        // 预填左侧零上下文，确保首个样本中心即位于 `half_taps`
        let buf = vec![0.0f32; half_taps];
        Ok(Self {
            in_rate,
            out_rate,
            step,
            cutoff,
            half_taps,
            buf,
            pos: half_taps as f64,
            mono_scratch: Vec::new(),
        })
    }

    /// 创建面向 `tinyasr`（16 kHz）的流式重采样器。
    pub fn to_16k(in_rate: u32) -> Result<Self, &'static str> {
        Self::new(in_rate, TARGET_SAMPLE_RATE)
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.buf.resize(self.half_taps, 0.0);
        self.pos = self.half_taps as f64;
    }

    /// 推入交错原始 PCM 字节，直接产出重采样后的 16 kHz 单声道 `f32` 与本块 RMS 电平。
    pub fn push_interleaved(
        &mut self,
        raw: &[u8],
        format: SampleFormat,
        channels: u16,
        out: &mut Vec<f32>,
    ) -> f32 {
        let mut scratch = std::mem::take(&mut self.mono_scratch);
        let rms = decode_interleaved_to_mono(raw, format, channels, &mut scratch);
        self.push_mono(&scratch, out);
        self.mono_scratch = scratch;
        rms
    }

    /// 推入单声道 `f32` 音频块，将已就绪的重采样输出追加到 `out`。
    pub fn push_mono(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.in_rate == self.out_rate {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let limit = self.buf.len().saturating_sub(self.half_taps) as f64;
        if limit <= self.pos {
            return;
        }
        let est = ((limit - self.pos) / self.step).ceil() as usize + 1;
        out.reserve(est);

        let half = self.half_taps as isize;
        let half_f = self.half_taps as f64;
        let cutoff = self.cutoff;

        while self.pos < limit {
            let center = self.pos.floor() as isize;
            let frac = self.pos - center as f64;
            let mut acc = 0.0f64;
            let mut norm = 0.0f64;

            // 覆盖 (center - half + 1)..=(center + half) 共 2*half 个输入点
            let k_start = 1 - half;
            let k_end = half;
            for k in k_start..=k_end {
                let idx = (center + k) as usize;
                let dist = (k as f64) - frac;
                if dist.abs() >= half_f {
                    continue;
                }
                let x = dist * cutoff;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    let px = PI * x;
                    px.sin() / px
                };
                let win = 0.5 + 0.5 * (PI * dist / half_f).cos();
                let w = sinc * win;
                acc += f64::from(self.buf[idx]) * w;
                norm += w;
            }
            let sample = if norm.abs() > 1e-9 {
                (acc / norm) as f32
            } else {
                0.0
            };
            out.push(sample.clamp(-1.0, 1.0));
            self.pos += self.step;
        }

        // 裁剪已经完全离开左侧滤波器窗口的旧样本，避免缓冲区增长
        let keep_from = (self.pos.floor() as usize).saturating_sub(self.half_taps);
        if keep_from > 0 {
            self.buf.drain(..keep_from);
            self.pos -= keep_from as f64;
        }
    }

    /// 音频流结束时冲刷残留的滤波器延迟尾帧（补零至滤波器右半宽）。
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.in_rate == self.out_rate || self.half_taps == 0 {
            return;
        }
        let pad = vec![0.0f32; self.half_taps];
        self.push_mono(&pad, out);
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_wave(rate: u32, freq_hz: f64, secs: f64) -> Vec<f32> {
        let n = (f64::from(rate) * secs).round() as usize;
        (0..n)
            .map(|i| (2.0 * PI * freq_hz * (i as f64) / f64::from(rate)).sin() as f32)
            .collect()
    }

    #[test]
    fn passthrough_16k_is_exact() {
        let mut r = StreamResampler::to_16k(16_000).unwrap();
        let src = sine_wave(16_000, 440.0, 0.25);
        let mut out = Vec::new();
        r.push_mono(&src, &mut out);
        assert_eq!(out, src);
    }

    #[test]
    fn streaming_48k_to_16k_matches_single_shot_without_boundary_clicks() {
        let src = sine_wave(48_000, 600.0, 1.0);

        let mut oneshot_r = StreamResampler::to_16k(48_000).unwrap();
        let mut oneshot = Vec::new();
        oneshot_r.push_mono(&src, &mut oneshot);
        oneshot_r.flush(&mut oneshot);

        let mut stream_r = StreamResampler::to_16k(48_000).unwrap();
        let mut streamed = Vec::new();
        // 模拟 WASAPI 10 ms（480 帧）高频小块回调
        for chunk in src.chunks(480) {
            stream_r.push_mono(chunk, &mut streamed);
        }
        stream_r.flush(&mut streamed);

        assert_eq!(oneshot.len(), streamed.len());
        assert!((streamed.len() as isize - 16_000).abs() <= 4, "len={}", streamed.len());
        let max_diff = oneshot
            .iter()
            .zip(&streamed)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_diff < 1e-5, "chunk boundary mismatch: max_diff={max_diff}");
    }

    #[test]
    fn downsampling_44k1_preserves_speech_band_and_rejects_alias() {
        // 1 kHz 语音带正弦波应几乎无衰减
        let pass = sine_wave(44_100, 1_000.0, 0.5);
        let mut r1 = StreamResampler::to_16k(44_100).unwrap();
        let mut out_pass = Vec::new();
        for c in pass.chunks(441) {
            r1.push_mono(c, &mut out_pass);
        }
        let rms_pass = rms_level(&out_pass[400..out_pass.len() - 400]);
        assert!(rms_pass > 0.65, "speech band attenuated too much: rms={rms_pass}");

        // 15 kHz 超过 16 kHz 奈奎斯特（8 kHz）的高频信号应被强烈抑制
        let stop = sine_wave(44_100, 15_000.0, 0.5);
        let mut r2 = StreamResampler::to_16k(44_100).unwrap();
        let mut out_stop = Vec::new();
        for c in stop.chunks(441) {
            r2.push_mono(c, &mut out_stop);
        }
        let rms_stop = rms_level(&out_stop[400..out_stop.len() - 400]);
        assert!(rms_stop < 0.02, "aliasing leaked through: rms={rms_stop}");
    }

    #[test]
    fn upsampling_8k_bluetooth_hfp_to_16k_works() {
        let src = sine_wave(8_000, 500.0, 0.5);
        let mut r = StreamResampler::to_16k(8_000).unwrap();
        let mut out = Vec::new();
        for c in src.chunks(160) {
            r.push_mono(c, &mut out);
        }
        r.flush(&mut out);
        assert!((out.len() as isize - 8_000).abs() <= 4, "len={}", out.len());
        let rms = rms_level(&out[200..out.len() - 200]);
        assert!(rms > 0.65, "upsampled HFP signal weak: rms={rms}");
    }

    #[test]
    fn interleaved_i16_stereo_decodes_to_mono_and_computes_rms() {
        // 4 帧立体声：左 +16384 (+0.5)，右 +16384 (+0.5) → 单声道 +0.5
        let mut raw = Vec::new();
        for _ in 0..4 {
            raw.extend_from_slice(&16384i16.to_le_bytes());
            raw.extend_from_slice(&16384i16.to_le_bytes());
        }
        let mut mono = Vec::new();
        let rms = decode_interleaved_to_mono(&raw, SampleFormat::I16, 2, &mut mono);
        assert_eq!(mono.len(), 4);
        assert!((mono[0] - 0.5).abs() < 1e-4);
        assert!((rms - 0.5).abs() < 1e-4);
    }
}
