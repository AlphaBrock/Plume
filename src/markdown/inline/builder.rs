//! 将 `mdast` 行内子树编译为 `InlineView` 的遍历构建器。

use std::collections::HashMap;
use std::ops::Range;

use markdown::mdast::Node;

use crate::markdown::inline::{
    ATOM_CHAR, ATOM_LEN, Atom, Elem, InlineView, Kind, Seg, Style, html_attr, html_pair_end, is_br, pos,
};
use crate::markdown::inline::scan::{Pattern, Piece, align, find_patterns};
use crate::markdown::wikilink::{WikiLink, unmask};

pub(super) struct Builder<'a> {
    pub(super) src: &'a str,
    pub(super) reveal: Option<usize>,
    pub(super) fn_numbers: HashMap<String, usize>,
    pub(super) defs_map: HashMap<String, (String, Option<String>)>,
    /// 这段里的双链；`masked` 时语法树是盖住双链内部后解析的
    pub(super) wikis: Vec<WikiLink>,
    pub(super) masked: bool,
    pub(super) view: InlineView,
    /// 下一个待输出的源码偏移
    pub(super) cursor: usize,
}

impl<'a> Builder<'a> {
    fn revealed(&self, r: &Range<usize>) -> bool {
        self.reveal.is_some_and(|c| r.start <= c && c <= r.end)
    }

    fn push_run(&mut self, disp: Range<usize>, style: &Style) {
        if disp.is_empty() {
            return;
        }
        if let Some((last, s)) = self.view.runs.last_mut()
            && last.end == disp.start && s == style
        {
            last.end = disp.end;
            return;
        }
        self.view.runs.push((disp, style.clone()));
    }

    fn push(&mut self, src: Range<usize>, text: &str, exact: bool, style: &Style) {
        let start = self.view.display.len();
        self.view.display.push_str(text);
        let end = self.view.display.len();
        let exact = exact && src.len() == text.len();
        // 合并连续的精确映射段，将 InlineView.segs 从每字符 40B 压缩约 30-40 倍
        if exact
            && self
                .view
                .segs
                .last()
                .is_some_and(|last| last.exact && last.disp.end == start && last.src.end == src.start)
        {
            if let Some(last) = self.view.segs.last_mut() {
                last.disp.end = end;
                last.src.end = src.end;
            }
        } else {
            self.view.segs.push(Seg {
                disp: start..end,
                src: src.clone(),
                exact,
            });
        }
        self.push_run(start..end, style);
        self.cursor = self.cursor.max(src.end);
    }

    fn atom(&mut self, src: Range<usize>, atom: Atom) {
        let start = self.view.display.len();
        self.view.atoms.push((start, atom));
        self.view.display.push(ATOM_CHAR);
        self.view.segs.push(Seg {
            disp: start..start + ATOM_LEN,
            src: src.clone(),
            exact: false,
        });
        self.cursor = self.cursor.max(src.end);
    }

    /// 原样输出源码（露出的符号、没被任何节点覆盖的空白；软换行始终按换行显示，避免单击聚焦时重排跳动）
    fn exact_src(&mut self, r: Range<usize>, style: &Style) {
        if r.is_empty() {
            return;
        }
        let text = &self.src[r.clone()];
        self.push(r, text, true, style);
    }

    fn hide(&mut self, r: Range<usize>) {
        self.cursor = self.cursor.max(r.end);
    }

    pub(super) fn gap_to(&mut self, at: usize, style: &Style) {
        if self.cursor < at {
            let r = self.cursor..at;
            self.exact_src(r, style);
        }
    }

    fn marker_style(style: &Style) -> Style {
        Style {
            marker: true,
            ..style.clone()
        }
    }

    fn elem(&mut self, kind: Kind, src: Range<usize>, inner: Range<usize>) -> usize {
        self.view.elems.push(Elem {
            kind,
            src,
            inner,
            url: None,
            title: None,
            alt: None,
            label: None,
        });
        self.view.elems.len() - 1
    }

    pub(super) fn children(&mut self, kids: &[Node], style: &Style) {
        let mut i = 0;
        while i < kids.len() {
            if let Some((tag, j)) = html_pair_end(kids, i)
                && let (Some(open_r), Some(close_r)) = (pos(&kids[i]), pos(&kids[j]))
            {
                self.html_pair(&tag, open_r, close_r, &kids[i + 1..j], style);
                i = j + 1;
                continue;
            }
            self.node(&kids[i], style);
            i += 1;
        }
    }

