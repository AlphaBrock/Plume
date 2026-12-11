//! Mermaid 源码轻量词法高亮（`syntect` / `two-face` 都没有 Mermaid 语法）：
//! 单遍逐行扫描、零依赖、不加载 `SyntaxSet`，产出与 syntect 路径相同的语义名区间，
//! 供代码块、源码模式围栏和 Mermaid 卡片编辑器共用。

use std::ops::Range;

/// 图表类型声明词（首个有效行）。
const DIAGRAM_KINDS: &[&str] = &[
    "flowchart", "graph", "sequenceDiagram", "classDiagram", "classDiagram-v2", "stateDiagram",
    "stateDiagram-v2", "erDiagram", "gantt", "pie", "journey", "gitGraph", "mindmap", "timeline",
    "quadrantChart", "requirementDiagram", "C4Context", "C4Container", "C4Component",
    "C4Dynamic", "C4Deployment", "sankey-beta", "xychart-beta", "block-beta", "packet-beta",
    "architecture-beta", "kanban", "radar-beta",
];

/// 语句关键字：只在行首（或紧跟图表类型声明，如 `pie title`）才算，
/// 甘特图 / 思维导图 / 旅程图里的自由文本不会被误染。
const STATEMENT_KEYWORDS: &[&str] = &[
    "subgraph", "end", "classDef", "class", "style", "linkStyle", "click", "direction",
    "participant", "actor", "note", "Note", "loop", "alt", "else", "opt", "par", "and",
    "rect", "critical", "break", "activate", "deactivate", "autonumber", "title", "section",
    "dateFormat", "axisFormat", "tickInterval", "excludes", "includes", "todayMarker", "state",
    "accTitle", "accDescr", "commit", "branch", "checkout", "merge", "cherry-pick", "showData",
    "box", "create", "destroy", "namespace", "x-axis", "y-axis", "line", "bar", "quadrant-1",
    "quadrant-2", "quadrant-3", "quadrant-4",
];

/// 行内关键字：只在特定语句里才算（`participant A as Alice`、`Note left of A`、`click A call f()`），
/// `title Plan of record` 这类标题里的同名单词保持正文。
fn is_inline_keyword(line_head: &str, word: &str) -> bool {
    match line_head {
        "note" | "Note" => matches!(word, "over" | "left" | "right" | "of"),
        "participant" | "actor" | "state" | "box" | "create" => word == "as",
        "click" => matches!(word, "call" | "href" | "callback"),
        _ => false,
    }
}

/// 方向常量：只跟在图表类型或 `direction` 后面。
const DIRECTIONS: &[&str] = &["LR", "RL", "TB", "TD", "BT"];

/// 后跟 `:` 时视为属性名的行首关键字（样式定义行）。
const STYLE_STATEMENTS: &[&str] = &["classDef", "style", "linkStyle"];

