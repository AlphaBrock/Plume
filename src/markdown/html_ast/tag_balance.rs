//! 原始 HTML 片段里没闭合的标签，以及跨多个 Markdown 块的 `<details>` 的起止判断。

use super::{HtmlBlock, HtmlInline, has_visible_content, parse_html_block};
use super::dom::is_void_tag;

/// 扫描输入到 `</` 之前的 HTML 上下文，返回当前栈顶最近的未闭合 HTML 标签名（保持原大小写），
/// 用于在用户输入 `<font color="red"></` 时自动补全 `font>`。
/// 自动跳过注释 `<!--...-->`、行内反引号代码、自闭合标签 `<.../>` 以及全部 HTML5 空元素（`<br>`、`<img>`、`<hr>` 等）。
pub fn unclosed_html_tag_for_closing_slash(text_before_close_prefix: &str) -> Option<String> {
    net_unclosed_html_tags(text_before_close_prefix).pop()
}

/// 返回一段文本中尚未闭合的所有 HTML 标签栈（从外到内，保留原标签名大小写）。
pub fn net_unclosed_html_tags(input: &str) -> Vec<String> {
    let mut stack: Vec<String> = Vec::new();
    push_net_unclosed_html_tags(input, &mut stack);
    stack
}

/// 将一段文本中的 HTML 开闭标签增量压入/弹出已有栈（用于跨块查找前序未闭合 `<details>` / `<div>` 等）。
pub fn push_net_unclosed_html_tags(input: &str, stack: &mut Vec<String>) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_code_ticks = 0usize;

    while i < len {
        // 跳过 Markdown 行内反引号代码片段（如 `` `<div>` ``），避免把示例代码当成未闭合标签
        if bytes[i] == b'`' {
            let mut ticks = 0usize;
            while i + ticks < len && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            if in_code_ticks == 0 {
                in_code_ticks = ticks;
            } else if in_code_ticks == ticks {
                in_code_ticks = 0;
            }
            i += ticks;
            continue;
        }
        if in_code_ticks > 0 {
            i += 1;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // 跳过 HTML 注释 `<!-- ... -->`
        if input[i..].starts_with("<!--") {
            if let Some(end) = input[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        // 跳过 `<!...>` / `<?...>`
        if bytes.get(i + 1).is_some_and(|&b| b == b'!' || b == b'?') {
            if let Some(end) = input[i + 2..].find('>') {
                i += 2 + end + 1;
                continue;
            }
            break;
        }
        // 闭合标签 `</tag>`
        if bytes.get(i + 1) == Some(&b'/') {
            let mut j = i + 2;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let name_start = j;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':') {
                j += 1;
            }
            let close_name = &input[name_start..j];
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            if j < len {
                // 仅当闭合标签确实写完了 `>` 才弹出栈
                j += 1;
                if !close_name.is_empty()
                    && let Some(pos) = stack
                    .iter()
                    .rposition(|open| open.eq_ignore_ascii_case(close_name))
                {
                    stack.truncate(pos);
                }
            }
            i = j;
            continue;
        }
        // 开启标签 `<tag ...>`（必须闭合了 `>` 且不是自动链接 `<https://...>` / `<a@b.c>`）
        let mut j = i + 1;
        if j >= len || !bytes[j].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let name_start = j;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        let raw_name = &input[name_start..j];
        // 排除 `<https://...>` / `<mailto:...>` / `<user@host>` 等 Markdown 自动链接
        if j < len && matches!(bytes[j], b':' | b'@') {
            if let Some(end) = input[j..].find('>') {
                i = j + end + 1;
                continue;
            }
            i += 1;
            continue;
        }
        if j < len && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'>' | b'/') {
            i += 1;
            continue;
        }
        // 扫描到当前标签结束的 `>`（跳过属性引号）
        let mut quote: Option<u8> = None;
        let mut found_gt = false;
        let mut last_non_ws = 0u8;
        while j < len {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                found_gt = true;
                j += 1;
                break;
            } else if !b.is_ascii_whitespace() {
                last_non_ws = b;
            }
            j += 1;
        }
        if !found_gt {
            break;
        }
        let self_closing = last_non_ws == b'/';
        let lower = raw_name.to_ascii_lowercase();
        if !self_closing && !is_void_tag(&lower) {
            stack.push(raw_name.to_string());
        }
        i = j;
    }
}

/// 统计一段 HTML 源码中 `<details>` 开始标签与 `</details>` 结束标签的数量（跳过 HTML 注释，忽略大小写）。
pub fn details_tag_balance(html: &str) -> (usize, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut opens = 0usize;
    let mut closes = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // 跳过 HTML 注释 `<!-- ... -->`
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let mut j = i + 1;
        let is_close = if j < len && bytes[j] == b'/' {
            j += 1;
            true
        } else {
            false
        };
        let name_start = j;
        while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        let name = &html[name_start..j];
        if name.eq_ignore_ascii_case("details")
            && (j >= len || bytes[j].is_ascii_whitespace() || bytes[j] == b'>' || bytes[j] == b'/')
        {
            if is_close {
                closes += 1;
            } else {
                opens += 1;
            }
        }
        // 前进到当前标签的 `>`（跳过引号内字符）
        let mut quote: Option<u8> = None;
        while j < len {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                j += 1;
                break;
            }
            j += 1;
        }
        i = j;
    }
    (opens, closes)
}

/// 判断是否为跨块 `<details>` 的开始块（含未闭合 `<details>`，常用于包裹后续 Markdown 表格/代码块）。
pub fn is_multiblock_details_open(html: &str) -> bool {
    let (opens, closes) = details_tag_balance(html);
    opens > closes
}

/// 判断是否为跨块 `<details>` 的结束块（含未匹配 `</details>`）。
pub fn is_multiblock_details_close(html: &str) -> bool {
    let (opens, closes) = details_tag_balance(html);
    closes > opens
}

/// 判断是否为纯闭合 `</details>` 块（剥离 `</details>` 与空白/注释后无其它可见内容）。
pub fn is_pure_details_close(html: &str) -> bool {
    is_multiblock_details_close(html) && !has_visible_content(&parse_html_block(html))
}

/// 提取跨块 `<details>` 开始块的属性、`<summary>` 标题与同块内紧随的子内容。
pub fn parse_multiblock_details_open(
    html: &str,
) -> Option<(bool, Vec<HtmlInline>, Vec<HtmlBlock>)> {
    if !is_multiblock_details_open(html) {
        return None;
    }
    let blocks = parse_html_block(html);
    for block in blocks {
        if let HtmlBlock::Details {
            open,
            summary,
            children,
        } = block
        {
            return Some((open, summary, children));
        }
    }
    Some((false, Vec::new(), Vec::new()))
}
