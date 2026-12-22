//! 系统自带的拼写检查器（Windows 8 起的 `ISpellChecker`），词典由系统提供。

use windows::Win32::Globalization::{
    GetUserPreferredUILanguages, ISpellChecker, ISpellCheckerFactory, MUI_LANGUAGE_NAME, SpellCheckerFactory,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IEnumString,
};
use windows::core::{HSTRING, PWSTR};

use crate::spell::{Script, pick_languages, script_of, script_of_language};

const MAX_SUGGESTIONS: usize = 5;

pub struct SystemSpeller {
    /// 每种语言一个；词只要有一种语言认得就算对
    checkers: Vec<(Script, ISpellChecker)>,
}

impl SystemSpeller {
    /// 在当前线程上打开检查器，交给 `f` 用完就放掉。没有可用的词典时给 `None`
    pub fn with(f: impl FnOnce(Option<&Self>)) {
        // SAFETY: 初始化和收尾在同一线程成对调用，检查器在收尾之前已经释放
        let ready = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let speller = if ready { Self::open() } else { None };
        f(speller.as_ref());
        drop(speller);
        if ready {
            unsafe { CoUninitialize() };
        }
    }

    fn open() -> Option<Self> {
        // SAFETY: COM 已初始化；传入的字符串在调用期间有效
        unsafe {
            let factory: ISpellCheckerFactory = CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let supported = strings(&factory.SupportedLanguages().ok()?, usize::MAX);
            let checkers: Vec<_> = pick_languages(&ui_languages(), &supported)
                .iter()
                .filter_map(|tag| Some((script_of_language(tag)?, factory.CreateSpellChecker(&HSTRING::from(tag)).ok()?)))
                .collect();
            (!checkers.is_empty()).then_some(Self { checkers })
        }
    }

    fn for_word(&self, word: &str) -> impl Iterator<Item = &ISpellChecker> {
        let script = word.chars().find_map(script_of);
        self.checkers.iter().filter(move |(s, _)| Some(*s) == script).map(|(_, c)| c)
    }

    /// 没有这种文字的词典时也算对
    pub fn is_correct(&self, word: &str) -> bool {
        let text = HSTRING::from(word);
        let mut asked = false;
        for checker in self.for_word(word) {
            // SAFETY: `text` 在调用期间有效
            let Ok(errors) = (unsafe { checker.Check(&text) }) else { continue };
            asked = true;
            let mut error = None;
            // SAFETY: 输出参数指向本地变量
            let _ = unsafe { errors.Next(&mut error) };
            if error.is_none() {
                return true;
            }
        }
        !asked
    }

    pub fn suggest(&self, word: &str) -> Vec<String> {
        let text = HSTRING::from(word);
        let mut out: Vec<String> = Vec::new();
        for checker in self.for_word(word) {
            // SAFETY: `text` 在调用期间有效
            if let Ok(list) = unsafe { checker.Suggest(&text) } {
                for s in strings(&list, MAX_SUGGESTIONS) {
                    if out.len() < MAX_SUGGESTIONS && s != word && !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
        out
    }

    /// 加进用户自己的系统词典，其他用系统检查器的程序也会认得
    pub fn add(&self, word: &str) -> bool {
        // SAFETY: 字符串在调用期间有效
        self.for_word(word).next().is_some_and(|c| unsafe { c.Add(&HSTRING::from(word)) }.is_ok())
    }
}

fn strings(list: &IEnumString, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    while out.len() < limit {
        let mut item = [PWSTR::null()];
        // SAFETY: 取到的字符串归调用方，读完用 `CoTaskMemFree` 释放
        unsafe {
            let _ = list.Next(&mut item, None);
            if item[0].is_null() {
                break;
            }
            out.extend(item[0].to_string());
            CoTaskMemFree(Some(item[0].0 as *const _));
        }
    }
    out
}

/// 用户的显示语言，最常用的在前
fn ui_languages() -> Vec<String> {
    let (mut count, mut len) = (0, 0);
    // SAFETY: 先问长度，再按这个长度给缓冲区；结果是一串以空字符隔开的名字
    unsafe {
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len).is_err() {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(buf.as_mut_ptr())), &mut len).is_err() {
            return Vec::new();
        }
        buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }
}
