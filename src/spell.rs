//! 拼写检查：从正文里挑出要查的词，交给后台线程上的系统检查器。
//!
//! 以词为单位查，结果由界面按词记住，编辑时只有没见过的词才需要再查。
//! 系统检查器是 COM 对象，固定在一个线程上用；第一次要查时才创建，一分钟没有新任务就连线程一起放掉。

use std::ops::Range;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use futures::channel::oneshot;

use crate::markdown::richtext::RichText;
use crate::platform::spell::SystemSpeller;

/// 多久没有任务就结束线程、放掉词典
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// 同时用的语言最多几种
const MAX_LANGUAGES: usize = 3;
/// 更长的段落（多半是贴进来的数据）不查
const MAX_TEXT_BYTES: usize = 100_000;
const MAX_WORD_CHARS: usize = 40;

/// 会查的文字；中日韩和其他文字不查
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Latin,
    Cyrillic,
    Greek,
}

pub fn script_of(c: char) -> Option<Script> {
    match c {
        'a'..='z' | 'A'..='Z' | '\u{C0}'..='\u{24F}' | '\u{1E00}'..='\u{1EFF}' if c.is_alphabetic() => Some(Script::Latin),
        '\u{370}'..='\u{3FF}' | '\u{1F00}'..='\u{1FFF}' if c.is_alphabetic() => Some(Script::Greek),
        '\u{400}'..='\u{52F}' if c.is_alphabetic() => Some(Script::Cyrillic),
        _ => None,
    }
}

/// 语言标签用哪种文字；不查的语言返回 `None`
pub fn script_of_language(tag: &str) -> Option<Script> {
    match primary(tag).as_str() {
        "zh" | "ja" | "ko" | "ar" | "fa" | "he" | "ur" | "hi" | "bn" | "ta" | "te" | "ml" | "kn" | "gu" | "pa" | "mr" | "th"
        | "ka" | "hy" => None,
        "ru" | "uk" | "bg" | "be" | "mk" | "kk" => Some(Script::Cyrillic),
        "el" => Some(Script::Greek),
        _ => Some(Script::Latin),
    }
}

fn primary(tag: &str) -> String {
    tag.split('-').next().unwrap_or(tag).to_ascii_lowercase()
}

/// 从系统装了词典的语言里挑：先是用户的显示语言，再是英语，最后是其余的，每种语言只取一个地区
pub fn pick_languages(preferred: &[String], supported: &[String]) -> Vec<String> {
    let find = |tag: &str| supported.iter().find(|s| s.eq_ignore_ascii_case(tag));
    let mut out: Vec<String> = Vec::new();
    let candidates = preferred.iter().filter_map(|p| find(p)).chain(find("en-US")).chain(supported);
    for tag in candidates {
        if out.len() == MAX_LANGUAGES {
            break;
        }
        if script_of_language(tag).is_some() && !out.iter().any(|t| primary(t) == primary(tag)) {
            out.push(tag.clone());
        }
    }
    out
}

/// 标识符、网址、路径、邮箱、算式之类，整串不查
fn code_like(chunk: &str) -> bool {
    let bytes = chunk.as_bytes();
    chunk.contains(|c: char| c.is_ascii_digit() || matches!(c, '/' | '\\' | '@' | '_' | '=' | '<' | '>' | '{' | '}' | '#' | '$' | '~' | '|' | '^' | '+' | '`'))
        || chunk.contains("::")
        || chunk.contains("()")
        || bytes.windows(3).any(|w| w[1] == b'.' && w[0].is_ascii_alphanumeric() && w[2].is_ascii_alphanumeric())
}

/// 缩写（NASA）和驼峰写法（GitHub）不查
fn checkable(word: &str) -> bool {
    let count = word.chars().count();
    (2..=MAX_WORD_CHARS).contains(&count) && !word.chars().skip(1).any(char::is_uppercase)
}

/// `text` 里要查的词。弯引号写的撇号换成直的，和词典一致
fn words(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    // 空白和不查的文字（中日韩、全角标点、占位符）把文本切成一串一串
    for chunk in text.split_inclusive(|c: char| c.is_whitespace() || (!c.is_ascii() && script_of(c).is_none() && c != '’')) {
        let start = at;
        at += chunk.len();
        if code_like(chunk) {
            continue;
        }
        let mut word: Option<Range<usize>> = None;
        let mut push = |r: Range<usize>| {
            let w = text[r.clone()].trim_end_matches(['\'', '’']);
            if checkable(w) {
                out.push((r.start..r.start + w.len(), w.replace('’', "'")));
            }
        };
        for (i, c) in chunk.char_indices() {
            let here = start + i..start + i + c.len_utf8();
            match &mut word {
                Some(w) if script_of(c).is_some() || matches!(c, '\'' | '’') => w.end = here.end,
                None if script_of(c).is_some() => word = Some(here),
                _ => {
                    if let Some(w) = word.take() {
                        push(w);
                    }
                }
            }
        }
        if let Some(w) = word {
            push(w);
        }
    }
    out
}

