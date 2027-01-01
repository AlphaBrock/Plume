//! 音视频转文字的后台任务：
//! - 每个任务一个低优先级线程，做完即退出并释放模型，不留热缓存；
//! - 解一小块、喂一小块、取一次结果，内存里只留还没转完的那一小段声音；
//! - 听写、字幕或会议开始时（`hold`）在当前一小段转完后让出模型，结束后从同一位置接着转。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::channel::mpsc as async_mpsc;
use tinyasr::{DEFAULT_BEAM, Word};

use crate::asr::decode::{AudioFile, DecodeError};
use crate::asr::engine::{DocContext, LoadedAsrModels, join_words};
use crate::asr::models::{AsrLanguage, resolved_paths_for};

const RATE: usize = 16_000;
/// 每次至少凑够这么多声音再识别
const FEED: usize = RATE;
/// 停顿这么久就另起一段
const PARA_GAP_SECS: f64 = 2.0;
/// 一段超过这么多字，到句末就另起一段
const PARA_CHARS: usize = 150;
const HOLD_POLL: Duration = Duration::from_millis(200);

/// 转写结果里的一段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptPara {
    pub start_secs: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscribeError {
    Decode(DecodeError),
    ModelMissing(AsrLanguage),
    Other(String),
}

#[derive(Clone, Debug)]
pub enum TranscribeEvent {
    /// 已经转到第几秒；文件没写总长时 `total_secs` 为 `None`
    Progress { done_secs: f64, total_secs: Option<f64> },
    /// 暂停让出模型，或者恢复
    Held(bool),
    Done(Vec<TranscriptPara>),
    Failed(TranscribeError),
}

/// 进行中的任务；丢弃它就取消任务。
pub struct TranscribeJob {
    cancel: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
}

impl TranscribeJob {
    pub fn start(
        path: PathBuf,
        lang: AsrLanguage,
        context: Option<DocContext>,
        held: bool,
    ) -> std::io::Result<(Self, async_mpsc::UnboundedReceiver<TranscribeEvent>)> {
        let (tx, rx) = async_mpsc::unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let hold = Arc::new(AtomicBool::new(held));
        let job = Self { cancel: cancel.clone(), hold: hold.clone() };
        std::thread::Builder::new().name("plume-transcribe".into()).spawn(move || {
            #[cfg(windows)]
            crate::platform::audio::set_current_thread_below_normal();
            let worker = Worker { cancel, hold, tx };
            let last = match worker.run(&path, lang, context.as_ref()) {
                Ok(Some(paras)) => TranscribeEvent::Done(paras),
                Ok(None) => return,
                Err(err) => TranscribeEvent::Failed(err),
            };
            let _ = worker.tx.unbounded_send(last);
        })?;
        Ok((job, rx))
    }

    /// 听写、字幕或会议正在用模型时传 `true`。
    pub fn set_hold(&self, hold: bool) {
        self.hold.store(hold, Ordering::Relaxed);
    }
}

impl Drop for TranscribeJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 读进来还没转完的声音，`start` 是它在文件里的起点（采样数）。
#[derive(Default)]
struct Tail {
    audio: Vec<f32>,
    start: usize,
}

impl Tail {
    /// 丢掉 `at`（文件里的采样位置）之前的声音。
    fn drop_before(&mut self, at: usize) {
        let n = at.saturating_sub(self.start).min(self.audio.len());
        self.audio.drain(..n);
        self.start += n;
    }
}

struct Worker {
    cancel: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    tx: async_mpsc::UnboundedSender<TranscribeEvent>,
}

