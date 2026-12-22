//! 轻量级纯 Rust HTML 片段解析器：将 Markdown 中的 `HtmlBlock`（如居中标题、徽章行、下载按钮、
//! `<picture>` 暗色适配图、`<details>` 折叠块、HTML 表格与列表等）无损降低为语义化渲染树，
//! 供编辑器所见即所得视图直接以原生 GPUI 元素渲染（同时保留原 HTML 源码 100% 字节无损往返）。

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HtmlAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HtmlDim {
    Px(f32),
    Percent(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct HtmlImg {
    pub src: String,
    pub alt: String,
    pub width: Option<HtmlDim>,
    pub height: Option<HtmlDim>,
    pub dark_src: Option<String>,
    pub light_src: Option<String>,
}

impl HtmlImg {
    /// 按当前主题选择最终展示的图片地址（支持 `<picture><source media="(prefers-color-scheme: ...)">`）。
    pub fn effective_src(&self, dark: bool) -> &str {
        if dark {
            self.dark_src
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.src)
        } else {
            self.light_src
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.src)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HtmlTextStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub kbd: bool,
    pub mark: bool,
    pub small: bool,
    pub big: bool,
    pub sup: bool,
    pub sub: bool,
    /// 前景文字颜色（RGBA，支持 `<font color="...">` 与 `style="color: ..."`）
    pub color: Option<[u8; 4]>,
    /// 文字背景色（RGBA，支持 `style="background-color: ..."` / `background: ...`）
    pub bg_color: Option<[u8; 4]>,
    /// 显式字号（单位 0.1px，如 `180` = `18.0px`；用 `u16` 保持 `Eq`）
    pub font_size_x10: Option<u16>,
    /// `<abbr title="...">` 悬停解释提示
    pub abbr_title: Option<String>,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HtmlInline {
    Text { text: String, style: HtmlTextStyle },
    Image { img: HtmlImg, link: Option<String> },
    Break,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HtmlTableCell {
    pub header: bool,
    pub align: HtmlAlign,
    pub colspan: usize,
    pub bg_color: Option<[u8; 4]>,
    pub inlines: Vec<HtmlInline>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtmlMediaKind {
    Audio,
    Iframe,
    Embed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HtmlBlock {
    Heading {
        level: u8,
        align: HtmlAlign,
        inlines: Vec<HtmlInline>,
    },
    Paragraph {
        align: HtmlAlign,
        inlines: Vec<HtmlInline>,
    },
    Container {
        align: HtmlAlign,
        bg_color: Option<[u8; 4]>,
        border_color: Option<[u8; 4]>,
        children: Vec<HtmlBlock>,
    },
    Blockquote {
        children: Vec<HtmlBlock>,
    },
    Details {
        open: bool,
        summary: Vec<HtmlInline>,
        children: Vec<HtmlBlock>,
    },
    List {
        ordered: bool,
        items: Vec<Vec<HtmlBlock>>,
    },
    DefinitionList {
        items: Vec<(Vec<HtmlInline>, Vec<HtmlBlock>)>,
    },
    Table {
        caption: Option<Vec<HtmlInline>>,
        rows: Vec<Vec<HtmlTableCell>>,
    },
    Pre {
        code: String,
    },
    Progress {
        value: f32,
        max: f32,
        label: String,
    },
    MediaLink {
        kind: HtmlMediaKind,
        src: String,
        title: String,
    },
    HorizontalRule,
}

/// 将一段 HTML 块源码解析为可供 WYSIWYG 渲染的语义块树。
/// 对任意不完整或容错 HTML 均保证安全不 panic。
pub fn parse_html_block(html: &str) -> Vec<HtmlBlock> {
    let dom = parse_dom(html);
    lower_blocks(&dom, HtmlAlign::Left, &HtmlTextStyle::default())
}

/// 解析单个原始 HTML 开始标签（如 `<font color="red" size="5">` 或 `<span style="color:#2563eb; background:#eff6ff">`）
/// 中的样式属性，供行内 Markdown 解析器与块级 HTML 解析器共用一套完整的颜色/样式引擎。
pub fn parse_inline_open_tag_style(tag: &str, raw_open_tag: &str) -> HtmlTextStyle {
    let mut style = HtmlTextStyle::default();
    if let Some((parsed_tag, attrs, _, _)) = parse_open_tag(raw_open_tag, 0) {
        let t = if parsed_tag.is_empty() { tag } else { parsed_tag.as_str() };
        apply_tag_semantic_style(t, &attrs, &mut style);
    } else {
        apply_tag_semantic_style(tag, &HashMap::new(), &mut style);
    }
    style
}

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

/// 将 RGBA 颜色转换为大写 6 位十六进制（如 `[255, 0, 0, 255]` → `"FF0000"`），供 Word OOXML 导出使用。
pub fn rgba_to_hex6(rgba: [u8; 4]) -> String {
    format!("{:02X}{:02X}{:02X}", rgba[0], rgba[1], rgba[2])
}

/// 解析 HTML/CSS 颜色值：支持 `#RGB`、`#RGBA`、`#RRGGBB`、`#RRGGBBAA`、`rgb()`、`rgba()`、
/// `hsl()`、`hsla()` 以及全部 148 个 W3C CSS3 命名色与 `transparent`（`allow_bare_hex` 用于兼容 `<font color="ff0000">`）。
pub fn parse_css_color(raw: &str) -> Option<[u8; 4]> {
    parse_color_impl(raw, false)
}

pub fn parse_html_color(raw: &str) -> Option<[u8; 4]> {
    parse_color_impl(raw, true)
}

fn parse_color_impl(raw: &str, allow_bare_hex: bool) -> Option<[u8; 4]> {
    let s = raw.trim().trim_end_matches("!important").trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some([0, 0, 0, 0]);
    }
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_rgb_func(inner);
    }
    if let Some(inner) = lower
        .strip_prefix("hsla(")
        .or_else(|| lower.strip_prefix("hsl("))
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_hsl_func(inner);
    }
    if let Some(rgb) = lookup_named_css_color(&lower) {
        return Some([
            ((rgb >> 16) & 0xFF) as u8,
            ((rgb >> 8) & 0xFF) as u8,
            (rgb & 0xFF) as u8,
            255,
        ]);
    }
    if allow_bare_hex && (s.len() == 6 || s.len() == 3) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return parse_hex_color(s);
    }
    None
}

fn parse_hex_color(hex: &str) -> Option<[u8; 4]> {
    let b = hex.as_bytes();
    let h = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let pair = |a: u8, c: u8| -> Option<u8> { Some((h(a)? << 4) | h(c)?) };
    match b.len() {
        3 => Some([pair(b[0], b[0])?, pair(b[1], b[1])?, pair(b[2], b[2])?, 255]),
        4 => Some([
            pair(b[0], b[0])?,
            pair(b[1], b[1])?,
            pair(b[2], b[2])?,
            pair(b[3], b[3])?,
        ]),
        6 => Some([pair(b[0], b[1])?, pair(b[2], b[3])?, pair(b[4], b[5])?, 255]),
        8 => Some([
            pair(b[0], b[1])?,
            pair(b[2], b[3])?,
            pair(b[4], b[5])?,
            pair(b[6], b[7])?,
        ]),
        _ => None,
    }
}

fn parse_rgb_func(inner: &str) -> Option<[u8; 4]> {
    let normalized = inner.replace(['/', ','], " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() < 3 {
        return None;
    }
    let ch = |tok: &str| -> Option<u8> {
        if let Some(pct) = tok.strip_suffix('%') {
            let v = pct.parse::<f32>().ok()?.clamp(0.0, 100.0);
            Some((v * 2.55).round() as u8)
        } else {
            Some(tok.parse::<f32>().ok()?.clamp(0.0, 255.0).round() as u8)
        }
    };
    let a = if let Some(a_tok) = parts.get(3) {
        if let Some(pct) = a_tok.strip_suffix('%') {
            (pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
        } else {
            (a_tok.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    } else {
        255
    };
    Some([ch(parts[0])?, ch(parts[1])?, ch(parts[2])?, a])
}

fn parse_hsl_func(inner: &str) -> Option<[u8; 4]> {
    let normalized = inner.replace(['/', ','], " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() < 3 {
        return None;
    }
    let h_raw = parts[0]
        .strip_suffix("deg")
        .unwrap_or(parts[0])
        .parse::<f32>()
        .ok()?;
    let h = ((h_raw % 360.0) + 360.0) % 360.0 / 360.0;
    let s = parts[1].strip_suffix('%')?.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
    let l = parts[2].strip_suffix('%')?.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
    let a = if let Some(a_tok) = parts.get(3) {
        if let Some(pct) = a_tok.strip_suffix('%') {
            (pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
        } else {
            (a_tok.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    } else {
        255
    };
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let hue2rgb = |mut t: f32| -> f32 {
            if t < 0.0 { t += 1.0; }
            if t > 1.0 { t -= 1.0; }
            if t < 1.0 / 6.0 { return p + (q - p) * 6.0 * t; }
            if t < 0.5 { return q; }
            if t < 2.0 / 3.0 { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
            p
        };
        (hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
    };
    Some([
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
        a,
    ])
}

/// 全部 148 个标准 W3C CSS3 命名色（严格按字母升序排列，供二分查找 O(log N)）。
const CSS_NAMED_COLORS: &[(&str, u32)] = &[
    ("aliceblue", 0xF0F8FF), ("antiquewhite", 0xFAEBD7), ("aqua", 0x00FFFF),
    ("aquamarine", 0x7FFFD4), ("azure", 0xF0FFFF), ("beige", 0xF5F5DC),
    ("bisque", 0xFFE4C4), ("black", 0x000000), ("blanchedalmond", 0xFFEBCD),
    ("blue", 0x0000FF), ("blueviolet", 0x8A2BE2), ("brown", 0xA52A2A),
    ("burlywood", 0xDEB887), ("cadetblue", 0x5F9EA0), ("chartreuse", 0x7FFF00),
    ("chocolate", 0xD2691E), ("coral", 0xFF7F50), ("cornflowerblue", 0x6495ED),
    ("cornsilk", 0xFFF8DC), ("crimson", 0xDC143C), ("cyan", 0x00FFFF),
    ("darkblue", 0x00008B), ("darkcyan", 0x008B8B), ("darkgoldenrod", 0xB8860B),
    ("darkgray", 0xA9A9A9), ("darkgreen", 0x006400), ("darkgrey", 0xA9A9A9),
    ("darkkhaki", 0xBDB76B), ("darkmagenta", 0x8B008B), ("darkolivegreen", 0x556B2F),
    ("darkorange", 0xFF8C00), ("darkorchid", 0x9932CC), ("darkred", 0x8B0000),
    ("darksalmon", 0xE9967A), ("darkseagreen", 0x8FBC8F), ("darkslateblue", 0x483D8B),
    ("darkslategray", 0x2F4F4F), ("darkslategrey", 0x2F4F4F), ("darkturquoise", 0x00CED1),
    ("darkviolet", 0x9400D3), ("deeppink", 0xFF1493), ("deepskyblue", 0x00BFFF),
    ("dimgray", 0x696969), ("dimgrey", 0x696969), ("dodgerblue", 0x1E90FF),
    ("firebrick", 0xB22222), ("floralwhite", 0xFFFAF0), ("forestgreen", 0x228B22),
    ("fuchsia", 0xFF00FF), ("gainsboro", 0xDCDCDC), ("ghostwhite", 0xF8F8FF),
    ("gold", 0xFFD700), ("goldenrod", 0xDAA520), ("gray", 0x808080),
    ("green", 0x008000), ("greenyellow", 0xADFF2F), ("grey", 0x808080),
    ("honeydew", 0xF0FFF0), ("hotpink", 0xFF69B4), ("indianred", 0xCD5C5C),
    ("indigo", 0x4B0082), ("ivory", 0xFFFFF0), ("khaki", 0xF0E68C),
    ("lavender", 0xE6E6FA), ("lavenderblush", 0xFFF0F5), ("lawngreen", 0x7CFC00),
    ("lemonchiffon", 0xFFFACD), ("lightblue", 0xADD8E6), ("lightcoral", 0xF08080),
    ("lightcyan", 0xE0FFFF), ("lightgoldenrodyellow", 0xFAFAD2), ("lightgray", 0xD3D3D3),
    ("lightgreen", 0x90EE90), ("lightgrey", 0xD3D3D3), ("lightpink", 0xFFB6C1),
    ("lightsalmon", 0xFFA07A), ("lightseagreen", 0x20B2AA), ("lightskyblue", 0x87CEFA),
    ("lightslategray", 0x778899), ("lightslategrey", 0x778899), ("lightsteelblue", 0xB0C4DE),
    ("lightyellow", 0xFFFFE0), ("lime", 0x00FF00), ("limegreen", 0x32CD32),
    ("linen", 0xFAF0E6), ("magenta", 0xFF00FF), ("maroon", 0x800000),
    ("mediumaquamarine", 0x66CDAA), ("mediumblue", 0x0000CD), ("mediumorchid", 0xBA55D3),
    ("mediumpurple", 0x9370DB), ("mediumseagreen", 0x3CB371), ("mediumslateblue", 0x7B68EE),
    ("mediumspringgreen", 0x00FA9A), ("mediumturquoise", 0x48D1CC), ("mediumvioletred", 0xC71585),
    ("midnightblue", 0x191970), ("mintcream", 0xF5FFFA), ("mistyrose", 0xFFE4E1),
    ("moccasin", 0xFFE4B5), ("navajowhite", 0xFFDEAD), ("navy", 0x000080),
    ("oldlace", 0xFDF5E6), ("olive", 0x808000), ("olivedrab", 0x6B8E23),
    ("orange", 0xFFA500), ("orangered", 0xFF4500), ("orchid", 0xDA70D6),
    ("palegoldenrod", 0xEEE8AA), ("palegreen", 0x98FB98), ("paleturquoise", 0xAFEEEE),
    ("palevioletred", 0xDB7093), ("papayawhip", 0xFFEFD5), ("peachpuff", 0xFFDAB9),
    ("peru", 0xCD853F), ("pink", 0xFFC0CB), ("plum", 0xDDA0DD),
    ("powderblue", 0xB0E0E6), ("purple", 0x800080), ("rebeccapurple", 0x663399),
    ("red", 0xFF0000), ("rosybrown", 0xBC8F8F), ("royalblue", 0x4169E1),
    ("saddlebrown", 0x8B4513), ("salmon", 0xFA8072), ("sandybrown", 0xF4A460),
    ("seagreen", 0x2E8B57), ("seashell", 0xFFF5EE), ("sienna", 0xA0522D),
    ("silver", 0xC0C0C0), ("skyblue", 0x87CEEB), ("slateblue", 0x6A5ACD),
    ("slategray", 0x708090), ("slategrey", 0x708090), ("snow", 0xFFFAFA),
    ("springgreen", 0x00FF7F), ("steelblue", 0x4682B4), ("tan", 0xD2B48C),
    ("teal", 0x008080), ("thistle", 0xD8BFD8), ("tomato", 0xFF6347),
    ("turquoise", 0x40E0D0), ("violet", 0xEE82EE), ("wheat", 0xF5DEB3),
    ("white", 0xFFFFFF), ("whitesmoke", 0xF5F5F5), ("yellow", 0xFFFF00),
    ("yellowgreen", 0x9ACD32),
];

fn lookup_named_css_color(lower: &str) -> Option<u32> {
    CSS_NAMED_COLORS
        .binary_search_by_key(&lower, |&(name, _)| name)
        .ok()
        .map(|ix| CSS_NAMED_COLORS[ix].1)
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

/// 判断解析结果是否包含用户可见内容（纯注释、空容器、`<script>`/`<style>` 等返回 `false`，回退源码卡片）。
pub fn has_visible_content(blocks: &[HtmlBlock]) -> bool {
    blocks.iter().any(block_is_visible)
}

fn block_is_visible(block: &HtmlBlock) -> bool {
    match block {
        HtmlBlock::Heading { inlines, .. } | HtmlBlock::Paragraph { inlines, .. } => {
            inlines_are_visible(inlines)
        }
        HtmlBlock::Container { children, .. } | HtmlBlock::Blockquote { children } => {
            children.iter().any(block_is_visible)
        }
        HtmlBlock::Details {
            summary, children, ..
        } => inlines_are_visible(summary) || children.iter().any(block_is_visible),
        HtmlBlock::List { items, .. } => items
            .iter()
            .any(|item| item.iter().any(block_is_visible)),
        HtmlBlock::DefinitionList { items } => items
            .iter()
            .any(|(term, desc)| inlines_are_visible(term) || desc.iter().any(block_is_visible)),
        HtmlBlock::Table { caption, rows } => {
            caption.as_deref().is_some_and(inlines_are_visible)
                || rows
                    .iter()
                    .any(|row| row.iter().any(|cell| inlines_are_visible(&cell.inlines)))
        }
        HtmlBlock::Pre { code } => !code.trim().is_empty(),
        HtmlBlock::Progress { .. } | HtmlBlock::MediaLink { .. } | HtmlBlock::HorizontalRule => true,
    }
}

fn inlines_are_visible(inlines: &[HtmlInline]) -> bool {
    inlines.iter().any(|item| match item {
        HtmlInline::Text { text, .. } => text.chars().any(|c| !c.is_whitespace() || c == '\u{00A0}'),
        HtmlInline::Image { img, .. } => !img.src.is_empty() || img.dark_src.is_some() || img.light_src.is_some(),
        HtmlInline::Break => false,
    })
}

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

fn parse_open_tag(input: &str, start: usize) -> Option<(String, HashMap<String, String>, bool, usize)> {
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

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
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

// ============================================================================
// 阶段二：DOM 语义化降低（块级结构、对齐继承、`<picture>` 主题解析与空白规范化）
// ============================================================================

fn parse_align_attr(attrs: &HashMap<String, String>, fallback: HtmlAlign) -> HtmlAlign {
    if let Some(a) = attrs.get("align") {
        match a.trim().to_ascii_lowercase().as_str() {
            "center" => return HtmlAlign::Center,
            "right" => return HtmlAlign::Right,
            "left" => return HtmlAlign::Left,
            _ => {}
        }
    }
    if let Some(style) = attrs.get("style")
        && let Some(val) = extract_css_prop(style, "text-align")
    {
        match val.to_ascii_lowercase().as_str() {
            "center" => return HtmlAlign::Center,
            "right" => return HtmlAlign::Right,
            "left" => return HtmlAlign::Left,
            _ => {}
        }
    }
    fallback
}

fn extract_css_prop<'a>(style: &'a str, prop: &str) -> Option<&'a str> {
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(prop) {
            let val = v.trim();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

fn parse_dim(raw: &str) -> Option<HtmlDim> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.trim().parse::<f32>().ok()?;
        return (v.is_finite() && v > 0.0).then_some(HtmlDim::Percent(v.min(100.0)));
    }
    let num = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("PX"))
        .unwrap_or(s)
        .trim();
    let v = num.parse::<f32>().ok()?;
    (v.is_finite() && v > 0.0).then_some(HtmlDim::Px(v))
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "h1" | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "p"
            | "div"
            | "center"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "aside"
            | "address"
            | "hgroup"
            | "search"
            | "figure"
            | "figcaption"
            | "blockquote"
            | "details"
            | "ul"
            | "ol"
            | "dl"
            | "table"
            | "pre"
            | "hr"
            | "progress"
            | "meter"
            | "audio"
            | "iframe"
            | "embed"
            | "object"
    )
}

fn contains_block_element(nodes: &[DomNode]) -> bool {
    nodes.iter().any(|n| match n {
        DomNode::Element(el) => is_block_tag(&el.tag),
        DomNode::Text(_) => false,
    })
}

/// 从标签语义及 HTML 属性（`color`/`size`/`face`/`bgcolor`/`style`）叠加行内文字样式。
fn apply_tag_semantic_style(tag: &str, attrs: &HashMap<String, String>, style: &mut HtmlTextStyle) {
    match tag {
        "b" | "strong" => style.bold = true,
        "i" | "em" | "cite" | "var" | "dfn" => style.italic = true,
        "u" | "ins" => style.underline = true,
        "s" | "del" | "strike" => style.strike = true,
        "code" | "tt" | "samp" => style.code = true,
        "kbd" => style.kbd = true,
        "mark" => style.mark = true,
        "small" => style.small = true,
        "big" => style.big = true,
        "sup" => style.sup = true,
        "sub" => style.sub = true,
        "a" => {
            if let Some(href) = attrs.get("href").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                style.link = Some(href.to_string());
            }
        }
        "abbr" => {
            style.underline = true;
            if let Some(t) = attrs.get("title").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                style.abbr_title = Some(t.to_string());
            }
        }
        "font" => {
            if let Some(c) = attrs.get("color").and_then(|v| parse_html_color(v)) {
                style.color = Some(c);
            }
            if let Some(sz) = attrs.get("size").and_then(|v| parse_html_font_size(v)) {
                style.font_size_x10 = Some(sz);
            }
            if let Some(face) = attrs.get("face")
                && face.to_ascii_lowercase().contains("mono")
            {
                style.code = true;
            }
        }
        _ => {}
    }

    if let Some(bg) = attrs.get("bgcolor").and_then(|v| parse_html_color(v)) {
        style.bg_color = Some(bg);
    }
    if let Some(css) = attrs.get("style") {
        apply_css_inline_style(css, style);
    }
}

fn apply_css_inline_style(css: &str, style: &mut HtmlTextStyle) {
    if let Some(v) = extract_css_prop(css, "color")
        && let Some(c) = parse_css_color(v)
    {
        style.color = Some(c);
    }
    if let Some(v) = extract_css_prop(css, "background-color")
        .or_else(|| extract_css_prop(css, "background"))
        && let Some(c) = parse_css_background_color(v)
    {
        style.bg_color = Some(c);
    }
    if let Some(w) = extract_css_prop(css, "font-weight") {
        let lw = w.to_ascii_lowercase();
        if lw == "bold" || lw == "bolder" || lw.parse::<u16>().is_ok_and(|n| n >= 600) {
            style.bold = true;
        } else if lw == "normal" || lw.parse::<u16>().is_ok_and(|n| n <= 400) {
            style.bold = false;
        }
    }
    if let Some(fs) = extract_css_prop(css, "font-style") {
        let lfs = fs.to_ascii_lowercase();
        if lfs == "italic" || lfs == "oblique" {
            style.italic = true;
        } else if lfs == "normal" {
            style.italic = false;
        }
    }
    if let Some(td) = extract_css_prop(css, "text-decoration")
        .or_else(|| extract_css_prop(css, "text-decoration-line"))
    {
        let ltd = td.to_ascii_lowercase();
        if ltd.contains("underline") {
            style.underline = true;
        }
        if ltd.contains("line-through") {
            style.strike = true;
        }
    }
    if let Some(sz) = extract_css_prop(css, "font-size").and_then(parse_css_font_size) {
        style.font_size_x10 = Some(sz);
    }
    if let Some(ff) = extract_css_prop(css, "font-family")
        && ff.to_ascii_lowercase().contains("mono")
    {
        style.code = true;
    }
}

fn parse_css_background_color(raw: &str) -> Option<[u8; 4]> {
    if let Some(c) = parse_css_color(raw) {
        return Some(c);
    }
    for token in raw.split_whitespace() {
        if let Some(c) = parse_css_color(token) {
            return Some(c);
        }
    }
    None
}

fn parse_css_border_color(css: &str) -> Option<[u8; 4]> {
    if let Some(v) = extract_css_prop(css, "border-color")
        && let Some(c) = parse_css_color(v)
    {
        return Some(c);
    }
    if let Some(v) = extract_css_prop(css, "border")
        .or_else(|| extract_css_prop(css, "border-left"))
    {
        for tok in v.split_whitespace() {
            if let Some(c) = parse_css_color(tok) {
                return Some(c);
            }
        }
    }
    None
}

/// HTML `<font size="1..7" | "+1" | "-1">` 映射到标准像素字号（×10）。
fn parse_html_font_size(raw: &str) -> Option<u16> {
    let s = raw.trim();
    let px: f32 = match s {
        "1" | "-2" => 11.0,
        "2" | "-1" => 13.0,
        "3" | "+0" => 15.5,
        "4" | "+1" => 18.0,
        "5" | "+2" => 22.0,
        "6" | "+3" => 28.0,
        "7" | "+4" => 36.0,
        _ => return parse_css_font_size(s),
    };
    Some((px * 10.0).round() as u16)
}

fn parse_css_font_size(raw: &str) -> Option<u16> {
    let s = raw.trim().to_ascii_lowercase();
    let px = match s.as_str() {
        "xx-small" => 10.0,
        "x-small" => 11.5,
        "small" | "smaller" => 13.0,
        "medium" => 15.5,
        "large" | "larger" => 18.5,
        "x-large" => 23.0,
        "xx-large" => 30.0,
        _ if s.ends_with("px") => s.strip_suffix("px")?.trim().parse::<f32>().ok()?,
        _ if s.ends_with("pt") => s.strip_suffix("pt")?.trim().parse::<f32>().ok()? * 1.333,
        _ if s.ends_with("rem") => s.strip_suffix("rem")?.trim().parse::<f32>().ok()? * 15.5,
        _ if s.ends_with("em") => s.strip_suffix("em")?.trim().parse::<f32>().ok()? * 15.5,
        _ if s.ends_with('%') => s.strip_suffix('%')?.trim().parse::<f32>().ok()? * 0.155,
        _ => return None,
    };
    (px.is_finite() && px >= 8.0).then_some((px.clamp(9.0, 64.0) * 10.0).round() as u16)
}

fn lower_blocks(
    nodes: &[DomNode],
    inherited_align: HtmlAlign,
    inherited_style: &HtmlTextStyle,
) -> Vec<HtmlBlock> {
    let mut out = Vec::new();
    let mut pending_inlines: Vec<DomNode> = Vec::new();

    let flush_inlines = |pending: &mut Vec<DomNode>, out: &mut Vec<HtmlBlock>| {
        if pending.is_empty() {
            return;
        }
        let mut inlines = Vec::new();
        collect_inlines(pending, inherited_style, &mut inlines);
        let inlines = normalize_inlines(inlines);
        if inlines_are_visible(&inlines) {
            out.push(HtmlBlock::Paragraph {
                align: inherited_align,
                inlines,
            });
        }
        pending.clear();
    };

    for node in nodes {
        match node {
            DomNode::Element(el) if is_block_tag(&el.tag) => {
                flush_inlines(&mut pending_inlines, &mut out);
                if let Some(blk) = lower_block_element(el, inherited_align, inherited_style) {
                    out.push(blk);
                }
            }
            _ => pending_inlines.push(node.clone()),
        }
    }
    flush_inlines(&mut pending_inlines, &mut out);
    out
}

fn lower_block_element(
    el: &DomElement,
    inherited_align: HtmlAlign,
    inherited_style: &HtmlTextStyle,
) -> Option<HtmlBlock> {
    let align = if el.tag == "center" {
        HtmlAlign::Center
    } else {
        parse_align_attr(&el.attrs, inherited_align)
    };
    let mut block_style = inherited_style.clone();
    apply_tag_semantic_style(&el.tag, &el.attrs, &mut block_style);
    // 容器自身的背景色/边框留给容器卡片，不把容器大背景误传成每个内联文字的背景高亮
    let container_bg = el
        .attrs
        .get("bgcolor")
        .and_then(|v| parse_html_color(v))
        .or_else(|| {
            el.attrs
                .get("style")
                .and_then(|css| {
                    extract_css_prop(css, "background-color")
                        .or_else(|| extract_css_prop(css, "background"))
                })
                .and_then(parse_css_background_color)
        });
    let container_border = el
        .attrs
        .get("style")
        .and_then(|css| parse_css_border_color(css));

    match el.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = el.tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            let mut inlines = Vec::new();
            collect_inlines(&el.children, &block_style, &mut inlines);
            let inlines = normalize_inlines(inlines);
            Some(HtmlBlock::Heading {
                level,
                align,
                inlines,
            })
        }
        "p" | "figcaption" | "address" => {
            if el.tag == "figcaption" {
                block_style.small = true;
            } else if el.tag == "address" {
                block_style.italic = true;
            }
            let mut inlines = Vec::new();
            collect_inlines(&el.children, &block_style, &mut inlines);
            let inlines = normalize_inlines(inlines);
            Some(HtmlBlock::Paragraph { align, inlines })
        }
        "div" | "center" | "section" | "article" | "header" | "footer" | "main" | "nav"
        | "aside" | "hgroup" | "search" | "figure" => {
            let mut child_text_style = block_style.clone();
            if container_bg.is_some() {
                child_text_style.bg_color = inherited_style.bg_color;
            }
            if contains_block_element(&el.children) || container_bg.is_some() || container_border.is_some() {
                let children = lower_blocks(&el.children, align, &child_text_style);
                Some(HtmlBlock::Container {
                    align,
                    bg_color: container_bg,
                    border_color: container_border,
                    children,
                })
            } else {
                let mut inlines = Vec::new();
                collect_inlines(&el.children, &child_text_style, &mut inlines);
                let inlines = normalize_inlines(inlines);
                Some(HtmlBlock::Paragraph { align, inlines })
            }
        }
        "blockquote" => {
            let children = lower_blocks(&el.children, align, &block_style);
            Some(HtmlBlock::Blockquote { children })
        }
        "details" => {
            let open = el.attrs.contains_key("open");
            let mut summary = Vec::new();
            let mut rest = Vec::new();
            for child in &el.children {
                if let DomNode::Element(sub) = child
                    && sub.tag == "summary"
                    && summary.is_empty()
                {
                    let mut sum_st = block_style.clone();
                    apply_tag_semantic_style("summary", &sub.attrs, &mut sum_st);
                    collect_inlines(&sub.children, &sum_st, &mut summary);
                    summary = normalize_inlines(summary);
                } else {
                    rest.push(child.clone());
                }
            }
            let children = lower_blocks(&rest, HtmlAlign::Left, &block_style);
            Some(HtmlBlock::Details {
                open,
                summary,
                children,
            })
        }
        "ul" | "ol" => {
            let ordered = el.tag == "ol";
            let mut items = Vec::new();
            for child in &el.children {
                if let DomNode::Element(li) = child
                    && li.tag == "li"
                {
                    let mut li_st = block_style.clone();
                    apply_tag_semantic_style("li", &li.attrs, &mut li_st);
                    let sub_blocks = lower_blocks(&li.children, HtmlAlign::Left, &li_st);
                    if !sub_blocks.is_empty() {
                        items.push(sub_blocks);
                    }
                }
            }
            Some(HtmlBlock::List { ordered, items })
        }
        "dl" => {
            let mut items: Vec<(Vec<HtmlInline>, Vec<HtmlBlock>)> = Vec::new();
            for child in &el.children {
                let DomNode::Element(sub) = child else { continue };
                match sub.tag.as_str() {
                    "dt" => {
                        let mut term = Vec::new();
                        let mut dt_st = block_style.clone();
                        dt_st.bold = true;
                        apply_tag_semantic_style("dt", &sub.attrs, &mut dt_st);
                        collect_inlines(&sub.children, &dt_st, &mut term);
                        items.push((normalize_inlines(term), Vec::new()));
                    }
                    "dd" => {
                        let mut dd_st = block_style.clone();
                        apply_tag_semantic_style("dd", &sub.attrs, &mut dd_st);
                        let desc = lower_blocks(&sub.children, HtmlAlign::Left, &dd_st);
                        if let Some(last) = items.last_mut() {
                            last.1.extend(desc);
                        } else {
                            items.push((Vec::new(), desc));
                        }
                    }
                    _ => {}
                }
            }
            Some(HtmlBlock::DefinitionList { items })
        }
        "table" => {
            let mut caption: Option<Vec<HtmlInline>> = None;
            let mut rows = Vec::new();
            collect_table_parts(&el.children, &block_style, &mut caption, &mut rows);
            Some(HtmlBlock::Table { caption, rows })
        }
        "pre" => {
            let mut code = String::new();
            collect_plain_text(&el.children, &mut code);
            let trimmed = code.trim_matches('\n').to_string();
            Some(HtmlBlock::Pre { code: trimmed })
        }
        "progress" | "meter" => {
            let max = el
                .attrs
                .get("max")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(1.0);
            let min = el
                .attrs
                .get("min")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let value = el
                .attrs
                .get("value")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let span = (max - min).max(0.001);
            let norm_val = (value - min).clamp(0.0, span);
            let mut label = String::new();
            collect_plain_text(&el.children, &mut label);
            let label = label.trim().to_string();
            Some(HtmlBlock::Progress {
                value: norm_val,
                max: span,
                label,
            })
        }
        "audio" | "iframe" | "embed" | "object" => {
            let src = el
                .attrs
                .get("src")
                .or_else(|| el.attrs.get("data"))
                .cloned()
                .or_else(|| {
                    el.children.iter().find_map(|c| match c {
                        DomNode::Element(s) if s.tag == "source" => s.attrs.get("src").cloned(),
                        _ => None,
                    })
                })
                .unwrap_or_default();
            let title = el
                .attrs
                .get("title")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| src.clone());
            if src.is_empty() && title.is_empty() {
                return None;
            }
            let kind = match el.tag.as_str() {
                "audio" => HtmlMediaKind::Audio,
                "iframe" => HtmlMediaKind::Iframe,
                _ => HtmlMediaKind::Embed,
            };
            Some(HtmlBlock::MediaLink { kind, src, title })
        }
        "hr" => Some(HtmlBlock::HorizontalRule),
        _ => None,
    }
}

fn collect_table_parts(
    nodes: &[DomNode],
    inherited: &HtmlTextStyle,
    caption: &mut Option<Vec<HtmlInline>>,
    rows: &mut Vec<Vec<HtmlTableCell>>,
) {
    for node in nodes {
        let DomNode::Element(el) = node else { continue };
        match el.tag.as_str() {
            "caption" if caption.is_none() => {
                let mut cap = Vec::new();
                collect_inlines(&el.children, inherited, &mut cap);
                let cap = normalize_inlines(cap);
                if inlines_are_visible(&cap) {
                    *caption = Some(cap);
                }
            }
            "thead" | "tbody" | "tfoot" => {
                collect_table_parts(&el.children, inherited, caption, rows);
            }
            "tr" => {
                let row_bg = el
                    .attrs
                    .get("bgcolor")
                    .and_then(|v| parse_html_color(v))
                    .or_else(|| {
                        el.attrs
                            .get("style")
                            .and_then(|css| extract_css_prop(css, "background-color"))
                            .and_then(parse_css_color)
                    });
                let mut cells = Vec::new();
                for cell_node in &el.children {
                    if let DomNode::Element(cell) = cell_node
                        && matches!(cell.tag.as_str(), "th" | "td")
                    {
                        let header = cell.tag == "th";
                        let align = parse_align_attr(&cell.attrs, HtmlAlign::Left);
                        let colspan = cell
                            .attrs
                            .get("colspan")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, 16);
                        let bg_color = cell
                            .attrs
                            .get("bgcolor")
                            .and_then(|v| parse_html_color(v))
                            .or_else(|| {
                                cell.attrs
                                    .get("style")
                                    .and_then(|css| {
                                        extract_css_prop(css, "background-color")
                                            .or_else(|| extract_css_prop(css, "background"))
                                    })
                                    .and_then(parse_css_background_color)
                            })
                            .or(row_bg);
                        let mut inlines = Vec::new();
                        let mut st = inherited.clone();
                        if header {
                            st.bold = true;
                        }
                        apply_tag_semantic_style(&cell.tag, &cell.attrs, &mut st);
                        // 单元格背景已交给 cell 容器绘制，不再重复涂在文字背景上
                        if bg_color.is_some() {
                            st.bg_color = inherited.bg_color;
                        }
                        collect_inlines(&cell.children, &st, &mut inlines);
                        cells.push(HtmlTableCell {
                            header,
                            align,
                            colspan,
                            bg_color,
                            inlines: normalize_inlines(inlines),
                        });
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            _ => {}
        }
    }
}

fn collect_plain_text(nodes: &[DomNode], out: &mut String) {
    for node in nodes {
        match node {
            DomNode::Text(t) => out.push_str(t),
            DomNode::Element(el) => {
                if el.tag == "br" {
                    out.push('\n');
                } else {
                    collect_plain_text(&el.children, out);
                }
            }
        }
    }
}

fn collect_inlines(nodes: &[DomNode], style: &HtmlTextStyle, out: &mut Vec<HtmlInline>) {
    for node in nodes {
        match node {
            DomNode::Text(t) => {
                if !t.is_empty() {
                    out.push(HtmlInline::Text {
                        text: collapse_ascii_ws(t),
                        style: style.clone(),
                    });
                }
            }
            DomNode::Element(el) => match el.tag.as_str() {
                "br" => out.push(HtmlInline::Break),
                "wbr" => {}
                "img" => {
                    if let Some(img) = parse_img_element(el) {
                        out.push(HtmlInline::Image {
                            img,
                            link: style.link.clone(),
                        });
                    }
                }
                "picture" => {
                    if let Some(img) = parse_picture_element(el) {
                        out.push(HtmlInline::Image {
                            img,
                            link: style.link.clone(),
                        });
                    }
                }
                "svg" => {
                    if let Some(raw_svg) = el.attrs.get("__raw_svg")
                        && !raw_svg.is_empty()
                    {
                        let b64 = crate::media::image_cache::encode_base64(raw_svg.as_bytes());
                        let style_str = el.attrs.get("style").map(String::as_str).unwrap_or("");
                        let width = el
                            .attrs
                            .get("width")
                            .and_then(|v| parse_dim(v))
                            .or_else(|| extract_css_prop(style_str, "width").and_then(parse_dim));
                        let height = el
                            .attrs
                            .get("height")
                            .and_then(|v| parse_dim(v))
                            .or_else(|| extract_css_prop(style_str, "height").and_then(parse_dim));
                        out.push(HtmlInline::Image {
                            img: HtmlImg {
                                src: format!("data:image/svg+xml;base64,{b64}"),
                                alt: "SVG".to_string(),
                                width,
                                height,
                                dark_src: None,
                                light_src: None,
                            },
                            link: style.link.clone(),
                        });
                    }
                }
                "input" => {
                    let kind = el
                        .attrs
                        .get("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if kind == "checkbox" {
                        let checked = el.attrs.contains_key("checked");
                        out.push(HtmlInline::Text {
                            text: if checked { "☑ ".into() } else { "☐ ".into() },
                            style: style.clone(),
                        });
                    }
                }
                "q" => {
                    let mut next = style.clone();
                    apply_tag_semantic_style("q", &el.attrs, &mut next);
                    out.push(HtmlInline::Text {
                        text: "“".to_string(),
                        style: next.clone(),
                    });
                    collect_inlines(&el.children, &next, out);
                    out.push(HtmlInline::Text {
                        text: "”".to_string(),
                        style: next,
                    });
                }
                "ruby" => {
                    let mut next = style.clone();
                    apply_tag_semantic_style("ruby", &el.attrs, &mut next);
                    for ch in &el.children {
                        match ch {
                            DomNode::Element(sub) if sub.tag == "rp" => {}
                            DomNode::Element(sub) if sub.tag == "rt" => {
                                let mut rt_st = next.clone();
                                rt_st.small = true;
                                out.push(HtmlInline::Text {
                                    text: " (".to_string(),
                                    style: rt_st.clone(),
                                });
                                collect_inlines(&sub.children, &rt_st, out);
                                out.push(HtmlInline::Text {
                                    text: ")".to_string(),
                                    style: rt_st,
                                });
                            }
                            other => collect_inlines(std::slice::from_ref(other), &next, out),
                        }
                    }
                }
                "rp" => {}
                "rt" => {
                    let mut rt_st = style.clone();
                    rt_st.small = true;
                    collect_inlines(&el.children, &rt_st, out);
                }
                tag => {
                    let mut next = style.clone();
                    apply_tag_semantic_style(tag, &el.attrs, &mut next);
                    collect_inlines(&el.children, &next, out);
                }
            },
        }
    }
}

fn parse_img_element(el: &DomElement) -> Option<HtmlImg> {
    let src = el.attrs.get("src").map(|s| s.trim()).unwrap_or("").to_string();
    let alt = el.attrs.get("alt").cloned().unwrap_or_default();
    let style = el.attrs.get("style").map(String::as_str).unwrap_or("");
    let width = el
        .attrs
        .get("width")
        .and_then(|v| parse_dim(v))
        .or_else(|| extract_css_prop(style, "width").and_then(parse_dim));
    let height = el
        .attrs
        .get("height")
        .and_then(|v| parse_dim(v))
        .or_else(|| extract_css_prop(style, "height").and_then(parse_dim));
    if src.is_empty() && alt.is_empty() {
        return None;
    }
    Some(HtmlImg {
        src,
        alt,
        width,
        height,
        dark_src: None,
        light_src: None,
    })
}

fn parse_picture_element(el: &DomElement) -> Option<HtmlImg> {
    let mut dark_src: Option<String> = None;
    let mut light_src: Option<String> = None;
    let mut fallback_img: Option<HtmlImg> = None;

    for child in &el.children {
        let DomNode::Element(sub) = child else {
            continue;
        };
        match sub.tag.as_str() {
            "source" => {
                let media = sub
                    .attrs
                    .get("media")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let srcset = sub
                    .attrs
                    .get("srcset")
                    .and_then(|s| first_srcset_url(s))
                    .map(str::to_string);
                if let Some(url) = srcset {
                    if media.contains("prefers-color-scheme") && media.contains("dark") {
                        dark_src.get_or_insert(url);
                    } else if media.contains("prefers-color-scheme") && media.contains("light") {
                        light_src.get_or_insert(url);
                    }
                }
            }
            "img" if fallback_img.is_none() => {
                fallback_img = parse_img_element(sub);
            }
            _ => {}
        }
    }

    let mut img = fallback_img.or_else(|| {
        let primary = light_src.clone().or_else(|| dark_src.clone())?;
        Some(HtmlImg {
            src: primary,
            alt: String::new(),
            width: None,
            height: None,
            dark_src: None,
            light_src: None,
        })
    })?;
    img.dark_src = dark_src;
    img.light_src = light_src;
    Some(img)
}

fn first_srcset_url(srcset: &str) -> Option<&str> {
    let first = srcset.split(',').next()?.trim();
    let url = first.split_whitespace().next()?.trim();
    (!url.is_empty()).then_some(url)
}

/// 折叠 HTML 源码中的 ASCII 空白（空格/制表/换行）为单个空格，同时完整保留 `&nbsp;` (`\u{00A0}`)。
fn collapse_ascii_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

/// 按 `<br>` 分行裁剪每行首尾冗余 ASCII 空格并合并相邻同样式文本，贴近浏览器行内空白排版规则。
fn normalize_inlines(raw: Vec<HtmlInline>) -> Vec<HtmlInline> {
    let mut lines: Vec<Vec<HtmlInline>> = vec![Vec::new()];
    for item in raw {
        match item {
            HtmlInline::Break => lines.push(Vec::new()),
            other => lines.last_mut().unwrap().push(other),
        }
    }

    let mut result = Vec::new();
    for (line_idx, mut line) in lines.into_iter().enumerate() {
        // 去掉行首 ASCII 空格
        while let Some(first) = line.first_mut() {
            if let HtmlInline::Text { text, .. } = first {
                let trimmed = text.trim_start_matches(' ');
                if trimmed.is_empty() {
                    line.remove(0);
                    continue;
                }
                if trimmed.len() != text.len() {
                    *text = trimmed.to_string();
                }
            }
            break;
        }
        // 去掉行尾 ASCII 空格
        while let Some(last) = line.last_mut() {
            if let HtmlInline::Text { text, .. } = last {
                let trimmed = text.trim_end_matches(' ');
                if trimmed.is_empty() {
                    line.pop();
                    continue;
                }
                if trimmed.len() != text.len() {
                    *text = trimmed.to_string();
                }
            }
            break;
        }

        // 消除相邻文本之间重复的边界空格，并合并相邻完全同样式的文本
        let mut compacted: Vec<HtmlInline> = Vec::with_capacity(line.len());
        for item in line {
            match item {
                HtmlInline::Text { mut text, style } => {
                    if text.is_empty() {
                        continue;
                    }
                    if let Some(HtmlInline::Text {
                        text: prev_text,
                        style: prev_style,
                    }) = compacted.last_mut()
                    {
                        if prev_text.ends_with(' ') && text.starts_with(' ') {
                            text = text.trim_start_matches(' ').to_string();
                            if text.is_empty() {
                                continue;
                            }
                        }
                        if *prev_style == style {
                            prev_text.push_str(&text);
                            continue;
                        }
                    }
                    compacted.push(HtmlInline::Text { text, style });
                }
                other => compacted.push(other),
            }
        }

        if line_idx > 0 {
            result.push(HtmlInline::Break);
        }
        result.extend(compacted);
    }

    // 移除首尾悬空的 Break
    while matches!(result.first(), Some(HtmlInline::Break)) {
        result.remove(0);
    }
    while matches!(result.last(), Some(HtmlInline::Break)) {
        result.pop();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absurdly_deep_nesting_does_not_overflow_the_stack() {
        let html = format!("{}x{}", "<div>".repeat(5000), "</div>".repeat(5000));
        // 和 Windows 主线程默认的栈一样大
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let blocks = parse_html_block(&html);
                assert!(has_visible_content(&blocks));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn parses_centered_heading_and_tagline_with_br() {
        let blocks = parse_html_block(r#"<h1 align="center">Quiet</h1>"#);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            HtmlBlock::Heading {
                level,
                align,
                inlines,
            } => {
                assert_eq!(*level, 1);
                assert_eq!(*align, HtmlAlign::Center);
                assert_eq!(
                    inlines,
                    &vec![HtmlInline::Text {
                        text: "Quiet".to_string(),
                        style: HtmlTextStyle::default(),
                    }]
                );
            }
            other => panic!("unexpected block: {other:?}"),
        }

        let tagline = r#"<p align="center">
  <b>又快又安静的笔记，就放在你自己的电脑上。</b><br>
  用 Rust + GPUI 原生绘制的笔记应用。
</p>"#;
        let blocks = parse_html_block(tagline);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            HtmlBlock::Paragraph { align, inlines } => {
                assert_eq!(*align, HtmlAlign::Center);
                assert_eq!(inlines.len(), 3);
                assert!(matches!(
                    &inlines[0],
                    HtmlInline::Text { text, style } if text == "又快又安静的笔记，就放在你自己的电脑上。" && style.bold
                ));
                assert_eq!(inlines[1], HtmlInline::Break);
                assert!(matches!(
                    &inlines[2],
                    HtmlInline::Text { text, style } if text == "用 Rust + GPUI 原生绘制的笔记应用。" && !style.bold
                ));
            }
            other => panic!("unexpected block: {other:?}"),
        }
    }

    #[test]
    fn parses_badges_download_buttons_and_full_width_image() {
        let html = r#"<p align="center">
  <a href="https://download.quiet.md/mac.dmg"><img src="docs/images/download-macos.svg" height="56" alt="下载 macOS 版"></a>
  &nbsp;
  <a href="https://download.quiet.md/win.exe"><img src="docs/images/download-windows.svg" height="56" alt="下载 Windows 版"></a>
</p>"#;
        let blocks = parse_html_block(html);
        assert_eq!(blocks.len(), 1);
        let HtmlBlock::Paragraph { align, inlines } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(*align, HtmlAlign::Center);
        let imgs: Vec<_> = inlines
            .iter()
            .filter_map(|i| match i {
                HtmlInline::Image { img, link } => Some((img, link)),
                _ => None,
            })
            .collect();
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].0.src, "docs/images/download-macos.svg");
        assert_eq!(imgs[0].0.height, Some(HtmlDim::Px(56.0)));
        assert_eq!(imgs[0].1.as_deref(), Some("https://download.quiet.md/mac.dmg"));
        assert_eq!(imgs[1].0.src, "docs/images/download-windows.svg");

        let hero = r#"<p align="center"><img src="docs/images/readme-home.webp" width="100%" alt="首页截图"></p>"#;
        let hero_blocks = parse_html_block(hero);
        let HtmlBlock::Paragraph { inlines, .. } = &hero_blocks[0] else {
            panic!("expected hero paragraph");
        };
        assert!(matches!(
            &inlines[0],
            HtmlInline::Image { img, .. } if img.width == Some(HtmlDim::Percent(100.0)) && img.src == "docs/images/readme-home.webp"
        ));
    }

    #[test]
    fn parses_picture_with_dark_and_light_sources() {
        let html = r#"<a href="https://www.star-history.com/#a/b">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=a/b&amp;theme=dark" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=a/b" />
  </picture>
</a>"#;
        let blocks = parse_html_block(html);
        assert_eq!(blocks.len(), 1);
        let HtmlBlock::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(inlines.len(), 1);
        let HtmlInline::Image { img, link } = &inlines[0] else {
            panic!("expected image");
        };
        assert_eq!(link.as_deref(), Some("https://www.star-history.com/#a/b"));
        assert_eq!(img.effective_src(false), "https://api.star-history.com/svg?repos=a/b");
        assert_eq!(
            img.effective_src(true),
            "https://api.star-history.com/svg?repos=a/b&theme=dark"
        );
    }

    #[test]
    fn comments_and_scripts_have_no_visible_content_and_malformed_html_never_panics() {
        assert!(!has_visible_content(&parse_html_block("<!-- just a comment -->")));
        assert!(!has_visible_content(&parse_html_block("<script>alert(1)</script>")));
        // 正在输入到一半的残缺 UTF-8/中文 HTML 不得 panic
        let partial = parse_html_block("<p align=\"center\"><b>未闭合中文<img src=\"a.png");
        assert!(has_visible_content(&partial));
    }

    #[test]
    fn classifies_multiblock_details_open_and_close_tags() {
        let open_html = "<details>\n<summary>完整基准测试数据（13 项场景）</summary>";
        assert!(is_multiblock_details_open(open_html));
        assert!(!is_multiblock_details_close(open_html));
        let (default_open, summary, trailing) =
            parse_multiblock_details_open(open_html).expect("details opener");
        assert!(!default_open);
        assert!(trailing.is_empty());
        assert!(matches!(
            summary.as_slice(),
            [HtmlInline::Text { text, .. }] if text == "完整基准测试数据（13 项场景）"
        ));

        let open_default = "<details open>\n<summary>Expanded</summary>";
        assert!(parse_multiblock_details_open(open_default).unwrap().0);

        assert!(is_multiblock_details_close("</details>"));
        assert!(is_pure_details_close("  </details> <!-- end --> "));
        assert!(!is_multiblock_details_open("<details><summary>Self</summary><p>Hi</p></details>"));
        assert!(!is_multiblock_details_close("<details><summary>Self</summary><p>Hi</p></details>"));
    }

    #[test]
    fn parses_font_span_css_colors_and_extended_html_elements() {
        // 1. 颜色解析：命名色、Hex、rgb/rgba、hsl/hsla、裸 hex
        assert_eq!(parse_css_color("red"), Some([255, 0, 0, 255]));
        assert_eq!(parse_css_color("DodgerBlue"), Some([30, 144, 255, 255]));
        assert_eq!(parse_css_color("#f0a"), Some([255, 0, 170, 255]));
        assert_eq!(parse_css_color("#2563eb"), Some([37, 99, 235, 255]));
        assert_eq!(parse_css_color("rgb(16, 185, 129)"), Some([16, 185, 129, 255]));
        assert_eq!(parse_css_color("rgba(255, 0, 0, 0.5)"), Some([255, 0, 0, 128]));
        assert_eq!(parse_css_color("hsl(120, 100%, 50%)"), Some([0, 255, 0, 255]));
        assert_eq!(parse_html_color("ff0000"), Some([255, 0, 0, 255]));

        // 2. `<font color="red" size="5">` 与 `<span style="...">`
        let html = r#"<p><font color="red" size="5">警告</font> <span style="color:#2563eb; background-color:#eff6ff; font-weight:bold; font-style:italic; text-decoration:underline">重点</span></p>"#;
        let blocks = parse_html_block(html);
        let HtmlBlock::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(matches!(
            &inlines[0],
            HtmlInline::Text { text, style }
                if text == "警告" && style.color == Some([255, 0, 0, 255]) && style.font_size_x10 == Some(220)
        ));
        assert!(inlines.iter().any(|it| matches!(
            it,
            HtmlInline::Text { text, style }
                if text == "重点"
                    && style.color == Some([37, 99, 235, 255])
                    && style.bg_color == Some([239, 246, 255, 255])
                    && style.bold
                    && style.italic
                    && style.underline
        )));

        // 3. `<dl>` 定义列表、`<progress>` 进度条、带 `<caption>`/`colspan`/`bgcolor` 的表格、`<ruby>`、`<q>`、`<abbr>`、内联 `<svg>`
        let dl = parse_html_block("<dl><dt>Rust</dt><dd>Systems language</dd></dl>");
        assert!(matches!(&dl[0], HtmlBlock::DefinitionList { items } if items.len() == 1));

        let prog = parse_html_block("<progress value=\"75\" max=\"100\">下载进度</progress>");
        assert!(matches!(
            &prog[0],
            HtmlBlock::Progress { value, max, label } if (*value - 75.0).abs() < 0.01 && (*max - 100.0).abs() < 0.01 && label == "下载进度"
        ));

        let tbl = parse_html_block(
            "<table><caption>标题</caption><tr><th colspan=\"2\" bgcolor=\"#f3f4f6\">合并表头</th></tr></table>",
        );
        assert!(matches!(
            &tbl[0],
            HtmlBlock::Table { caption: Some(_), rows }
                if rows[0][0].colspan == 2 && rows[0][0].bg_color == Some([243, 244, 246, 255])
        ));

        let rich = parse_html_block(
            r#"<p><q>引用</q> <abbr title="HyperText">HTML</abbr> <ruby>汉<rt>hàn</rt></ruby> <input type="checkbox" checked> <svg width="16" height="16"><circle r="8"/></svg></p>"#,
        );
        let HtmlBlock::Paragraph { inlines, .. } = &rich[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { text, .. } if text.contains('“'))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { style, .. } if style.abbr_title.as_deref() == Some("HyperText"))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { text, .. } if text.contains("hàn"))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { text, .. } if text.contains('☑'))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Image { img, .. } if img.src.starts_with("data:image/svg+xml;base64,"))));
    }

    #[test]
    fn autocompletes_nearest_unclosed_html_tag_on_closing_slash() {
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<font color=\"red\">").as_deref(),
            Some("font")
        );
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<font color=\"red\">红色正文").as_deref(),
            Some("font")
        );
        // 嵌套栈：先闭合内层 `b`，再闭合外层 `div`
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<div align=\"center\"><b>Hello").as_deref(),
            Some("b")
        );
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<div align=\"center\"><b>Hello</b>").as_deref(),
            Some("div")
        );
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<div align=\"center\"><b>Hello</b></div>"),
            None
        );
        // 忽略空元素 `<br>` / `<img>`、自闭合 `<svg/>`、注释、行内反引号代码与自动链接
        assert_eq!(
            unclosed_html_tag_for_closing_slash(
                "<p>a<br>b<img src=\"x.png\"><!-- <span> -->`<div>`<https://a.com><svg />"
            )
            .as_deref(),
            Some("p")
        );
        // 跨块栈：前序 `<details><summary>T</summary>` 跨块延续到后续闭合
        let mut stack = Vec::new();
        push_net_unclosed_html_tags("<details>\n<summary>T</summary>", &mut stack);
        assert_eq!(stack, vec!["details".to_string()]);
    }

    #[test]
    fn implicit_table_cell_and_row_autoclose_produces_multiple_rows() {
        let blocks = parse_html_block("<table><tr><td>A<tr><td>B</table>");
        let HtmlBlock::Table { rows, .. } = &blocks[0] else {
            panic!("expected table, got {blocks:?}");
        };
        assert_eq!(rows.len(), 2, "unclosed <tr><td> must auto-close both td and tr on next <tr>");
    }
}
