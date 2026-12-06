//! 混合式 LaTeX / MathML → Microsoft Word 原生 OMML（`<m:oMath>` / `<m:oMathPara>`）编译器：
//! - 主路径：接收 `mathra` 输出的标准 W3C MathML，编译为 Word 原生可编辑公式 OMML；
//! - 回退路径：mathra 排不了的公式走内置纯 Rust LaTeX → MathML 递归下降解析器，再走同一套 MathML → OMML 编译器。

use std::fmt::Write as _;

use super::xml::write_xml_escaped;

/// 将 mathra 产出的 MathML（优先）或原始 LaTeX（纯 Rust 回退）编译为 `<m:oMath>…</m:oMath>`
///（块级公式自动包成居中 `<m:oMathPara>`）。
pub fn compile_formula_to_omml(
    tex: &str,
    mathml: Option<&str>,
    display: bool,
) -> Option<String> {
    let inner = mathml
        .and_then(mathml_to_omml_inner)
        .or_else(|| {
            let fallback_mml = tex_to_mathml(tex);
            mathml_to_omml_inner(&fallback_mml)
        })?;
    if inner.trim().is_empty() {
        return None;
    }
    if display {
        Some(format!(
            "<m:oMathPara><m:oMathParaPr><m:jc m:val=\"center\"/></m:oMathParaPr><m:oMath>{inner}</m:oMath></m:oMathPara>"
        ))
    } else {
        Some(format!("<m:oMath>{inner}</m:oMath>"))
    }
}

/// 将标准 Presentation MathML 字符串转为 `<m:oMath>` 内部节点 XML。
pub fn mathml_to_omml_inner(mml: &str) -> Option<String> {
    let root = parse_xml_element(mml)?;
    let mut out = String::with_capacity(mml.len());
    emit_node(&root, &mut out, MathStyle::default());
    if out.is_empty() { None } else { Some(out) }
}

// ============================================================================
// 1. 轻量级 MathML XML 解析器（支持实体、&#xHEX;、属性、自闭合标签与注释）
// ============================================================================

#[derive(Debug, Clone)]
enum XmlNode {
    Element(XmlElem),
    Text(String),
}

#[derive(Debug, Clone)]
struct XmlElem {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
}

impl XmlElem {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn elem_children(&self) -> Vec<&XmlElem> {
        self.children
            .iter()
            .filter_map(|n| match n {
                XmlNode::Element(e) => Some(e),
                XmlNode::Text(_) => None,
            })
            .collect()
    }

    fn text_content(&self) -> String {
        let mut out = String::new();
        for ch in &self.children {
            match ch {
                XmlNode::Text(t) => out.push_str(t),
                XmlNode::Element(e) => out.push_str(&e.text_content()),
            }
        }
        out
    }
}

fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            "nbsp" => out.push('\u{00A0}'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&ent[2..], 16) {
                    if let Some(c) = char::from_u32(code) {
                        out.push(c);
                    }
                }
            }
            _ if ent.starts_with('#') => {
                if let Ok(code) = ent[1..].parse::<u32>() {
                    if let Some(c) = char::from_u32(code) {
                        out.push(c);
                    }
                }
            }
            _ => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.rest().chars().next() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn skip_misc(&mut self) {
        loop {
            self.skip_ws();
            if self.rest().starts_with("<!--") {
                if let Some(end) = self.rest().find("-->") {
                    self.pos += end + 3;
                    continue;
                }
            } else if self.rest().starts_with("<?") {
                if let Some(end) = self.rest().find("?>") {
                    self.pos += end + 2;
                    continue;
                }
            }
            break;
        }
    }

    fn parse_name(&mut self) -> String {
        let start = self.pos;
        while let Some(ch) = self.rest().chars().next() {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.') {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let raw = &self.src[start..self.pos];
        raw.rsplit(':').next().unwrap_or(raw).to_string()
    }

    fn parse_element(&mut self) -> Option<XmlElem> {
        self.skip_misc();
        if !self.rest().starts_with('<') || self.rest().starts_with("</") {
            return None;
        }
        self.pos += 1;
        let tag = self.parse_name();
        if tag.is_empty() {
            return None;
        }
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return Some(XmlElem {
                    tag,
                    attrs,
                    children: Vec::new(),
                });
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                break;
            }
            if self.rest().is_empty() {
                return None;
            }
            let name = self.parse_name();
            if name.is_empty() {
                self.pos += self.rest().chars().next()?.len_utf8();
                continue;
            }
            self.skip_ws();
            let val = if self.rest().starts_with('=') {
                self.pos += 1;
                self.skip_ws();
                let quote = self.rest().chars().next()?;
                if quote == '"' || quote == '\'' {
                    self.pos += 1;
                    let vstart = self.pos;
                    let end_rel = self.rest().find(quote)?;
                    let raw = &self.src[vstart..vstart + end_rel];
                    self.pos += end_rel + 1;
                    decode_xml_entities(raw)
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            attrs.push((name, val));
        }

        let mut children = Vec::new();
        while !self.rest().is_empty() {
            if self.rest().starts_with("</") {
                if let Some(end) = self.rest().find('>') {
                    self.pos += end + 1;
                }
                break;
            }
            if self.rest().starts_with("<!--") {
                if let Some(end) = self.rest().find("-->") {
                    self.pos += end + 3;
                    continue;
                }
            }
            if self.rest().starts_with('<') {
                let saved = self.pos;
                if let Some(child) = self.parse_element() {
                    children.push(XmlNode::Element(child));
                } else {
                    // `parse_element` 失败时可能已前进至末尾；恢复到 `<` 后跳过 1 字节，杜绝越界 slice panic
                    self.pos = saved + 1;
                }
            } else {
                let next_lt = self.rest().find('<').unwrap_or(self.rest().len());
                let raw = &self.rest()[..next_lt];
                self.pos += next_lt;
                let decoded = decode_xml_entities(raw);
                if !decoded.trim().is_empty() || decoded.contains('\u{00A0}') {
                    children.push(XmlNode::Text(decoded));
                }
            }
        }
        Some(XmlElem {
            tag,
            attrs,
            children,
        })
    }
}