impl Worker {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || self.tx.is_closed()
    }

    fn held(&self) -> bool {
        self.hold.load(Ordering::Relaxed)
    }

    fn send(&self, ev: TranscribeEvent) {
        let _ = self.tx.unbounded_send(ev);
    }

    /// 返回 `None` 表示被取消。
    fn run(
        &self,
        path: &Path,
        lang: AsrLanguage,
        context: Option<&DocContext>,
    ) -> Result<Option<Vec<TranscriptPara>>, TranscribeError> {
        let mut file = AudioFile::open(path).map_err(TranscribeError::Decode)?;
        let total_secs = file.duration_secs();
        let mut paras = ParaBuilder::default();
        let mut tail = Tail::default();
        let mut stands_at = None;
        let mut eof = false;
        // 每次让出模型后重新开始一轮，从 `stands_at` 接着转
        loop {
            if self.held() {
                self.send(TranscribeEvent::Held(true));
                while self.held() && !self.cancelled() {
                    std::thread::sleep(HOLD_POLL);
                }
                self.send(TranscribeEvent::Held(false));
            }
            if self.cancelled() {
                return Ok(None);
            }
            let finished = {
                let (asr, vad) = resolved_paths_for(lang).ok_or(TranscribeError::ModelMissing(lang))?;
                let other = |e: anyhow::Error| TranscribeError::Other(e.to_string());
                let models = LoadedAsrModels::load_from_files(&asr, &vad, None, None).map_err(other)?;
                let mut session = models
                    .start_transcription(lang.tinyasr_code(), DEFAULT_BEAM, stands_at.as_ref())
                    .map_err(other)?;
                if let Some(context) = context {
                    context.apply_to_transcription(&mut session);
                }
                session.push(&tail.audio);
                if eof {
                    session.finish();
                }
                loop {
                    if self.cancelled() || self.held() {
                        break false;
                    }
                    let words = session.next();
                    if let Some(words) = words {
                        paras.push(words);
                    } else if eof {
                        break true;
                    } else {
                        let from = tail.audio.len();
                        while !eof && tail.audio.len() - from < FEED {
                            eof = !file.read(&mut tail.audio).map_err(TranscribeError::Decode)?;
                        }
                        session.push(&tail.audio[from..]);
                        if eof {
                            session.finish();
                        }
                    }
                    let at = session.checkpoint();
                    tail.drop_before(at.first_sample());
                    stands_at = Some(at);
                    self.send(TranscribeEvent::Progress { done_secs: f64::from(session.position()), total_secs });
                }
            };
            // 走到这里模型已经释放，把内存还给系统
            #[cfg(windows)]
            {
                crate::platform::compact_process_heap();
                crate::platform::trim_process_working_set();
            }
            if finished {
                return Ok(Some(paras.finish()));
            }
        }
    }
}

/// 按停顿和字数把识别出的字词分段。
#[derive(Default)]
struct ParaBuilder {
    done: Vec<TranscriptPara>,
    words: Vec<Word>,
    chars: usize,
    start_secs: f64,
    end_secs: f64,
}

impl ParaBuilder {
    fn push(&mut self, words: Vec<Word>) {
        for word in words {
            let start = f64::from(word.start);
            let long = self.chars >= PARA_CHARS && self.words.last().is_some_and(|w| ends_sentence(&w.text));
            if !self.words.is_empty() && (long || start - self.end_secs >= PARA_GAP_SECS) {
                self.close();
            }
            if self.words.is_empty() {
                self.start_secs = start;
            }
            self.end_secs = f64::from(word.end);
            self.chars += word.text.chars().count();
            self.words.push(word);
        }
    }

    fn close(&mut self) {
        let text = join_words(&std::mem::take(&mut self.words)).trim().replace('\n', " ");
        self.chars = 0;
        if !text.is_empty() {
            self.done.push(TranscriptPara { start_secs: self.start_secs.max(0.0) as u64, text });
        }
    }