    fn html_pair(&mut self, tag: &str, open_r: Range<usize>, close_r: Range<usize>, inner: &[Node], style: &Style) {
        let whole = open_r.start..close_r.end;
        let inner_r = open_r.end..close_r.start;
        let kind = match tag {
            "sup" => Kind::Sup,
            "sub" => Kind::Sub,
            "a" => Kind::Link,
            _ => Kind::HtmlPair,
        };
        let raw_open = &self.src[open_r.clone()];
        let parsed = crate::markdown::html_ast::parse_inline_open_tag_style(tag, raw_open);
        let idx = self.elem(kind, whole.clone(), inner_r.clone());
        self.view.elems[idx].label = Some(tag.to_string());
        if let Some(href) = parsed.link.clone() {
            self.view.elems[idx].url = Some(href);
        }
        let revealed = self.revealed(&whole);
        self.gap_to(whole.start, style);
        if matches!(kind, Kind::Sup | Kind::Sub) && !revealed {
            let text = plain_of(inner);
            if is_short_inline_script(inner, &text) {
                let atom = if kind == Kind::Sup {
                    Atom::Sup { text }
                } else {
                    Atom::Sub { text }
                };
                self.atom(whole, atom);
                return;
            }
        }
        let mut inner_style = style.clone();
        if kind == Kind::Sub && inner_style.fg_color.is_none() {
            inner_style.dimmed = true;
        }
        if parsed.bold {
            inner_style.bold = true;
        }
        if parsed.italic {
            inner_style.italic = true;
        }
        if parsed.strike {
            inner_style.strike = true;
        }
        if parsed.underline {
            inner_style.underline = true;
        }
        if parsed.mark {
            inner_style.highlight = true;
        }
        if parsed.code || parsed.kbd {
            inner_style.code = true;
        }
        if let Some(c) = parsed.color {
            inner_style.fg_color = Some(c);
        }
        if let Some(bg) = parsed.bg_color {
            inner_style.bg_color = Some(bg);
        }
        if let Some(href) = parsed.link {
            inner_style.link = Some(href);
        }
        if revealed {
            self.exact_src(open_r.clone(), &Self::marker_style(style));
        } else {
            self.hide(open_r.clone());
        }
        self.children(inner, &inner_style);
        self.gap_to(close_r.start, &inner_style);
        if revealed {
            self.exact_src(close_r, &Self::marker_style(style));
        } else {
            self.hide(close_r);
        }
    }

    /// 两侧带符号、内容是子节点的元素（加粗、斜体、删除线、链接）
    fn wrap(&mut self, kind: Kind, r: Range<usize>, kids: &[Node], style: &Style, inner_style: &Style) -> usize {
        let first = kids.first().and_then(pos).map_or(r.end, |p| p.start);
        let last = kids.last().and_then(pos).map_or(first, |p| p.end);
        let idx = self.elem(kind, r.clone(), first..last);
        let revealed = self.revealed(&r);
        self.gap_to(r.start, style);
        if revealed {
            self.exact_src(r.start..first, &Self::marker_style(style));
        } else {
            self.hide(r.start..first);
        }
        self.children(kids, inner_style);
        self.gap_to(last, inner_style);
        if revealed {
            self.exact_src(last..r.end, &Self::marker_style(style));
        } else {
            self.hide(last..r.end);
        }
        idx
    }

