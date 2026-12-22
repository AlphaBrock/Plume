//! 宽容的 HTML 分词与 DOM 解析，以及字符实体解码。

use std::collections::HashMap;

// ============================================================================
// 阶段一：容错 HTML 词法与 DOM 树构建
// ============================================================================

#[derive(Clone, Debug)]
pub(crate) enum DomNode {
    Text(String),
    Element(DomElement),
}

#[derive(Clone, Debug)]
pub(crate) struct DomElement {
    pub(crate) tag: String,
    pub(crate) attrs: HashMap<String, String>,
    pub(crate) children: Vec<DomNode>,
}

pub(crate) fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn is_raw_ignored_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "noscript" | "template")
}

/// 标签最多嵌套这么多层，再往里的标签忽略、内容留在当前层：
/// 后面的处理和绘制都是逐层递归的，几千层的 HTML 会把栈用光、整个程序退出
const MAX_DOM_DEPTH: usize = 128;

pub(crate) fn parse_dom(input: &str) -> Vec<DomNode> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<DomElement> = vec![DomElement {
        tag: String::new(),
        attrs: HashMap::new(),
        children: Vec::new(),
    }];

    while i < len {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let raw = &input[start..i];
            if !raw.is_empty() {
                let decoded = decode_entities(raw);
                if let Some(top) = stack.last_mut() {
                    top.children.push(DomNode::Text(decoded));
                }
            }
            continue;
        }

        // 1. HTML 注释 `<!-- ... -->`
        if input[i..].starts_with("<!--") {
            if let Some(rel_end) = input[i + 4..].find("-->") {
                i = i + 4 + rel_end + 3;
            } else {
                break;
            }
            continue;
        }

        // 2. DOCTYPE / XML 处理指令 `<!...>` 或 `<?...>`
        if bytes.get(i + 1).is_some_and(|&b| b == b'!' || b == b'?') {
            if let Some(rel_end) = input[i + 2..].find('>') {
                i = i + 2 + rel_end + 1;
            } else {
                break;
            }
            continue;
        }

        // 3. 闭合标签 `</tag>`
        if bytes.get(i + 1) == Some(&b'/') {
            let mut j = i + 2;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let name_start = j;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':') {
                j += 1;
            }
            let tag_name = input[name_start..j].to_ascii_lowercase();
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            if j < len {
                j += 1;
            }
            i = j;

            if !tag_name.is_empty() {
                // 在栈中查找最近的同名开启标签（跳过第 0 层根容器），避免未闭合标签卡死整个栈
                if let Some(pos) = stack[1..].iter().rposition(|el| el.tag == tag_name) {
                    let target_idx = pos + 1;
                    while stack.len() > target_idx {
                        let finished = stack.pop().unwrap();
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(DomNode::Element(finished));
                        }
                    }
                }
            }
            continue;
        }

        // 4. 开启标签 `<tag ...>`
        let tag_raw_start = i;
        let Some((tag_name, mut attrs, self_closing, next_i)) = parse_open_tag(input, i) else {
            // 非法 `<`（例如数学比较 `a < b`），按普通文本保留
            if let Some(top) = stack.last_mut() {
                top.children.push(DomNode::Text("<".to_string()));
            }
            i += 1;
            continue;
        };
        i = next_i;

        // 跳过 `<script>` / `<style>` 内部原始内容
        if is_raw_ignored_tag(&tag_name) && !self_closing {
            let close_pat = format!("</{tag_name}");
            let rest = &input[i..];
            if let Some(rel) = find_ascii_ci(rest, &close_pat) {
                let after_close = i + rel + close_pat.len();
                if let Some(gt) = input[after_close..].find('>') {
                    i = after_close + gt + 1;
                } else {
                    i = len;
                }
            } else {
                i = len;
            }
            continue;
        }

        // 内联 `<svg ...>...</svg>` 整体捕获为原始矢量源码，直接交给图片光栅管线渲染
        if tag_name == "svg" {
            let raw_end = if self_closing {
                i
            } else if let Some(rel) = find_ascii_ci(&input[i..], "</svg") {
                let after = i + rel + 5;
                if let Some(gt) = input[after..].find('>') {
                    after + gt + 1
                } else {
                    len
                }
            } else {
                len
            };
            attrs.insert("__raw_svg".to_string(), input[tag_raw_start..raw_end].to_string());
            i = raw_end;
            let elem = DomElement {
                tag: tag_name,
                attrs,
                children: Vec::new(),
            };
            if let Some(top) = stack.last_mut() {
                top.children.push(DomNode::Element(elem));
            }
            continue;
        }

        // 容错自动闭合常见隐式兄弟标签（如 `<li>A<li>B`、`<dt>术语<dd>释义`、`<td>1<td>2`）
        auto_close_implicit_parent(&tag_name, &mut stack);

        let elem = DomElement {
            tag: tag_name.clone(),
            attrs,
            children: Vec::new(),
        };

        if self_closing || is_void_tag(&tag_name) {
            if let Some(top) = stack.last_mut() {
                top.children.push(DomNode::Element(elem));
            }
        } else if stack.len() < MAX_DOM_DEPTH {
            stack.push(elem);
        }
    }

    // 容错收拢所有未闭合标签
    while stack.len() > 1 {
        let finished = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(DomNode::Element(finished));
        }
    }
    stack.pop().map(|r| r.children).unwrap_or_default()
}