    fn finish(mut self) -> Vec<TranscriptPara> {
        self.close();
        self.done
    }
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(['"', '\'', '”', '’', '」', '）', ')'])
        .ends_with(['。', '！', '？', '.', '!', '?', '…'])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start: f32, end: f32) -> Word {
        Word { text: text.into(), start, end, join: true }
    }

    #[test]
    fn paragraphs_break_on_pauses_and_length() {
        let mut b = ParaBuilder::default();
        b.push(vec![word("你", 0.5, 0.7), word("好。", 0.7, 1.0)]);
        b.push(vec![word("再", 2.0, 2.2), word("见。", 2.2, 2.4)]);
        // 停顿 2 秒以上另起一段
        b.push(vec![word("新", 61.0, 61.2), word("段。", 61.2, 61.4)]);
        let paras = b.finish();
        assert_eq!(
            paras,
            vec![
                TranscriptPara { start_secs: 0, text: "你好。再见。".into() },
                TranscriptPara { start_secs: 61, text: "新段。".into() },
            ]
        );

        // 没有停顿时，满 150 字后到句末才断
        let mut b = ParaBuilder::default();
        let mut words: Vec<Word> = (0..160).map(|i| word("字", i as f32 * 0.1, i as f32 * 0.1 + 0.1)).collect();
        words.push(word("完。", 16.0, 16.2));
        words.push(word("后", 16.2, 16.4));
        b.push(words);
        let paras = b.finish();
        assert_eq!(paras.len(), 2);
        assert!(paras[0].text.ends_with("完。"));
        assert_eq!(paras[1], TranscriptPara { start_secs: 16, text: "后".into() });
    }

    #[test]
    fn tail_keeps_only_unfinished_audio() {
        let mut tail = Tail { audio: vec![0.0; 1000], start: 5000 };
        tail.drop_before(4000);
        assert_eq!((tail.start, tail.audio.len()), (5000, 1000));
        tail.drop_before(5600);
        assert_eq!((tail.start, tail.audio.len()), (5600, 400));
        tail.drop_before(99_999);
        assert_eq!((tail.start, tail.audio.len()), (6000, 0));
    }

    /// 真机测试（手动触发）：把 `PLUME_TRANSCRIBE_DIR` 里每个文件转一遍，途中让出一次模型。
    /// `cargo test transcribe_folder -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn transcribe_folder() {
        use futures::StreamExt as _;
        use std::time::Instant;
        let dir = std::env::var("PLUME_TRANSCRIBE_DIR").expect("set PLUME_TRANSCRIBE_DIR");
        let hold_at = std::env::var("PLUME_TRANSCRIBE_HOLD").ok().and_then(|v| v.parse::<f64>().ok());
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        for path in files {
            let t0 = Instant::now();
            let decoded = AudioFile::open(&path).and_then(|mut f| {
                let mut n = 0;
                let mut out = Vec::new();
                while f.read(&mut out)? {
                    n += out.len();
                    out.clear();
                }
                Ok((n as f64 / RATE as f64, f.duration_secs()))
            });
            println!("== {} | decode {:?} in {:.2}s", path.file_name().unwrap().to_string_lossy(), decoded, t0.elapsed().as_secs_f64());
            let t0 = Instant::now();
            let (job, mut rx) = TranscribeJob::start(path, AsrLanguage::ZhHans, None, false).unwrap();
            let (mut held, mut peak) = (false, 0.0f64);
            futures::executor::block_on(async {
                while let Some(ev) = rx.next().await {
                    #[cfg(windows)]
                    {
                        peak = peak.max(crate::platform::process_memory_mb().0);
                    }
                    match ev {
                        TranscribeEvent::Progress { done_secs, .. } => {
                            if !held && hold_at.is_some_and(|at| done_secs >= at) {
                                held = true;
                                job.set_hold(true);
                            }
                        }
                        TranscribeEvent::Held(on) => {
                            println!("   held={on}");
                            job.set_hold(false);
                        }
                        TranscribeEvent::Done(paras) => {
                            for p in paras {
                                println!("   [{}] {}", p.start_secs, p.text);
                            }
                        }
                        TranscribeEvent::Failed(e) => println!("   failed: {e:?}"),
                    }
                }
            });
            println!("   {:.1}s, peak private {:.0} MB", t0.elapsed().as_secs_f64(), peak);
        }
    }
}