    fn text(&mut self, r: Range<usize>, value: &str, style: &Style) {
        // markdown-rs 的文本节点以转义开头时，位置不含那个反斜杠：补回来，否则反斜杠会被原样显示
        let mut r = r;
        if r.start > self.cursor && self.src[..r.start].ends_with('\\') {
            let next = self.src[r.start..].chars().next();
            if next.is_some_and(|c| c.is_ascii_punctuation()) && value.starts_with(next.unwrap()) {
                r.start -= 1;
            }
        }
        self.gap_to(r.start, style);
        let wikis: Vec<&WikiLink> =
            self.wikis.iter().filter(|w| r.start <= w.src.start && w.src.end <= r.end).collect();
        let restored = (self.masked && !wikis.is_empty()).then(|| unmask(value, self.src, &wikis));
        let pieces = align(&self.src[r.clone()], r.start, restored.as_deref().unwrap_or(value), true);
        let disp: String = pieces.iter().map(|p| p.disp.as_str()).collect();
        let mut patterns = find_patterns(&disp);
        if style.link.is_some() {
            // 链接不能套链接：文字本身是网址时，点击去的是外层的地址
            patterns.retain(|p| p.url.is_none());
        }
        // 每个片段在显示里的起点
        let mut starts = Vec::with_capacity(pieces.len());
        let mut acc = 0;
        for p in &pieces {
            starts.push(acc);
            acc += p.disp.len();
        }
        if !wikis.is_empty() {
            // 双链按源码认出来，换算成显示偏移；和它重叠的其他扩展语法（如 `[[a:smile:]]`）让位
            let disp_at = |s: usize| pieces.iter().position(|p| p.src.start >= s).map_or(disp.len(), |ix| starts[ix]);
            let links: Vec<Pattern> = wikis
                .iter()
                .map(|w| {
                    let shown = w.shown();
                    Pattern {
                        kind: Kind::Link,
                        open: disp_at(w.src.start)..disp_at(shown.start),
                        close: disp_at(shown.end)..disp_at(w.src.end),
                        emoji: None,
                        url: Some(w.url(self.src)),
                    }
                })
                .collect();
            patterns.retain(|p| !links.iter().any(|l| p.open.start < l.close.end && l.open.start < p.close.end));
            patterns.extend(links);
            patterns.sort_by_key(|p| p.open.start);
        }
        let src_at = |d: usize, end: bool| -> usize {
            // 显示偏移 d（片段边界）对应的源码偏移
            for (ix, p) in pieces.iter().enumerate() {
                let s = starts[ix];
                if !end && s >= d && !p.disp.is_empty() {
                    return p.src.start;
                }
                if end && s + p.disp.len() >= d && !p.disp.is_empty() && s < d {
                    return p.src.end;
                }
            }
            r.end
        };
        let mut pi = 0;
        let mut pat_ix = 0;
        while pi < pieces.len() {
            let d = starts[pi];
            let p = &pieces[pi];
            let pat = patterns.get(pat_ix).filter(|pt| pt.open.start <= d && d < pt.close.end);
            match pat {
                Some(pt) => {
                    let el_src = src_at(pt.open.start, false)..src_at(pt.close.end, true);
                    let inner_src = src_at(pt.open.end, false)..src_at(pt.close.start, true);
                    let revealed = self.revealed(&el_src);
                    if d == pt.open.start {
                        let idx = self.elem(pt.kind, el_src.clone(), inner_src.clone());
                        self.view.elems[idx].url = pt.url.clone();
                        if !revealed && matches!(pt.kind, Kind::Sup | Kind::Emoji) {
                            let atom_text = disp[pt.open.end..pt.close.start].to_string();
                            if pt.kind == Kind::Emoji {
                                let e = pt.emoji.unwrap_or("");
                                self.push(el_src.clone(), e, false, style);
                                while pi < pieces.len() && starts[pi] < pt.close.end {
                                    pi += 1;
                                }
                                pat_ix += 1;
                                continue;
                            } else if !atom_text.is_empty()
                                && !atom_text.contains('\n')
                                && atom_text.chars().count() <= 16
                            {
                                self.atom(el_src.clone(), Atom::Sup { text: atom_text });
                                while pi < pieces.len() && starts[pi] < pt.close.end {
                                    pi += 1;
                                }
                                pat_ix += 1;
                                continue;
                            }
                        }
                    }
                    let in_marker = (pt.open.start <= d && d < pt.open.end) || (pt.close.start <= d && d < pt.close.end);
                    if in_marker {
                        if revealed {
                            self.push(p.src.clone(), &p.disp, p.exact, &Self::marker_style(style));
                        } else {
                            self.hide(p.src.clone());
                        }
                    } else {
                        let mut st = style.clone();
                        if pt.kind == Kind::Highlight {
                            st.highlight = true;
                        }
                        st.link = pt.url.clone().or(st.link);
                        self.piece(p, &st);
                    }
                    if d + p.disp.len() >= pt.close.end {
                        pat_ix += 1;
                    }
                }
                None => self.piece(p, style),
            }
            pi += 1;
        }
        self.cursor = self.cursor.max(r.end);
    }

