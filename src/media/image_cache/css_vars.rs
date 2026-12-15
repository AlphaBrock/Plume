//! usvg 0.45 不支持 CSS 自定义属性：`fill: var(--x)` 解析失败会直接填黑，整张图变成黑块。
//! 交给 usvg 之前，先把 `var(--x)` 换成 `<style>` 与 `style="…"` 里声明的值。
//!
//! 简化处理：
//! - 自定义属性按全局处理，同名时后声明的覆盖先声明的，不区分选择器作用域；
//! - `@media` 等 at 规则里的声明不收集（usvg 本来就跳过 at 规则），所以带
//!   `prefers-color-scheme: dark` 的图按浅色基础值渲染，与浏览器浅色模式一致；
//! - 支持 `var(--x, 默认值)` 与变量引用变量，循环引用按深度上限截断。

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

/// 变量引用变量的最大展开深度，同时防住 `--a: var(--b); --b: var(--a)` 这类循环。
const MAX_DEPTH: usize = 8;

type Decls<'a> = HashMap<&'a str, &'a str>;

/// 把 SVG 里的 `var(--x)` 换成实际值；不含 `var(`、不是 UTF-8 或没有可替换的引用时原样借用返回。
pub(crate) fn resolve_css_vars(bytes: &[u8]) -> Cow<'_, [u8]> {
    const NEEDLE: &[u8] = b"var(";
    if !bytes.windows(NEEDLE.len()).any(|w| w == NEEDLE) {
        return Cow::Borrowed(bytes);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Cow::Borrowed(bytes);
    };

    let sheets = style_regions(text);
    let mut decls = Decls::new();
    for range in &sheets {
        collect_sheet(&text[range.clone()], &mut decls);
    }
    for attr in style_attrs(text) {
        collect_decls(attr, &mut decls);
    }

    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut push = |segment: &str, in_attr: bool| match replace_vars(segment, &decls, 0, in_attr) {
        Some(s) => {
            out.push_str(&s);
            changed = true;
        }
        None => out.push_str(segment),
    };
    let mut pos = 0;
    for range in &sheets {
        push(&text[pos..range.start], true);
        push(&text[range.clone()], false);
        pos = range.end;
    }
    push(&text[pos..], true);

    if changed {
        Cow::Owned(out.into_bytes())
    } else {
        Cow::Borrowed(bytes)
    }
}

/// 所有 `<style …>` 元素的内容区间（字节下标，均落在 ASCII 分隔符上）。
fn style_regions(text: &str) -> Vec<Range<usize>> {
    let mut regions = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find("<style") {
        let tag = from + rel;
        let after_name = tag + "<style".len();
        // 排除 `<styleSheet` 之类的其它标签名
        if text[after_name..]
            .bytes()
            .next()
            .is_some_and(|b| !(b == b'>' || b == b'/' || b.is_ascii_whitespace()))
        {
            from = after_name;
            continue;
        }
        let Some(gt) = text[after_name..].find('>').map(|i| after_name + i) else {
            break;
        };
        if text.as_bytes()[gt - 1] == b'/' {
            from = gt + 1;
            continue;
        }
        let start = gt + 1;
        let end = text[start..]
            .find("</style")
            .map_or(text.len(), |i| start + i);
        regions.push(start..end);
        from = end;
    }
    regions
}

/// 所有 `style="…"` / `style='…'` 属性的值。
fn style_attrs(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut attrs = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find("style=") {
        let at = from + rel;
        let quote_at = at + "style=".len();
        from = quote_at;
        if at == 0 || !bytes[at - 1].is_ascii_whitespace() {
            continue;
        }
        let Some(&quote) = bytes.get(quote_at) else {
            break;
        };
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        let start = quote_at + 1;
        let Some(len) = text[start..].find(quote as char) else {
            break;
        };
        attrs.push(&text[start..start + len]);
        from = start + len + 1;
    }
    attrs
}

