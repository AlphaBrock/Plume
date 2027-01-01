//! 识别准确率评测（手动运行）：读一个目录里的录音和人工校对的原话，用四种识别参数各跑一遍，统计错字、漏字和多字。
//!
//! 目录里放：
//! - `名字.wav` 等音视频文件；
//! - `名字.txt`：校对过的原话（没有就只输出识别结果）。以 `#` 开头的行忽略，行首的 `[mm:ss]` 忽略；
//! - `名字.context.txt`：热词来源（可选）。第一行当文档标题，其余当小标题。有它就开、关热词各跑一遍。
//!
//! 识别结果写在 `名字.<参数>.out.txt`。已经有的不重跑，只重新比较；要重跑就先删掉。

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use tinyasr::{DEFAULT_BEAM, Event, Word};

use super::decode::AudioFile;
use super::engine::{DocContext, DualTrackMeeting, LoadedAsrModels, join_words, should_use_low_cpu};
use super::gain::AutoGain;
use super::models::{self, AsrLanguage};

/// 一次喂 40 ms，和实时收音相近
const CHUNK: usize = 640;

#[derive(Clone, Copy)]
enum Mode {
    /// 音视频卡片转文字
    Offline,
    Dictation,
    /// 会议的「参会者」一路
    Meeting,
    /// 现场会议：麦克风一路，先自动调节音量
    Room,
}

impl Mode {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Offline, "offline"),
        (Self::Dictation, "dictation"),
        (Self::Meeting, "meeting"),
        (Self::Room, "room"),
    ];

    /// 返回一段段定稿的文字，和每段定稿时已经听到第几秒。
    fn run(self, loaded: &LoadedAsrModels, pcm: &[f32], ctx: Option<&DocContext>) -> Vec<(f64, Vec<Word>)> {
        let lang = AsrLanguage::ZhHans.tinyasr_code();
        let mut out = Vec::new();
        let mut heard = 0.0;
        let mut keep = |heard: f64, event: Event| {
            if let Event::Commit(words) = event {
                out.push((heard, words));
            }
        };
        match self {
            Self::Offline => {
                let mut job = loaded.start_transcription(lang, DEFAULT_BEAM, None).unwrap();
                if let Some(ctx) = ctx {
                    ctx.apply_to_transcription(&mut job);
                }
                job.push(pcm);
                job.finish();
                return job.map(|words| (0.0, words)).collect();
            }
            Self::Dictation => {
                let mut session = loaded.start_session(lang, DEFAULT_BEAM, should_use_low_cpu()).unwrap();
                if let Some(ctx) = ctx {
                    ctx.apply_to_session(&mut session);
                }
                for chunk in pcm.chunks(CHUNK) {
                    heard += chunk.len() as f64 / 16_000.0;
                    session.push(chunk).into_iter().for_each(|event| keep(heard, event));
                }
                session.finish().into_iter().for_each(|event| keep(heard, event));
            }
            Self::Meeting => {
                let mut session = DualTrackMeeting::new(loaded, lang, ctx).unwrap();
                for chunk in pcm.chunks(CHUNK) {
                    heard += chunk.len() as f64 / 16_000.0;
                    session.push_remote(chunk).into_iter().for_each(|e| keep(heard, e.event));
                }
                session.finish().into_iter().for_each(|e| keep(heard, e.event));
            }
            Self::Room => {
                let mut session = DualTrackMeeting::new(loaded, lang, ctx).unwrap();
                let mut gain = AutoGain::new();
                for chunk in pcm.chunks(CHUNK) {
                    heard += chunk.len() as f64 / 16_000.0;
                    let mut chunk = chunk.to_vec();
                    gain.process(&mut chunk);
                    session.push_local(chunk, 0.0).into_iter().for_each(|e| keep(heard, e.event));
                }
                session.finish().into_iter().for_each(|e| keep(heard, e.event));
            }
        }
        out
    }
}

/// 比较用的单位：一个汉字，或者一个英文单词。去掉标点，数字统一写成汉字。
fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let (mut word, mut digits) = (String::new(), String::new());
    let chars: Vec<char> = text.chars().collect();
    for (ix, &c) in chars.iter().chain([&' ']).enumerate() {
        if c.is_ascii_digit() {
            out.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            out.extend(spoken_number(&std::mem::take(&mut digits)).chars().map(String::from));
            if c == '.' && chars.get(ix + 1).is_some_and(char::is_ascii_digit) {
                out.push("点".into());
            }
        }
        if c.is_ascii_alphabetic() {
            word.push(c.to_ascii_lowercase());
            continue;
        }
        out.extend((!word.is_empty()).then(|| std::mem::take(&mut word)));
        if c == '%' {
            // 「35%」读作「百分之三十五」，次序不同，只能算个大概
            out.extend("百分之".chars().map(String::from));
        } else if c.is_alphanumeric() {
            out.push(if c == '〇' { '零' } else { c }.to_string());
        }
    }
    out
}

