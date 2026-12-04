//! 语言别名规范化与各语言词法规则表。

use crate::markdown::lang;

#[derive(Default)]
pub(super) struct Syntax {
    pub(super) line_comments: &'static [&'static str],
    pub(super) block_comment: Option<(&'static str, &'static str)>,
    pub(super) quotes: &'static str,
    pub(super) keywords: &'static [&'static str],
    pub(super) literals: &'static [&'static str],
    pub(super) builtins: &'static [&'static str],
    pub(super) types: &'static [&'static str],
    /// 后接标识符视为定义名（函数名、类型名等）。
    pub(super) defs: &'static [&'static str],
    /// `name!` 视为 Rust 宏。
    pub(super) bang_macros: bool,
    /// `$var` / `@var` 样式变量前缀。
    pub(super) sigil_vars: &'static str,
    /// 在双引号字符串内继续高亮 `$var` / `${var}`（Bash / PowerShell / PHP）。
    pub(super) interp_dq_vars: bool,
    /// 首字母大写标识符按类型着色（Ruby 等）。
    pub(super) caps_types: bool,
    pub(super) case_insensitive: bool,
    /// Python `f"…"` 前缀与三引号字符串。
    pub(super) py_strings: bool,
}

const C_LIKE_LITERALS: &[&str] = &[
    "true", "false", "null", "nullptr", "NULL", "undefined", "nil", "None", "True", "False",
];

/// 把围栏语言标识（含别名、大小写、信息串首词）规整为统一的小写 token（常见语言零堆分配）。
pub(super) fn canonical_lang(raw: &str) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    let first = raw.split_whitespace().next().unwrap_or("").trim();
    if first.is_empty() {
        return Cow::Borrowed("");
    }
    if let Some(spec) = lang::lookup(first) {
        return Cow::Borrowed(spec.token);
    }
    let lower = first.to_ascii_lowercase();
    match lower.as_str() {
        "c++" | "cxx" | "cc" | "hpp" => Cow::Borrowed("cpp"),
        "c#" | "cs" => Cow::Borrowed("csharp"),
        "rs" => Cow::Borrowed("rust"),
        "py" | "python3" => Cow::Borrowed("python"),
        "js" | "jsx" | "mjs" | "cjs" => Cow::Borrowed("javascript"),
        "ts" | "tsx" | "mts" | "cts" => Cow::Borrowed("typescript"),
        "sh" | "shell" | "zsh" | "ash" | "ksh" => Cow::Borrowed("bash"),
        "ps1" | "pwsh" => Cow::Borrowed("powershell"),
        "yml" => Cow::Borrowed("yaml"),
        "md" | "mdx" => Cow::Borrowed("markdown"),
        "htm" => Cow::Borrowed("html"),
        "plain" | "plaintext" | "txt" | "plain-text" => Cow::Borrowed("text"),
        _ => Cow::Owned(lower),
    }
}

