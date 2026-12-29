//! 代码块语言目录、60 种原版彩色语言 SVG 图标光栅缓存与模糊匹配
//! （供输入 ```` ``` ```` 实时下拉补全与代码块语言选择器共用）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};
use resvg::usvg;
use tiny_skia::{Pixmap, Transform};

const ICON_RASTER_PX: u32 = 48;

#[derive(Clone, Copy, Debug)]
pub struct LangSpec {
    /// 写入 Markdown 围栏的标准语言标识（如 `python`、`rust`、`toml`）
    pub token: &'static str,
    /// 列表中展示的名称
    pub label: &'static str,
    /// 1~3 字符回退徽章文字
    pub badge: &'static str,
    /// 语言品牌色（RRGGBB）
    pub color: u32,
    /// 常用别名与扩展名，用于前缀/包含匹配
    pub aliases: &'static [&'static str],
    /// 内嵌原版彩色 SVG 字节流（浅色或通用）
    pub icon_svg: &'static [u8],
    /// 可选深色主题专用 SVG 字节流（深色底上需要反白的徽标）
    pub icon_svg_dark: Option<&'static [u8]>,
}

macro_rules! lang_entry {
    ($token:literal, $label:literal, $badge:literal, $color:literal, $aliases:expr) => {
        LangSpec {
            token: $token,
            label: $label,
            badge: $badge,
            color: $color,
            aliases: $aliases,
            icon_svg: include_bytes!(concat!("../../assets/icons/langs/", $token, ".svg")),
            icon_svg_dark: None,
        }
    };
    ($token:literal, $label:literal, $badge:literal, $color:literal, $aliases:expr, dark) => {
        LangSpec {
            token: $token,
            label: $label,
            badge: $badge,
            color: $color,
            aliases: $aliases,
            icon_svg: include_bytes!(concat!("../../assets/icons/langs/", $token, ".svg")),
            icon_svg_dark: Some(include_bytes!(concat!(
                "../../assets/icons/langs/",
                $token,
                "-dark.svg"
            ))),
        }
    };
}