/// 一串数字念出来：年份、编号和很长的数逐位念，其余按数值念。
fn spoken_number(digits: &str) -> String {
    const NAMES: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    let values: Vec<usize> = digits.bytes().map(|b| usize::from(b - b'0')).collect();
    let year = values.len() == 4 && (digits.starts_with("19") || digits.starts_with("20"));
    if values.len() > 4 || year || (values.len() > 1 && values[0] == 0) {
        return values.iter().map(|&v| NAMES[v]).collect();
    }
    let mut out = String::new();
    let mut zero = false;
    for (ix, &v) in values.iter().enumerate() {
        if v == 0 {
            zero = true;
            continue;
        }
        if zero && !out.is_empty() {
            out.push('零');
        }
        zero = false;
        let unit = ["", "十", "百", "千"][values.len() - 1 - ix];
        // 「十五」不念「一十五」
        if !(v == 1 && unit == "十" && out.is_empty()) {
            out.push(NAMES[v]);
        }
        out.push_str(unit);
    }
    if out.is_empty() { "零".into() } else { out }
}

#[derive(Default, Clone, Debug, PartialEq)]
struct Score {
    total: usize,
    wrong: usize,
    missing: usize,
    extra: usize,
    /// 哪些字认成了哪些字
    swaps: HashMap<(String, String), usize>,
}

impl Score {
    fn new(reference: &[String], heard: &[String]) -> Self {
        let (n, m) = (reference.len(), heard.len());
        let mut cost = vec![vec![0usize; m + 1]; n + 1];
        for (i, row) in cost.iter_mut().enumerate() {
            row[0] = i;
        }
        cost[0] = (0..=m).collect();
        for i in 1..=n {
            for j in 1..=m {
                let same = usize::from(reference[i - 1] != heard[j - 1]);
                cost[i][j] = (cost[i - 1][j - 1] + same).min(cost[i - 1][j] + 1).min(cost[i][j - 1] + 1);
            }
        }
        let mut score = Self { total: n, ..Self::default() };
        let (mut i, mut j) = (n, m);
        while i > 0 || j > 0 {
            let differs = i > 0 && j > 0 && reference[i - 1] != heard[j - 1];
            if i > 0 && j > 0 && cost[i][j] == cost[i - 1][j - 1] + usize::from(differs) {
                if differs {
                    score.wrong += 1;
                    *score.swaps.entry((reference[i - 1].clone(), heard[j - 1].clone())).or_default() += 1;
                }
                (i, j) = (i - 1, j - 1);
            } else if i > 0 && cost[i][j] == cost[i - 1][j] + 1 {
                score.missing += 1;
                i -= 1;
            } else {
                score.extra += 1;
                j -= 1;
            }
        }
        score
    }

    fn add(&mut self, other: &Self) {
        self.total += other.total;
        self.wrong += other.wrong;
        self.missing += other.missing;
        self.extra += other.extra;
        for (swap, count) in &other.swaps {
            *self.swaps.entry(swap.clone()).or_default() += count;
        }
    }

    fn line(&self) -> String {
        let pct = |n: usize| n as f64 * 100.0 / self.total.max(1) as f64;
        format!(
            "字错率 {:.1}%（共 {} 字：错 {:.1}%，漏 {:.1}%，多 {:.1}%）",
            pct(self.wrong + self.missing + self.extra),
            self.total,
            pct(self.wrong),
            pct(self.missing),
            pct(self.extra)
        )
    }
}

