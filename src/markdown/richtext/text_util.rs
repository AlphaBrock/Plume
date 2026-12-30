//! 文本偏移换算、词边界、HTML 属性改写与 Markdown 序列化辅助工具。

use std::ops::Range;

use crate::markdown::blocks::Ctn;
use crate::markdown::{is_thematic_break, leading_spaces, parse_atx_heading, parse_fence_open};
use crate::markdown::richtext::block::RichBlock;
use crate::markdown::richtext::rich_text::RichText;

/// 显示文本里的字边界、词边界、UTF-16 换算（输入法用）
/// 一块的（字数，非空白字符数）：中日韩每字算一个词，连续字母数字算一个词。
pub(super) fn block_stats(block: &RichBlock) -> (usize, usize) {
    let mut words = 0usize;
    let mut chars = 0usize;
    let mut in_word = false;
    for ch in block.searchable_text_once().chars() {
        if !ch.is_whitespace() {
            chars += 1;
        }
        let is_cjk = matches!(
            ch as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
        );
        if is_cjk {
            words += 1;
            in_word = false;
        } else if ch.is_alphanumeric() || ch == '_' {
            if !in_word {
                words += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    (words, chars)
}

/// 少于这么多件就在当前线程做，开线程不划算
const PARALLEL_FROM: usize = 1024;
const PARALLEL_THREADS: usize = 8;

/// 对每一件做同样的事，件数多时分给几个线程，结果的次序不变。
pub(super) fn parallel_map<T: Send, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(PARALLEL_THREADS);
    if items.len() < PARALLEL_FROM || threads == 1 {
        return items.into_iter().map(work).collect();
    }
    let share = items.len().div_ceil(threads);
    let mut items = items.into_iter();
    let work = &work;
    std::thread::scope(|scope| {
        let mut running = Vec::with_capacity(threads);
        loop {
            let part: Vec<T> = items.by_ref().take(share).collect();
            if part.is_empty() {
                break;
            }
            running.push(scope.spawn(move || part.into_iter().map(work).collect::<Vec<R>>()));
        }
        running
            .into_iter()
            .flat_map(|part| part.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    })
}

pub fn utf8_to_utf16_in(text: &str, byte_offset: usize) -> usize {
    let pos = clamp_str_boundary(text, byte_offset);
    text[..pos].encode_utf16().count()
}

pub fn utf16_to_utf8_in(text: &str, utf16_offset: usize) -> usize {
    let mut units = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if units >= utf16_offset {
            return byte_idx;
        }
        units += ch.len_utf16();
    }
    text.len()
}

pub fn word_range_in(text: &str, offset: usize) -> Range<usize> {
    let pos = clamp_str_boundary(text, offset);
    if text.is_empty() {
        return 0..0;
    }
    let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = pos;
    for (idx, ch) in text[..pos].char_indices().rev() {
        if is_word_char(ch) {
            start = idx;
        } else {
            break;
        }
    }
    let mut end = pos;
    for (rel, ch) in text[pos..].char_indices() {
        if is_word_char(ch) {
            end = pos + rel + ch.len_utf8();
        } else {
            break;
        }
    }
    if start == end && pos < text.len() {
        end = pos + text[pos..].chars().next().map_or(0, char::len_utf8);
    }
    start..end
}


/// 链接文字里的 `[`、`]` 要转义
pub(super) fn escape_link_text(text: &str) -> String {
    text.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]")
}

/// 有序列表第 `level` 层（0 起）的显示编号（三层循环：数字 / 小写字母 / 小写罗马数字）：
/// 第一层 `1.`、第二层 `a.`、第三层 `i.`，再往下三层一轮循环。源码里仍然写数字。
pub fn ordered_marker(n: u32, level: u8) -> String {
    match (level % 3, n) {
        (1, 1..) => {
            // Word 的小写字母：a … z，之后 aa、bb … zz、aaa
            let letter = char::from(b'a' + ((n - 1) % 26) as u8);
            let times = ((n - 1) / 26 + 1) as usize;
            format!("{}.", letter.to_string().repeat(times))
        }
        (2, 1..=3999) => {
            let mut left = n;
            let mut out = String::new();
            for (value, sym) in [
                (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"),
                (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
            ] {
                while left >= value {
                    out.push_str(sym);
                    left -= value;
                }
            }
            format!("{out}.")
        }
        _ => format!("{n}."),
    }
}

/// 判断扩展名是否为常见视频格式。
pub fn is_video_extension(ext: &str) -> bool {
    matches!(
        ext.trim().trim_start_matches('.').to_ascii_lowercase().as_str(),
        "mp4" | "webm" | "mov" | "mkv" | "m4v" | "avi" | "ogv"
    )
}

/// 判断扩展名是否为常见图片格式。
pub fn is_image_extension(ext: &str) -> bool {
    matches!(
        ext.trim().trim_start_matches('.').to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg"
    )
}

pub(super) fn extract_html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        let before_ok = at > 0 && lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = &lower[at + name.len()..];
        let trimmed = rest.trim_start();
        if before_ok && trimmed.starts_with('=') {
            let eq = at + name.len() + (rest.len() - trimmed.len());
            let after_eq = tag[eq + 1..].trim_start();
            let raw = match after_eq.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let inner = &after_eq[1..];
                    inner.split(q).next().unwrap_or("")
                }
                _ => after_eq
                    .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                    .next()
                    .unwrap_or(""),
            };
            let decoded = raw
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            let trimmed_val = decoded.trim();
            if !trimmed_val.is_empty() {
                return Some(trimmed_val.to_string());
            }
        }
        from = at + name.len();
    }
    None
}