pub(super) fn syntax_for(lang: &str) -> Option<Syntax> {
    let s = match lang {
        "rust" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"",
            keywords: &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
                "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "type", "unsafe", "use", "where", "while", "union",
                "macro_rules",
            ],
            literals: &["true", "false", "Some", "None", "Ok", "Err"],
            types: &[
                "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128",
                "usize", "f32", "f64", "str", "char", "bool", "Box", "Option", "Result", "String",
                "Vec", "Arc", "Rc", "HashMap", "HashSet", "BTreeMap", "BTreeSet", "Path",
                "PathBuf",
            ],
            defs: &["fn", "struct", "enum", "trait", "mod", "type", "union"],
            bang_macros: true,
            ..Default::default()
        },
        "javascript" | "typescript" | "coffeescript" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'`",
            keywords: &[
                "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
                "debugger", "default", "delete", "do", "else", "enum", "export", "extends",
                "finally", "for", "from", "function", "get", "if", "implements", "import", "in",
                "instanceof", "interface", "let", "new", "of", "private", "protected", "public",
                "readonly", "return", "set", "static", "super", "switch", "this", "throw", "try",
                "type", "typeof", "var", "void", "while", "with", "yield", "declare", "namespace",
                "abstract", "keyof", "satisfies",
            ],
            literals: &["true", "false", "null", "undefined", "NaN", "Infinity"],
            builtins: &[
                "console", "window", "document", "Math", "JSON", "Promise", "Object", "Array",
                "String", "Number", "Boolean", "Symbol", "Map", "Set", "Date", "Error", "RegExp",
                "require", "module", "exports", "parseInt", "parseFloat", "fetch", "setTimeout",
            ],
            types: &[
                "string", "number", "boolean", "any", "unknown", "never", "object", "bigint",
                "Record", "Partial", "Required", "Readonly", "Pick", "Omit",
            ],
            defs: &["function", "class", "interface"],
            ..Default::default()
        },
        "python" => Syntax {
            line_comments: &["#"],
            quotes: "\"'",
            keywords: &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "finally", "for", "from", "global", "if",
                "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
                "return", "try", "while", "with", "yield", "match", "case",
            ],
            literals: &["True", "False", "None"],
            builtins: &[
                "print", "len", "range", "int", "str", "float", "bool", "list", "dict", "set",
                "tuple", "open", "super", "isinstance", "enumerate", "zip", "map", "filter",
                "sorted", "sum", "min", "max", "abs", "type", "object", "self", "cls", "any",
                "all", "round", "repr", "format",
            ],
            defs: &["def", "class"],
            py_strings: true,
            ..Default::default()
        },
        "go" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'`",
            keywords: &[
                "break", "case", "chan", "const", "continue", "default", "defer", "else",
                "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map",
                "package", "range", "return", "select", "struct", "switch", "type", "var",
            ],
            literals: &["true", "false", "nil", "iota"],
            builtins: &[
                "append", "cap", "close", "copy", "delete", "len", "make", "new", "panic",
                "print", "println", "recover",
            ],
            types: &[
                "bool", "byte", "error", "float32", "float64", "int", "int8", "int16", "int32",
                "int64", "rune", "string", "uint", "uint8", "uint16", "uint32", "uint64",
                "uintptr", "any",
            ],
            defs: &["func"],
            ..Default::default()
        },
        "java" | "kotlin" | "csharp" | "c" | "cpp" | "objectivec" | "swift" | "dart" | "scala"
        | "groovy" | "solidity" | "glsl" | "protobuf" | "thrift" | "php" | "zig" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'",
            keywords: &[
                "abstract", "auto", "break", "case", "catch", "class", "const", "continue",
                "default", "delete", "do", "else", "enum", "explicit", "export", "extends",
                "extern", "final", "finally", "for", "fun", "func", "function", "goto", "if",
                "implements", "import", "include", "inline", "interface", "internal", "let",
                "namespace", "new", "object", "operator", "override", "package", "private",
                "protected", "public", "return", "sealed", "sizeof", "static", "struct",
                "switch", "template", "this", "throw", "throws", "try", "typedef", "typename",
                "union", "using", "val", "var", "virtual", "volatile", "while", "when", "yield",
                "async", "await", "guard", "in", "is", "as", "self", "super", "message",
                "service", "rpc", "returns", "contract", "pragma", "echo", "pub", "fn", "comptime",
                "defer", "errdefer",
            ],
            literals: C_LIKE_LITERALS,
            types: &[
                "int", "long", "short", "char", "float", "double", "void", "bool", "boolean",
                "byte", "unsigned", "signed", "string", "String", "Int", "Double", "Float",
                "Bool", "Unit", "size_t", "uint8_t", "uint32_t", "int32_t", "int64_t", "uint64_t",
                "vec2", "vec3", "vec4", "mat4", "int32", "int64", "uint32", "uint64", "usize",
                "u8", "u16", "u32", "u64", "i32", "i64", "f32", "f64",
            ],
            defs: &[
                "class", "struct", "interface", "enum", "fun", "func", "function", "fn",
                "message", "service", "contract",
            ],
            sigil_vars: if lang == "php" { "$" } else { "" },
            interp_dq_vars: lang == "php",
            ..Default::default()
        },
        "bash" | "powershell" | "dockerfile" | "makefile" | "cmake" | "nginx" | "perl" | "bat" => {
            Syntax {
                line_comments: if lang == "bat" { &["REM", "::"] } else { &["#"] },
                quotes: "\"'",
                keywords: &[
                    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done",
                    "case", "esac", "in", "function", "return", "local", "export", "select",
                    "FROM", "RUN", "CMD", "COPY", "ADD", "ENV", "ARG", "WORKDIR", "EXPOSE",
                    "ENTRYPOINT", "USER", "VOLUME", "LABEL", "sub", "my", "use", "param",
                    "foreach", "switch", "try", "catch", "finally",
                ],
                literals: &["true", "false", "$true", "$false", "$null"],
                builtins: &[
                    "echo", "cd", "ls", "cat", "grep", "sed", "awk", "rm", "cp", "mv", "mkdir",
                    "export", "source", "set", "unset", "printf", "read", "exit", "sudo", "chmod",
                    "chown", "git", "npm", "pnpm", "cargo", "curl", "wget", "date", "ss", "ps",
                    "top", "find", "xargs", "tar", "ssh", "scp", "docker", "kubectl", "systemctl",
                    "journalctl", "netstat", "lsof", "tail", "head", "wc", "sort", "uniq", "cut",
                    "tr", "tee", "kill", "pkill", "python", "python3", "node", "jq", "pwsh",
                ],
                sigil_vars: "$",
                interp_dq_vars: matches!(lang, "bash" | "powershell" | "perl"),
                ..Default::default()
            }
        }
        "sql" => Syntax {
            line_comments: &["--"],
            block_comment: Some(("/*", "*/")),
            quotes: "'\"`",
            keywords: &[
                "select", "from", "where", "and", "or", "not", "insert", "into", "values",
                "update", "set", "delete", "create", "table", "drop", "alter", "add", "index",
                "join", "left", "right", "inner", "outer", "on", "group", "by", "order", "having",
                "limit", "offset", "as", "distinct", "union", "all", "case", "when", "then",
                "else", "end", "in", "is", "like", "between", "exists", "primary", "key",
                "foreign", "references", "default", "asc", "desc", "with", "returning", "explain",
            ],
            literals: &["null", "true", "false"],
            builtins: &["count", "sum", "avg", "min", "max", "coalesce", "now", "concat"],
            types: &[
                "int", "integer", "varchar", "text", "char", "date", "datetime", "timestamp",
                "boolean", "decimal", "float", "bigint", "jsonb", "uuid",
            ],
            case_insensitive: true,
            ..Default::default()
        },
        "ruby" => Syntax {
            line_comments: &["#"],
            quotes: "\"'",
            keywords: &[
                "alias", "and", "begin", "break", "case", "class", "def", "defined?", "do",
                "else", "elsif", "end", "ensure", "for", "if", "in", "module", "next", "not",
                "or", "redo", "rescue", "retry", "return", "self", "super", "then", "undef",
                "unless", "until", "when", "while", "yield", "require", "attr_accessor",
            ],
            literals: &["true", "false", "nil"],
            builtins: &["puts", "print", "p"],
            defs: &["def", "class", "module"],
            sigil_vars: "@$",
            caps_types: true,
            ..Default::default()
        },
        "lua" => Syntax {
            line_comments: &["--"],
            quotes: "\"'",
            keywords: &[
                "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if",
                "in", "local", "not", "or", "repeat", "return", "then", "until", "while",
            ],
            literals: &["true", "false", "nil"],
            builtins: &[
                "print", "pairs", "ipairs", "require", "table", "string", "math", "type",
                "tostring", "tonumber",
            ],
            defs: &["function"],
            ..Default::default()
        },
        "r" | "matlab" | "haskell" | "erlang" | "elixir" | "lisp" | "fortran" | "verilog"
        | "graphql" | "nix" | "tcl" | "assembly" => Syntax {
            line_comments: match lang {
                "matlab" | "erlang" => &["%"],
                "haskell" => &["--"],
                "lisp" | "assembly" => &[";"],
                "fortran" => &["!"],
                "verilog" => &["//"],
                _ => &["#"],
            },
            quotes: "\"",
            keywords: &[
                "function", "end", "if", "else", "elseif", "for", "while", "return", "in", "do",
                "then", "module", "let", "where", "case", "of", "import", "begin", "procedure",
                "program", "var", "const", "type", "query", "mutation", "fragment", "entity",
                "architecture", "signal", "process", "always", "assign", "wire", "reg", "input",
                "output", "define", "lambda", "with", "rec", "inherit", "def", "defmodule", "proc",
            ],
            literals: &[
                "true", "false", "TRUE", "FALSE", "NULL", "nothing", "Nothing", "nil", "#t", "#f",
                "null",
            ],
            ..Default::default()
        },
        _ => return None,
    };
    Some(s)
}