/// 收集样式表里普通规则块中的自定义属性，跳过注释与 at 规则（含其嵌套块）。
fn collect_sheet<'a>(css: &'a str, decls: &mut Decls<'a>) {
    let bytes = css.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut block_start = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..].find("*/").map_or(bytes.len(), |e| i + 2 + e + 2);
                continue;
            }
            b'@' if depth == 0 => {
                i = skip_at_rule(bytes, i);
                continue;
            }
            b'{' => {
                depth += 1;
                block_start = i + 1;
            }
            b'}' => {
                if depth > 0 {
                    collect_decls(&css[block_start..i], decls);
                    depth -= 1;
                }
                block_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
}

/// 从 `@` 起跳过整条 at 规则：到 `;` 为止，或跳过与之配对的 `{…}` 块。返回其后的下标。
fn skip_at_rule(bytes: &[u8], at: usize) -> usize {
    let mut i = at;
    while i < bytes.len() && bytes[i] != b';' && bytes[i] != b'{' {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] == b';' {
        return (i + 1).min(bytes.len());
    }
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// 收集一段声明列表（`a: b; --c: d`）里的自定义属性。
fn collect_decls<'a>(block: &'a str, decls: &mut Decls<'a>) {
    for decl in block.split(';') {
        let Some((name, value)) = decl.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.len() <= 2 || !name.starts_with("--") {
            continue;
        }
        let mut value = value.trim();
        if value.len() >= "!important".len() {
            let tail = value.len() - "!important".len();
            if value.is_char_boundary(tail) && value[tail..].eq_ignore_ascii_case("!important") {
                value = value[..tail].trim_end();
            }
        }
        if !value.is_empty() {
            decls.insert(name, value);
        }
    }
}

/// 替换 `s` 里所有能解析的 `var(…)`；没有任何替换时返回 `None`。
/// `in_attr` 为真表示 `s` 落在属性值里，插入的引号要转义。
fn replace_vars(s: &str, decls: &Decls<'_>, depth: usize, in_attr: bool) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut last = 0;
    let mut changed = false;
    let mut from = 0;
    while let Some(rel) = s[from..].find("var(") {
        let at = from + rel;
        let open = at + "var(".len();
        if at > 0 && is_ident_byte(bytes[at - 1]) {
            from = open;
            continue;
        }
        let Some(close) = matching_paren(bytes, open) else {
            break;
        };
        from = close + 1;
        let Some(value) = resolve_var(&s[open..close], decls, depth) else {
            continue;
        };
        if value.contains('<') || value.contains('&') {
            continue;
        }
        out.push_str(&s[last..at]);
        if in_attr {
            out.push_str(&value.replace('"', "&quot;").replace('\'', "&apos;"));
        } else {
            out.push_str(&value);
        }
        last = close + 1;
        changed = true;
    }
    if !changed {
        return None;
    }
    out.push_str(&s[last..]);
    Some(out)
}

/// 解析 `var(` 与 `)` 之间的内容：先找声明，找不到再用默认值；值里的嵌套 `var()` 一并展开。
fn resolve_var(inner: &str, decls: &Decls<'_>, depth: usize) -> Option<String> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let (name, fallback) = match top_level_comma(inner.as_bytes()) {
        Some(i) => (inner[..i].trim(), Some(inner[i + 1..].trim())),
        None => (inner.trim(), None),
    };
    if !name.starts_with("--") {
        return None;
    }
    let raw = decls.get(name).copied().or(fallback)?;
    if raw.contains("var(") {
        let expanded = replace_vars(raw, decls, depth + 1, false);
        // 展开后仍残留 `var(` 说明有循环或缺失：放弃替换，交给 usvg 自己兜底
        match expanded {
            Some(v) if !v.contains("var(") => Some(v),
            _ => None,
        }
    } else {
        Some(raw.to_string())
    }
}