/// 从 HTML 块中解析 `<video src="...">` / `<audio src="...">` 或 `<video|audio><source src="..."></video|audio>` 的媒体源地址。
pub fn extract_video_src(html: &str) -> Option<String> {
    let trimmed = html.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (tag_at, tag_len) = match (lower.find("<video"), lower.find("<audio")) {
        (Some(v), Some(a)) => if v <= a { (v, 6) } else { (a, 6) },
        (Some(v), None) => (v, 6),
        (None, Some(a)) => (a, 6),
        (None, None) => return None,
    };
    let after_tag = lower.as_bytes().get(tag_at + tag_len).copied();
    if !matches!(after_tag, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')) {
        return None;
    }
    let open_end = trimmed[tag_at..].find('>')? + tag_at + 1;
    let media_open = &trimmed[tag_at..open_end];
    if let Some(src) = extract_html_attr(media_open, "src") {
        return Some(src);
    }
    // 兼容 `<video controls><source src="..." type="video/mp4"></video>` 与 `<audio controls><source ...></audio>`
    let body = &trimmed[open_end..];
    let body_lower = body.to_ascii_lowercase();
    let src_at = body_lower.find("<source")?;
    let src_end = body[src_at..].find('>')? + src_at + 1;
    extract_html_attr(&body[src_at..src_end], "src")
}

/// 插入音频时写进文档的标准 HTML（供会议可选录音回放卡片使用）
pub fn audio_html(src: &str) -> String {
    format!("<audio src=\"{}\" controls></audio>", html_attr_escape(src.trim()))
}


pub(super) fn html_attr_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;")
}

/// 插入视频时写进文档的那一段 HTML
pub fn video_html(src: &str) -> String {
    format!("<video src=\"{}\" controls></video>", html_attr_escape(src.trim()))
}

/// 改 `<img>` 标签的一个属性，其余原样保留；没有这个属性就加在标签名后面
pub(super) fn set_html_attr(tag: &str, name: &str, value: &str) -> String {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        let before_ok = at > 0 && lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = &lower[at + name.len()..];
        let trimmed = rest.trim_start();
        if before_ok && trimmed.starts_with('=') {
            let eq = at + name.len() + (rest.len() - trimmed.len());
            let after_eq = &tag[eq + 1..];
            let v = after_eq.trim_start();
            let vstart = eq + 1 + (after_eq.len() - v.len());
            let (vend, quote) = match v.chars().next() {
                Some(q @ ('"' | '\'')) => (
                    tag[vstart + 1..].find(q).map_or(tag.len(), |e| vstart + 1 + e + 1),
                    q,
                ),
                _ => (
                    vstart
                        + v.find(|c: char| c.is_whitespace() || c == '>' || c == '/')
                            .unwrap_or(v.len()),
                    '"',
                ),
            };
            return format!(
                "{}{quote}{}{quote}{}",
                &tag[..vstart],
                html_attr_escape(value),
                &tag[vend..]
            );
        }
        from = at + name.len();
    }
    let name_end = tag
        .char_indices()
        .skip(1)
        .find(|(_, c)| !c.is_ascii_alphanumeric())
        .map_or(tag.len(), |(i, _)| i);
    format!(
        "{} {name}=\"{}\"{}",
        &tag[..name_end],
        html_attr_escape(value),
        &tag[name_end..]
    )
}

/// 代码块信息串的第一个词（语言）
pub fn code_lang(info: &str) -> &str {
    info.split_whitespace().next().unwrap_or("")
}

