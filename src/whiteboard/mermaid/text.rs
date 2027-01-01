//! Mermaid 的配置头和文字：换行、实体、泛型写法、标注。

use crate::whiteboard::core::tex::{Piece, pieces, readable};

// ---- 配置与文字 ----

/// 配置里某一项的值：'key': 'value'、"key": value、key: value 都认。
pub(crate) fn setting(config: &str, key: &str) -> Option<String> {
    let rest = &config[config.find(key)? + key.len()..];
    let rest = rest.trim_start_matches(['"', '\'']).trim_start().strip_prefix(':')?.trim_start();
    let quoted = rest.starts_with(['"', '\'']);
    let rest = rest.trim_start_matches(['"', '\'']);
    let end = if quoted { rest.find(['"', '\''])? } else { rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len()) };
    Some(rest[..end].trim().to_string())
}

/// 把配置从正文里拿出来：开头 --- 包着的 front matter，和 %%{init: ...}%% 指令（可以写成好几行）。
/// 返回（正文，配置原文）。
pub(crate) fn split_config(source: &str) -> (String, String) {
    let lines: Vec<&str> = source.lines().collect();
    let mut front = None;
    if let Some(first) = lines.iter().position(|line| !line.trim().is_empty())
        && lines[first].trim() == "---"
        && let Some(end) = lines[first + 1..].iter().position(|line| line.trim() == "---")
    {
        front = Some(first..=first + 1 + end);
    }
    let (mut body, mut config) = (String::new(), String::new());
    let mut directive = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let configured = front.as_ref().is_some_and(|range| range.contains(&index));
        if configured || directive || trimmed.starts_with("%%{") {
            if !configured {
                directive = !trimmed.ends_with("}%%");
            }
            config.push_str(line);
            config.push('\n');
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    (body, config)
}

/// <br>、<br/>、<BR /> 这些写法换成换行，换行两边的空格去掉。
fn line_breaks(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        result.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let after = tail
            .get(..2)
            .filter(|name| name.eq_ignore_ascii_case("br"))
            .map(|_| tail[2..].trim_start())
            .map(|tag| tag.strip_prefix('/').unwrap_or(tag).trim_start())
            .and_then(|tag| tag.strip_prefix('>'));
        match after {
            Some(after) => {
                result.truncate(result.trim_end_matches(' ').len());
                result.push('\n');
                rest = after.trim_start_matches(' ');
            }
            None => {
                result.push('<');
                rest = tail;
            }
        }
    }
    result.push_str(rest);
    result
}

/// 图里写的字变成画布上的字：`\n` 和 <br> 是换行，Markdown 字符串（"`**粗体**`"）去掉记号，
/// Mermaid 的实体（#quot;、#35;）还原成字符，简单的公式（`$H \times W$`）换成普通字符。
pub(super) fn plain(text: &str) -> String {
    readable(&with_math(text))
}

/// 同 [`plain`]，公式照原样留着，由画节点的地方排版。
pub(super) fn with_math(text: &str) -> String {
    let text = text.trim();
    let (text, markdown) = match text.strip_prefix('`').and_then(|inner| inner.strip_suffix('`')) {
        Some(inner) => (inner, true),
        None => (text, false),
    };
    let mut out = String::with_capacity(text.len());
    for piece in pieces(text) {
        match piece {
            Piece::Words(words) => {
                let words = if markdown { words.replace("**", "").replace("__", "") } else { words.to_string() };
                out.push_str(&line_breaks(&entities(&words.replace("\\n", "\n"))));
            }
            // 公式里的 \nabla、\nu 不是换行
            Piece::Math(math) => {
                out.push('$');
                out.push_str(&math.replace('\n', " "));
                out.push('$');
            }
        }
    }
    out.lines().map(str::trim).collect::<Vec<_>>().join("\n")
}

/// Mermaid 的实体写法还原成字符：#quot; #amp; #lt; #gt; #35; #x2665; 这些。认不出的原样留着。
pub(super) fn entities(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('#') {
        result.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let decoded = tail.find(';').filter(|end| *end <= 8).and_then(|end| {
            let name = &tail[..end];
            let character = match name {
                "quot" => Some('"'),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "nbsp" => Some('\u{a0}'),
                _ => match name.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok().and_then(char::from_u32),
                    None => name.parse::<u32>().ok().and_then(char::from_u32),
                },
            };
            character.map(|character| (character, end))
        });
        match decoded {
            Some((character, end)) => {
                result.push(character);
                rest = &tail[end + 1..];
            }
            None => {
                result.push('#');
                rest = tail;
            }
        }
    }
    result.push_str(rest);
    result
}

/// 类型参数 `List~int~` 写成 `List<int>`，里层的先换。
pub(super) fn generics(text: &str) -> String {
    let mut text = text.to_string();
    loop {
        let tildes: Vec<usize> = text.match_indices('~').map(|(at, _)| at).collect();
        let Some((open, close)) = tildes.windows(2).filter(|pair| pair[1] > pair[0] + 1).map(|pair| (pair[0], pair[1])).next_back() else {
            return text;
        };
        text = format!("{}<{}>{}", &text[..open], &text[open + 1..close], &text[close + 1..]);
    }
}

/// 类的注解：«interface»、<<abstract>> 这样的一行。
pub(super) fn is_annotation(line: &str) -> bool {
    let line = line.trim();
    (line.starts_with("<<") && line.ends_with(">>")) || (line.starts_with('«') && line.ends_with('»'))
}