/// 从 `open`（`(` 之后）起找配对的 `)`。
fn matching_paren(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' if depth == 0 => return Some(i),
            b')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// 括号外的第一个逗号（`var(--a, rgb(1, 2, 3))` 里只取 `--a` 后那个）。
fn top_level_comma(bytes: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::usvg;
    use tiny_skia::{Pixmap, Transform};

    fn resolved(svg: &str) -> String {
        String::from_utf8(resolve_css_vars(svg.as_bytes()).into_owned()).unwrap()
    }

    fn pixel(svg: &[u8], x: u32, y: u32) -> (u8, u8, u8) {
        let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).unwrap();
        let size = tree.size();
        let mut pixmap = Pixmap::new(size.width() as u32, size.height() as u32).unwrap();
        resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
        let c = pixmap.pixel(x, y).unwrap().demultiply();
        (c.red(), c.green(), c.blue())
    }

    const THEMED: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" class="root" width="40" height="20">
<style>
  .root { --surface:#ffffff; --bar:#257de0; }
  @media (prefers-color-scheme: dark) {
    .root { --surface:#191919; --bar:#338ced; }
  }
  .bg { fill: var(--surface); }
  .bar { fill: var(--bar); }
</style>
<rect class="bg" width="40" height="20"/>
<rect class="bar" x="20" width="20" height="20"/>
</svg>"#;

    #[test]
    fn themed_chart_renders_with_light_values_instead_of_black() {
        // 不做替换时 usvg 把 `var()` 填成黑色，这正是要修的问题
        assert_eq!(pixel(THEMED.as_bytes(), 5, 10), (0, 0, 0));

        let out = resolve_css_vars(THEMED.as_bytes());
        assert_eq!(pixel(&out, 5, 10), (255, 255, 255));
        assert_eq!(pixel(&out, 30, 10), (0x25, 0x7d, 0xe0));
    }

    #[test]
    fn media_block_values_are_not_used() {
        let out = resolved(THEMED);
        assert!(out.contains(".bg { fill: #ffffff; }"));
        assert!(out.contains(".bar { fill: #257de0; }"));
    }

    #[test]
    fn svg_without_var_is_borrowed_untouched() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="red"/></svg>"#;
        assert!(matches!(resolve_css_vars(svg), Cow::Borrowed(_)));
    }

    #[test]
    fn fallback_is_used_when_the_variable_is_missing() {
        let out = resolved(r#"<svg><rect fill="var(--missing, rgb(1, 2, 3))"/></svg>"#);
        assert!(out.contains(r#"fill="rgb(1, 2, 3)""#), "{out}");
    }

    #[test]
    fn variables_can_reference_other_variables() {
        let out = resolved("<svg><style>:root { --a: var(--b); --b: #123456 !important; } rect { fill: var(--a); }</style></svg>");
        assert!(out.contains("rect { fill: #123456; }"), "{out}");
    }

    #[test]
    fn cyclic_variables_are_left_alone() {
        let out = resolved("<svg><style>:root { --a: var(--b); --b: var(--a); } rect { fill: var(--a); }</style></svg>");
        assert!(out.contains("rect { fill: var(--a); }"), "{out}");
    }

    #[test]
    fn style_attribute_declarations_are_collected() {
        let out = resolved(r#"<svg><g style="--c: blue"><rect fill="var(--c)"/></g></svg>"#);
        assert!(out.contains(r#"<rect fill="blue"/>"#), "{out}");
    }

    #[test]
    fn quotes_are_escaped_inside_attributes_but_not_in_style_sheets() {
        let svg = r#"<svg><style>:root { --f: "Segoe UI"; } text { font-family: var(--f); }</style><text font-family="var(--f)">x</text></svg>"#;
        let out = resolved(svg);
        assert!(out.contains(r#"text { font-family: "Segoe UI"; }"#), "{out}");
        assert!(out.contains(r#"font-family="&quot;Segoe UI&quot;""#), "{out}");
    }

    #[test]
    fn identifiers_ending_in_var_are_not_treated_as_var_calls() {
        let out = resolved("<svg><style>:root { --a: red; }</style><text>myvar(--a)</text></svg>");
        assert!(out.contains("myvar(--a)"), "{out}");
    }
}