/// 校对稿里要比较的部分
fn reference_text(file: &str) -> String {
    file.lines()
        .map(|line| line.trim_start_matches('\u{feff}').trim())
        .filter(|line| !line.starts_with('#'))
        .map(|line| match line.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            Some((time, rest)) if time.chars().all(|c| c.is_ascii_digit() || c == ':') => rest,
            _ => line,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_audio(path: &Path) -> Vec<f32> {
    let mut file = AudioFile::open(path).unwrap();
    let mut pcm = Vec::new();
    while file.read(&mut pcm).unwrap() {}
    pcm
}

/// `PLUME_ASR_EVAL_DIR=<目录> cargo test --release asr_accuracy -- --ignored --nocapture`
#[test]
#[ignore]
fn asr_accuracy() {
    let dir = std::env::var("PLUME_ASR_EVAL_DIR").expect("set PLUME_ASR_EVAL_DIR");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|entry| entry.path()).collect();
    files.retain(|path| path.is_file() && path.extension().is_some_and(|ext| ext != "txt"));
    files.sort();
    let (asr, vad) = models::resolved_paths_for(AsrLanguage::ZhHans).expect("先在设置里下载中文模型");
    let loaded = LoadedAsrModels::load_from_files(&asr, &vad, None, None).unwrap();
    let mut totals: Vec<(String, Score)> = Vec::new();
    for path in files {
        let pcm = read_audio(&path);
        let secs = pcm.len() as f64 / 16_000.0;
        println!("== {} | {secs:.1} 秒", path.file_name().unwrap().to_string_lossy());
        let reference = std::fs::read_to_string(path.with_extension("txt")).ok().map(|text| tokens(&reference_text(&text)));
        let context = std::fs::read_to_string(path.with_extension("context.txt")).ok().map(|text| {
            let (title, terms) = text.split_once('\n').unwrap_or((&text, ""));
            DocContext { title: title.trim().into(), headings_and_terms: terms.trim().into(), ..DocContext::default() }
        });
        let runs = [None, context.as_ref()];
        for (mode, name) in Mode::ALL {
            for ctx in runs.iter().take(1 + usize::from(context.is_some())) {
                let name = format!("{name}{}", if ctx.is_some() { "-context" } else { "" });
                let out_path = path.with_extension(format!("{name}.out.txt"));
                let done = std::fs::read_to_string(&out_path).ok();
                let (text, cost) = done.map(|text| (text, "（用已有的结果）".into())).unwrap_or_else(|| {
                    let started = Instant::now();
                    let parts = mode.run(&loaded, &pcm, *ctx);
                    let speed = secs / started.elapsed().as_secs_f64();
                    // 一句话的最后一个字说完，到它定稿，隔了多久
                    let mut waits: Vec<f64> =
                        parts.iter().filter_map(|(heard, words)| Some(heard - f64::from(words.last()?.end))).collect();
                    waits.sort_by(f64::total_cmp);
                    let wait = match mode {
                        Mode::Offline => String::new(),
                        _ => format!("，定稿延迟中位数 {:.1} 秒", waits.get(waits.len() / 2).copied().unwrap_or(0.0)),
                    };
                    let lines: Vec<String> = parts
                        .iter()
                        .filter_map(|(_, words)| {
                            let at = words.first()?.start as u64;
                            Some(format!("[{:02}:{:02}] {}", at / 60, at % 60, join_words(words)))
                        })
                        .collect();
                    let text = lines.join("\n");
                    std::fs::write(&out_path, &text).unwrap();
                    (text, format!("，{speed:.1} 倍速{wait}"))
                });
                let score = reference.as_ref().map(|reference| Score::new(reference, &tokens(&reference_text(&text))));
                let line = score.as_ref().map_or("没有校对稿".into(), Score::line);
                println!("   {name:<18} {line}{cost}");
                if let Some(score) = score {
                    match totals.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, total)) => total.add(&score),
                        None => totals.push((name, score)),
                    }
                }
            }
        }
    }
    if !totals.is_empty() {
        println!("== 合计");
    }
    for (name, score) in totals {
        println!("   {name:<18} {}", score.line());
        let mut swaps: Vec<_> = score.swaps.into_iter().collect();
        swaps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let top: Vec<_> = swaps.iter().take(12).map(|((from, to), n)| format!("{from}→{to}×{n}")).collect();
        println!("      {}", top.join("  "));
    }
}

#[test]
fn scoring_ignores_punctuation_case_and_number_style() {
    let score = |reference: &str, heard: &str| {
        let score = Score::new(&tokens(reference), &tokens(heard));
        (score.total, score.wrong, score.missing, score.extra)
    };
    assert_eq!(score("今天下午三点，开会。", "今天下午3点开会"), (8, 0, 0, 0));
    assert_eq!(score("License 容量", "license容量！"), (3, 0, 0, 0));
    assert_eq!(score("二零二六年十五个", "2026年15个"), (8, 0, 0, 0));
    assert_eq!(score("一百零五", "105"), (4, 0, 0, 0));
    assert_eq!(score("版本五点六", "版本5.6"), (5, 0, 0, 0));
    assert_eq!(score("今天开会", "今年开个会"), (4, 1, 0, 1));
    assert_eq!(score("今天开会", "今天会"), (4, 0, 1, 0));
    assert_eq!(reference_text("# 说明\n[00:12] 第一句\n第二句").trim(), "第一句 第二句");
}
