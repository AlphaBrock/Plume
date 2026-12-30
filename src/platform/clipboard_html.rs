//! 读写剪贴板里的 HTML，Windows 上是 `HTML Format`（CF_HTML）。
//!
//! GPUI 的剪贴板只认纯文本、图片和文件列表，这里由 Plume 自己用 Win32 读写，不改 vendor。
//! CF_HTML 是 UTF-8 文本：开头一段 `Key:Value` 头部，用字节偏移标出 HTML 和片段的范围，
//! 片段两端另有 `<!--StartFragment-->` / `<!--EndFragment-->` 注释。

/// 剪贴板里的 HTML 片段
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardHtml {
    /// `StartFragment`…`EndFragment` 之间的 HTML
    pub fragment: String,
    /// 复制来源页面的地址（浏览器会给，Word 一般没有）
    pub source_url: Option<String>,
}

/// 解析 CF_HTML 原始字节，截取片段。
///
/// 先找片段注释（浏览器、Word、Excel 都会写，而且不受偏移算错的影响），
/// 再用头部的 `StartFragment` / `EndFragment` 字节偏移，最后退回整段 HTML。
pub fn parse_cf_html(raw: &[u8]) -> Option<ClipboardHtml> {
    let end = raw.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let raw = &raw[..end];
    if raw.is_empty() {
        return None;
    }
    // 头部只在第一个 '<' 之前
    let header_end = raw.iter().position(|&b| b == b'<').unwrap_or(raw.len());
    let header = String::from_utf8_lossy(&raw[..header_end]);
    let mut start_html = None;
    let mut start_frag = None;
    let mut end_frag = None;
    let mut source_url = None;
    for line in header.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "StartHTML" => start_html = v.parse::<i64>().ok(),
            "StartFragment" => start_frag = v.parse::<i64>().ok(),
            "EndFragment" => end_frag = v.parse::<i64>().ok(),
            "SourceURL" if !v.is_empty() => source_url = Some(v.to_string()),
            _ => {}
        }
    }
    let valid = |s: Option<i64>, e: Option<i64>| match (s, e) {
        (Some(s), Some(e)) if s >= 0 && s <= e && (e as usize) <= raw.len() => {
            Some((s as usize, e as usize))
        }
        _ => None,
    };
    let by_comments = || {
        let s = find(raw, b"<!--StartFragment-->")? + b"<!--StartFragment-->".len();
        let e = find(&raw[s..], b"<!--EndFragment-->")? + s;
        Some((s, e))
    };
    let range = by_comments()
        .or_else(|| valid(start_frag, end_frag))
        .or_else(|| valid(start_html, Some(raw.len() as i64)))
        .unwrap_or((header_end, raw.len()));
    let fragment = String::from_utf8_lossy(&raw[range.0..range.1]).into_owned();
    if fragment.trim().is_empty() {
        return None;
    }
    Some(ClipboardHtml { fragment, source_url })
}

/// 把 HTML 片段包成 CF_HTML 字节。头部的偏移按 UTF-8 字节数算，不是字符数。
pub fn build_cf_html(fragment: &str) -> Vec<u8> {
    const PRE: &str = "<html><body>\r\n<!--StartFragment-->";
    const POST: &str = "<!--EndFragment-->\r\n</body></html>";
    // 偏移都写成 10 位，头部长度固定，可以先算长度再填数
    let header = |start_html: usize, end_html: usize, start: usize, end: usize| {
        format!(
            "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\n"
        )
    };
    let start_html = header(0, 0, 0, 0).len();
    let start = start_html + PRE.len();
    let end = start + fragment.len();
    let mut out = header(start_html, end + POST.len(), start, end);
    out.reserve(PRE.len() + fragment.len() + POST.len() + 1);
    out.push_str(PRE);
    out.push_str(fragment);
    out.push_str(POST);
    out.push('\0');
    out.into_bytes()
}

