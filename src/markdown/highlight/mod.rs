//! 统一代码块语法高亮：
//! - 所见即所得代码块、HTML 导出、PDF 导出共用同一套零依赖词法高亮与配色体系
//! - 源码模式通过 `apply_to_highlight_theme` 同步同一套调色板，保证全软件视觉完全一致
//! - 语言标识统一通过 `crate::markdown::lang::lookup` 规范化，自动支持别名（如 `rs`/`py`/`sh`/`yml`/`tsx`）

use std::fmt::Write as _;
use std::ops::Range;

use gpui_kit::{FontStyle, HighlightStyle, Hsla, rgb};

/// 语法高亮结果片段：字节范围、RGB 颜色（0xRRGGBB）、是否斜体（注释）。
pub type HighlightSpan = (Range<usize>, u32, bool);

mod languages;
mod lexers;
mod palette;

pub use palette::{SyntaxPalette, apply_to_highlight_theme, palette};
#[cfg(test)]
pub use palette::LIGHT_PALETTE;
use languages::{Syntax, canonical_lang, syntax_for};
use palette::{Tok, color_of};

/// 为指定语言的代码文本生成有序、不重叠的语法高亮片段（RGB hex + 是否斜体）。
pub fn spans(lang: &str, text: &str, dark: bool) -> Vec<HighlightSpan> {
    if text.is_empty() {
        return Vec::new();
    }
    let canon = canonical_lang(lang);
    if canon.is_empty() || canon == "text" {
        return Vec::new();
    }
    let pal = palette(dark);
    match canon.as_ref() {
        "html" | "xml" => lexers::markup(text, pal),
        "css" | "scss" => lexers::css(text, pal),
        "json" => lexers::json(text, pal),
        "yaml" | "toml" | "ini" => lexers::kv_config(text, pal),
        "diff" => lexers::diff(text, pal),
        "markdown" => lexers::markdown(text, pal),
        "tex" => lexers::tex(text, pal),
        "http" => lexers::http(text, pal),
        other => match syntax_for(other) {
            Some(s) => lexers::code(&s, text, pal),
            None => Vec::new(),
        },
    }
}

fn hash_code_key(canon: &str, text: &str, dark: bool) -> (u64, u64, bool) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    for b in canon.as_bytes() {
        h1 ^= u64::from(*b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut h2: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h2 ^= u64::from(*b);
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h1, h2 ^ (text.len() as u64).rotate_left(17), dark)
}

struct HighlightStyleCache {
    map: std::collections::HashMap<(u64, u64, bool), Vec<(Range<usize>, HighlightStyle)>>,
    order: std::collections::VecDeque<(u64, u64, bool)>,
}

const MAX_HIGHLIGHT_CACHE_ENTRIES: usize = 256;

/// 生成 gpui-kit `RenderContext::with_code_block_highlighter` 所需的 `HighlightStyle` 区间列表。
/// 内置有界缓存，避免每帧滚动/光标闪烁重复词法分析同一代码块。
pub fn highlight_styles(lang: &str, text: &str, dark: bool) -> Vec<(Range<usize>, HighlightStyle)> {
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Mutex, OnceLock};

    if text.is_empty() {
        return Vec::new();
    }
    let canon = canonical_lang(lang);
    if canon.is_empty() || canon == "text" {
        return Vec::new();
    }
    let key = hash_code_key(canon.as_ref(), text, dark);
    static CACHE: OnceLock<Mutex<HighlightStyleCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        Mutex::new(HighlightStyleCache {
            map: HashMap::new(),
            order: VecDeque::new(),
        })
    });
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.map.get(&key) {
            return hit.clone();
        }
    }
    let styles: Vec<(Range<usize>, HighlightStyle)> = spans(canon.as_ref(), text, dark)
        .into_iter()
        .map(|(range, hex, italic)| {
            (
                range,
                HighlightStyle {
                    color: Some(Hsla::from(rgb(hex))),
                    font_style: italic.then_some(FontStyle::Italic),
                    ..Default::default()
                },
            )
        })
        .collect();
    if let Ok(mut guard) = cache.lock() {
        if !guard.map.contains_key(&key) {
            if guard.order.len() >= MAX_HIGHLIGHT_CACHE_ENTRIES {
                if let Some(old) = guard.order.pop_front() {
                    guard.map.remove(&old);
                }
            }
            guard.order.push_back(key);
            guard.map.insert(key, styles.clone());
        }
    }
    styles
}