fn push(out: &mut Vec<(Range<usize>, &'static str)>, range: Range<usize>, name: &'static str) {
    if range.is_empty() {
        return;
    }
    match out.last_mut() {
        Some((last, last_name)) if last.end == range.start && *last_name == name => {
            last.end = range.end;
        }
        _ => out.push((range, name)),
    }
}

#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[inline]
fn is_link_byte(b: u8) -> bool {
    matches!(b, b'-' | b'=' | b'.' | b'<' | b'>' | b'~')
}

/// 节点形状的闭合符：`[` → `]`，`((` → `))`，`{{` → `}}`，`>` → `]` 等。
fn shape_close(line: &[u8], i: usize) -> Option<(usize, &'static [u8])> {
    let rest = &line[i..];
    let pairs: &[(&[u8], &[u8])] = &[
        (b"(((", b")))"),
        (b"[[", b"]]"),
        (b"[(", b")]"),
        (b"[/", b"/]"),
        (b"[\\", b"\\]"),
        (b"((", b"))"),
        (b"([", b"])"),
        (b"{{", b"}}"),
        (b"[", b"]"),
        (b"(", b")"),
        (b"{", b"}"),
        (b">", b"]"),
    ];
    pairs
        .iter()
        .find(|(open, _)| rest.starts_with(open))
        .map(|(open, close)| (open.len(), *close))
}

/// 解析 Mermaid 源码为有序不重叠的 `(字节区间, 语义名)` 列表。
pub(super) fn parse(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut line_start = 0usize;
    let mut seen_kind = false;
    let mut kind_is_git = false;
    // 时序 / 状态 / 旅程 / 时间线图里 `A->>B: 文本` 冒号后是消息文本
    let mut colon_text = false;

    while line_start < bytes.len() {
        let line_end = text[line_start..]
            .find('\n')
            .map_or(bytes.len(), |n| line_start + n);
        let line = &bytes[line_start..line_end];
        let trimmed_at = line.iter().position(|b| !b.is_ascii_whitespace());
        let Some(first) = trimmed_at else {
            line_start = line_end + 1;
            continue;
        };
        if line[first..].starts_with(b"%%") {
            push(&mut out, line_start + first..line_start + line.len(), "comment");
            line_start = line_end + 1;
            continue;
        }

        // 行首关键字决定后续标识符的含义（`classDef hot ...` 的 `hot` 是类名）
        let mut prev_word: &[u8] = b"";
        let mut prev_was_kind = false;
        let mut word_index = 0usize;
        let mut line_head: &str = "";
        let mut i = first;
        while i < line.len() {
            let b = line[i];
            let abs = line_start + i;
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            // 行尾注释
            if line[i..].starts_with(b"%%") {
                push(&mut out, abs..line_start + line.len(), "comment");
                break;
            }
            // 字符串
            if b == b'"' {
                let end = line[i + 1..]
                    .iter()
                    .position(|&c| c == b'"')
                    .map_or(line.len(), |n| i + 1 + n + 1);
                push(&mut out, abs..line_start + end, "string");
                i = end;
                continue;
            }
            // 连线标签 `|yes|`
            if b == b'|' {
                if let Some(n) = line[i + 1..].iter().position(|&c| c == b'|') {
                    push(&mut out, abs..abs + 1, "punctuation.bracket");
                    push(&mut out, abs + 1..abs + 1 + n, "string");
                    push(&mut out, abs + 1 + n..abs + 2 + n, "punctuation.bracket");
                    i += n + 2;
                    continue;
                }
                push(&mut out, abs..abs + 1, "operator");
                i += 1;
                continue;
            }
            // `:::className`
            if line[i..].starts_with(b":::") {
                push(&mut out, abs..abs + 3, "operator");
                let s = i + 3;
                let e = s + line[s..].iter().take_while(|&&c| is_ident_byte(c)).count();
                push(&mut out, line_start + s..line_start + e, "type");
                i = e;
                continue;
            }
            // 消息文本：冒号后到行尾
            if b == b':' && colon_text {
                push(&mut out, abs..abs + 1, "punctuation.delimiter");
                let s = i + 1;
                let s = s + line[s..].iter().take_while(|c| c.is_ascii_whitespace()).count();
                push(&mut out, line_start + s..line_start + line.len(), "string");
                break;
            }
            // 连线 / 箭头：`-->` `==>` `-.->` `->>` `--x` `--o` `<-->` `---`
            if is_link_byte(b) {
                let mut e = i + line[i..].iter().take_while(|&&c| is_link_byte(c)).count();
                if e - i >= 2 {
                    // `--x` / `--o` / `-x` / `-)` 端点
                    if e < line.len()
                        && matches!(line[e], b'x' | b'o' | b')')
                        && line.get(e + 1).is_none_or(|c| c.is_ascii_whitespace() || is_ident_byte(*c))
                        && line[e - 1] == b'-'
                    {
                        e += 1;
                    }
                    push(&mut out, abs..line_start + e, "operator");
                    i = e;
                    continue;
                }
            }
            // 节点形状：`A[文本]` `B{判断}` `C((圆))`，形状总是紧贴节点 id
            if let Some((open_len, close)) = (i > first && is_ident_byte(line[i - 1]))
                .then(|| shape_close(line, i))
                .flatten()
            {
                let body = i + open_len;
                let close_at = line[body..]
                    .windows(close.len())
                    .position(|w| w == close)
                    .map(|n| body + n);
                push(&mut out, abs..abs + open_len, "punctuation.bracket");
                match close_at {
                    Some(c) => {
                        // 形状内若是带引号的标签，交给字符串规则统一着色
                        push(&mut out, line_start + body..line_start + c, "string");
                        push(&mut out, line_start + c..line_start + c + close.len(), "punctuation.bracket");
                        i = c + close.len();
                    }
                    None => {
                        push(&mut out, line_start + body..line_start + line.len(), "string");
                        i = line.len();
                    }
                }
                continue;
            }
            // `#f96` 颜色
            if b == b'#' {
                let e = i + 1 + line[i + 1..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
                if e > i + 1 {
                    push(&mut out, abs..line_start + e, "number");
                    i = e;
                    continue;
                }
            }
            // 数字（含 `30d` `2024-01-01` 这类甘特图时长 / 日期）
            if b.is_ascii_digit() {
                let e = i + line[i..]
                    .iter()
                    .take_while(|&&c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-' || c == b'%')
                    .count();
                push(&mut out, abs..line_start + e, "number");
                i = e;
                continue;
            }
            // 标识符 / 关键字
            if is_ident_byte(b) && b != b'-' {
                // `-` 只在两侧都是字母数字时算进标识符（`stroke-width`、`x-axis`），
                // `A---B` `A--oB` `A-.->B` 的连线留给连线规则
                let mut e = i + 1;
                while e < line.len() {
                    let c = line[e];
                    if c == b'-' {
                        if line.get(e + 1).is_some_and(|n| n.is_ascii_alphanumeric()) && line[e - 1] != b'-' {
                            e += 1;
                            continue;
                        }
                        break;
                    }
                    if !is_ident_byte(c) {
                        break;
                    }
                    e += 1;
                }
                let word = &line[i..e];
                let word_str = std::str::from_utf8(word).unwrap_or("");
                let next_ws = line[e..].iter().copied().find(|c| !c.is_ascii_whitespace());
                let next = line.get(e).copied();
                let at_statement_head = word_index == 0 || (word_index == 1 && prev_was_kind);
                let name = if !seen_kind && DIAGRAM_KINDS.contains(&word_str) {
                    seen_kind = true;
                    kind_is_git = word_str == "gitGraph";
                    colon_text = matches!(
                        word_str,
                        "sequenceDiagram" | "stateDiagram" | "stateDiagram-v2" | "journey" | "timeline"
                    );
                    Some("keyword.storage")
                } else if (prev_was_kind || prev_word == b"direction") && DIRECTIONS.contains(&word_str) {
                    Some("constant")
                } else if matches!(word_str, "true" | "false") {
                    Some("constant")
                } else if at_statement_head && STATEMENT_KEYWORDS.contains(&word_str) {
                    if word_index == 0 {
                        line_head = word_str;
                    }
                    Some("keyword")
                } else if is_inline_keyword(line_head, word_str) {
                    Some("keyword")
                } else if matches!(prev_word, b"classDef" | b"class" | b"style" | b"state" | b"participant" | b"actor") {
                    Some("type")
                } else if next == Some(b':')
                    && (STYLE_STATEMENTS.contains(&line_head) || kind_is_git)
                {
                    // `fill:#f96` / `stroke-width:2px` / gitGraph `id:` `tag:` 这类属性
                    Some("property")
                } else if matches!(next_ws, Some(b'[' | b'(' | b'{' | b'>')) {
                    // 带形状的节点定义
                    Some("function")
                } else {
                    None
                };
                if let Some(name) = name {
                    push(&mut out, abs..line_start + e, name);
                }
                prev_was_kind = name == Some("keyword.storage");
                prev_word = word;
                word_index += 1;
                i = e;
                continue;
            }
            if matches!(b, b',' | b';' | b':') {
                push(&mut out, abs..abs + 1, "punctuation.delimiter");
                i += 1;
                continue;
            }
            // 其余字符（含多字节 UTF-8）原样跳过
            i += 1;
        }
        line_start = line_end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named<'a>(src: &'a str, spans: &[(Range<usize>, &'static str)]) -> Vec<(&'a str, &'static str)> {
        spans.iter().map(|(r, n)| (&src[r.clone()], *n)).collect()
    }

    #[test]
    fn flowchart_tokens() {
        let src = "flowchart LR\n  %% note\n  A[Start] -->|yes| B{Check?}\n  B -- no --> C((End))\n  classDef hot fill:#f96,stroke:#333\n  C:::hot\n";
        let t = named(src, &parse(src));
        for want in [
            ("flowchart", "keyword.storage"),
            ("LR", "constant"),
            ("%% note", "comment"),
            ("A", "function"),
            ("Start", "string"),
            ("-->", "operator"),
            ("yes", "string"),
            ("Check?", "string"),
            ("End", "string"),
            ("classDef", "keyword"),
            ("hot", "type"),
            ("fill", "property"),
            ("#f96", "number"),
            (":::", "operator"),
        ] {
            assert!(t.contains(&want), "missing {want:?} in {t:?}");
        }
        // 区间有序、不重叠、落在字符边界
        let mut prev = 0;
        for (r, _) in parse(src) {
            assert!(r.start >= prev && r.start < r.end && r.end <= src.len());
            prev = r.end;
        }
    }

    #[test]
    fn free_text_diagrams_do_not_light_up_ordinary_words() {
        let gantt = "gantt\n  title Plan of record\n  dateFormat YYYY-MM-DD\n  section Review and line up\n  Review of docs :a1, 2024-01-01, 30d\n";
        let t = named(gantt, &parse(gantt));
        assert!(t.contains(&("gantt", "keyword.storage")), "{t:?}");
        assert!(t.contains(&("title", "keyword")), "{t:?}");
        assert!(t.contains(&("section", "keyword")), "{t:?}");
        assert!(t.contains(&("30d", "number")), "{t:?}");
        for word in ["of", "and", "line", "docs", "Review", "Plan"] {
            assert!(!t.iter().any(|(w, _)| *w == word), "`{word}` must stay plain: {t:?}");
        }

        let pie = "pie title Pets adopted\n  \"Dogs\" : 386\n";
        let t = named(pie, &parse(pie));
        assert!(t.contains(&("title", "keyword")), "{t:?}");
        assert!(t.contains(&("\"Dogs\"", "string")), "{t:?}");
        assert!(t.contains(&("386", "number")), "{t:?}");

        let mindmap = "mindmap\n  root((ideas))\n    end of line\n    Tools as type\n";
        let t = named(mindmap, &parse(mindmap));
        assert!(t.contains(&("root", "function")), "{t:?}");
        for word in ["of", "line", "as", "type"] {
            assert!(!t.iter().any(|(w, _)| *w == word), "`{word}` must stay plain: {t:?}");
        }

        let journey = "journey\n  section Go to work\n  Make tea: 5: Me\n";
        let t = named(journey, &parse(journey));
        assert!(t.contains(&("section", "keyword")), "{t:?}");
        assert!(t.contains(&("5: Me", "string")), "{t:?}");

        let timeline = "timeline\n  title History\n  2002 : LinkedIn\n";
        let t = named(timeline, &parse(timeline));
        assert!(t.contains(&("2002", "number")), "{t:?}");
        assert!(t.contains(&("LinkedIn", "string")), "{t:?}");
    }

    #[test]
    fn links_are_not_swallowed_by_identifiers() {
        for (src, link) in [
            ("graph TD\nA---B\n", "---"),
            ("graph TD\nA--oB\n", "--o"),
            ("graph TD\nA-.->B\n", "-.->"),
            ("graph TD\nA==>B\n", "==>"),
        ] {
            let t = named(src, &parse(src));
            assert!(t.contains(&(link, "operator")), "{src:?}: {t:?}");
        }
        let src = "flowchart LR\n  classDef a stroke-width:2px\n";
        let t = named(src, &parse(src));
        assert!(t.contains(&("stroke-width", "property")), "{t:?}");
        assert!(t.contains(&("2px", "number")), "{t:?}");
    }

    #[test]
    fn sequence_message_text_and_utf8() {
        let src = "sequenceDiagram\n  participant 客户端\n  Alice->>Bob: 你好 \"x\"\n  Note over Alice: hi\n";
        let sp = parse(src);
        let t = named(src, &sp);
        assert!(t.contains(&("sequenceDiagram", "keyword.storage")), "{t:?}");
        assert!(t.contains(&("->>", "operator")), "{t:?}");
        assert!(t.contains(&("你好 \"x\"", "string")), "{t:?}");
        assert!(t.contains(&("over", "keyword")), "{t:?}");
        for (r, _) in sp {
            assert!(src.is_char_boundary(r.start) && src.is_char_boundary(r.end));
        }
    }
}
