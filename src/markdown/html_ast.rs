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
    pub sup: bool,
    pub sub: bool,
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
    pub inlines: Vec<HtmlInline>,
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
    Table {
        rows: Vec<Vec<HtmlTableCell>>,
    },
    Pre {
        code: String,
    },
    HorizontalRule,
}

/// 将一段 HTML 块源码解析为可供 WYSIWYG 渲染的语义块树。
/// 对任意不完整或容错 HTML 均保证安全不 panic。
pub fn parse_html_block(html: &str) -> Vec<HtmlBlock> {
    let dom = parse_dom(html);
    lower_blocks(&dom, HtmlAlign::Left)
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
        HtmlBlock::Table { rows } => rows
            .iter()
            .any(|row| row.iter().any(|cell| inlines_are_visible(&cell.inlines))),
        HtmlBlock::Pre { code } => !code.trim().is_empty(),
        HtmlBlock::HorizontalRule => true,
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
enum DomNode {
    Text(String),
    Element(DomElement),
}

#[derive(Clone, Debug)]
struct DomElement {
    tag: String,
    attrs: HashMap<String, String>,
    children: Vec<DomNode>,
}

fn is_void_tag(tag: &str) -> bool {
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

fn parse_dom(input: &str) -> Vec<DomNode> {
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
        let Some((tag_name, attrs, self_closing, next_i)) = parse_open_tag(input, i) else {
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

        let elem = DomElement {
            tag: tag_name.clone(),
            attrs,
            children: Vec::new(),
        };

        if self_closing || is_void_tag(&tag_name) {
            if let Some(top) = stack.last_mut() {
                top.children.push(DomNode::Element(elem));
            }
        } else {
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
    if let Some(style) = attrs.get("style") {
        if let Some(val) = extract_css_prop(style, "text-align") {
            match val.to_ascii_lowercase().as_str() {
                "center" => return HtmlAlign::Center,
                "right" => return HtmlAlign::Right,
                "left" => return HtmlAlign::Left,
                _ => {}
            }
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
            | "figure"
            | "figcaption"
            | "blockquote"
            | "details"
            | "ul"
            | "ol"
            | "table"
            | "pre"
            | "hr"
    )
}

fn contains_block_element(nodes: &[DomNode]) -> bool {
    nodes.iter().any(|n| match n {
        DomNode::Element(el) => is_block_tag(&el.tag),
        DomNode::Text(_) => false,
    })
}

fn lower_blocks(nodes: &[DomNode], inherited_align: HtmlAlign) -> Vec<HtmlBlock> {
    let mut out = Vec::new();
    let mut pending_inlines: Vec<DomNode> = Vec::new();

    let flush_inlines = |pending: &mut Vec<DomNode>, out: &mut Vec<HtmlBlock>| {
        if pending.is_empty() {
            return;
        }
        let mut inlines = Vec::new();
        collect_inlines(pending, &HtmlTextStyle::default(), &mut inlines);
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
                if let Some(blk) = lower_block_element(el, inherited_align) {
                    out.push(blk);
                }
            }
            _ => pending_inlines.push(node.clone()),
        }
    }
    flush_inlines(&mut pending_inlines, &mut out);
    out
}

fn lower_block_element(el: &DomElement, inherited_align: HtmlAlign) -> Option<HtmlBlock> {
    let align = if el.tag == "center" {
        HtmlAlign::Center
    } else {
        parse_align_attr(&el.attrs, inherited_align)
    };

    match el.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = el.tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            let mut inlines = Vec::new();
            collect_inlines(&el.children, &HtmlTextStyle::default(), &mut inlines);
            let inlines = normalize_inlines(inlines);
            Some(HtmlBlock::Heading {
                level,
                align,
                inlines,
            })
        }
        "p" | "figcaption" => {
            let mut style = HtmlTextStyle::default();
            if el.tag == "figcaption" {
                style.small = true;
            }
            let mut inlines = Vec::new();
            collect_inlines(&el.children, &style, &mut inlines);
            let inlines = normalize_inlines(inlines);
            Some(HtmlBlock::Paragraph { align, inlines })
        }
        "div" | "center" | "section" | "article" | "header" | "footer" | "main" | "nav"
        | "aside" | "figure" => {
            if contains_block_element(&el.children) {
                let children = lower_blocks(&el.children, align);
                Some(HtmlBlock::Container { align, children })
            } else {
                let mut inlines = Vec::new();
                collect_inlines(&el.children, &HtmlTextStyle::default(), &mut inlines);
                let inlines = normalize_inlines(inlines);
                Some(HtmlBlock::Paragraph { align, inlines })
            }
        }
        "blockquote" => {
            let children = lower_blocks(&el.children, align);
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
                    collect_inlines(&sub.children, &HtmlTextStyle::default(), &mut summary);
                    summary = normalize_inlines(summary);
                } else {
                    rest.push(child.clone());
                }
            }
            let children = lower_blocks(&rest, HtmlAlign::Left);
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
                    let sub_blocks = lower_blocks(&li.children, HtmlAlign::Left);
                    if !sub_blocks.is_empty() {
                        items.push(sub_blocks);
                    }
                }
            }
            Some(HtmlBlock::List { ordered, items })
        }
        "table" => {
            let mut rows = Vec::new();
            collect_table_rows(&el.children, &mut rows);
            Some(HtmlBlock::Table { rows })
        }
        "pre" => {
            let mut code = String::new();
            collect_plain_text(&el.children, &mut code);
            let trimmed = code.trim_matches('\n').to_string();
            Some(HtmlBlock::Pre { code: trimmed })
        }
        "hr" => Some(HtmlBlock::HorizontalRule),
        _ => None,
    }
}