/// 将代码文本渲染为带内联 `<span style="color:#rrggbb">` 的高亮 HTML。
pub fn highlight_html(lang: &str, text: &str, dark: bool) -> String {
    let sp = spans(lang, text, dark);
    if sp.is_empty() {
        return escape_html(text);
    }
    let mut out = String::with_capacity(text.len() + sp.len() * 32);
    let mut at = 0;
    for (r, hex, italic) in sp {
        if r.start < at || r.end > text.len() || !text.is_char_boundary(r.start) || !text.is_char_boundary(r.end) {
            continue;
        }
        push_escaped(&mut out, &text[at..r.start]);
        let _ = write!(
            out,
            "<span style=\"color:#{hex:06x}{}\">",
            if italic { ";font-style:italic" } else { "" }
        );
        push_escaped(&mut out, &text[r.clone()]);
        out.push_str("</span>");
        at = r.end;
    }
    push_escaped(&mut out, &text[at..]);
    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_escaped(&mut out, s);
    out
}

fn push_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(lang: &str, text: &str) -> Vec<(String, u32)> {
        spans(lang, text, false)
            .into_iter()
            .map(|(r, hex, _)| (text[r].to_string(), hex))
            .collect()
    }

    #[test]
    fn rust_matches_highlight_palette() {
        let k = tokens(
            "rs",
            "fn main() {\n    println!(\"hi\"); // x\n    let n: u8 = 3;\n}",
        );
        assert_eq!(
            k,
            vec![
                ("fn".into(), LIGHT_PALETTE.keyword),
                ("main".into(), LIGHT_PALETTE.function),
                ("println!".into(), LIGHT_PALETTE.function),
                ("\"hi\"".into(), LIGHT_PALETTE.string),
                ("// x".into(), LIGHT_PALETTE.comment),
                ("let".into(), LIGHT_PALETTE.keyword),
                ("u8".into(), LIGHT_PALETTE.ty),
                ("3".into(), LIGHT_PALETTE.number),
            ]
        );
    }

    #[test]
    fn bash_highlights_commands_strings_and_interpolated_vars() {
        let k = tokens(
            "bash",
            "read -r -p '输入 IP: ' agent_ip\nss -tin \"( dst $agent_ip )\"",
        );
        assert!(k.contains(&("read".into(), LIGHT_PALETTE.function)));
        assert!(k.contains(&("'输入 IP: '".into(), LIGHT_PALETTE.string)));
        assert!(k.contains(&("ss".into(), LIGHT_PALETTE.function)));
        assert!(k.contains(&("$agent_ip".into(), LIGHT_PALETTE.ty)));
    }

    #[test]
    fn html_and_json_and_yaml_highlight_accurately() {
        let h = tokens("html", "<a href=\"x\">t</a>");
        assert_eq!(h[0], ("a".into(), LIGHT_PALETTE.tag));
        assert_eq!(h[1], ("href".into(), LIGHT_PALETTE.attr));
        assert_eq!(h[2], ("\"x\"".into(), LIGHT_PALETTE.string));

        let j = tokens("json", "{\"name\": \"ok\", \"count\": 42, \"ok\": true}");
        assert_eq!(j[0], ("\"name\"".into(), LIGHT_PALETTE.attr));
        assert_eq!(j[1], ("\"ok\"".into(), LIGHT_PALETTE.string));
        assert_eq!(j[3], ("42".into(), LIGHT_PALETTE.number));
        assert_eq!(j[5], ("true".into(), LIGHT_PALETTE.literal));

        let y = tokens("yaml", "title: \"Demo\"\nport: 8080\nenabled: true\n");
        assert_eq!(y[0], ("title".into(), LIGHT_PALETTE.attr));
        assert_eq!(y[1], ("\"Demo\"".into(), LIGHT_PALETTE.string));
        assert_eq!(y[3], ("8080".into(), LIGHT_PALETTE.number));
        assert_eq!(y[5], ("true".into(), LIGHT_PALETTE.literal));
    }

    #[test]
    fn plain_text_stays_uncolored_and_html_escapes() {
        assert!(spans("text", "fn main() {}", false).is_empty());
        assert!(spans("", "fn main() {}", false).is_empty());
        let html = highlight_html("rust", "let x = a < b && c > d; // note", false);
        assert!(html.contains("&lt;"));
        assert!(html.contains("&amp;&amp;"));
        assert!(html.contains("&gt;"));
        assert!(html.contains("color:#b2565c"));
        assert!(html.contains("font-style:italic"));
    }
}
