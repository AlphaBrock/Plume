//! 零额外依赖的 16 kHz 单声道 16-bit PCM WAV 流式录制器与按时间戳跳转读取器：
//! - 仅在用户显式开启「保存会议录音」开关时使用（默认关闭，不写任何音频到磁盘）；
//! - 录制期间每 5 秒刷新一次 WAV 文件头长度，避免异常中断造成不可播文件；
//! - 支持按 `[mm:ss]` 时间戳秒数直接跳过偏移读取 PCM 供会议页即时回放。

use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};

pub const WAV_SAMPLE_RATE: u32 = 16_000;
const WAV_CHANNELS: u16 = 1;
const WAV_BITS_PER_SAMPLE: u16 = 16;
const WAV_HEADER_LEN: u64 = 44;

/// 写入标准 44 字节 RIFF/WAVE 头（16 kHz / 16-bit / mono PCM）。
fn build_wav_header(data_bytes: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = WAV_SAMPLE_RATE * u32::from(WAV_CHANNELS) * u32::from(WAV_BITS_PER_SAMPLE / 8);
    let block_align = WAV_CHANNELS * (WAV_BITS_PER_SAMPLE / 8);

    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    h[22..24].copy_from_slice(&WAV_CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&WAV_SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&WAV_BITS_PER_SAMPLE.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// 流式写入 16 kHz 单声道 WAV 文件（固定约 32 KB/s，1 小时约 112 MB）。
pub struct StreamingWavWriter {
    path: PathBuf,
    writer: BufWriter<File>,
    data_bytes: u64,
    last_header_sync: Instant,
    finished: bool,
}

impl StreamingWavWriter {
    pub fn create(path: PathBuf) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create audio dir {}", parent.display()))?;
        }
        let file = File::create(&path)
            .with_context(|| format!("failed to create WAV file {}", path.display()))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer.write_all(&build_wav_header(0))?;
        Ok(Self {
            path,
            writer,
            data_bytes: 0,
            last_header_sync: Instant::now(),
            finished: false,
        })
    }

    /// 写入 16 kHz 单声道 `f32`（`[-1.0, 1.0]`）样本。
    pub fn write_f32(&mut self, samples: &[f32]) -> anyhow::Result<()> {
        if samples.is_empty() || self.finished {
            return Ok(());
        }
        // 单文件上限 2 GiB（WAV 32-bit 长度上限之内，约 18 小时 16 kHz 单声道）
        if self.data_bytes >= 2 * 1024 * 1024 * 1024 {
            return Ok(());
        }
        for &s in samples {
            let clamped = s.clamp(-1.0, 1.0);
            let v = (clamped * 32767.0).round() as i16;
            self.writer.write_all(&v.to_le_bytes())?;
        }
        self.data_bytes = self.data_bytes.saturating_add((samples.len() * 2) as u64);
        if self.last_header_sync.elapsed() >= Duration::from_secs(5) {
            self.sync_header()?;
            self.last_header_sync = Instant::now();
        }
        Ok(())
    }

    fn sync_header(&mut self) -> anyhow::Result<()> {
        self.writer.flush()?;
        let data_u32 = self.data_bytes.min(u32::MAX as u64 - 64) as u32;
        let file = self.writer.get_mut();
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&build_wav_header(data_u32))?;
        file.seek(SeekFrom::End(0))?;
        Ok(())
    }

    /// 结束写入并回填准确的 WAV 头部长度。
    pub fn finish(mut self) -> anyhow::Result<PathBuf> {
        if !self.finished {
            self.sync_header()?;
            self.finished = true;
        }
        Ok(self.path.clone())
    }
}

impl Drop for StreamingWavWriter {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.sync_header();
            self.finished = true;
        }
    }
}

/// 从标准 16-bit PCM WAV 文件的指定秒偏移起读取单声道 `f32` 样本与采样率（供点击时间戳回放）。
pub fn read_wav_from_offset(
    path: &Path,
    start_secs: f64,
    max_duration_secs: Option<f64>,
) -> anyhow::Result<(u32, Vec<f32>)> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open WAV file {}", path.display()))?;
    let mut header = [0u8; 44];
    file.read_exact(&mut header)
        .context("WAV file is shorter than 44-byte header")?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        bail!("not a valid RIFF/WAVE file");
    }
    let audio_fmt = u16::from_le_bytes([header[20], header[21]]);
    let channels = u16::from_le_bytes([header[22], header[23]]).max(1);
    let sample_rate =
        u32::from_le_bytes([header[24], header[25], header[26], header[27]]).max(8_000);
    let bits = u16::from_le_bytes([header[34], header[35]]);
    if audio_fmt != 1 || bits != 16 {
        bail!("only 16-bit PCM WAV is supported for instant seek playback");
    }

    let file_len = file.metadata()?.len();
    let data_bytes = file_len.saturating_sub(WAV_HEADER_LEN);
    let frame_bytes = u64::from(channels) * 2;
    let total_frames = data_bytes / frame_bytes;
    let start_frame = ((start_secs.max(0.0) * f64::from(sample_rate)) as u64).min(total_frames);
    let remaining_frames = total_frames.saturating_sub(start_frame);
    let frames_to_read = match max_duration_secs {
        Some(secs) => remaining_frames.min((secs.max(0.0) * f64::from(sample_rate)) as u64),
        None => remaining_frames,
    };

    file.seek(SeekFrom::Start(WAV_HEADER_LEN + start_frame * frame_bytes))?;
    let byte_len = (frames_to_read * frame_bytes) as usize;
    let mut raw = vec![0u8; byte_len];
    file.read_exact(&mut raw)?;

    let mut out = Vec::with_capacity(frames_to_read as usize);
    let ch = usize::from(channels);
    for frame in raw.chunks_exact(ch * 2) {
        let mut sum = 0.0f32;
        for c in 0..ch {
            let s = i16::from_le_bytes([frame[c * 2], frame[c * 2 + 1]]);
            sum += f32::from(s) / 32768.0;
        }
        out.push(sum / ch as f32);
    }
    Ok((sample_rate, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_wav_roundtrip_and_timestamp_seek_are_exact() {
        let path = std::env::temp_dir().join(format!("plume-wav-test-{}.wav", std::process::id()));
        let mut writer = StreamingWavWriter::create(path.clone()).unwrap();
        // 写入 2 秒：第 1 秒 0.25，第 2 秒 -0.5
        let sec1 = vec![0.25f32; WAV_SAMPLE_RATE as usize];
        let sec2 = vec![-0.50f32; WAV_SAMPLE_RATE as usize];
        writer.write_f32(&sec1).unwrap();
        writer.write_f32(&sec2).unwrap();
        let saved = writer.finish().unwrap();
        assert_eq!(fs::metadata(&saved).unwrap().len(), 44 + (WAV_SAMPLE_RATE as u64) * 2 * 2);

        let (sr, tail) = read_wav_from_offset(&saved, 1.0, Some(0.5)).unwrap();
        assert_eq!(sr, WAV_SAMPLE_RATE);
        assert_eq!(tail.len(), (WAV_SAMPLE_RATE / 2) as usize);
        assert!((tail[0] - (-0.5)).abs() < 0.001);
        assert!((tail[tail.len() - 1] - (-0.5)).abs() < 0.001);

        let _ = fs::remove_file(&saved);
    }
}
