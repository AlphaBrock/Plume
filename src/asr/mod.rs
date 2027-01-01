//! 端侧语音识别（基于 `vendor/tinyasr`）基础运行时：
//! - 有状态流式重采样与 PCM 解码（[`resample`]）
//! - 零新增依赖 `.gz` 模型解压（[`gzip`]）
//! - 单轨听写与双轨会议共享权重封装（[`engine`]）
//!
//! 当前处于阶段 0 技术原型验证期，尚未接入主编辑器 UI。

pub mod decode;
pub mod engine;
#[cfg(test)]
mod eval;
pub mod gzip;
mod gain;
mod hotwords;
pub mod meeting_service;
pub mod models;
pub mod resample;
pub mod service;
pub mod transcribe_service;
pub mod wav;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use tinyasr::{DEFAULT_BEAM, Event};

    use super::engine::{DocContext, DualTrackMeeting, LoadedAsrModels, MeetingTrack, join_words};
    use super::gzip::gunzip_file;
    use super::resample::{SampleFormat, StreamResampler, decode_interleaved_to_mono};

    /// 极简 WAV 读取器（仅测试用，支持 16-bit PCM 与 32-bit IEEE Float WAV）。
    fn read_wav_16k_mono(path: &Path) -> anyhow::Result<Vec<f32>> {
        let bytes = std::fs::read(path)?;
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            anyhow::bail!("not a RIFF/WAVE file: {}", path.display());
        }
        let mut pos = 12usize;
        let mut format_tag = 0u16;
        let mut channels = 1u16;
        let mut sample_rate = 16_000u32;
        let mut bits_per_sample = 16u16;
        let mut data_slice: Option<&[u8]> = None;

        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let len = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            pos += 8;
            let end = (pos + len).min(bytes.len());
            if id == b"fmt " && end - pos >= 16 {
                format_tag = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
                channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
                sample_rate = u32::from_le_bytes([
                    bytes[pos + 4],
                    bytes[pos + 5],
                    bytes[pos + 6],
                    bytes[pos + 7],
                ]);
                bits_per_sample = u16::from_le_bytes([bytes[pos + 14], bytes[pos + 15]]);
            } else if id == b"data" {
                data_slice = Some(&bytes[pos..end]);
            }
            pos = end + (len & 1);
        }

        let raw = data_slice.ok_or_else(|| anyhow::anyhow!("WAV missing data chunk"))?;
        let fmt = match (format_tag, bits_per_sample) {
            (3, 32) => SampleFormat::F32,
            (1, 16) => SampleFormat::I16,
            (1, 24) => SampleFormat::I24,
            (1, 32) => SampleFormat::I32,
            other => anyhow::bail!("unsupported WAV format: {other:?}"),
        };
        let mut mono = Vec::new();
        decode_interleaved_to_mono(raw, fmt, channels, &mut mono);
        if sample_rate == 16_000 {
            return Ok(mono);
        }
        let mut r = StreamResampler::to_16k(sample_rate).map_err(|e| anyhow::anyhow!(e))?;
        let mut out = Vec::new();
        r.push_mono(&mono, &mut out);
        r.flush(&mut out);
        Ok(out)
    }

    #[test]
    fn join_words_respects_cjk_join_flag() {
        use tinyasr::Word;
        let ws = vec![
            Word { text: "今".into(), start: 0.0, end: 0.1, join: false },
            Word { text: "天".into(), start: 0.1, end: 0.2, join: true },
            Word { text: "测".into(), start: 0.2, end: 0.3, join: true },
            Word { text: "Plume".into(), start: 0.3, end: 0.5, join: false },
            Word { text: "模".into(), start: 0.5, end: 0.6, join: true },
            Word { text: "式。".into(), start: 0.6, end: 0.8, join: true },
        ];
        assert_eq!(join_words(&ws), "今天测 Plume模式。");
    }

    /// 阶段 0 真机实测（手动触发）：
    /// `PLUME_ASR_TEST_DIR=<含模型与测试音频的目录> cargo test --release asr::tests::phase0_real_model_benchmark -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn phase0_real_model_benchmark() {
        let dir = PathBuf::from(
            std::env::var("PLUME_ASR_TEST_DIR")
                .expect("set PLUME_ASR_TEST_DIR to folder containing zh.tzf(.gz), silero_vad.onnx(.gz), test.wav"),
        );

        let ensure_unpacked = |name: &str| -> PathBuf {
            let plain = dir.join(name);
            if plain.is_file() {
                return plain;
            }
            let gz = dir.join(format!("{name}.gz"));
            assert!(gz.is_file(), "missing {} or {}", plain.display(), gz.display());
            let t0 = Instant::now();
            let sz = gunzip_file(&gz, &plain).expect("gunzip model");
            println!(
                "[gunzip] {} -> {} ({:.2} MiB in {:.0} ms)",
                gz.file_name().unwrap().to_string_lossy(),
                plain.file_name().unwrap().to_string_lossy(),
                sz as f64 / (1024.0 * 1024.0),
                t0.elapsed().as_secs_f64() * 1000.0
            );
            plain
        };

        let asr_path = ensure_unpacked("zh.tzf");
        let vad_path = ensure_unpacked("silero_vad.onnx");
        let wav_path = dir.join("test_zh_en.wav");
        let pcm = read_wav_16k_mono(&wav_path).expect("read test_zh_en.wav");
        let audio_secs = pcm.len() as f64 / 16_000.0;
        println!(
            "[audio] {} | {:.2} s ({} samples @ 16kHz mono)",
            wav_path.display(),
            audio_secs,
            pcm.len()
        );

        #[cfg(windows)]
        let mem_before = crate::platform::process_memory_mb();
        #[cfg(windows)]
        println!(
            "[memory] before load: private={:.1} MB, working_set={:.1} MB",
            mem_before.0, mem_before.1
        );

        let t_load = Instant::now();
        let loaded = LoadedAsrModels::load_from_files(&asr_path, &vad_path, None, None)
            .expect("load tinyasr models");
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[load] tinyasr v{} loaded in {:.1} ms | langs={:?} | threads={} | low_cpu={}",
            tinyasr::version(),
            load_ms,
            loaded.langs(),
            loaded.threads(),
            super::engine::should_use_low_cpu()
        );

        #[cfg(windows)]
        let mem_loaded = crate::platform::process_memory_mb();
        #[cfg(windows)]
        println!(
            "[memory] after load:  private={:.1} MB (+{:.1} MB), working_set={:.1} MB (+{:.1} MB)",
            mem_loaded.0,
            mem_loaded.0 - mem_before.0,
            mem_loaded.1,
            mem_loaded.1 - mem_before.1
        );

        // 1. 离线全上下文转录（无上下文热词）
        let t1 = Instant::now();
        let mut tr_plain = loaded.start_transcription("zh-Hans", DEFAULT_BEAM, None).unwrap();
        tr_plain.push(&pcm);
        tr_plain.finish();
        let plain_words: Vec<_> = tr_plain.flatten().collect();
        let plain_secs = t1.elapsed().as_secs_f64();
        let plain_text = join_words(&plain_words);
        println!(
            "[offline-plain]   {:.3} s (RTF={:.3}, {:.1}x RT) | text: {}",
            plain_secs,
            plain_secs / audio_secs,
            audio_secs / plain_secs.max(1e-6),
            plain_text
        );

        // 2. 离线全上下文转录（开启文档上下文热词偏置）
        let ctx = DocContext {
            title: "Plume 会议模式与 GPUI 渲染管线设计".into(),
            headings_and_terms: "WASAPI Process Loopback tinyasr Markdown Mermaid Silero".into(),
            nearby_text: "我们在 Plume 里用 Rust 和 GPUI 实现本地离线语音转写。".into(),
        };
        let t2 = Instant::now();
        let mut tr_ctx = loaded.start_transcription("zh-Hans", DEFAULT_BEAM, None).unwrap();
        ctx.apply_to_transcription(&mut tr_ctx);
        tr_ctx.push(&pcm);
        tr_ctx.finish();
        let ctx_words: Vec<_> = tr_ctx.flatten().collect();
        let ctx_secs = t2.elapsed().as_secs_f64();
        let ctx_text = join_words(&ctx_words);
        println!(
            "[offline-context] {:.3} s (RTF={:.3}, {:.1}x RT) | text: {}",
            ctx_secs,
            ctx_secs / audio_secs,
            audio_secs / ctx_secs.max(1e-6),
            ctx_text
        );

        // 3. 实时流式 Session（对比 low_cpu=false 与 low_cpu=true，按 40 ms 帧模拟麦克风流式喂入）
        for low_cpu in [false, true] {
            let t3 = Instant::now();
            let mut sess = loaded.start_session("zh-Hans", DEFAULT_BEAM, low_cpu).unwrap();
            ctx.apply_to_session(&mut sess);
            let mut committed = Vec::new();
            let mut partials = 0usize;
            for chunk in pcm.chunks(640) {
                for ev in sess.push(chunk) {
                    match ev {
                        Event::Commit(ws) => committed.extend(ws),
                        Event::Partial { .. } => partials += 1,
                        _ => {}
                    }
                }
            }
            for ev in sess.finish() {
                if let Event::Commit(ws) = ev {
                    committed.extend(ws);
                }
            }
            let stream_secs = t3.elapsed().as_secs_f64();
            let tag = if low_cpu { "streaming-lowcpu" } else { "streaming-full  " };
            println!(
                "[{tag}] {:.3} s (RTF={:.3}, {:.1}x RT, {} partial updates) | text: {}",
                stream_secs,
                stream_secs / audio_secs,
                audio_secs / stream_secs.max(1e-6),
                partials,
                join_words(&committed)
            );
        }

        // 4. 双轨共享权重验证（模拟会议模式：LocalMic + RemoteLoopback 共用同一份 LoadedAsrModels）
        let mut dual = DualTrackMeeting::new(&loaded, "zh-Hans", Some(&ctx)).unwrap();
        let silence = vec![0.0f32; 640];
        let mut local_words = Vec::new();
        let mut remote_words = Vec::new();
        let collect = |evs: Vec<super::engine::TrackTranscriptEvent>,
                       local_w: &mut Vec<tinyasr::Word>,
                       remote_w: &mut Vec<tinyasr::Word>| {
            for e in evs {
                if let Event::Commit(ws) = e.event {
                    match e.track {
                        MeetingTrack::LocalMic => local_w.extend(ws),
                        MeetingTrack::RemoteLoopback => remote_w.extend(ws),
                    }
                }
            }
        };
        // 前半段放远端，后半段放近端
        let half = pcm.len() / 2;
        for chunk in pcm[..half].chunks(640) {
            collect(dual.push_remote(chunk), &mut local_words, &mut remote_words);
            collect(dual.push_local(silence.clone(), 0.0), &mut local_words, &mut remote_words);
        }
        for chunk in pcm[half..].chunks(640) {
            collect(dual.push_remote(&silence), &mut local_words, &mut remote_words);
            collect(dual.push_local(chunk.to_vec(), super::resample::rms_level(chunk)), &mut local_words, &mut remote_words);
        }
        collect(dual.finish(), &mut local_words, &mut remote_words);
        #[cfg(windows)]
        let mem_dual = crate::platform::process_memory_mb();
        #[cfg(windows)]
        println!(
            "[dual-track]      private={:.1} MB (delta vs single-load: {:+.1} MB) | remote='{}' | local='{}'",
            mem_dual.0,
            mem_dual.0 - mem_loaded.0,
            join_words(&remote_words),
            join_words(&local_words)
        );
        drop(dual);

        // 5. 卸载模型 + 压缩进程堆，验证内存回落
        drop(loaded);
        #[cfg(windows)]
        {
            crate::platform::compact_process_heap();
            crate::platform::trim_process_working_set();
            std::thread::sleep(Duration::from_millis(50));
            let mem_after = crate::platform::process_memory_mb();
            println!(
                "[memory] after drop:  private={:.1} MB (delta vs before: {:+.1} MB), working_set={:.1} MB",
                mem_after.0,
                mem_after.0 - mem_before.0,
                mem_after.1
            );
        }
    }

    /// 阶段 0 WASAPI 硬件与进程回环真机烟雾测试（手动触发）：
    /// `cargo test --release asr::tests::phase0_wasapi_probe -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn phase0_wasapi_probe() {
        use crate::platform::audio::{
            AudioCaptureStream, AudioEndpointKind, AudioRole, CaptureSource,
            detect_meeting_processes, enumerate_audio_devices, supports_process_loopback,
        };

        println!(
            "[wasapi] supports_process_loopback={} | recommended_threads={} | low_cpu={}",
            supports_process_loopback(),
            super::engine::recommended_threads(),
            super::engine::should_use_low_cpu()
        );

        let mics = enumerate_audio_devices(AudioEndpointKind::Capture).unwrap_or_default();
        println!("[wasapi] capture devices ({}):", mics.len());
        for d in &mics {
            println!("  - {} [default={}] ({})", d.name, d.is_default, d.id);
        }

        let spks = enumerate_audio_devices(AudioEndpointKind::Render).unwrap_or_default();
        println!("[wasapi] render devices ({}):", spks.len());
        for d in &spks {
            println!("  - {} [default={}] ({})", d.name, d.is_default, d.id);
        }

        let procs = detect_meeting_processes();
        println!("[wasapi] detected meeting/browser processes ({}):", procs.len());
        for p in procs.iter().take(12) {
            println!("  - pid={} {} ({})", p.pid, p.display_name, p.exe_name);
        }

        // 1. 测试系统级 Device Loopback（eConsole）采集 600ms
        match AudioCaptureStream::start(CaptureSource::SystemLoopback {
            device_id: None,
            role: AudioRole::Console,
        }) {
            Ok((stream, rx)) => {
                let mut chunks = 0usize;
                let mut samples = 0usize;
                let deadline = Instant::now() + Duration::from_millis(600);
                while Instant::now() < deadline {
                    if let Ok(c) = rx.recv_timeout(Duration::from_millis(50)) {
                        chunks += 1;
                        samples += c.samples_16k.len();
                    }
                }
                let info = stream.format_summary().to_string();
                stream.stop();
                println!("[wasapi] Device Loopback OK: {info} | chunks={chunks}, samples_16k={samples}");
            }
            Err(e) => println!("[wasapi] Device Loopback failed: {e:#}"),
        }

        // 2. 若系统支持（Build >= 20348），测试 Process Loopback 激活与启动（目标：当前进程或检测到的会议进程）
        if supports_process_loopback() {
            let target_pid = procs.first().map_or(std::process::id(), |p| p.pid);
            match AudioCaptureStream::start(CaptureSource::ProcessLoopback {
                pid: target_pid,
                include_tree: true,
            }) {
                Ok((stream, rx)) => {
                    let mut chunks = 0usize;
                    let mut samples = 0usize;
                    let deadline = Instant::now() + Duration::from_millis(600);
                    while Instant::now() < deadline {
                        if let Ok(c) = rx.recv_timeout(Duration::from_millis(50)) {
                            chunks += 1;
                            samples += c.samples_16k.len();
                        }
                    }
                    let info = stream.format_summary().to_string();
                    stream.stop();
                    println!(
                        "[wasapi] Process Loopback (pid={target_pid}) OK: {info} | chunks={chunks}, samples_16k={samples}"
                    );
                }
                Err(e) => println!("[wasapi] Process Loopback (pid={target_pid}) failed: {e:#}"),
            }
        }
    }
}
