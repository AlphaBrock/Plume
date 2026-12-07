//! 统一代码块与源码模式语法高亮：
//! - 所见即所得代码块、源码模式 `Editor`、HTML/PDF 导出、Word 导出全部共享同一套 `syntect` + `two-face`（200+ 语言）
//!   单实例可释放引擎与 `SyntaxPalette` 配色体系，视觉 100% 一致
//! - 按需加载，空闲 6 秒或关闭全部文档时整块释放 `SyntaxSet`（保留轻量结果缓存，零闪烁）

use std::fmt::Write as _;
use std::ops::Range;

use gpui_kit::{FontStyle, HighlightStyle, Hsla, rgb};

/// 语法高亮结果片段：字节范围、RGB 颜色（0xRRGGBB）、是否斜体（注释）。
pub type HighlightSpan = (Range<usize>, u32, bool);

mod engine;
mod palette;

#[cfg(test)]
use engine::input_highlighter_factory;
pub use engine::{
    SourceLineKinds, markdown_editor_highlighter_factory, markdown_line_decoration_provider,
    release_engine, release_idle_engine,
};
#[cfg(test)]
pub use palette::LIGHT_PALETTE;
pub use palette::{apply_to_highlight_theme, palette};
use engine::{canonical_lang, is_plain_lang, parse_language};
use palette::style_of_semantic;