/// 把 HTML 和纯文本一起写进剪贴板：富文本编辑器粘贴 HTML，记事本一类的粘贴纯文本。
/// 剪贴板被别的程序占着时会稍等重试，可以在后台线程调用。
pub fn write_clipboard_html(fragment: &str, plain: &str) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        super::windows::write_cf_html_to_clipboard(&build_cf_html(fragment), plain)
    }
    #[cfg(not(windows))]
    {
        let _ = (fragment, plain);
        anyhow::bail!("HTML clipboard is not supported on this platform yet")
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 读取当前剪贴板的 HTML 片段；没有 HTML 或剪贴板被别的程序占着时返回 `None`。
#[cfg(windows)]
pub fn read_clipboard_html() -> Option<ClipboardHtml> {
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::core::w;

    /// 片段太大（整页复制几十 MB 的 data URI）就不转了，按纯文本粘贴
    const MAX_HTML_BYTES: usize = 64 * 1024 * 1024;

    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    static FMT: OnceLock<u32> = OnceLock::new();
    let fmt = *FMT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("HTML Format")) });
    if fmt == 0 || unsafe { IsClipboardFormatAvailable(fmt) }.is_err() {
        return None;
    }
    unsafe { OpenClipboard(None) }.ok()?;
    let _guard = Guard;
    let handle = unsafe { GetClipboardData(fmt) }.ok()?;
    let hglobal = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(hglobal) };
    if size == 0 || size > MAX_HTML_BYTES {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) }.to_vec();
    let _ = unsafe { GlobalUnlock(hglobal) };
    // 规范要求 UTF-8；个别程序（如 Windows PowerShell 5.1 的 `Set-Clipboard -AsHtml`）写的是 ANSI 代码页
    if std::str::from_utf8(&bytes).is_err()
        && let Some(converted) = ansi_to_utf8(&bytes)
    {
        return parse_cf_html(&converted);
    }
    parse_cf_html(&bytes)
}

/// 按系统 ANSI 代码页把字节转成 UTF-8
#[cfg(windows)]
fn ansi_to_utf8(bytes: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
    if len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; len as usize];
    let written = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut wide)) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(String::from_utf16_lossy(&wide).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(fragment: &str, source: Option<&str>) -> Vec<u8> {
        let pre = "<html><body>\r\n<!--StartFragment-->";
        let post = "<!--EndFragment-->\r\n</body></html>";
        let src_line = source.map(|s| format!("SourceURL:{s}\r\n")).unwrap_or_default();
        // 头部长度固定（偏移都是 10 位数字），先算头部再填偏移
        let header_tpl = |a: usize, b: usize, c: usize, d: usize| {
            format!(
                "Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n{src_line}"
            )
        };
        let hlen = header_tpl(0, 0, 0, 0).len();
        let start_html = hlen;
        let start_frag = hlen + pre.len();
        let end_frag = start_frag + fragment.len();
        let end_html = end_frag + post.len();
        let mut s = header_tpl(start_html, end_html, start_frag, end_frag);
        s.push_str(pre);
        s.push_str(fragment);
        s.push_str(post);
        let mut v = s.into_bytes();
        v.push(0);
        v
    }

    #[test]
    fn extracts_fragment_by_offsets_with_utf8() {
        let raw = build("<p>你好 <b>世界</b></p>", Some("https://example.com/a"));
        let html = parse_cf_html(&raw).unwrap();
        assert_eq!(html.fragment, "<p>你好 <b>世界</b></p>");
        assert_eq!(html.source_url.as_deref(), Some("https://example.com/a"));
    }

    #[test]
    fn falls_back_to_fragment_comments_when_offsets_are_bad() {
        let raw = b"Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:999999\r\nEndFragment:5\r\n<html><body><!--StartFragment--><i>x</i><!--EndFragment--></body></html>";
        let html = parse_cf_html(raw).unwrap();
        assert_eq!(html.fragment, "<i>x</i>");
        assert_eq!(html.source_url, None);
    }

    #[test]
    fn built_offsets_count_bytes_of_chinese_text() {
        let fragment = "<p>复制到<b>微信公众号</b> 🚀</p>";
        let raw = build_cf_html(fragment);
        let text = std::str::from_utf8(&raw).unwrap();
        let offset = |key: &str| -> usize {
            let at = text.find(&format!("{key}:")).unwrap() + key.len() + 1;
            text[at..at + 10].parse().unwrap()
        };
        assert_eq!(&raw[offset("StartFragment")..offset("EndFragment")], fragment.as_bytes());
        assert!(raw[offset("StartHTML")..].starts_with(b"<html>"));
        assert!(raw[..offset("EndHTML")].ends_with(b"</html>"));
        assert_eq!(raw.last(), Some(&0));
        assert_eq!(parse_cf_html(&raw).unwrap().fragment, fragment);
    }

    #[test]
    fn empty_input_is_none() {
        assert_eq!(parse_cf_html(b""), None);
        assert_eq!(parse_cf_html(b"\0\0"), None);
    }
}