pub const LANGS: &[LangSpec] = &[
    lang_entry!("python", "python", "PY", 0x3776ab, &["py", "python3"]),
    lang_entry!("rust", "rust", "RS", 0xde5833, &["rs"]),
    lang_entry!("typescript", "typescript", "TS", 0x3178c6, &["ts", "tsx"]),
    lang_entry!("javascript", "javascript", "JS", 0xd97706, &["js", "jsx", "mjs"]),
    lang_entry!("go", "go", "Go", 0x00add8, &["golang"]),
    lang_entry!("java", "java", "JV", 0xea580c, &["jsp"]),
    lang_entry!("c", "c", "C", 0x5c6bc0, &["h"]),
    lang_entry!("cpp", "c++", "C+", 0x00599c, &["cc", "cxx", "hpp", "cpp"]),
    lang_entry!("csharp", "c#", "C#", 0x7c3aed, &["cs", "dotnet"]),
    lang_entry!("bash", "bash", "$_", 0x16a34a, &["sh", "shell", "zsh", "ash"]),
    lang_entry!("powershell", "powershell", "PS", 0x2563eb, &["ps1", "pwsh"]),
    lang_entry!("sql", "sql", "DB", 0x7c3aed, &["mysql", "postgres", "sqlite"]),
    lang_entry!("spl", "logease spl", "LE", 0x193356, &["logease", "logease-spl", "logease_spl", "rizhiyi"], dark),
    lang_entry!("splunk", "splunk spl", "SP", 0xff6b2b, &["splunk-spl", "splunk_spl", "spl-splunk", "spl2"]),
    lang_entry!("json", "json", "{}", 0xca8a04, &["jsonc", "jsonl"]),
    lang_entry!("yaml", "yaml", "YM", 0xcb171e, &["yml"]),
    lang_entry!("toml", "toml", "[T]", 0x64748b, &["cfg"]),
    lang_entry!("xml", "xml", "<>", 0xea580c, &["svg", "plist"]),
    lang_entry!("html", "html", "H5", 0xe34f26, &["htm"]),
    lang_entry!("css", "css", "CS", 0x264de4, &[]),
    lang_entry!("scss", "scss", "SC", 0xcf649a, &["sass", "less"]),
    lang_entry!("markdown", "markdown", "MD", 0x475569, &["md"]),
    lang_entry!("mermaid", "mermaid", "MM", 0xec4899, &["mmd", "diagram", "flowchart"]),
    lang_entry!("excalidraw", "excalidraw", "WB", 0x006cca, &["whiteboard"]),
    lang_entry!("dockerfile", "dockerfile", "DK", 0x0db7ed, &["docker"]),
    lang_entry!("makefile", "makefile", "MK", 0x64748b, &["make", "mk"]),
    lang_entry!("cmake", "cmake", "CM", 0x064f8c, &[]),
    lang_entry!("nginx", "nginx", "NG", 0x009639, &["conf"]),
    lang_entry!("graphql", "graphql", "GQ", 0xe10098, &["gql"]),
    lang_entry!("protobuf", "protobuf", "PB", 0x4f46e5, &["proto"]),
    lang_entry!("kotlin", "kotlin", "KT", 0x7f52ff, &["kt", "kts"]),
    lang_entry!("swift", "swift", "SW", 0xf05138, &[]),
    lang_entry!("dart", "dart", "DT", 0x0175c2, &["flutter"]),
    lang_entry!("ruby", "ruby", "RB", 0xcc342d, &["rb"]),
    lang_entry!("php", "php", "PH", 0x777bb4, &[]),
    lang_entry!("perl", "perl", "PL", 0x39457e, &["pl", "pm"]),
    lang_entry!("lua", "lua", "LU", 0x2c2d72, &[]),
    lang_entry!("r", "r", "R", 0x276dc3, &[]),
    lang_entry!("scala", "scala", "SL", 0xdc322f, &[]),
    lang_entry!("haskell", "haskell", "HS", 0x5d4f85, &["hs"]),
    lang_entry!("elixir", "elixir", "EX", 0x6e4a7e, &["ex", "exs"]),
    lang_entry!("erlang", "erlang", "ER", 0xa90533, &["erl"]),
    lang_entry!("zig", "zig", "ZG", 0xf7a41d, &[]),
    lang_entry!("nix", "nix", "NX", 0x5277c3, &[]),
    lang_entry!("groovy", "groovy", "GV", 0x4298b8, &["gradle"]),
    lang_entry!("objectivec", "objective-c", "OC", 0x438eff, &["objc", "mm"]),
    lang_entry!("matlab", "matlab", "ML", 0xe16737, &[]),
    lang_entry!("fortran", "fortran", "FT", 0x734f96, &["f90", "f95"]),
    lang_entry!("assembly", "assembly", "AS", 0x64748b, &["asm", "nasm"]),
    lang_entry!("solidity", "solidity", "SO", 0x363636, &["sol"]),
    lang_entry!("tcl", "tcl", "TC", 0xe11d48, &[]),
    lang_entry!("tex", "tex", "TeX", 0x0284c7, &["latex", "math"]),
    lang_entry!("thrift", "thrift", "TH", 0x059669, &[]),
    lang_entry!("diff", "diff", "+-", 0x16a34a, &["patch"]),
    lang_entry!("http", "http", "HT", 0x0284c7, &["https"]),
    lang_entry!("ini", "ini", "IN", 0x64748b, &["properties", "dotenv", "env"]),
    lang_entry!("glsl", "glsl", "GL", 0x5586a4, &["wgsl", "hlsl"]),
    lang_entry!("verilog", "verilog", "VL", 0xb2b7f8, &["sv", "vhdl"]),
    lang_entry!("lisp", "lisp", "()", 0x3fb68b, &["scheme", "clojure", "elisp"]),
    lang_entry!("bat", "batch", "BT", 0x64748b, &["cmd", "dos"]),
    lang_entry!("text", "plain text", "TX", 0x64748b, &["plain", "plaintext", "txt"]),
];

fn rasterize_square_svg(svg_bytes: &[u8], px_size: u32) -> Option<Pixmap> {
    let tree = usvg::Tree::from_data(svg_bytes, &usvg::Options::default()).ok()?;
    let raw_w = tree.size().width().max(1.0);
    let raw_h = tree.size().height().max(1.0);
    let mut pixmap = Pixmap::new(px_size, px_size)?;
    let scale = (px_size as f32) / raw_w.max(raw_h);
    let dx = (px_size as f32 - raw_w * scale) * 0.5;
    let dy = (px_size as f32 - raw_h * scale) * 0.5;
    let tf = Transform::from_scale(scale, scale).post_translate(dx, dy);
    resvg::render(&tree, tf, &mut pixmap.as_mut());
    Some(pixmap)
}

/// 获取指定语言的原版彩色光栅图标（按需首次光栅化为 48×48 高清正方形纹理并全局复用）。
#[cfg(test)]
pub fn icon_render_image(spec: &'static LangSpec) -> Option<Arc<RenderImage>> {
    icon_render_image_for_theme(spec, false)
}