/// 为指定语言的代码文本生成有序、不重叠的语法高亮片段（RGB hex + 是否斜体）。
pub fn spans(lang: &str, text: &str, dark: bool) -> Vec<HighlightSpan> {
    if text.is_empty() || is_plain_lang(lang) {
        return Vec::new();
    }
    let pal = palette(dark);
    let raw = parse_language(lang, text);
    let mut out: Vec<HighlightSpan> = Vec::with_capacity(raw.len());
    for (range, semantic) in raw {
        let Some((hex, italic)) = style_of_semantic(semantic, pal) else {
            continue;
        };
        // 剥离尾部换行符，避免注释等规则把 `\n` 包进 `<span>` / Word 样式 run
        let mut end = range.end.min(text.len());
        let start = range.start.min(end);
        while end > start && matches!(text.as_bytes()[end - 1], b'\n' | b'\r') {
            end -= 1;
        }
        if start >= end {
            continue;
        }
        match out.last_mut() {
            Some((last_r, last_hex, last_italic))
                if last_r.end == start && *last_hex == hex && *last_italic == italic =>
            {
                last_r.end = end;
            }
            _ => out.push((start..end, hex, italic)),
        }
    }
    out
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

fn style_cache() -> &'static std::sync::Mutex<HighlightStyleCache> {
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Mutex, OnceLock};

    static CACHE: OnceLock<Mutex<HighlightStyleCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(HighlightStyleCache {
            map: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

/// 清空代码块与源码模式语法高亮样式缓存（关闭所有文档回主页时调用）。
pub fn clear_cache() {
    engine::clear_source_cache();
    if let Ok(mut guard) = style_cache().lock() {
        guard.map.clear();
        guard.map.shrink_to_fit();
        guard.order.clear();
        guard.order.shrink_to_fit();
    }
}

/// 生成 gpui-kit `RenderContext::with_code_block_highlighter` 所需的 `HighlightStyle` 区间列表。
/// 内置有界缓存，避免每帧滚动/光标闪烁重复词法分析同一代码块。
pub fn highlight_styles(lang: &str, text: &str, dark: bool) -> Vec<(Range<usize>, HighlightStyle)> {
    if text.is_empty() {
        return Vec::new();
    }
    let canon = canonical_lang(lang);
    if canon.is_empty() || canon == "text" {
        return Vec::new();
    }
    let key = hash_code_key(canon.as_ref(), text, dark);
    let cache = style_cache();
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
        let src = "fn main() {\n    println!(\"hi\"); // x\n    let n: Option<u8> = Some(3);\n}";
        let k = tokens("rs", src);
        assert!(k.contains(&("fn".into(), LIGHT_PALETTE.keyword)), "{k:?}");
        assert!(k.contains(&("main".into(), LIGHT_PALETTE.function)), "{k:?}");
        assert!(k.contains(&("println!".into(), LIGHT_PALETTE.function)), "{k:?}");
        assert!(k.contains(&("\"hi\"".into(), LIGHT_PALETTE.string)), "{k:?}");
        assert!(k.contains(&("// x".into(), LIGHT_PALETTE.comment)), "{k:?}");
        assert!(k.contains(&("let".into(), LIGHT_PALETTE.keyword)), "{k:?}");
        assert!(k.contains(&("Option".into(), LIGHT_PALETTE.ty)), "{k:?}");
        assert!(k.contains(&("3".into(), LIGHT_PALETTE.number)), "{k:?}");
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

    #[test]
    fn syntect_engine_loads_on_demand_and_releases_cleanly() {
        use std::time::Duration;

        // 使用独立 EnginePool 验证按需加载与空闲/主动释放状态机（不受并行测试影响，零偶发抖动）
        let pool = engine::EnginePool::new();
        assert!(!pool.is_loaded());

        // 纯文本与空正文绝不触发 SyntaxSet 加载
        assert!(engine::parse_language_with(&pool, "text", "fn main() {}").is_empty());
        assert!(engine::parse_language_with(&pool, "rust", "").is_empty());
        assert!(!pool.is_loaded(), "plain text or empty input must not load SyntaxSet");

        // 构造源码编辑器工厂同样不触发加载
        let factory = input_highlighter_factory();
        assert!(factory("markdown").is_some());
        assert!(factory("text").is_none());

        // 首次真实代码解析按需加载 SyntaxSet
        let parsed = engine::parse_language_with(&pool, "rust", "fn demo() -> u32 { 42 }");
        assert!(!parsed.is_empty());
        assert!(pool.is_loaded());

        // 未到空闲超时时不释放；超过超时立即释放
        assert!(!pool.release_idle_after(Duration::from_secs(3600)));
        assert!(pool.is_loaded());
        assert!(pool.release_idle_after(Duration::ZERO));
        assert!(!pool.is_loaded());

        // 释放后再次请求新语言（如 nginx）按需重载，再主动 release 立即归零
        let nginx = engine::parse_language_with(&pool, "nginx", "server {\n    listen 80;\n}\n");
        assert!(!nginx.is_empty());
        assert!(pool.is_loaded());
        assert!(pool.release());
        assert!(!pool.is_loaded());
        assert!(!pool.release(), "second release on empty pool is a no-op");

        // 结果缓存校验：highlight_styles 写入后即使主动释放全局引擎仍可稳定返回同等高亮区间
        let sample = "fn cached_style_hit() -> usize { 7 }";
        let first = highlight_styles("rust", sample, false);
        assert!(!first.is_empty());
        let _ = release_engine();
        let second = highlight_styles("rust", sample, false);
        assert_eq!(second.len(), first.len());
    }

    #[test]
    fn extended_languages_and_long_minified_line_guard() {
        for lang in [
            "rust", "rs", "toml", "typescript", "ts", "tsx", "javascript", "js", "jsx",
            "python", "py", "bash", "sh", "powershell", "ps1", "yaml", "yml", "json", "jsonc",
            "markdown", "md", "go", "c", "cpp", "csharp", "cs", "java", "kotlin", "swift",
            "ruby", "html", "css", "scss", "sql", "diff", "make", "makefile", "cmake",
            "dockerfile", "nginx", "graphql", "protobuf", "zig", "lua", "php", "haskell",
            "elixir", "nix", "tex", "latex",
        ] {
            assert!(
                engine::supports_syntax(lang),
                "expected syntax support for `{lang}`"
            );
        }
        assert!(!engine::supports_syntax("text"));
        assert!(!engine::supports_syntax("no-such-lang-xyz"));

        // 超长压缩单行安全跳过，紧随其后的正常行仍精准高亮
        let huge_line = format!("{{\"a\":\"{}\"}}\n", "x".repeat(6000));
        let input = format!("{huge_line}{{\"ok\": true}}\n");
        let sp = spans("json", &input, false);
        assert!(
            sp.iter().any(|(r, hex, _)| &input[r.clone()] == "true" && *hex == LIGHT_PALETTE.literal),
            "normal line after skipped minified line must still highlight"
        );
    }

    #[test]
    fn parse_markdown_source_distinguishes_h1_to_h6_and_rich_inline_syntax() {
        let md = "# Title H1\n## Section H2\n### Subsection H3\n#### H4\n##### H5\n###### H6\n\n> quote with `code`\n- [x] **Microsoft Word (`.docx`)** *italic* ~~gone~~ ==mark== [link](https://example.com) [^1] $a+b$ <span>hi</span>\n\n```rust\nfn main() {}\n```\n";
        let parsed = engine::parse_markdown_source(md);
        let sp = &parsed.highlights;
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "#" && *n == "md.h1.marker"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == " Title H1" && *n == "md.h1"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "##" && *n == "md.h2.marker"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == " Section H2" && *n == "md.h2"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "###" && *n == "md.h3.marker"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == " Subsection H3" && *n == "md.h3"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == " H4" && *n == "md.h4"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == " H5" && *n == "md.h5"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == " H6" && *n == "md.h6"));
        // 整行装饰分类：H1/H2 与围栏代码块各自带独立行标
        assert_eq!(parsed.line_kinds[0], palette::LINE_KIND_H1);
        assert_eq!(parsed.line_kinds[1], palette::LINE_KIND_H2);
        assert_eq!(parsed.line_kinds[2], palette::LINE_KIND_NORMAL);
        assert_eq!(parsed.line_kinds[10], palette::LINE_KIND_CODE);
        assert_eq!(parsed.line_kinds[11], palette::LINE_KIND_CODE);
        // 嵌套粗体内的行内代码胶囊 + 丰富行内语法
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "[x]" && *n == "md.task.done"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "Microsoft Word (" && *n == "md.strong"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == ".docx" && *n == "md.code.inline"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "italic" && *n == "md.italic"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "gone" && *n == "md.strike"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "mark" && *n == "md.highlight"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "https://example.com" && *n == "md.link.uri"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "[^1]" && *n == "md.footnote"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "$a+b$" && *n == "md.math"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "<span>" && *n == "md.html.tag"));
        assert!(sp.iter().any(|(r, n)| &md[r.clone()] == "rust" && *n == "md.fence.lang"));
        assert_eq!(parsed.fenced_blocks.len(), 1);
        assert_eq!(parsed.fenced_blocks[0].0, "rust");
        // 全区间必须严格单调不重叠且落在合法 UTF-8 字符边界
        let mut prev_end = 0usize;
        for (r, _) in sp {
            assert!(r.start >= prev_end && r.start < r.end && r.end <= md.len());
            assert!(md.is_char_boundary(r.start) && md.is_char_boundary(r.end));
            prev_end = r.end;
        }
        // 校验每级标题样式在明/暗模式下均有明确区别
        for dark in [false, true] {
            let h1 = palette::markdown_source_style("md.h1", dark).unwrap();
            let h2 = palette::markdown_source_style("md.h2", dark).unwrap();
            let h3 = palette::markdown_source_style("md.h3", dark).unwrap();
            let h6 = palette::markdown_source_style("md.h6", dark).unwrap();
            assert!(h1.underline.is_some() && h2.underline.is_some() && h3.underline.is_none());
            assert_ne!(h1.color, h6.color);
            assert!(palette::markdown_source_style("md.code.inline", dark).unwrap().background_color.is_some());
        }
    }
}