fn auto_close_implicit_parent(next_tag: &str, stack: &mut Vec<DomElement>) {
    while stack.len() > 1 {
        let should_pop = matches!(
            (stack.last().map(|e| e.tag.as_str()), next_tag),
            (Some("li"), "li")
            | (Some("dt"), "dt" | "dd")
            | (Some("dd"), "dt" | "dd")
            | (Some("td" | "th"), "td" | "th" | "tr")
            | (Some("tr"), "tr")
            | (Some("p"), "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "dl" | "table" | "blockquote" | "pre" | "hr" | "details")
        );
        if !should_pop {
            break;
        }
        let finished = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(DomNode::Element(finished));
        }
    }
}

pub(super) fn parse_open_tag(input: &str, start: usize) -> Option<(String, HashMap<String, String>, bool, usize)> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = start + 1; // 跳过 '<'
    if i >= len || !bytes[i].is_ascii_alphabetic() {
        return None;
    }
    let name_start = i;
    while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b':') {
        i += 1;
    }
    let tag_name = input[name_start..i].to_ascii_lowercase();
    let mut attrs = HashMap::new();
    let mut self_closing = false;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return Some((tag_name, attrs, self_closing, len));
        }
        if bytes[i] == b'>' {
            return Some((tag_name, attrs, self_closing, i + 1));
        }
        if bytes[i] == b'/' {
            if bytes.get(i + 1) == Some(&b'>') {
                return Some((tag_name, attrs, true, i + 2));
            }
            self_closing = true;
            i += 1;
            continue;
        }

        // 属性名
        let attr_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let attr_name = input[attr_start..i].to_ascii_lowercase();

        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let attr_val = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let raw = &input[val_start..i];
                if i < len && bytes[i] == quote {
                    i += 1;
                }
                decode_entities(raw)
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                        break;
                    }
                    i += 1;
                }
                decode_entities(&input[val_start..i])
            }
        } else {
            String::new()
        };

        attrs.insert(attr_name, attr_val);
    }

    Some((tag_name, attrs, self_closing, len))
}

pub(super) fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

/// 解码常见 HTML 命名实体与十进制/十六进制数字字符引用。
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut last = 0usize;

    while i < len {
        if bytes[i] == b'&' {
            // 实体长度上限设为 16 字节，避免遇到普通 URL query `&foo=bar` 时无意义扫描整段文本
            let search_end = (i + 16).min(len);
            if let Some(rel_semi) = bytes[i + 1..search_end].iter().position(|&b| b == b';') {
                let entity = &s[i + 1..i + 1 + rel_semi];
                if let Some(decoded) = decode_single_entity(entity) {
                    out.push_str(&s[last..i]);
                    out.push_str(&decoded);
                    i = i + 1 + rel_semi + 1;
                    last = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            num.parse::<u32>().ok()?
        };
        return char::from_u32(code).map(|c| c.to_string());
    }
    let ch = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "middot" => "·",
        "bull" => "•",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "laquo" => "«",
        "raquo" => "»",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "times" => "×",
        "divide" => "÷",
        "plusmn" => "±",
        "deg" => "°",
        "sect" => "§",
        "rarr" => "→",
        "larr" => "←",
        "uarr" => "↑",
        "darr" => "↓",
        "ne" => "≠",
        "le" => "≤",
        "ge" => "≥",
        _ => return None,
    };
    Some(ch.to_string())
}
