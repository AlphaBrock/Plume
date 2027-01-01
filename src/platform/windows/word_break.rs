//! 中文分词：用系统自带的 ICU 词典（`icu.dll`，Windows 10 1903 起自带），不给安装包增加体积。
//! 运行时加载：旧系统没有它时返回 `None`，由调用方退回到不分词。

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{s, w};

const UBRK_WORD: i32 = 1;

type Open = unsafe extern "C" fn(i32, *const u8, *const u16, i32, *mut i32) -> *mut c_void;
type Next = unsafe extern "C" fn(*mut c_void) -> i32;
type Close = unsafe extern "C" fn(*mut c_void);

struct Icu {
    open: Open,
    next: Next,
    close: Close,
}

fn icu() -> Option<&'static Icu> {
    static ICU: OnceLock<Option<Icu>> = OnceLock::new();
    ICU.get_or_init(|| unsafe {
        let dll = LoadLibraryExW(w!("icu.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        // 函数签名取自 Windows SDK 的 icu.h
        Some(Icu {
            open: std::mem::transmute::<unsafe extern "system" fn() -> isize, Open>(GetProcAddress(dll, s!("ubrk_open"))?),
            next: std::mem::transmute::<unsafe extern "system" fn() -> isize, Next>(GetProcAddress(dll, s!("ubrk_next"))?),
            close: std::mem::transmute::<unsafe extern "system" fn() -> isize, Close>(GetProcAddress(
                dll,
                s!("ubrk_close"),
            )?),
        })
    })
    .as_ref()
}

/// 把一段中文切成词，词典里没有的字各自成段。
pub fn split_words(text: &str) -> Option<Vec<String>> {
    let icu = icu()?;
    let units: Vec<u16> = text.encode_utf16().collect();
    let len = i32::try_from(units.len()).ok()?;
    let mut out = Vec::new();
    unsafe {
        let mut status = 0;
        let iter = (icu.open)(UBRK_WORD, c"zh".as_ptr().cast(), units.as_ptr(), len, &mut status);
        // 大于 0 是错误，小于 0 只是提示
        if iter.is_null() || status > 0 {
            return None;
        }
        let mut from = 0;
        while let Ok(to) = usize::try_from((icu.next)(iter)) {
            out.push(String::from_utf16_lossy(&units[from..to]));
            from = to;
        }
        (icu.close)(iter);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_chinese_into_words() {
        assert_eq!(super::split_words("我们的文档").unwrap(), ["我们", "的", "文", "档"]);
        assert_eq!(super::split_words(""), Some(vec![]));
    }
}
