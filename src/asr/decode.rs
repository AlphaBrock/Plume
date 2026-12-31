//! 把本地音视频文件解成 16 kHz 单声道声音，边读边给，不把整段读进内存：
//! 先用系统自带的 Media Foundation，解不了再用本机装的 `ffmpeg`。

use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Stdio};

use crate::asr::resample::{SampleFormat, decode_interleaved_to_mono};
#[cfg(windows)]
use crate::asr::resample::StreamResampler;
use crate::media::video_player::{ffprobe_duration, new_hidden_command};
#[cfg(windows)]
use crate::platform::media_decode::{MfAudioReader, MfOpenError};

const RATE: usize = 16_000;
/// 一次从 ffmpeg 读这么多字节（0.5 秒）
const PIPE_CHUNK: usize = RATE;
/// 时间戳比已解出的声音晚这么多才补静音，小于它的是编码器的正常抖动
#[cfg(windows)]
const GAP_SECS: f64 = 0.25;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// 文件不存在、被占用或没有权限
    Open(String),
    /// 文件里没有声音
    NoAudio,
    /// 系统和 ffmpeg 都读不了
    Unsupported,
    /// 读到一半出错（文件不完整或损坏）
    Broken,
}

enum Source {
    #[cfg(windows)]
    System(Box<SystemSource>),
    Ffmpeg(FfmpegSource),
}

/// 正在读的一个音视频文件。只能在创建它的线程上使用。
pub struct AudioFile {
    source: Source,
    duration_secs: Option<f64>,
}

impl AudioFile {
    pub fn open(path: &Path) -> Result<Self, DecodeError> {
        std::fs::File::open(path).map_err(|e| DecodeError::Open(e.to_string()))?;
        #[cfg(windows)]
        match MfAudioReader::open(path) {
            Ok(reader) => {
                let duration_secs = reader.duration_secs();
                return Ok(Self {
                    source: Source::System(Box::new(SystemSource::new(reader))),
                    duration_secs,
                });
            }
            Err(MfOpenError::NoAudio) => return Err(DecodeError::NoAudio),
            Err(MfOpenError::Unavailable | MfOpenError::Unsupported) => {}
        }
        Ok(Self {
            source: Source::Ffmpeg(FfmpegSource::open(path)?),
            duration_secs: ffprobe_duration(path).map(f64::from),
        })
    }

    pub fn duration_secs(&self) -> Option<f64> {
        self.duration_secs
    }

    /// 把接下来的一小段声音追加到 `out`；没有更多声音时返回 `false`。
    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        match &mut self.source {
            #[cfg(windows)]
            Source::System(s) => s.read(out),
            Source::Ffmpeg(s) => s.read(out),
        }
    }
}

#[cfg(windows)]
struct SystemSource {
    reader: MfAudioReader,
    resampler: Option<StreamResampler>,
    /// 已经给出的采样数（16 kHz），用来核对时间戳
    given: u64,
    /// 还要补的静音采样数；分批给出，免得一大段空白占满内存
    silence: u64,
    /// 补完静音才能给出的声音
    held: Vec<f32>,
    eof: bool,
}

#[cfg(windows)]
impl SystemSource {
    fn new(reader: MfAudioReader) -> Self {
        Self { reader, resampler: None, given: 0, silence: 0, held: Vec::new(), eof: false }
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        let before = out.len();
        if self.silence > 0 {
            let n = self.silence.min(RATE as u64);
            self.silence -= n;
            out.resize(before + n as usize, 0.0);
        } else if !self.held.is_empty() {
            out.append(&mut self.held);
        } else if self.eof {
            return Ok(false);
        } else {
            self.read_block(out)?;
        }
        self.given += (out.len() - before) as u64;
        Ok(true)
    }