fn parse_xml_element(src: &str) -> Option<XmlElem> {
    let mut p = XmlParser { src, pos: 0 };
    p.parse_element()
}

// ============================================================================
// 2. MathML → Microsoft Word OMML 编译器
// ============================================================================

#[derive(Clone, Copy, Default)]
struct MathStyle {
    script: Option<&'static str>,
    style: Option<&'static str>,
    normal_text: bool,
}

impl MathStyle {
    fn apply_variant(mut self, variant: Option<&str>) -> Self {
        match variant {
            Some("normal") => {
                self.style = Some("p");
            }
            Some("bold") => {
                self.style = Some("b");
            }
            Some("italic") => {
                self.style = Some("i");
            }
            Some("bold-italic") => {
                self.style = Some("bi");
            }
            Some("double-struck") => {
                self.script = Some("double-struck");
                self.style = Some("p");
            }
            Some("script") => {
                self.script = Some("script");
            }
            Some("bold-script") => {
                self.script = Some("script");
                self.style = Some("b");
            }
            Some("fraktur") => {
                self.script = Some("fraktur");
            }
            Some("bold-fraktur") => {
                self.script = Some("fraktur");
                self.style = Some("b");
            }
            Some("sans-serif") => {
                self.script = Some("sans-serif");
                self.style = Some("p");
            }
            Some("bold-sans-serif") => {
                self.script = Some("sans-serif");
                self.style = Some("b");
            }
            Some("sans-serif-italic") => {
                self.script = Some("sans-serif");
                self.style = Some("i");
            }
            Some("monospace") => {
                self.script = Some("monospace");
                self.style = Some("p");
            }
            _ => {}
        }
        self
    }
}

fn strip_invisible_math_chars(s: &str) -> String {
    s.chars()
        .filter(|&c| !matches!(c, '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}'))
        .collect()
}

fn emit_omml_run(out: &mut String, text: &str, style: MathStyle) {
    let cleaned = strip_invisible_math_chars(text);
    if cleaned.is_empty() {
        return;
    }
    out.push_str("<m:r>");
    if style.normal_text || style.script.is_some() || style.style.is_some() {
        out.push_str("<m:rPr>");
        if style.normal_text {
            out.push_str("<m:nor/>");
        } else {
            if let Some(scr) = style.script {
                let _ = write!(out, "<m:scr m:val=\"{scr}\"/>");
            }
            if let Some(sty) = style.style {
                let _ = write!(out, "<m:sty m:val=\"{sty}\"/>");
            }
        }
        out.push_str("</m:rPr>");
    }
    out.push_str("<w:rPr><w:rFonts w:ascii=\"Cambria Math\" w:hAnsi=\"Cambria Math\" w:eastAsia=\"Microsoft YaHei\"/></w:rPr>");
    out.push_str("<m:t xml:space=\"preserve\">");
    write_xml_escaped(out, &cleaned);
    out.push_str("</m:t></m:r>");
}

fn is_nary_operator(ch: &str) -> bool {
    matches!(
        ch,
        "∑" | "∏" | "∐" | "∫" | "∬" | "∭" | "∮" | "∯" | "∰" | "⋃" | "⋂" | "⋁" | "⋀" | "⨁" | "⨂"
    )
}

fn nary_uses_sub_sup(ch: &str) -> bool {
    matches!(ch, "∫" | "∬" | "∭" | "∮" | "∯" | "∰")
}

fn is_open_fence(s: &str) -> bool {
    matches!(s, "(" | "[" | "{" | "|" | "‖" | "⟨" | "⌊" | "⌈")
}

fn is_close_fence(s: &str) -> bool {
    matches!(s, ")" | "]" | "}" | "|" | "‖" | "⟩" | "⌋" | "⌉")
}