/// 给每行加上容器前缀：从里到外，列表项内容区缩进到内容列，引用加 `> `（空行只加 `>`）
pub(super) fn with_prefix(text: &str, path: &[Ctn], item_col: impl Fn(u8) -> usize) -> String {
    if path.is_empty() {
        return text.to_string();
    }
    text.split('\n')
        .map(|line| {
            let mut l = line.to_string();
            for c in path.iter().rev() {
                match c {
                    Ctn::Quote => {
                        l = if l.is_empty() { ">".to_string() } else { format!("> {l}") };
                    }
                    Ctn::Item(level) => {
                        if !l.is_empty() {
                            l = format!("{}{l}", " ".repeat(item_col(*level)));
                        }
                    }
                }
            }
            l
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 在行首加反斜杠，让它保持是普通文字。本解析器不认识的写法（如 `3)` 列表）不动，保持原文语义。
/// `continuation` 表示段落或列表项的第二行起；`in_bullet` 表示无序列表项的第一行（防止变成任务项）。
pub(super) fn escape_line_start(line: &str, continuation: bool, in_bullet: bool) -> String {
    let lead = leading_spaces(line);
    let t = &line[lead..];
    if t.is_empty() || lead > 3 {
        return line.to_string();
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits) && t[digits..].starts_with(". ") {
        return format!("{}{}\\{}", &line[..lead], &t[..digits], &t[digits..]);
    }
    let all_same = |c: char| t.trim_end().chars().all(|x| x == c);
    let needs = match t.chars().next().unwrap_or(' ') {
        '#' => parse_atx_heading(t).is_some(),
        '-' | '*' | '+' => {
            t.len() == 1
                || t[1..].starts_with(' ')
                || is_thematic_break(t)
                || (continuation && all_same('-'))
        }
        '>' => true,
        '`' | '~' => parse_fence_open(t).is_some(),
        '=' => continuation && all_same('='),
        '_' => is_thematic_break(t),
        '[' => in_bullet && ["[ ] ", "[x] ", "[X] "].iter().any(|m| t.starts_with(m) || t == m.trim_end()),
        _ => false,
    };
    if needs {
        format!("{}\\{t}", &line[..lead])
    } else {
        line.to_string()
    }
}

/// 标题结尾的 `#` 会被当成收尾符号，前面是空格时转义。
pub(super) fn escape_heading_end(body: String) -> String {
    let without = body.trim_end_matches('#');
    if body.ends_with('#') && (without.is_empty() || without.ends_with(' ')) {
        let cut = body.len() - 1;
        format!("{}\\#", &body[..cut])
    } else {
        body
    }
}

pub(super) fn quote_lines(body: &str) -> String {
    body.split('\n')
        .map(|l| {
            if l.is_empty() {
                ">".to_string()
            } else {
                format!("> {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 列表项：第一行写标记，续行缩进到内容列。返回 `(Markdown, 内容列)`。
pub(super) fn list_item_markdown(
    pad: &str,
    marker: &str,
    marker_width: usize,
    content: &RichText,
    in_bullet: bool,
) -> (String, usize) {
    let content_col = pad.len() + marker_width;
    let indent = " ".repeat(content_col);
    let md = content.to_markdown();
    let mut out = String::new();
    for (k, line) in md.split('\n').enumerate() {
        if k == 0 {
            out.push_str(pad);
            out.push_str(marker);
            out.push_str(&escape_line_start(line, false, in_bullet));
        } else {
            out.push('\n');
            if !line.is_empty() {
                out.push_str(&indent);
                out.push_str(&escape_line_start(line, true, false));
            }
        }
    }
    (out, content_col)
}


pub fn clamp_str_boundary(s: &str, offset: usize) -> usize {
    let mut pos = offset.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn char_class(ch: char) -> u8 {
    if ch.is_whitespace() {
        0
    } else if matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    ) {
        3
    } else if ch.is_alphanumeric() || ch == '_' {
        1
    } else {
        2
    }
}

pub fn prev_word_in_str(s: &str, offset: usize) -> usize {
    let mut pos = clamp_str_boundary(s, offset);
    if pos == 0 {
        return 0;
    }
    // 1. 跳过光标左侧连续空白
    while pos > 0 {
        let Some((idx, ch)) = s[..pos].char_indices().next_back() else {
            break;
        };
        if ch.is_whitespace() {
            pos = idx;
        } else {
            break;
        }
    }
    if pos == 0 {
        return 0;
    }
    // 2. 汉字按单字步进，拉丁/数字/符号按同类连续跳过
    let Some((last_idx, last_ch)) = s[..pos].char_indices().next_back() else {
        return 0;
    };
    let cls = char_class(last_ch);
    pos = last_idx;
    if cls == 3 {
        return pos;
    }
    while pos > 0 {
        let Some((idx, ch)) = s[..pos].char_indices().next_back() else {
            break;
        };
        if char_class(ch) == cls {
            pos = idx;
        } else {
            break;
        }
    }
    pos
}

pub fn next_word_in_str(s: &str, offset: usize) -> usize {
    let mut pos = clamp_str_boundary(s, offset);
    let len = s.len();
    if pos >= len {
        return len;
    }
    // 1. 若当前在词内，先跳完当前词（汉字跳一字）
    let Some(first) = s[pos..].chars().next() else {
        return len;
    };
    let cls = char_class(first);
    if cls == 3 {
        pos += first.len_utf8();
    } else if cls != 0 {
        while pos < len {
            let Some(ch) = s[pos..].chars().next() else {
                break;
            };
            if char_class(ch) == cls {
                pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    // 2. 跳过紧随空白
    while pos < len {
        let Some(ch) = s[pos..].chars().next() else {
            break;
        };
        if ch.is_whitespace() {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    pos
}