fn collect_table_rows(nodes: &[DomNode], rows: &mut Vec<Vec<HtmlTableCell>>) {
    for node in nodes {
        let DomNode::Element(el) = node else { continue };
        match el.tag.as_str() {
            "thead" | "tbody" | "tfoot" => collect_table_rows(&el.children, rows),
            "tr" => {
                let mut cells = Vec::new();
                for cell_node in &el.children {
                    if let DomNode::Element(cell) = cell_node
                        && matches!(cell.tag.as_str(), "th" | "td")
                    {
                        let header = cell.tag == "th";
                        let align = parse_align_attr(&cell.attrs, HtmlAlign::Left);
                        let mut inlines = Vec::new();
                        let mut st = HtmlTextStyle::default();
                        if header {
                            st.bold = true;
                        }
                        collect_inlines(&cell.children, &st, &mut inlines);
                        cells.push(HtmlTableCell {
                            header,
                            align,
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
                "a" => {
                    let mut next = style.clone();
                    if let Some(href) = el.attrs.get("href").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        next.link = Some(href.to_string());
                    }
                    collect_inlines(&el.children, &next, out);
                }
                "b" | "strong" => {
                    let mut next = style.clone();
                    next.bold = true;
                    collect_inlines(&el.children, &next, out);
                }
                "i" | "em" | "cite" | "var" => {
                    let mut next = style.clone();
                    next.italic = true;
                    collect_inlines(&el.children, &next, out);
                }
                "u" | "ins" => {
                    let mut next = style.clone();
                    next.underline = true;
                    collect_inlines(&el.children, &next, out);
                }
                "s" | "del" | "strike" => {
                    let mut next = style.clone();
                    next.strike = true;
                    collect_inlines(&el.children, &next, out);
                }
                "code" | "tt" | "samp" => {
                    let mut next = style.clone();
                    next.code = true;
                    collect_inlines(&el.children, &next, out);
                }
                "kbd" => {
                    let mut next = style.clone();
                    next.kbd = true;
                    collect_inlines(&el.children, &next, out);
                }
                "mark" => {
                    let mut next = style.clone();
                    next.mark = true;
                    collect_inlines(&el.children, &next, out);
                }
                "small" => {
                    let mut next = style.clone();
                    next.small = true;
                    collect_inlines(&el.children, &next, out);
                }
                "sup" => {
                    let mut next = style.clone();
                    next.sup = true;
                    collect_inlines(&el.children, &next, out);
                }
                "sub" => {
                    let mut next = style.clone();
                    next.sub = true;
                    collect_inlines(&el.children, &next, out);
                }
                _ => collect_inlines(&el.children, style, out),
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
            "img" => {
                if fallback_img.is_none() {
                    fallback_img = parse_img_element(sub);
                }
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
}