fn extract_nary<'a>(node: &'a XmlElem) -> Option<(String, Option<&'a XmlElem>, Option<&'a XmlElem>, bool)> {
    let kids = node.elem_children();
    match node.tag.as_str() {
        "mo" => {
            let t = strip_invisible_math_chars(&node.text_content());
            let trimmed = t.trim();
            if is_nary_operator(trimmed) {
                Some((trimmed.to_string(), None, None, nary_uses_sub_sup(trimmed)))
            } else {
                None
            }
        }
        "msub" | "munder" if kids.len() >= 2 => {
            let base = strip_invisible_math_chars(&kids[0].text_content());
            let trimmed = base.trim();
            if is_nary_operator(trimmed) {
                Some((
                    trimmed.to_string(),
                    Some(kids[1]),
                    None,
                    node.tag == "msub" || nary_uses_sub_sup(trimmed),
                ))
            } else {
                None
            }
        }
        "msup" | "mover" if kids.len() >= 2 => {
            let base = strip_invisible_math_chars(&kids[0].text_content());
            let trimmed = base.trim();
            if is_nary_operator(trimmed) {
                Some((
                    trimmed.to_string(),
                    None,
                    Some(kids[1]),
                    node.tag == "msup" || nary_uses_sub_sup(trimmed),
                ))
            } else {
                None
            }
        }
        "msubsup" | "munderover" if kids.len() >= 3 => {
            let base = strip_invisible_math_chars(&kids[0].text_content());
            let trimmed = base.trim();
            if is_nary_operator(trimmed) {
                Some((
                    trimmed.to_string(),
                    Some(kids[1]),
                    Some(kids[2]),
                    node.tag == "msubsup" || nary_uses_sub_sup(trimmed),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn is_nary_stop_operator(node: &XmlElem) -> bool {
    if node.tag != "mo" {
        return false;
    }
    let t = strip_invisible_math_chars(&node.text_content());
    matches!(
        t.trim(),
        "=" | "+" | "-" | "−" | "±" | "∓" | "<" | ">" | "≤" | "≥" | "≠" | "≈" | "≡" | "," | ";" | "→" | "⇒" | "⇔"
    )
}

fn emit_nary(
    out: &mut String,
    chr: &str,
    sub: Option<&XmlElem>,
    sup: Option<&XmlElem>,
    sub_sup_loc: bool,
    operands: &[&XmlElem],
    style: MathStyle,
) {
    let lim_loc = if sub_sup_loc { "subSup" } else { "undOvr" };
    let sub_hide = if sub.is_some() { "0" } else { "1" };
    let sup_hide = if sup.is_some() { "0" } else { "1" };
    out.push_str("<m:nary><m:naryPr><m:chr m:val=\"");
    write_xml_escaped(out, chr);
    let _ = write!(
        out,
        "\"/><m:limLoc m:val=\"{lim_loc}\"/><m:subHide m:val=\"{sub_hide}\"/><m:supHide m:val=\"{sup_hide}\"/></m:naryPr>"
    );
    out.push_str("<m:sub>");
    if let Some(s) = sub {
        emit_node(s, out, style);
    }
    out.push_str("</m:sub><m:sup>");
    if let Some(s) = sup {
        emit_node(s, out, style);
    }
    out.push_str("</m:sup><m:e>");
    emit_sequence(operands, out, style);
    out.push_str("</m:e></m:nary>");
}

fn accent_combining_char(s: &str) -> Option<&'static str> {
    match s.trim() {
        "^" | "ˆ" | "\u{0302}" => Some("\u{0302}"),
        "~" | "˜" | "\u{0303}" => Some("\u{0303}"),
        "→" | "\u{20D7}" => Some("\u{20D7}"),
        "˙" | "." | "\u{0307}" => Some("\u{0307}"),
        "¨" | ".." | "\u{0308}" => Some("\u{0308}"),
        "´" | "\u{0301}" => Some("\u{0301}"),
        "`" | "\u{0300}" => Some("\u{0300}"),
        "˘" | "\u{0306}" => Some("\u{0306}"),
        "ˇ" | "\u{030C}" => Some("\u{030C}"),
        _ => None,
    }
}

fn is_bar_char(s: &str) -> bool {
    matches!(s.trim(), "¯" | "_" | "―" | "‾" | "\u{0304}" | "\u{0305}" | "-")
}

fn emit_sequence(elems: &[&XmlElem], out: &mut String, style: MathStyle) {
    // 识别包裹定界符的 `<mrow><mo stretchy="true">(</mo>…<mo>)</mo></mrow>` → 原生 `<m:d>`
    if elems.len() >= 2 && elems[0].tag == "mo" && elems[elems.len() - 1].tag == "mo" {
        let open = strip_invisible_math_chars(&elems[0].text_content());
        let close = strip_invisible_math_chars(&elems[elems.len() - 1].text_content());
        let (o, c) = (open.trim(), close.trim());
        let stretchy = elems[0].attr("fence") == Some("true")
            || elems[0].attr("stretchy") == Some("true")
            || elems[elems.len() - 1].attr("fence") == Some("true")
            || elems[elems.len() - 1].attr("stretchy") == Some("true");
        let has_tall_inner = elems[1..elems.len() - 1].iter().any(|e| {
            matches!(
                e.tag.as_str(),
                "mfrac" | "mtable" | "msqrt" | "mroot" | "munderover" | "msubsup" | "mrow"
            )
        });
        // 明确标了 stretchy="false" 的是普通括号（如 f(x)），不当定界符
        let plain = elems[0].attr("stretchy") == Some("false");
        if !plain && (stretchy || has_tall_inner) && is_open_fence(o) && (is_close_fence(c) || c.is_empty()) {
            out.push_str("<m:d><m:dPr><m:begChr m:val=\"");
            write_xml_escaped(out, o);
            out.push_str("\"/><m:endChr m:val=\"");
            write_xml_escaped(out, c);
            out.push_str("\"/></m:dPr><m:e>");
            emit_sequence(&elems[1..elems.len() - 1], out, style);
            out.push_str("</m:e></m:d>");
            return;
        }
    }
    // 识别 `\begin{cases}`（左侧 `{` + `<mtable>`，无右侧关闭括号）
    if elems.len() == 2 && elems[0].tag == "mo" && elems[1].tag == "mtable" {
        let open = strip_invisible_math_chars(&elems[0].text_content());
        if is_open_fence(open.trim()) {
            out.push_str("<m:d><m:dPr><m:begChr m:val=\"");
            write_xml_escaped(out, open.trim());
            out.push_str("\"/><m:endChr m:val=\"\"/></m:dPr><m:e>");
            emit_node(elems[1], out, style);
            out.push_str("</m:e></m:d>");
            return;
        }
    }

    let mut i = 0;
    while i < elems.len() {
        if let Some((chr, sub, sup, sub_sup_loc)) = extract_nary(elems[i]) {
            let mut j = i + 1;
            while j < elems.len() && !is_nary_stop_operator(elems[j]) {
                j += 1;
            }
            emit_nary(out, &chr, sub, sup, sub_sup_loc, &elems[i + 1..j], style);
            i = j;
            continue;
        }
        emit_node(elems[i], out, style);
        i += 1;
    }
}

fn emit_node(node: &XmlElem, out: &mut String, inherited: MathStyle) {
    let style = inherited.apply_variant(node.attr("mathvariant"));
    let kids = node.elem_children();

    match node.tag.as_str() {
        "math" | "mrow" | "mstyle" | "mpadded" | "mphantom" | "menclose" | "maction" => {
            emit_sequence(&kids, out, style);
        }
        "semantics" => {
            if let Some(first) = kids.first() {
                emit_node(first, out, style);
            }
        }
        "mi" => {
            let text = node.text_content();
            let mut s = style;
            // 多字母标识符（如 sin、cos、lim）按标准数学排版使用直立体
            if s.style.is_none() && text.chars().count() > 1 {
                s.style = Some("p");
            }
            emit_omml_run(out, &text, s);
        }
        "mn" | "mo" => {
            let text = node.text_content();
            let mut s = style;
            if s.style.is_none() {
                s.style = Some("p");
            }
            emit_omml_run(out, &text, s);
        }
        "mtext" | "ms" => {
            let mut s = style;
            s.normal_text = true;
            emit_omml_run(out, &node.text_content(), s);
        }
        "mspace" => {
            emit_omml_run(out, " ", MathStyle { normal_text: true, ..style });
        }
        "mfrac" if kids.len() >= 2 => {
            let no_bar = node.attr("linethickness").is_some_and(|v| v == "0" || v == "0px" || v == "0pt");
            out.push_str("<m:f>");
            if no_bar {
                out.push_str("<m:fPr><m:type m:val=\"noBar\"/></m:fPr>");
            }
            out.push_str("<m:num>");
            emit_node(kids[0], out, style);
            out.push_str("</m:num><m:den>");
            emit_node(kids[1], out, style);
            out.push_str("</m:den></m:f>");
        }
        "msqrt" => {
            out.push_str("<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/><m:e>");
            emit_sequence(&kids, out, style);
            out.push_str("</m:e></m:rad>");
        }
        "mroot" if kids.len() >= 2 => {
            out.push_str("<m:rad><m:deg>");
            emit_node(kids[1], out, style);
            out.push_str("</m:deg><m:e>");
            emit_node(kids[0], out, style);
            out.push_str("</m:e></m:rad>");
        }
        "msup" if kids.len() >= 2 => {
            if let Some((chr, sub, sup, loc)) = extract_nary(node) {
                emit_nary(out, &chr, sub, sup, loc, &[], style);
                return;
            }
            out.push_str("<m:sSup><m:e>");
            emit_node(kids[0], out, style);
            out.push_str("</m:e><m:sup>");
            emit_node(kids[1], out, style);
            out.push_str("</m:sup></m:sSup>");
        }
        "msub" if kids.len() >= 2 => {
            if let Some((chr, sub, sup, loc)) = extract_nary(node) {
                emit_nary(out, &chr, sub, sup, loc, &[], style);
                return;
            }
            out.push_str("<m:sSub><m:e>");
            emit_node(kids[0], out, style);
            out.push_str("</m:e><m:sub>");
            emit_node(kids[1], out, style);
            out.push_str("</m:sub></m:sSub>");
        }
        "msubsup" if kids.len() >= 3 => {
            if let Some((chr, sub, sup, loc)) = extract_nary(node) {
                emit_nary(out, &chr, sub, sup, loc, &[], style);
                return;
            }
            out.push_str("<m:sSubSup><m:e>");
            emit_node(kids[0], out, style);
            out.push_str("</m:e><m:sub>");
            emit_node(kids[1], out, style);
            out.push_str("</m:sub><m:sup>");
            emit_node(kids[2], out, style);
            out.push_str("</m:sup></m:sSubSup>");
        }
        "mover" if kids.len() >= 2 => {
            if let Some((chr, sub, sup, loc)) = extract_nary(node) {
                emit_nary(out, &chr, sub, sup, loc, &[], style);
                return;
            }
            let over = strip_invisible_math_chars(&kids[1].text_content());
            if over.trim() == "⏞" {
                out.push_str("<m:groupChr><m:groupChrPr><m:chr m:val=\"⏞\"/><m:pos m:val=\"top\"/><m:vertJc m:val=\"bot\"/></m:groupChrPr><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e></m:groupChr>");
            } else if is_bar_char(&over) {
                out.push_str("<m:bar><m:barPr><m:pos m:val=\"top\"/></m:barPr><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e></m:bar>");
            } else if let Some(acc) = accent_combining_char(&over) {
                let _ = write!(out, "<m:acc><m:accPr><m:chr m:val=\"{acc}\"/></m:accPr><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e></m:acc>");
            } else {
                out.push_str("<m:limUpp><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e><m:lim>");
                emit_node(kids[1], out, style);
                out.push_str("</m:lim></m:limUpp>");
            }
        }
        "munder" if kids.len() >= 2 => {
            if let Some((chr, sub, sup, loc)) = extract_nary(node) {
                emit_nary(out, &chr, sub, sup, loc, &[], style);
                return;
            }
            let under = strip_invisible_math_chars(&kids[1].text_content());
            if under.trim() == "⏟" {
                out.push_str("<m:groupChr><m:groupChrPr><m:chr m:val=\"⏟\"/><m:pos m:val=\"bot\"/><m:vertJc m:val=\"top\"/></m:groupChrPr><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e></m:groupChr>");
            } else if is_bar_char(&under) {
                out.push_str("<m:bar><m:barPr><m:pos m:val=\"bot\"/></m:barPr><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e></m:bar>");
            } else {
                out.push_str("<m:limLow><m:e>");
                emit_node(kids[0], out, style);
                out.push_str("</m:e><m:lim>");
                emit_node(kids[1], out, style);
                out.push_str("</m:lim></m:limLow>");
            }
        }
        "munderover" if kids.len() >= 3 => {
            if let Some((chr, sub, sup, loc)) = extract_nary(node) {
                emit_nary(out, &chr, sub, sup, loc, &[], style);
                return;
            }
            out.push_str("<m:limUpp><m:e><m:limLow><m:e>");
            emit_node(kids[0], out, style);
            out.push_str("</m:e><m:lim>");
            emit_node(kids[1], out, style);
            out.push_str("</m:lim></m:limLow></m:e><m:lim>");
            emit_node(kids[2], out, style);
            out.push_str("</m:lim></m:limUpp>");
        }
        "mfenced" => {
            let open = node.attr("open").unwrap_or("(");
            let close = node.attr("close").unwrap_or(")");
            out.push_str("<m:d><m:dPr><m:begChr m:val=\"");
            write_xml_escaped(out, open);
            out.push_str("\"/><m:endChr m:val=\"");
            write_xml_escaped(out, close);
            out.push_str("\"/></m:dPr>");
            if kids.is_empty() {
                out.push_str("<m:e/>");
            } else {
                for k in &kids {
                    out.push_str("<m:e>");
                    emit_node(k, out, style);
                    out.push_str("</m:e>");
                }
            }
            out.push_str("</m:d>");
        }
        "mtable" => {
            let rows: Vec<&XmlElem> = kids
                .iter()
                .copied()
                .filter(|e| e.tag == "mtr" || e.tag == "mlabeledtr")
                .collect();
            let max_cols = rows
                .iter()
                .map(|r| {
                    r.elem_children()
                        .into_iter()
                        .filter(|c| c.tag == "mtd")
                        .count()
                })
                .max()
                .unwrap_or(1)
                .max(1);
            let _ = write!(
                out,
                "<m:m><m:mPr><m:mcs><m:mc><m:mcPr><m:count m:val=\"{max_cols}\"/><m:mcJc m:val=\"center\"/></m:mcPr></m:mc></m:mcs></m:mPr>"
            );
            for row in rows {
                let cells: Vec<&XmlElem> = row
                    .elem_children()
                    .into_iter()
                    .filter(|c| c.tag == "mtd")
                    .collect();
                out.push_str("<m:mr>");
                for col in 0..max_cols {
                    out.push_str("<m:e>");
                    if let Some(cell) = cells.get(col) {
                        emit_sequence(&cell.elem_children(), out, style);
                    }
                    out.push_str("</m:e>");
                }
                out.push_str("</m:mr>");
            }
            out.push_str("</m:m>");
        }
        "mtr" | "mtd" => {
            emit_sequence(&kids, out, style);
        }
        "mmultiscripts" if !kids.is_empty() => {
            out.push_str("<m:sSubSup><m:e>");
            emit_node(kids[0], out, style);
            out.push_str("</m:e><m:sub>");
            if let Some(sub) = kids.get(1).filter(|e| e.tag != "none" && e.tag != "mprescripts") {
                emit_node(sub, out, style);
            }
            out.push_str("</m:sub><m:sup>");
            if let Some(sup) = kids.get(2).filter(|e| e.tag != "none" && e.tag != "mprescripts") {
                emit_node(sup, out, style);
            }
            out.push_str("</m:sup></m:sSubSup>");
        }
        "merror" => {
            emit_omml_run(out, &node.text_content(), MathStyle { normal_text: true, ..style });
        }
        _ => {
            if !kids.is_empty() {
                emit_sequence(&kids, out, style);
            } else {
                let text = node.text_content();
                if !text.is_empty() {
                    emit_omml_run(out, &text, style);
                }
            }
        }
    }
}

// ============================================================================
// 3. 纯 Rust LaTeX → MathML 回退解析器
// ============================================================================

/// 纯 Rust 轻量 LaTeX → Presentation MathML 解析器（mathra 排不了时接管）。
pub fn tex_to_mathml(tex: &str) -> String {
    let mut parser = TexParser::new(tex);
    let body = parser.parse_until(&[]);
    format!("<math xmlns=\"http://www.w3.org/1998/Math/MathML\">{body}</math>")
}

struct TexParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> TexParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn parse_until(&mut self, stops: &[&str]) -> String {
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().is_empty() {
                break;
            }
            if stops.iter().any(|s| self.rest().starts_with(s)) {
                break;
            }
            if self.rest().starts_with('}') {
                break;
            }
            if let Some(atom) = self.parse_scripted() {
                items.push(atom);
            } else {
                break;
            }
        }
        if items.len() == 1 {
            items.pop().unwrap_or_default()
        } else {
            format!("<mrow>{}</mrow>", items.concat())
        }
    }

    fn parse_scripted(&mut self) -> Option<String> {
        let base = self.parse_atom()?;
        let mut sub: Option<String> = None;
        let mut sup: Option<String> = None;
        loop {
            self.skip_ws();
            if self.rest().starts_with('_') && sub.is_none() {
                self.pos += 1;
                sub = Some(self.parse_arg().unwrap_or_else(|| "<mrow/>".into()));
            } else if self.rest().starts_with('^') && sup.is_none() {
                self.pos += 1;
                sup = Some(self.parse_arg().unwrap_or_else(|| "<mrow/>".into()));
            } else if self.rest().starts_with('\'') {
                let mut primes = String::new();
                while self.rest().starts_with('\'') {
                    self.pos += 1;
                    primes.push('′');
                }
                let p = format!("<mo>{primes}</mo>");
                sup = Some(match sup {
                    Some(prev) => format!("<mrow>{prev}{p}</mrow>"),
                    None => p,
                });
            } else {
                break;
            }
        }
        let is_underover = base.contains(">∑<")
            || base.contains(">∏<")
            || base.contains(">⋃<")
            || base.contains(">⋂<")
            || base.contains(">lim<")
            || base.contains(">max<")
            || base.contains(">min<");
        Some(match (sub, sup) {
            (Some(b), Some(p)) if is_underover => format!("<munderover>{base}{b}{p}</munderover>"),
            (Some(b), None) if is_underover => format!("<munder>{base}{b}</munder>"),
            (None, Some(p)) if is_underover => format!("<mover>{base}{p}</mover>"),
            (Some(b), Some(p)) => format!("<msubsup>{base}{b}{p}</msubsup>"),
            (Some(b), None) => format!("<msub>{base}{b}</msub>"),
            (None, Some(p)) => format!("<msup>{base}{p}</msup>"),
            (None, None) => base,
        })
    }

    fn parse_arg(&mut self) -> Option<String> {
        self.skip_ws();
        if self.rest().starts_with('{') {
            self.pos += 1;
            let inner = self.parse_until(&["}"]);
            if self.rest().starts_with('}') {
                self.pos += 1;
            }
            Some(inner)
        } else {
            self.parse_atom()
        }
    }

    fn parse_bracket_opt(&mut self) -> Option<String> {
        self.skip_ws();
        if !self.rest().starts_with('[') {
            return None;
        }
        self.pos += 1;
        let inner = self.parse_until(&["]"]);
        if self.rest().starts_with(']') {
            self.pos += 1;
        }
        Some(inner)
    }

    fn parse_raw_group(&mut self) -> String {
        self.skip_ws();
        if !self.rest().starts_with('{') {
            return String::new();
        }
        self.pos += 1;
        let mut depth = 1usize;
        let start = self.pos;
        while let Some(c) = self.rest().chars().next() {
            self.pos += c.len_utf8();
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return self.src[start..self.pos - 1].to_string();
                    }
                }
                _ => {}
            }
        }
        self.src[start..self.pos].to_string()
    }

    fn read_command_name(&mut self) -> &'a str {
        let start = self.pos;
        if let Some(first) = self.rest().chars().next() {
            if !first.is_ascii_alphabetic() {
                self.pos += first.len_utf8();
                return &self.src[start..self.pos];
            }
        }
        while let Some(c) = self.rest().chars().next() {
            if c.is_ascii_alphabetic() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        &self.src[start..self.pos]
    }

    fn read_delim(&mut self) -> String {
        self.skip_ws();
        if self.rest().starts_with('.') {
            self.pos += 1;
            return String::new();
        }
        if self.rest().starts_with('\\') {
            self.pos += 1;
            let cmd = self.read_command_name();
            return match cmd {
                "{" => "{".into(),
                "}" => "}".into(),
                "|" | "Vert" => "‖".into(),
                "langle" => "⟨".into(),
                "rangle" => "⟩".into(),
                "lfloor" => "⌊".into(),
                "rfloor" => "⌋".into(),
                "lceil" => "⌈".into(),
                "rceil" => "⌉".into(),
                other => other.into(),
            };
        }
        if let Some(c) = self.rest().chars().next() {
            self.pos += c.len_utf8();
            c.to_string()
        } else {
            String::new()
        }
    }

    fn parse_atom(&mut self) -> Option<String> {
        self.skip_ws();
        let first = self.rest().chars().next()?;
        match first {
            '{' => {
                self.pos += 1;
                let inner = self.parse_until(&["}"]);
                if self.rest().starts_with('}') {
                    self.pos += 1;
                }
                Some(inner)
            }
            '\\' => {
                self.pos += 1;
                let cmd = self.read_command_name();
                Some(self.handle_command(cmd))
            }
            '0'..='9' => {
                let start = self.pos;
                while let Some(c) = self.rest().chars().next() {
                    if c.is_ascii_digit() || c == '.' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Some(format!("<mn>{}</mn>", &self.src[start..self.pos]))
            }
            'a'..='z' | 'A'..='Z' => {
                self.pos += 1;
                Some(format!("<mi>{first}</mi>"))
            }
            _ => {
                self.pos += first.len_utf8();
                let mut esc = String::new();
                write_xml_escaped(&mut esc, &first.to_string());
                Some(format!("<mo>{esc}</mo>"))
            }
        }
    }

    fn handle_command(&mut self, cmd: &str) -> String {
        match cmd {
            "frac" | "dfrac" | "tfrac" => {
                let num = self.parse_arg().unwrap_or_else(|| "<mrow/>".into());
                let den = self.parse_arg().unwrap_or_else(|| "<mrow/>".into());
                format!("<mfrac>{num}{den}</mfrac>")
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_arg().unwrap_or_else(|| "<mrow/>".into());
                let den = self.parse_arg().unwrap_or_else(|| "<mrow/>".into());
                format!("<mrow><mo stretchy=\"true\">(</mo><mfrac linethickness=\"0\">{num}{den}</mfrac><mo stretchy=\"true\">)</mo></mrow>")
            }
            "sqrt" => {
                let deg = self.parse_bracket_opt();
                let body = self.parse_arg().unwrap_or_else(|| "<mrow/>".into());
                match deg {
                    Some(d) => format!("<mroot>{body}{d}</mroot>"),
                    None => format!("<msqrt>{body}</msqrt>"),
                }
            }
            "left" => {
                let open = self.read_delim();
                let inner = self.parse_until(&["\\right"]);
                let close = if self.rest().starts_with("\\right") {
                    self.pos += 6;
                    self.read_delim()
                } else {
                    String::new()
                };
                let (mut eo, mut ec) = (String::new(), String::new());
                write_xml_escaped(&mut eo, &open);
                write_xml_escaped(&mut ec, &close);
                format!("<mrow><mo fence=\"true\" stretchy=\"true\">{eo}</mo>{inner}<mo fence=\"true\" stretchy=\"true\">{ec}</mo></mrow>")
            }
            "begin" => {
                let env = self.parse_raw_group();
                let end_marker = format!("\\end{{{env}}}");
                let body_start = self.pos;
                let end_rel = self.rest().find(&end_marker).unwrap_or(self.rest().len());
                let raw_body = &self.src[body_start..body_start + end_rel];
                self.pos = body_start + end_rel;
                if self.rest().starts_with(&end_marker) {
                    self.pos += end_marker.len();
                }
                let mut rows_xml = String::from("<mtable>");
                for row in raw_body.split("\\\\") {
                    if row.trim().is_empty() {
                        continue;
                    }
                    rows_xml.push_str("<mtr>");
                    for cell in row.split('&') {
                        let mut cell_parser = TexParser::new(cell);
                        let cell_mml = cell_parser.parse_until(&[]);
                        let _ = write!(rows_xml, "<mtd>{cell_mml}</mtd>");
                    }
                    rows_xml.push_str("</mtr>");
                }
                rows_xml.push_str("</mtable>");
                match env.as_str() {
                    "pmatrix" => format!("<mrow><mo stretchy=\"true\">(</mo>{rows_xml}<mo stretchy=\"true\">)</mo></mrow>"),
                    "bmatrix" => format!("<mrow><mo stretchy=\"true\">[</mo>{rows_xml}<mo stretchy=\"true\">]</mo></mrow>"),
                    "Bmatrix" => format!("<mrow><mo stretchy=\"true\">{{</mo>{rows_xml}<mo stretchy=\"true\">}}</mo></mrow>"),
                    "vmatrix" => format!("<mrow><mo stretchy=\"true\">|</mo>{rows_xml}<mo stretchy=\"true\">|</mo></mrow>"),
                    "Vmatrix" => format!("<mrow><mo stretchy=\"true\">‖</mo>{rows_xml}<mo stretchy=\"true\">‖</mo></mrow>"),
                    "cases" => format!("<mrow><mo stretchy=\"true\">{{</mo>{rows_xml}</mrow>"),
                    _ => rows_xml,
                }
            }
            "text" | "textrm" | "mbox" | "operatorname" => {
                let raw = self.parse_raw_group();
                let mut esc = String::new();
                write_xml_escaped(&mut esc, &raw);
                format!("<mtext>{esc}</mtext>")
            }
            "mathrm" => format!("<mstyle mathvariant=\"normal\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathbf" | "boldsymbol" | "bm" => format!("<mstyle mathvariant=\"bold\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathit" => format!("<mstyle mathvariant=\"italic\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathbb" => format!("<mstyle mathvariant=\"double-struck\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathcal" | "mathscr" => format!("<mstyle mathvariant=\"script\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathfrak" => format!("<mstyle mathvariant=\"fraktur\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathsf" => format!("<mstyle mathvariant=\"sans-serif\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "mathtt" => format!("<mstyle mathvariant=\"monospace\">{}</mstyle>", self.parse_arg().unwrap_or_default()),
            "hat" | "widehat" => format!("<mover>{}<mo>^</mo></mover>", self.parse_arg().unwrap_or_default()),
            "tilde" | "widetilde" => format!("<mover>{}<mo>~</mo></mover>", self.parse_arg().unwrap_or_default()),
            "bar" | "overline" => format!("<mover>{}<mo>¯</mo></mover>", self.parse_arg().unwrap_or_default()),
            "underline" => format!("<munder>{}<mo>_</mo></munder>", self.parse_arg().unwrap_or_default()),
            "vec" => format!("<mover>{}<mo>→</mo></mover>", self.parse_arg().unwrap_or_default()),
            "dot" => format!("<mover>{}<mo>˙</mo></mover>", self.parse_arg().unwrap_or_default()),
            "ddot" => format!("<mover>{}<mo>¨</mo></mover>", self.parse_arg().unwrap_or_default()),
            "overbrace" => format!("<mover>{}<mo>⏞</mo></mover>", self.parse_arg().unwrap_or_default()),
            "underbrace" => format!("<munder>{}<mo>⏟</mo></munder>", self.parse_arg().unwrap_or_default()),
            "overset" => {
                let top = self.parse_arg().unwrap_or_default();
                let base = self.parse_arg().unwrap_or_default();
                format!("<mover>{base}{top}</mover>")
            }
            "underset" => {
                let bot = self.parse_arg().unwrap_or_default();
                let base = self.parse_arg().unwrap_or_default();
                format!("<munder>{base}{bot}</munder>")
            }
            "," | ";" | ":" | " " | "quad" | "qquad" => "<mspace/>".to_string(),
            "!" | "displaystyle" | "textstyle" | "limits" | "nolimits" => String::new(),
            "{" => "<mo>{</mo>".to_string(),
            "}" => "<mo>}</mo>".to_string(),
            "%" => "<mo>%</mo>".to_string(),
            "$" => "<mo>$</mo>".to_string(),
            "&" => "<mo>&amp;</mo>".to_string(),
            "_" => "<mo>_</mo>".to_string(),
            "\\" => "<mspace/>".to_string(),
            other => {
                if let Some((tag, sym)) = tex_symbol(other) {
                    let mut esc = String::new();
                    write_xml_escaped(&mut esc, sym);
                    format!("<{tag}>{esc}</{tag}>")
                } else {
                    let mut esc = String::new();
                    write_xml_escaped(&mut esc, other);
                    format!("<mi>{esc}</mi>")
                }
            }
        }
    }
}

fn tex_symbol(cmd: &str) -> Option<(&'static str, &'static str)> {
    Some(match cmd {
        // 希腊字母（小写 & 大写）
        "alpha" => ("mi", "α"), "beta" => ("mi", "β"), "gamma" => ("mi", "γ"),
        "delta" => ("mi", "δ"), "epsilon" => ("mi", "ϵ"), "varepsilon" => ("mi", "ε"),
        "zeta" => ("mi", "ζ"), "eta" => ("mi", "η"), "theta" => ("mi", "θ"),
        "vartheta" => ("mi", "ϑ"), "iota" => ("mi", "ι"), "kappa" => ("mi", "κ"),
        "lambda" => ("mi", "λ"), "mu" => ("mi", "μ"), "nu" => ("mi", "ν"),
        "xi" => ("mi", "ξ"), "pi" => ("mi", "π"), "varpi" => ("mi", "ϖ"),
        "rho" => ("mi", "ρ"), "varrho" => ("mi", "ϱ"), "sigma" => ("mi", "σ"),
        "varsigma" => ("mi", "ς"), "tau" => ("mi", "τ"), "upsilon" => ("mi", "υ"),
        "phi" => ("mi", "ϕ"), "varphi" => ("mi", "φ"), "chi" => ("mi", "χ"),
        "psi" => ("mi", "ψ"), "omega" => ("mi", "ω"),
        "Gamma" => ("mi", "Γ"), "Delta" => ("mi", "Δ"), "Theta" => ("mi", "Θ"),
        "Lambda" => ("mi", "Λ"), "Xi" => ("mi", "Ξ"), "Pi" => ("mi", "Π"),
        "Sigma" => ("mi", "Σ"), "Upsilon" => ("mi", "Υ"), "Phi" => ("mi", "Φ"),
        "Psi" => ("mi", "Ψ"), "Omega" => ("mi", "Ω"),
        // 大型运算符
        "sum" => ("mo", "∑"), "prod" => ("mo", "∏"), "coprod" => ("mo", "∐"),
        "int" => ("mo", "∫"), "iint" => ("mo", "∬"), "iiint" => ("mo", "∭"), "oint" => ("mo", "∮"),
        "bigcup" => ("mo", "⋃"), "bigcap" => ("mo", "⋂"), "bigvee" => ("mo", "⋁"),
        "bigwedge" => ("mo", "⋀"), "bigoplus" => ("mo", "⨁"), "bigotimes" => ("mo", "⨂"),
        // 常用运算符、关系符与箭头
        "infty" => ("mi", "∞"), "partial" => ("mo", "∂"), "nabla" => ("mo", "∇"),
        "pm" => ("mo", "±"), "mp" => ("mo", "∓"), "times" => ("mo", "×"), "div" => ("mo", "÷"),
        "cdot" => ("mo", "·"), "ast" => ("mo", "∗"), "star" => ("mo", "⋆"), "circ" => ("mo", "∘"),
        "leq" | "le" => ("mo", "≤"), "geq" | "ge" => ("mo", "≥"), "neq" | "ne" => ("mo", "≠"),
        "approx" => ("mo", "≈"), "equiv" => ("mo", "≡"), "sim" => ("mo", "∼"), "simeq" => ("mo", "≃"),
        "cong" => ("mo", "≅"), "propto" => ("mo", "∝"), "ll" => ("mo", "≪"), "gg" => ("mo", "≫"),
        "in" => ("mo", "∈"), "notin" => ("mo", "∉"), "ni" => ("mo", "∋"),
        "subset" => ("mo", "⊂"), "supset" => ("mo", "⊃"), "subseteq" => ("mo", "⊆"), "supseteq" => ("mo", "⊇"),
        "cup" => ("mo", "∪"), "cap" => ("mo", "∩"), "emptyset" | "varnothing" => ("mi", "∅"),
        "forall" => ("mo", "∀"), "exists" => ("mo", "∃"), "neg" | "lnot" => ("mo", "¬"),
        "land" | "wedge" => ("mo", "∧"), "lor" | "vee" => ("mo", "∨"), "oplus" => ("mo", "⊕"), "otimes" => ("mo", "⊗"),
        "to" | "rightarrow" => ("mo", "→"), "leftarrow" => ("mo", "←"), "leftrightarrow" => ("mo", "↔"),
        "Rightarrow" | "implies" => ("mo", "⇒"), "Leftarrow" => ("mo", "⇐"), "Leftrightarrow" | "iff" => ("mo", "⇔"),
        "mapsto" => ("mo", "↦"), "uparrow" => ("mo", "↑"), "downarrow" => ("mo", "↓"),
        "ldots" | "dots" => ("mo", "…"), "cdots" => ("mo", "⋯"), "vdots" => ("mo", "⋮"), "ddots" => ("mo", "⋱"),
        "angle" => ("mo", "∠"), "perp" => ("mo", "⊥"), "parallel" => ("mo", "∥"), "triangle" => ("mo", "△"),
        "degree" => ("mo", "°"), "prime" => ("mo", "′"), "hbar" => ("mi", "ℏ"), "ell" => ("mi", "ℓ"),
        "Re" => ("mo", "ℜ"), "Im" => ("mo", "ℑ"), "aleph" => ("mi", "ℵ"),
        // 常见直立数学函数
        "sin" => ("mi", "sin"), "cos" => ("mi", "cos"), "tan" => ("mi", "tan"),
        "cot" => ("mi", "cot"), "sec" => ("mi", "sec"), "csc" => ("mi", "csc"),
        "arcsin" => ("mi", "arcsin"), "arccos" => ("mi", "arccos"), "arctan" => ("mi", "arctan"),
        "sinh" => ("mi", "sinh"), "cosh" => ("mi", "cosh"), "tanh" => ("mi", "tanh"),
        "log" => ("mi", "log"), "ln" => ("mi", "ln"), "exp" => ("mi", "exp"),
        "lim" => ("mi", "lim"), "limsup" => ("mi", "lim sup"), "liminf" => ("mi", "lim inf"),
        "max" => ("mi", "max"), "min" => ("mi", "min"), "sup" => ("mi", "sup"), "inf" => ("mi", "inf"),
        "arg" => ("mi", "arg"), "det" => ("mi", "det"), "dim" => ("mi", "dim"),
        "gcd" => ("mi", "gcd"), "ker" => ("mi", "ker"), "Pr" => ("mi", "Pr"), "mod" => ("mi", "mod"),
        _ => return None,
    })
}