    fn read_block(&mut self, out: &mut Vec<f32>) -> Result<(), DecodeError> {
        let (resampler, given) = (&mut self.resampler, self.given);
        let (mut fresh, mut late, mut bad_rate) = (Vec::new(), 0.0, false);
        let more = self
            .reader
            .read(|block| {
                late = block.start_secs - given as f64 / RATE as f64;
                if resampler.as_ref().is_none_or(|r| r.in_rate() != block.format.rate) {
                    if let Some(old) = resampler {
                        old.flush(&mut fresh);
                    }
                    *resampler = StreamResampler::to_16k(block.format.rate).ok();
                }
                match resampler {
                    Some(r) => {
                        r.push_interleaved(block.bytes, block.format.sample, block.format.channels, &mut fresh);
                    }
                    None => bad_rate = true,
                }
            })
            .map_err(|_| DecodeError::Broken)?;
        if bad_rate {
            return Err(DecodeError::Unsupported);
        }
        if !more {
            self.eof = true;
            if let Some(r) = resampler {
                r.flush(&mut fresh);
            }
        }
        // 音轨比画面晚开始，或者中间缺了一段：补上静音，时间戳才对得上
        if late > GAP_SECS {
            self.silence = (late * RATE as f64) as u64;
            self.held = fresh;
        } else {
            out.append(&mut fresh);
        }
        Ok(())
    }
}

struct FfmpegSource {
    child: Child,
    stdout: ChildStdout,
    buf: Vec<u8>,
    any: bool,
}

impl FfmpegSource {
    fn open(path: &Path) -> Result<Self, DecodeError> {
        let mut child = new_hidden_command("ffmpeg")
            .args(["-v", "quiet", "-nostdin", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-vn", "-ac", "1", "-ar", "16000", "-f", "s16le", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| DecodeError::Unsupported)?;
        let stdout = child.stdout.take().ok_or(DecodeError::Unsupported)?;
        Ok(Self { child, stdout, buf: Vec::with_capacity(PIPE_CHUNK), any: false })
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        self.buf.clear();
        let n = (&mut self.stdout)
            .take(PIPE_CHUNK as u64)
            .read_to_end(&mut self.buf)
            .map_err(|_| DecodeError::Broken)?;
        if n == 0 {
            let ok = self.child.wait().is_ok_and(|status| status.success());
            return match (ok, self.any) {
                (true, true) => Ok(false),
                // ffmpeg 没有给出任何声音：不认识的格式，或者没有音轨
                (_, false) => Err(DecodeError::Unsupported),
                (false, true) => Err(DecodeError::Broken),
            };
        }
        self.any = true;
        let mut mono = Vec::new();
        decode_interleaved_to_mono(&self.buf, SampleFormat::I16, 1, &mut mono);
        out.append(&mut mono);
        Ok(true)
    }
}

impl Drop for FfmpegSource {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            crate::platform::kill_with_grace(&mut self.child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(rate: u32, channels: u16, secs: f32) -> Vec<u8> {
        let frames = (rate as f32 * secs) as usize;
        let data_len = (frames * usize::from(channels) * 2) as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        v.extend_from_slice(&(channels * 2).to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let s = ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 16_000.0) as i16;
            for _ in 0..channels {
                v.extend_from_slice(&s.to_le_bytes());
            }
        }
        v
    }

    #[cfg(windows)]
    #[test]
    fn system_decoder_reads_wav_as_16k_mono() {
        let dir = std::env::temp_dir().join(format!("plume-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("录音 48k.wav");
        std::fs::write(&path, wav(48_000, 2, 1.5)).unwrap();
        let opened = AudioFile::open(&path);
        // N 版 Windows 没有系统解码器，又没装 ffmpeg 时跳过
        if let Ok(mut file) = opened {
            assert!((file.duration_secs().unwrap() - 1.5).abs() < 0.05);
            let mut out = Vec::new();
            while file.read(&mut out).unwrap() {}
            assert!((out.len() as i64 - 24_000).abs() < 400, "{}", out.len());
            assert!(crate::asr::resample::rms_level(&out[2_000..20_000]) > 0.2);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_reports_open_error() {
        let path = std::env::temp_dir().join("plume-no-such-file.mp3");
        assert!(matches!(AudioFile::open(&path), Err(DecodeError::Open(_))));
    }
}