/// 一段正文里要查的词和它们的显示范围：代码、公式、网址、语法符号里的不算
pub fn prose_words(text: &RichText) -> Vec<(Range<usize>, String)> {
    let shown = text.rendered_text();
    if shown.len() > MAX_TEXT_BYTES || !shown.contains(|c| script_of(c).is_some()) {
        return Vec::new();
    }
    let mut found = words(&shown);
    if !found.is_empty() {
        let skip = text.non_prose_ranges();
        found.retain(|(r, _)| !skip.iter().any(|s| s.start < r.end && r.start < s.end));
    }
    found
}

type Job = Box<dyn FnOnce(Option<&SystemSpeller>) + Send>;

static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

/// 在后台线程上用系统检查器做一件事；系统里没有可用的词典时得到 `None`
pub fn run<T: Send + 'static>(job: impl FnOnce(&SystemSpeller) -> T + Send + 'static) -> oneshot::Receiver<Option<T>> {
    let (tx, rx) = oneshot::channel();
    let job: Job = Box::new(move |speller| {
        let _ = tx.send(speller.map(job));
    });
    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let job = match worker.as_ref() {
        Some(jobs) => match jobs.send(job) {
            Ok(()) => return rx,
            Err(err) => err.0,
        },
        None => job,
    };
    let (jobs, queue) = channel::<Job>();
    let _ = jobs.send(job);
    if std::thread::Builder::new().name("spell".into()).spawn(move || work(&queue)).is_ok() {
        *worker = Some(jobs);
    }
    rx
}

fn work(queue: &Receiver<Job>) {
    SystemSpeller::with(|speller| {
        // 没有词典就不留着：用户装好语言再打开开关时，要重新去系统里找
        let idle = if speller.is_some() { IDLE_EXIT } else { Duration::ZERO };
        loop {
            match queue.recv_timeout(idle) {
                Ok(job) => job(speller),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    // 任务都是拿着锁放进来的：拿到锁还是空的，才能放心结束
                    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
                    match queue.try_recv() {
                        Ok(job) => {
                            drop(worker);
                            job(speller);
                        }
                        Err(_) => {
                            *worker = None;
                            return;
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(md: &str) -> Vec<String> {
        prose_words(&RichText::from_markdown(md)).into_iter().map(|(_, w)| w).collect()
    }

    #[test]
    fn only_prose_words_are_checked() {
        assert_eq!(checked("Hello **bold** wrold, don’t stop"), ["Hello", "bold", "wrold", "don't", "stop"]);
        assert_eq!(checked("run `cargo buidl` then $\\alpha + betta$ now"), ["run", "then", "now"]);
        assert_eq!(checked("see [the guide](notes/guidde.md) and https://exampel.com/abc"), ["see", "the", "guide", "and"]);
        assert_eq!(checked("[[Raod Map]] or [[Plan|the pln]]"), ["or", "the", "pln"]);
        assert_eq!(checked("a <kbd>Ctrll</kbd> key <!-- hiden -->"), ["key"]);
        assert_eq!(checked("![alt txet](a.png) pic"), ["pic"]);
    }

    #[test]
    fn identifiers_and_cjk_are_skipped() {
        assert_eq!(checked("GitHub NASA foo_bar main.rs src/lib v2 std::mem call() me@x.org x"), Vec::<String>::new());
        assert_eq!(checked("中文里的word和，another。日本語 한국어"), ["word", "another"]);
        assert_eq!(checked("well-known (really) 'quoted' naïve Привет"), ["well", "known", "really", "quoted", "naïve", "Привет"]);
    }

    #[test]
    fn ranges_point_at_the_shown_text() {
        let rt = RichText::from_markdown("中文 **teh** `x` cat");
        let shown = rt.rendered_text();
        let found: Vec<&str> = prose_words(&rt).iter().map(|(r, _)| &shown[r.clone()]).collect();
        assert_eq!(found, ["teh", "cat"]);
    }

    #[test]
    fn languages_follow_the_user_and_always_include_english() {
        let s = |tags: &[&str]| tags.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        let supported = s(&["de-DE", "en-AU", "en-GB", "en-US", "fr-FR", "ru-RU", "zh-Latn-CN-x-ext"]);
        assert_eq!(pick_languages(&s(&["zh-CN", "en-GB"]), &supported), ["en-GB", "de-DE", "fr-FR"]);
        assert_eq!(pick_languages(&s(&["zh-CN"]), &supported), ["en-US", "de-DE", "fr-FR"]);
        assert!(pick_languages(&s(&["zh-CN"]), &s(&["zh-Latn-CN-x-ext"])).is_empty());
    }

    /// 本机没装词典时只确认得到 `None`、不出错
    #[test]
    fn the_system_checker_answers_from_its_own_thread() {
        let rx = run(|s| (s.is_correct("hello"), s.is_correct("wrold"), s.suggest("wrold")));
        if let Some((good, bad, suggestions)) = futures::executor::block_on(rx).unwrap() {
            assert!(good && !bad, "{suggestions:?}");
            assert!(suggestions.iter().any(|w| w == "world"), "{suggestions:?}");
        }
    }
}
