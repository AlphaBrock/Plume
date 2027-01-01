//! 现场会议的自动音量：离麦克风远时声音很小，识别前先放大；一直很小就提醒用户。
//! 只跟踪有人说话时的音量，停顿时不放大底噪；正常音量原样通过。

/// 说话时希望达到的音量（约 −24 dBFS）
const TARGET_RMS: f32 = 0.063;
/// 最多放大 20 dB；实测放大 30 dB 反而错得更多
const MAX_GAIN: f32 = 10.0;
/// 底噪至少按这个算（−80 dBFS），免得刚打开麦克风时的全静音让普通底噪也像说话
const MIN_NOISE: f32 = 0.0001;
/// 20 ms
const FRAME: usize = 320;
/// 说话时低于这个音量（−40 dBFS）算太小
const QUIET_RMS: f32 = 0.01;
/// 说话声累计这么久（帧数，约 5 秒）都太小才提醒；中间有一帧够响就重新计
const QUIET_FRAMES: f32 = 250.0;

/// 100 Hz 以下多是风扇和桌面震动，量音量时去掉（二阶巴特沃斯高通，16 kHz）
#[derive(Default)]
struct RumbleFilter {
    x: [f32; 2],
    y: [f32; 2],
}

impl RumbleFilter {
    fn next(&mut self, x: f32) -> f32 {
        let y = 0.972_61 * (x - 2.0 * self.x[0] + self.x[1]) + 1.944_48 * self.y[0] - 0.945_98 * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

pub struct AutoGain {
    rumble: RumbleFilter,
    /// 底噪和说话的音量
    noise: f32,
    speech: Option<f32>,
    gain: f32,
    quiet: f32,
}

impl AutoGain {
    pub fn new() -> Self {
        Self { rumble: RumbleFilter::default(), noise: 0.0, speech: None, gain: 1.0, quiet: 0.0 }
    }

    /// 一直有人说话，但声音都太小。
    pub fn too_quiet(&self) -> bool {
        self.quiet >= QUIET_FRAMES
    }

    pub fn process(&mut self, pcm: &mut [f32]) {
        for frame in pcm.chunks_mut(FRAME) {
            // 不满一帧的按比例慢慢跟
            let part = frame.len() as f32 / FRAME as f32;
            let sum: f32 = frame.iter().map(|&s| self.rumble.next(s).powi(2)).sum();
            let rms = (sum / frame.len() as f32).sqrt();
            // 底噪：变小立刻跟上，变大约 10 秒翻一倍
            self.noise = if self.noise == 0.0 { rms } else { rms.min(self.noise * (1.0 + 0.0014 * part)) }.max(MIN_NOISE);
            if rms > self.noise * 3.0 {
                self.quiet = if rms < QUIET_RMS { self.quiet + part } else { 0.0 };
                let speech = self.speech.get_or_insert(rms);
                // 变大约 0.1 秒跟上，免得爆音；变小约 2 秒，免得一句话里忽大忽小
                let speed = if rms > *speech { 0.2 } else { 0.01 };
                *speech += (rms - *speech) * speed * part;
            }
            let want = self.speech.map_or(1.0, |speech| (TARGET_RMS / speech).clamp(1.0, MAX_GAIN));
            let peak = frame.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            let (from, to) = (self.gain, (self.gain + (want - self.gain) * 0.2 * part).min(0.98 / peak.max(0.98 / MAX_GAIN)));
            let step = (to - from) / frame.len() as f32;
            let mut gain = from;
            for sample in frame {
                gain += step;
                *sample = (*sample * gain).clamp(-1.0, 1.0);
            }
            self.gain = to.max(1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::resample::rms_level;

    /// 说 1 秒停 0.5 秒，说话和底噪都是正弦波
    fn talk(secs: usize, speech: f32, noise: f32) -> Vec<f32> {
        (0..secs * 16_000)
            .map(|i| {
                let level = if i % 24_000 < 16_000 { speech } else { noise };
                (i as f32 * 0.2).sin() * level * std::f32::consts::SQRT_2
            })
            .collect()
    }

    fn after(mut pcm: Vec<f32>) -> Vec<f32> {
        let mut gain = AutoGain::new();
        // 麦克风每次给的长度不固定
        pcm.chunks_mut(441).for_each(|chunk| gain.process(chunk));
        pcm
    }

    #[test]
    fn far_voices_are_raised_and_near_voices_are_not() {
        let far = after(talk(12, 0.01, 0.0005));
        let level = rms_level(&far[9 * 16_000 + 3_200..10 * 16_000 - 3_200]);
        assert!((0.045..0.08).contains(&level), "{level}");
        let near = talk(12, 0.1, 0.001);
        assert_eq!(after(near.clone()), near);
    }

    #[test]
    fn noise_alone_is_left_as_it_is() {
        let hum = talk(20, 0.002, 0.002);
        assert_eq!(after(hum.clone()), hum);
    }

    #[test]
    fn only_voices_that_stay_quiet_are_reported() {
        let quiet = |pcm: Vec<f32>| {
            let mut gain = AutoGain::new();
            pcm.chunks(441).for_each(|chunk| gain.process(&mut chunk.to_vec()));
            gain.too_quiet()
        };
        assert!(quiet(talk(12, 0.004, 0.0003)));
        assert!(!quiet(talk(5, 0.004, 0.0003)));
        assert!(!quiet(talk(30, 0.03, 0.0003)));
        assert!(!quiet(talk(30, 0.0003, 0.0003)));
        // 前面轻，后面有人大声说
        assert!(!quiet([talk(6, 0.004, 0.0003), talk(2, 0.05, 0.0003), talk(5, 0.004, 0.0003)].concat()));
        // 只有 30 Hz 的震动声时断时续
        let hum = |i: usize| (i as f32 * 30.0 * std::f32::consts::TAU / 16_000.0).sin() * if i % 24_000 < 16_000 { 0.004 } else { 0.0004 };
        assert!(!quiet((0..30 * 16_000).map(hum).collect()));
    }

    #[test]
    fn a_sudden_loud_voice_does_not_clip_for_long() {
        let mut pcm = talk(9, 0.006, 0.0003);
        pcm.extend(talk(3, 0.3, 0.0003));
        let out = after(pcm);
        assert!(out.iter().all(|s| s.abs() <= 1.0));
        let clipped = out.iter().filter(|s| s.abs() >= 0.999).count();
        assert!(clipped < 320, "{clipped}");
    }
}