    fn piece(&mut self, p: &Piece, style: &Style) {
        if p.disp.is_empty() {
            self.hide(p.src.clone());
        } else {
            self.push(p.src.clone(), &p.disp, p.exact, style);
        }
    }

    fn node(&mut self, n: &Node, style: &Style) {
        let Some(r) = pos(n) else {
            return;
        };
        if r.end > self.src.len() {
            return;
        }
        match n {
            Node::Text(t) => self.text(r, &t.value, style),
            Node::Strong(s) => {
                let inner = Style { bold: true, ..style.clone() };
                self.wrap(Kind::Strong, r, &s.children, style, &inner);
            }
            Node::Emphasis(e) => {
                let inner = Style { italic: true, ..style.clone() };
                self.wrap(Kind::Emphasis, r, &e.children, style, &inner);
            }
            Node::Delete(d) => {
                let inner = Style { strike: true, ..style.clone() };
                self.wrap(Kind::Delete, r, &d.children, style, &inner);
            }
            // markdown-rs 会在链接文字里再认出网址；链接不能套链接，按普通文字显示
            Node::Link(l) if style.link.is_some() => self.children(&l.children, style),
            Node::Link(l) => {
                let inner = Style {
                    link: Some(l.url.clone()),
                    ..style.clone()
                };
                let idx = self.wrap(Kind::Link, r, &l.children, style, &inner);
                self.view.elems[idx].url = Some(l.url.clone());
                self.view.elems[idx].title = l.title.clone();
            }
            Node::LinkReference(l) => {
                let key = l.identifier.to_lowercase();
                let (url, title) = self.defs_map.get(&key).cloned().unwrap_or_default();
                let inner = Style {
                    link: Some(url.clone()),
                    ..style.clone()
                };
                let idx = self.wrap(Kind::Link, r, &l.children, style, &inner);
                self.view.elems[idx].url = Some(url);
                self.view.elems[idx].title = title;
                self.view.elems[idx].label = Some(l.label.clone().unwrap_or_else(|| l.identifier.clone()));
            }
            Node::InlineCode(c) => {
                let src = &self.src[r.clone()];
                let ticks = src.bytes().take_while(|b| *b == b'`').count();
                let inner_r = r.start + ticks..r.end.saturating_sub(ticks).max(r.start + ticks);
                self.elem(Kind::Code, r.clone(), inner_r.clone());
                let revealed = self.revealed(&r);
                self.gap_to(r.start, style);
                let code_style = Style { code: true, ..style.clone() };
                if revealed {
                    self.exact_src(r.start..inner_r.start, &Self::marker_style(&code_style));
                } else {
                    self.hide(r.start..inner_r.start);
                }
                let pieces = align(&self.src[inner_r.clone()], inner_r.start, &c.value, false);
                for p in &pieces {
                    self.piece(p, &code_style);
                }
                self.cursor = self.cursor.max(inner_r.end);
                if revealed {
                    self.exact_src(inner_r.end..r.end, &Self::marker_style(&code_style));
                } else {
                    self.hide(inner_r.end..r.end);
                }
            }
            Node::InlineMath(m) => {
                self.elem(Kind::Math, r.clone(), r.clone());
                self.gap_to(r.start, style);
                if self.revealed(&r) {
                    let st = Style { code: true, marker: true, ..style.clone() };
                    self.exact_src(r, &st);
                } else {
                    self.atom(r, Atom::Math { tex: m.value.clone() });
                }
            }
            Node::Image(img) => {
                self.image(r, img.alt.clone(), img.url.clone(), img.title.clone(), None, style, None, None);
            }
            Node::ImageReference(img) => {
                let key = img.identifier.to_lowercase();
                let (url, title) = self.defs_map.get(&key).cloned().unwrap_or_default();
                let label = img.label.clone().unwrap_or_else(|| img.identifier.clone());
                self.image(r, img.alt.clone(), url, title, Some(label), style, None, None);
            }
            Node::Html(h) => {
                let v = h.value.as_str();
                let lower = v.to_ascii_lowercase();
                self.gap_to(r.start, style);
                if lower.starts_with("<img") {
                    let url = html_attr(v, "src").unwrap_or_default();
                    let alt = html_attr(v, "alt").unwrap_or_default();
                    let w = html_attr(v, "width").and_then(|s| s.trim_end_matches("px").parse().ok());
                    let h2 = html_attr(v, "height").and_then(|s| s.trim_end_matches("px").parse().ok());
                    self.image(r, alt, url, None, None, style, w, h2);
                } else if is_br(v) {
                    self.elem(Kind::Break, r.clone(), r.clone());
                    if self.revealed(&r) {
                        self.exact_src(r.clone(), &Self::marker_style(style));
                    }
                    let st = style.clone();
                    let at = r.end;
                    self.push(at..at, "\n", false, &st);
                    self.cursor = self.cursor.max(r.end);
                } else if lower.starts_with("<!--") {
                    self.elem(Kind::Comment, r.clone(), r.clone());
                    if self.revealed(&r) {
                        self.exact_src(r, &Self::marker_style(style));
                    } else {
                        self.hide(r);
                    }
                } else {
                    // 不认识的标签原样显示成语法符号的样子
                    self.exact_src(r, &Self::marker_style(style));
                }
            }
            Node::Break(_) => {
                self.elem(Kind::Break, r.clone(), r.clone());
                self.gap_to(r.start, style);
                let backslash = self.src[r.clone()].starts_with('\\');
                if backslash && self.revealed(&r) {
                    self.exact_src(r.start..r.start + 1, &Self::marker_style(style));
                    self.push(r.start + 1..r.end, "\n", false, style);
                } else {
                    self.push(r, "\n", false, style);
                }
            }
            Node::FootnoteReference(f) => {
                self.elem(Kind::FootnoteRef, r.clone(), r.clone());
                self.gap_to(r.start, style);
                if self.revealed(&r) {
                    self.exact_src(r, &Self::marker_style(style));
                } else {
                    let label = f.label.clone().unwrap_or_else(|| f.identifier.clone());
                    let number = self.fn_numbers.get(&f.identifier.to_lowercase()).copied().unwrap_or(0);
                    self.atom(r, Atom::FootnoteRef { label, number });
                }
            }
            other => {
                if let Some(kids) = other.children() {
                    self.children(kids, style);
                } else {
                    self.gap_to(r.end, style);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn image(
        &mut self,
        r: Range<usize>,
        alt: String,
        url: String,
        title: Option<String>,
        label: Option<String>,
        style: &Style,
        width: Option<u32>,
        height: Option<u32>,
    ) {
        let idx = self.elem(Kind::Image, r.clone(), r.clone());
        {
            let e = &mut self.view.elems[idx];
            e.url = Some(url.clone());
            e.alt = Some(alt.clone());
            e.title = title;
            e.label = label;
        }
        // 替代文字的源码范围，改替代文字时用
        let src = &self.src[r.clone()];
        if src.starts_with("![")
            && let Some(close) = src.find("](").or_else(|| src.find("][")).or_else(|| src.rfind(']'))
        {
            self.view.elems[idx].inner = r.start + 2..r.start + close;
        }
        self.gap_to(r.start, style);
        let atom = Atom::Image {
            alt,
            url,
            width,
            height,
        };
        if self.revealed(&r) {
            self.exact_src(r.clone(), &Self::marker_style(style));
            // 露出源码时强制换行，让渲染图片独立成行显示在源码下方，避免长路径末段文字与大图挤在同一行
            let at = r.end;
            self.push(at..at, "\n", false, &Style::default());
            self.atom(at..at, atom);
            if !self.src[at..].is_empty() && !self.src[at..].starts_with('\n') {
                self.push(at..at, "\n", false, &Style::default());
            }
        } else {
            self.atom(r, atom);
        }
    }
}

/// 仅短纯文本上下标（如 `H<sub>2</sub>O`、`x<sup>2n+1</sup>`）渲染为带基线偏移的行内原子；
/// 长说明段或包含行内代码/链接/加粗的 `<sub>...</sub>` 走常规行内排版，自动随编辑器宽度换行，避免超宽溢出。
fn is_short_inline_script(inner: &[Node], text: &str) -> bool {
    !text.is_empty()
        && !text.contains('\n')
        && text.chars().count() <= 16
        && inner.iter().all(|n| matches!(n, Node::Text(_)))
}

pub(super) fn plain_of(nodes: &[Node]) -> String {
    let mut out = String::new();
    for n in nodes {
        match n {
            Node::Text(t) => out.push_str(&t.value),
            Node::InlineCode(c) => out.push_str(&c.value),
            other => {
                if let Some(kids) = other.children() {
                    out.push_str(&plain_of(kids));
                }
            }
        }
    }
    out
}