/// 按明暗主题获取指定语言的光栅图标；没有独立深色图标的语言在明暗模式下共享同一份缓存。
pub fn icon_render_image_for_theme(spec: &'static LangSpec, dark: bool) -> Option<Arc<RenderImage>> {
    type IconCache = Mutex<HashMap<(&'static str, bool), Option<Arc<RenderImage>>>>;
    static CACHE: OnceLock<IconCache> = OnceLock::new();
    let use_dark = dark && spec.icon_svg_dark.is_some();
    let key = (spec.token, use_dark);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(LANGS.len() + 2)));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&key)
    {
        return hit.clone();
    }
    let svg_bytes = if use_dark {
        spec.icon_svg_dark.unwrap_or(spec.icon_svg)
    } else {
        spec.icon_svg
    };
    let rendered = rasterize_square_svg(svg_bytes, ICON_RASTER_PX).and_then(|pixmap| {
        // tiny-skia 输出预乘 RGBA；反预乘并交换 R/B 通道得到 GPUI 所需的 BGRA
        let mut bgra = Vec::with_capacity((ICON_RASTER_PX as usize) * (ICON_RASTER_PX as usize) * 4);
        for pixel in pixmap.pixels() {
            let c = pixel.demultiply();
            bgra.extend_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
        }
        let img = RgbaImage::from_raw(ICON_RASTER_PX, ICON_RASTER_PX, bgra)?;
        Some(Arc::new(RenderImage::new(vec![Frame::new(img)])))
    });
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, rendered.clone());
    }
    rendered
}

/// 按语言标识或别名查找规格（优先精确匹配 token/label，其次匹配别名）；找不到时返回 None。
pub fn lookup(lang: &str) -> Option<&'static LangSpec> {
    let q = lang.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    LANGS
        .iter()
        .find(|spec| spec.token == q || spec.label == q)
        .or_else(|| {
            LANGS
                .iter()
                .find(|spec| spec.aliases.iter().any(|a| *a == q))
        })
}

/// 按输入前缀过滤语言列表：精确匹配 > token/label/别名开头匹配 > 包含匹配。
pub fn filter_languages(query: &str) -> Vec<&'static LangSpec> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return LANGS.iter().collect();
    }
    let mut ranked: Vec<(u8, usize, &'static LangSpec)> = Vec::new();
    for (idx, spec) in LANGS.iter().enumerate() {
        let rank = if spec.token == q || spec.label == q || spec.aliases.contains(&q.as_str()) {
            0
        } else if spec.token.starts_with(&q) || spec.label.starts_with(&q) {
            1
        } else if spec.aliases.iter().any(|a| a.starts_with(&q)) {
            2
        } else if spec.token.contains(&q)
            || spec.label.contains(&q)
            || spec.aliases.iter().any(|a| a.contains(&q))
        {
            3
        } else {
            continue;
        };
        ranked.push((rank, idx, spec));
    }
    ranked.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    ranked.into_iter().map(|(_, _, spec)| spec).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_languages_ranks_prefix_and_aliases() {
        let py = filter_languages("py");
        assert_eq!(py[0].token, "python");

        let t_matches = filter_languages("t");
        let tokens: Vec<&str> = t_matches.iter().map(|s| s.token).collect();
        assert!(tokens.contains(&"toml"));
        assert!(tokens.contains(&"tex"));
        assert!(tokens.contains(&"tcl"));
        assert!(tokens.contains(&"typescript"));

        let rs = filter_languages("rs");
        assert_eq!(rs[0].token, "rust");

        assert_eq!(lookup("yml").unwrap().token, "yaml");
        assert_eq!(lookup("ini").unwrap().token, "ini");
        assert_eq!(lookup("toml").unwrap().token, "toml");
        assert_eq!(lookup("spl").unwrap().token, "spl");
        assert_eq!(lookup("logease").unwrap().token, "spl");
        assert_eq!(lookup("logease-spl").unwrap().token, "spl");
        assert_eq!(lookup("logease_spl").unwrap().token, "spl");
        assert_eq!(lookup("splunk").unwrap().token, "splunk");
        assert_eq!(lookup("splunk-spl").unwrap().token, "splunk");
        assert_eq!(lookup("splunk_spl").unwrap().token, "splunk");

        let spl = filter_languages("spl");
        assert_eq!(spl[0].token, "spl");
        assert_eq!(spl[1].token, "splunk");
    }

    #[test]
    fn all_language_svgs_rasterize_to_visible_icons() {
        assert!(LANGS.len() >= 50);
        for spec in LANGS {
            for (variant, bytes) in std::iter::once(("light", spec.icon_svg))
                .chain(spec.icon_svg_dark.into_iter().map(|b| ("dark", b)))
            {
                let pixmap = rasterize_square_svg(bytes, 32)
                    .unwrap_or_else(|| panic!("failed to rasterize {variant} SVG for {}", spec.token));
                let visible_pixels = pixmap.pixels().iter().filter(|p| p.alpha() > 20).count();
                assert!(
                    visible_pixels >= 16,
                    "language icon {} ({variant}) rendered too few visible pixels ({visible_pixels})",
                    spec.token
                );
            }
        }
    }
}
