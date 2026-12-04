//! 代码块语言目录与模糊匹配（供输入 ```` ``` ```` 实时下拉补全与代码块语言选择器共用）。

#[derive(Clone, Copy, Debug)]
pub struct LangSpec {
    /// 写入 Markdown 围栏的标准语言标识（如 `python`、`rust`、`toml`）
    pub token: &'static str,
    /// 列表中展示的名称
    pub label: &'static str,
    /// 1~3 字符彩色徽章文字，模拟专业编辑器语言图标
    pub badge: &'static str,
    /// 语言品牌色（RRGGBB）
    pub color: u32,
    /// 常用别名与扩展名，用于前缀/包含匹配
    pub aliases: &'static [&'static str],
}

pub const LANGS: &[LangSpec] = &[
    LangSpec { token: "python", label: "python", badge: "PY", color: 0x3776ab, aliases: &["py", "python3"] },
    LangSpec { token: "rust", label: "rust", badge: "RS", color: 0xde5833, aliases: &["rs"] },
    LangSpec { token: "typescript", label: "typescript", badge: "TS", color: 0x3178c6, aliases: &["ts", "tsx"] },
    LangSpec { token: "javascript", label: "javascript", badge: "JS", color: 0xd97706, aliases: &["js", "jsx", "mjs"] },
    LangSpec { token: "go", label: "go", badge: "Go", color: 0x00add8, aliases: &["golang"] },
    LangSpec { token: "java", label: "java", badge: "JV", color: 0xea580c, aliases: &["jsp"] },
    LangSpec { token: "c", label: "c", badge: "C", color: 0x5c6bc0, aliases: &["h"] },
    LangSpec { token: "cpp", label: "c++", badge: "C+", color: 0x00599c, aliases: &["cc", "cxx", "hpp", "cpp"] },
    LangSpec { token: "csharp", label: "c#", badge: "C#", color: 0x7c3aed, aliases: &["cs", "dotnet"] },
    LangSpec { token: "bash", label: "bash", badge: "$_", color: 0x16a34a, aliases: &["sh", "shell", "zsh", "ash"] },
    LangSpec { token: "powershell", label: "powershell", badge: "PS", color: 0x2563eb, aliases: &["ps1", "pwsh"] },
    LangSpec { token: "sql", label: "sql", badge: "DB", color: 0x7c3aed, aliases: &["mysql", "postgres", "sqlite"] },
    LangSpec { token: "json", label: "json", badge: "{}", color: 0xca8a04, aliases: &["jsonc", "jsonl"] },
    LangSpec { token: "yaml", label: "yaml", badge: "YM", color: 0xcb171e, aliases: &["yml"] },
    LangSpec { token: "toml", label: "toml", badge: "[T]", color: 0x64748b, aliases: &["ini", "cfg"] },
    LangSpec { token: "xml", label: "xml", badge: "<>", color: 0xea580c, aliases: &["svg", "plist"] },
    LangSpec { token: "html", label: "html", badge: "H5", color: 0xe34f26, aliases: &["htm"] },
    LangSpec { token: "css", label: "css", badge: "CS", color: 0x264de4, aliases: &[] },
    LangSpec { token: "scss", label: "scss", badge: "SC", color: 0xcf649a, aliases: &["sass", "less"] },
    LangSpec { token: "markdown", label: "markdown", badge: "MD", color: 0x475569, aliases: &["md"] },
    LangSpec { token: "mermaid", label: "mermaid", badge: "MM", color: 0xec4899, aliases: &["mmd", "diagram", "flowchart"] },
    LangSpec { token: "dockerfile", label: "dockerfile", badge: "DK", color: 0x0db7ed, aliases: &["docker"] },
    LangSpec { token: "makefile", label: "makefile", badge: "MK", color: 0x64748b, aliases: &["make", "mk"] },
    LangSpec { token: "cmake", label: "cmake", badge: "CM", color: 0x064f8c, aliases: &[] },
    LangSpec { token: "nginx", label: "nginx", badge: "NG", color: 0x009639, aliases: &["conf"] },
    LangSpec { token: "graphql", label: "graphql", badge: "GQ", color: 0xe10098, aliases: &["gql"] },
    LangSpec { token: "protobuf", label: "protobuf", badge: "PB", color: 0x4f46e5, aliases: &["proto"] },
    LangSpec { token: "kotlin", label: "kotlin", badge: "KT", color: 0x7f52ff, aliases: &["kt", "kts"] },
    LangSpec { token: "swift", label: "swift", badge: "SW", color: 0xf05138, aliases: &[] },
    LangSpec { token: "dart", label: "dart", badge: "DT", color: 0x0175c2, aliases: &["flutter"] },
    LangSpec { token: "ruby", label: "ruby", badge: "RB", color: 0xcc342d, aliases: &["rb"] },
    LangSpec { token: "php", label: "php", badge: "PH", color: 0x777bb4, aliases: &[] },
    LangSpec { token: "perl", label: "perl", badge: "PL", color: 0x39457e, aliases: &["pl", "pm"] },
    LangSpec { token: "lua", label: "lua", badge: "LU", color: 0x2c2d72, aliases: &[] },
    LangSpec { token: "r", label: "r", badge: "R", color: 0x276dc3, aliases: &[] },
    LangSpec { token: "scala", label: "scala", badge: "SL", color: 0xdc322f, aliases: &[] },
    LangSpec { token: "haskell", label: "haskell", badge: "HS", color: 0x5d4f85, aliases: &["hs"] },
    LangSpec { token: "elixir", label: "elixir", badge: "EX", color: 0x6e4a7e, aliases: &["ex", "exs"] },
    LangSpec { token: "erlang", label: "erlang", badge: "ER", color: 0xa90533, aliases: &["erl"] },
    LangSpec { token: "zig", label: "zig", badge: "ZG", color: 0xf7a41d, aliases: &[] },
    LangSpec { token: "nix", label: "nix", badge: "NX", color: 0x5277c3, aliases: &[] },
    LangSpec { token: "groovy", label: "groovy", badge: "GV", color: 0x4298b8, aliases: &["gradle"] },
    LangSpec { token: "objectivec", label: "objective-c", badge: "OC", color: 0x438eff, aliases: &["objc", "mm"] },
    LangSpec { token: "matlab", label: "matlab", badge: "ML", color: 0xe16737, aliases: &[] },
    LangSpec { token: "fortran", label: "fortran", badge: "FT", color: 0x734f96, aliases: &["f90", "f95"] },
    LangSpec { token: "assembly", label: "assembly", badge: "AS", color: 0x64748b, aliases: &["asm", "nasm"] },
    LangSpec { token: "solidity", label: "solidity", badge: "SO", color: 0x363636, aliases: &["sol"] },
    LangSpec { token: "tcl", label: "tcl", badge: "TC", color: 0xe11d48, aliases: &[] },
    LangSpec { token: "tex", label: "tex", badge: "TeX", color: 0x0284c7, aliases: &["latex", "math"] },
    LangSpec { token: "thrift", label: "thrift", badge: "TH", color: 0x059669, aliases: &[] },
    LangSpec { token: "diff", label: "diff", badge: "+-", color: 0x16a34a, aliases: &["patch"] },
    LangSpec { token: "http", label: "http", badge: "HT", color: 0x0284c7, aliases: &["https"] },
    LangSpec { token: "ini", label: "ini", badge: "IN", color: 0x64748b, aliases: &["properties", "dotenv", "env"] },
    LangSpec { token: "glsl", label: "glsl", badge: "GL", color: 0x5586a4, aliases: &["wgsl", "hlsl"] },
    LangSpec { token: "verilog", label: "verilog", badge: "VL", color: 0xb2b7f8, aliases: &["sv", "vhdl"] },
    LangSpec { token: "lisp", label: "lisp", badge: "()", color: 0x3fb68b, aliases: &["scheme", "clojure", "elisp"] },
    LangSpec { token: "bat", label: "batch", badge: "BT", color: 0x64748b, aliases: &["cmd", "dos"] },
    LangSpec { token: "text", label: "plain text", badge: "TX", color: 0x64748b, aliases: &["plain", "plaintext", "txt"] },
];

/// 按语言标识或别名查找规格；找不到时返回 None。
pub fn lookup(lang: &str) -> Option<&'static LangSpec> {
    let q = lang.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    LANGS.iter().find(|spec| {
        spec.token == q
            || spec.label == q
            || spec.aliases.iter().any(|a| *a == q)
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
    }
}
