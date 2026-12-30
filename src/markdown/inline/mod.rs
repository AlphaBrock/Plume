//! 行内 Markdown 以源码为准：用 markdown-rs 解析出显示文本、样式、原子（图片、公式、上下标、脚注编号）
//! 和“显示偏移 ↔ 源码偏移”对照表。光标所在的元素露出语法符号，其余元素隐藏符号。
//!
//! 源码里的一个字节要么原样显示（exact，逐字节对应），要么被隐藏（语法符号），要么折成一个显示单元
//! （opaque：转义 `\*`、实体 `&copy;`、图片、公式、硬换行）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use markdown::mdast::Node;
use markdown::{ParseOptions, to_mdast};

use crate::markdown::wikilink;

/// 原子（图片、公式、上下标、脚注编号）在显示文本里的占位符，和 editor_host 一致占 3 字节。
pub const ATOM_CHAR: char = '\u{FFFC}';
pub const ATOM_LEN: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub underline: bool,
    pub highlight: bool,
    /// 行内 HTML 前景色（如 `<font color="red">` / `<span style="color:#2563eb">`）
    pub fg_color: Option<[u8; 4]>,
    /// 行内 HTML 背景色（如 `<span style="background-color:#fef2f2">` / `<mark style="background:...">`）
    pub bg_color: Option<[u8; 4]>,
    pub link: Option<String>,
    /// 柔和弱化前景色（用于多行换行展示的长 `<sub>...</sub>` 注释块）
    pub dimmed: bool,
    /// 露出的语法符号
    pub marker: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Atom {
    Image {
        alt: String,
        url: String,
        width: Option<u32>,
        height: Option<u32>,
    },
    Math {
        tex: String,
    },
    Sup {
        text: String,
    },
    Sub {
        text: String,
    },
    FootnoteRef {
        label: String,
        number: usize,
    },
}

impl Atom {
    /// 统计、搜索、大纲里用的文字
    pub fn plain(&self) -> String {
        match self {
            Atom::Image { alt, .. } => alt.clone(),
            Atom::Math { tex } => tex.clone(),
            Atom::Sup { text } | Atom::Sub { text } => text.clone(),
            Atom::FootnoteRef { number, .. } => number.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Strong,
    Emphasis,
    Delete,
    Code,
    Link,
    Image,
    Math,
    Highlight,
    Sup,
    Sub,
    /// `<u>`、`<kbd>`、`<b>` 这类成对 HTML 标签
    HtmlPair,
    FootnoteRef,
    Break,
    Comment,
    Emoji,
}

impl Kind {
    /// 拆段落、删除时可以在中间断开、两边各补符号的元素
    fn splittable(self) -> bool {
        matches!(
            self,
            Kind::Strong
                | Kind::Emphasis
                | Kind::Delete
                | Kind::Code
                | Kind::Link
                | Kind::Highlight
                | Kind::HtmlPair
                | Kind::Sup
                | Kind::Sub
        )
    }

    /// 两段拼接时首尾相同的符号可以合并
    fn mergeable(self) -> bool {
        matches!(
            self,
            Kind::Strong | Kind::Emphasis | Kind::Delete | Kind::Highlight | Kind::HtmlPair
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elem {
    pub kind: Kind,
    /// 整个元素的源码范围
    pub src: Range<usize>,
    /// 内容范围（不含两侧符号）；原子元素等于整个范围
    pub inner: Range<usize>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub alt: Option<String>,
    /// 引用式链接/图片的标签
    pub label: Option<String>,
}

impl Elem {
    /// `[[双链]]`：地址写成 `[[文件名#标题]]`
    pub fn is_wiki(&self) -> bool {
        self.kind == Kind::Link && self.url.as_deref().is_some_and(|u| u.starts_with("[["))
    }

    /// 里面能不能放换行，放进去这个元素还成立。`src` 是所在的整段源码。
    /// 双链、尖括号网址、`[标签]` 式链接、图片、脚注引用、表情、注释、`^上标^` 里都放不了
    pub fn holds_break(&self, src: &str) -> bool {
        match self.kind {
            Kind::Image | Kind::FootnoteRef | Kind::Emoji | Kind::Comment => false,
            Kind::Sup => !src[self.src.clone()].starts_with('^'),
            Kind::Link => {
                let raw = &src[self.src.clone()];
                let html = raw.starts_with('<') && self.label.as_deref() == Some("a");
                let label_only = raw.starts_with('[') && matches!(&src[self.inner.end..self.src.end], "]" | "][]");
                html || !(self.is_wiki() || raw.starts_with('<') || label_only)
            }
            _ => true,
        }
    }

    /// 能在中间断开、两边各补符号。没有显示文本的双链断开就成了两个找不到的文件名，不能断
    pub fn splittable(&self) -> bool {
        self.kind.splittable() && !(self.is_wiki() && self.inner.start == self.src.start + 2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Seg {
    disp: Range<usize>,
    src: Range<usize>,
    exact: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlineView {
    pub display: String,
    pub runs: Vec<(Range<usize>, Style)>,
    /// (显示偏移, 原子)，按偏移排序
    pub atoms: Vec<(usize, Atom)>,
    /// 所有元素，按源码起点排序
    pub elems: Vec<Elem>,
    segs: Vec<Seg>,
    src_len: usize,
}

/// 只解析行内：关掉会把段落变成别的块的构造，保留定义（引用式链接、脚注靠它解析）
fn inline_options() -> ParseOptions {
    let mut opts = ParseOptions::gfm();
    // 严格要求双波浪线 `~~text~~` 才渲染为删除线，避免正文中的 `~1 ms`、`20~60` 被误判为删除线
    opts.gfm_strikethrough_single_tilde = false;
    let c = &mut opts.constructs;
    c.heading_atx = false;
    c.heading_setext = false;
    c.list_item = false;
    c.block_quote = false;
    c.code_indented = false;
    c.code_fenced = false;
    c.thematic_break = false;
    c.html_flow = false;
    c.gfm_table = false;
    c.gfm_task_list_item = false;
    c.math_flow = false;
    c.math_text = true;
    c.frontmatter = false;
    opts
}

fn pos(node: &Node) -> Option<Range<usize>> {
    node.position().map(|p| p.start.offset..p.end.offset)
}

/// 引用标签的宽松归一化：空白折叠成单个空格（去掉首尾），再做 lower→upper 近似 Unicode 大小写折叠。
fn fold_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        for lower in ch.to_lowercase() {
            out.extend(lower.to_uppercase());
        }
    }
    out
}

/// 一条定义：在定义串里的字节范围（含续行），脚注另带（小写标签，按全文出现顺序的编号）
type DefEntry = (Range<usize>, Option<(String, usize)>);

/// 文档定义的索引。各叶子共享同一个定义串 `Arc<str>`，只在它变化时解析一次；叶子按自己正文里的
/// `[...]` 去查，单个叶子的开销与它的引用数成正比，而不是与全文定义数成正比。
///
/// 以前每个叶子都把全文定义原样拼到自己后面交给 markdown-rs 解析，开销是「叶子数 × 定义总长」，
/// 脚注多的大文档打开时会长时间卡死。
struct DefsIndex {
    defs: Arc<str>,
    /// 每条定义在 `defs` 里的字节范围（含续行），脚注另带（小写标签，按全文出现顺序的编号）
    entries: Vec<DefEntry>,
    /// 归一化标签（脚注带 `^` 前缀）→ 条目序号
    by_label: HashMap<String, Vec<usize>>,
    /// 标签解析不出或含转义的条目：宁多勿少，总是带上
    always: Vec<usize>,
}

impl DefsIndex {
    fn new(defs: Arc<str>) -> Self {
        let mut entries: Vec<DefEntry> = Vec::new();
        let mut by_label: HashMap<String, Vec<usize>> = HashMap::new();
        let mut always = Vec::new();
        let mut footnote_order: HashMap<String, usize> = HashMap::new();
        let mut offset = 0;
        for line in defs.split_inclusive('\n') {
            let start = offset;
            offset += line.len();
            let t = line.trim_start();
            if !t.starts_with('[') {
                // 不以 `[` 开头的是上一条定义的续行（如换行后的标题），并入上一条
                if let Some(last) = entries.last_mut() {
                    last.0.end = offset;
                }
                continue;
            }
            let ix = entries.len();
            let footnote = t
                .strip_prefix("[^")
                .and_then(|rest| rest.find("]:").map(|end| &rest[..end]));
            let mut footnote_info = None;
            if let Some(label) = footnote {
                let key = label.to_lowercase();
                let next = footnote_order.len() + 1;
                let number = *footnote_order.entry(key.clone()).or_insert(next);
                footnote_info = Some((key, number));
                by_label.entry(fold_label(&format!("^{label}"))).or_default().push(ix);
            } else {
                match t[1..].find("]:").map(|end| &t[1..1 + end]) {
                    Some(label) if !label.contains('\\') && !fold_label(label).is_empty() => {
                        by_label.entry(fold_label(label)).or_default().push(ix);
                    }
                    _ => always.push(ix),
                }
            }
            entries.push((start..offset, footnote_info));
        }
        Self { defs, entries, by_label, always }
    }

    /// 挑出 `src` 可能引用到的定义（保持全文顺序）和这些脚注的编号
    fn select(&self, src: &str) -> (String, HashMap<String, usize>) {
        let mut kept = String::new();
        let mut numbers = HashMap::new();
        // 链接引用和脚注引用都要写 `[`，没有就不可能引用任何定义
        if self.entries.is_empty() || !src.contains('[') {
            return (kept, numbers);
        }
        let mut picked = self.always.clone();
        for label in bracket_labels(src) {
            if let Some(ixs) = self.by_label.get(&fold_label(label)) {
                picked.extend_from_slice(ixs);
            }
        }
        picked.sort_unstable();
        picked.dedup();
        for ix in picked {
            let (range, footnote) = &self.entries[ix];
            let text = &self.defs[range.clone()];
            kept.push_str(text);
            if !text.ends_with('\n') {
                kept.push('\n');
            }
            if let Some((key, number)) = footnote {
                numbers.entry(key.clone()).or_insert(*number);
            }
        }
        (kept, numbers)
    }
}

/// 正文里每个 `[` 到其后第一个未转义 `]` 之间的文本（标签里不允许出现未转义的 `[`）
fn bracket_labels(src: &str) -> Vec<&str> {
    // 标签最多 999 个字符，按字节放宽到 4 KiB 以容纳中日韩字符
    const MAX_LABEL_BYTES: usize = 4096;
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'[' {
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && j - i <= MAX_LABEL_BYTES {
            match bytes[j] {
                // 跳过被转义的字符；落进多字节字符中间也无妨，续字节不会是 `[` `]` `\`
                b'\\' => j += 2,
                b']' => {
                    out.push(&src[i + 1..j]);
                    break;
                }
                b'[' => break,
                _ => j += 1,
            }
        }
    }
    out
}

thread_local! {
    static DEFS_INDEX_CACHE: RefCell<Vec<Rc<DefsIndex>>> = const { RefCell::new(Vec::new()) };
}

/// 按 `Arc` 身份缓存最近几份定义的索引（缓存持有 `Arc`，地址不会被复用成别的内容）
fn cached_defs_index(defs: &Arc<str>) -> Rc<DefsIndex> {
    const CAPACITY: usize = 4;
    DEFS_INDEX_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|ix| Arc::ptr_eq(&ix.defs, defs)) {
            let hit = cache.remove(pos);
            cache.insert(0, Rc::clone(&hit));
            return hit;
        }
        let built = Rc::new(DefsIndex::new(Arc::clone(defs)));
        cache.insert(0, Rc::clone(&built));
        cache.truncate(CAPACITY);
        built
    })
}

/// 从全文定义里挑出 `src` 可能引用到的条目，并按全文出现顺序给脚注编号（只返回挑中的脚注）
fn relevant_defs(src: &str, defs: &str) -> (String, HashMap<String, usize>) {
    if defs.is_empty() || !src.contains('[') {
        return (String::new(), HashMap::new());
    }
    DefsIndex::new(Arc::from(defs)).select(src)
}

const FORMAT_TAGS: &[&str] = &[
    "b", "strong", "i", "em", "cite", "var", "dfn", "s", "del", "strike", "u", "ins", "mark",
    "kbd", "sup", "sub", "code", "tt", "samp", "font", "span", "small", "big", "abbr", "q",
    "time", "a",
];

/// `<tag ...>` → 小写标签名（支持全部常见行内格式/语义 HTML 标签）
fn open_tag(html: &str) -> Option<String> {
    let rest = html.strip_prefix('<')?;
    if rest.starts_with('/') || rest.starts_with('!') {
        return None;
    }
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let after_name = rest.as_bytes().get(name.len()).copied();
    if after_name.is_some_and(|b| !b.is_ascii_whitespace() && b != b'>' && b != b'/') {
        return None;
    }
    if !html.ends_with('>') || html.ends_with("/>") {
        return None;
    }
    FORMAT_TAGS.contains(&name.as_str()).then_some(name)
}

/// `kids[at]` 是 `<b>` 这样的行内开始标签时，返回标签名和配对的结束标签的下标。
/// 认同名嵌套，如 `<span>外 <span style="color:red">内</span></span>`。
pub(crate) fn html_pair_end(kids: &[Node], at: usize) -> Option<(String, usize)> {
    let Node::Html(open) = kids.get(at)? else {
        return None;
    };
    let tag = open_tag(&open.value)?;
    let mut depth = 1usize;
    for (i, node) in kids.iter().enumerate().skip(at + 1) {
        let Node::Html(html) = node else {
            continue;
        };
        if open_tag(&html.value).as_deref() == Some(tag.as_str()) {
            depth += 1;
        } else if is_close_tag(&html.value, &tag) {
            depth -= 1;
            if depth == 0 {
                return Some((tag, i));
            }
        }
    }
    None
}

fn is_close_tag(html: &str, name: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.trim_end_matches('>').trim() == format!("</{name}")
}

pub(crate) fn is_br(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.starts_with("<br") && lower[3..].trim_start_matches(['/', ' ']).starts_with('>')
}

pub fn html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        let before_ok = at > 0 && lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = lower[at + name.len()..].trim_start();
        if before_ok && rest.starts_with('=') {
            let vstart = tag.len() - rest.len() + 1;
            let v = tag[vstart..].trim_start();
            let v_off = tag.len() - v.len();
            return Some(match v.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let end = tag[v_off + 1..].find(q).map_or(tag.len(), |e| v_off + 1 + e);
                    tag[v_off + 1..end].to_string()
                }
                _ => tag[v_off..]
                    .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_string(),
            });
        }
        from = at + name.len();
    }
    None
}


mod builder;
mod ops;
mod scan;
#[cfg(test)]
mod tests;

pub use ops::{code_text, delete, join_code, link_dest, merge, slice, split, split_code, unwrap_kind, wrap_range};
pub(crate) use scan::find_patterns;
use builder::Builder;

/// `s` 末尾有没有落单的反斜杠；成对的是转义出来的文字
pub(crate) fn ends_with_lone_backslash(s: &str) -> bool {
    (s.len() - s.trim_end_matches('\\').len()) % 2 == 1
}

/// 段落末尾（后面至多有空白）的反斜杠换行的范围
pub(crate) fn trailing_break(src: &str) -> Option<Range<usize>> {
    let body = src.trim_end_matches([' ', '\t', '\n']);
    (src[body.len()..].starts_with('\n') && ends_with_lone_backslash(body)).then(|| body.len() - 1..body.len() + 1)
}

/// `s` 是不是以换行开头：换行符、反斜杠换行或 `<br>`
pub(crate) fn starts_with_break(s: &str) -> bool {
    s.starts_with('\n') || s.starts_with("\\\n") || is_br(s)
}

/// 解析行内源码。`defs` 是文档里的链接定义和脚注定义原文，`reveal` 是光标的源码偏移。
/// 软换行 `\n` 无论是否聚焦均按换行渲染（与 Typora 所见即所得排版一致），避免单击进入编辑时重排跳动。
pub fn build(src: &str, defs: &str, reveal: Option<usize>) -> InlineView {
    let (defs, fn_numbers) = relevant_defs(src, defs);
    build_selected(src, &defs, fn_numbers, reveal)
}

/// 同 [`build`]，但 `defs` 是文档里各叶子共享的定义串：索引按 `Arc` 身份缓存，不必每个叶子重新扫一遍。
pub fn build_shared(src: &str, defs: &Arc<str>, reveal: Option<usize>) -> InlineView {
    let (defs, fn_numbers) = if defs.is_empty() || !src.contains('[') {
        (String::new(), HashMap::new())
    } else {
        cached_defs_index(defs).select(src)
    };
    build_selected(src, &defs, fn_numbers, reveal)
}

/// `defs` 已是本段可能引用到的定义，`fn_numbers` 是这些脚注按全文顺序的编号
fn build_selected(
    src: &str,
    defs: &str,
    fn_numbers: HashMap<String, usize>,
    reveal: Option<usize>,
) -> InlineView {
    let mut b = Builder {
        src,
        reveal,
        fn_numbers,
        defs_map: HashMap::new(),
        wikis: Vec::new(),
        masked: false,
        view: InlineView {
            src_len: src.len(),
            ..Default::default()
        },
        cursor: 0,
    };
    if !src.is_empty() {
        // 段落末尾的反斜杠换行按规范不算硬换行，解析时在后面垫一个字，让它和段落中间的一样
        let pad = if trailing_break(src).is_some() { "x" } else { "" };
        let text = if defs.is_empty() {
            format!("{src}{pad}")
        } else {
            format!("{src}{pad}\n\n{defs}")
        };
        if let Ok(mut root) = to_mdast(&text, &inline_options()) {
            if src.contains("[[") {
                let (wikis, needs_mask) =
                    wikilink::confirm(root.children().map_or(&[][..], Vec::as_slice), wikilink::candidates(src));
                if needs_mask && let Ok(again) = to_mdast(&wikilink::mask(&text, &wikis), &inline_options()) {
                    root = again;
                    b.masked = true;
                }
                b.wikis = wikis;
            }
            let kids = root.children().cloned().unwrap_or_default();
            for k in &kids {
                if let Node::Definition(d) = k {
                    b.defs_map
                        .entry(d.identifier.to_lowercase())
                        .or_insert((d.url.clone(), d.title.clone()));
                }
            }
            let plain = Style::default();
            for k in &kids {
                let Some(r) = pos(k) else { continue };
                if r.end > src.len() + pad.len() {
                    break;
                }
                if let Node::Paragraph(p) = k {
                    b.children(&p.children, &plain);
                }
            }
        }
    }
    let end = src.len();
    b.gap_to(end, &Style::default());
    let mut view = b.view;
    view.elems.sort_by_key(|e| (e.src.start, std::cmp::Reverse(e.src.end)));
    view
}

impl InlineView {
    /// 显示偏移 → 源码偏移。落在被隐藏的符号两侧时，`right` 为假取靠前的位置（符号之前/内容之内），
    /// 为真取靠后的位置。
    pub fn to_src(&self, d: usize, right: bool) -> usize {
        let mut best: Option<usize> = None;
        let mut take = |v: usize| {
            best = Some(match best {
                None => v,
                Some(b) if right => b.max(v),
                Some(b) => b.min(v),
            });
        };
        // 开头和结尾在所有元素之外：在段落末尾接着打字不会落进加粗、代码里
        if d >= self.display.len() {
            return self.src_len;
        }
        if d == 0 {
            return 0;
        }
        for seg in &self.segs {
            if seg.disp.start < d && d < seg.disp.end {
                if seg.exact {
                    return seg.src.start + (d - seg.disp.start);
                }
                take(if right { seg.src.end } else { seg.src.start });
            }
            if seg.disp.end == d {
                take(seg.src.end);
            }
            if seg.disp.start == d {
                take(seg.src.start);
            }
        }
        best.unwrap_or(if right { self.src_len } else { 0 })
    }

    /// 显示范围里的字在原文中的范围，不含外侧的符号。`to_src` 在段首段尾会落到符号外面，这里不会
    pub fn src_covering(&self, d: Range<usize>) -> Range<usize> {
        let first = self.segs.iter().find(|s| s.disp.start <= d.start && d.start < s.disp.end);
        let last = self.segs.iter().rev().find(|s| s.disp.start < d.end && d.end <= s.disp.end);
        let start = match first {
            Some(s) if s.exact => s.src.start + (d.start - s.disp.start),
            Some(s) => s.src.start,
            None => self.to_src(d.start, true),
        };
        let end = match last {
            Some(s) if s.exact => s.src.start + (d.end - s.disp.start),
            Some(s) => s.src.end,
            None => self.to_src(d.end, false),
        };
        start..end.max(start)
    }

    /// 源码偏移 → 显示偏移。被隐藏的源码落到相邻显示位置。
    pub fn to_disp(&self, s: usize) -> usize {
        let mut last_end = 0;
        for seg in &self.segs {
            if seg.src.start <= s && s <= seg.src.end && !(seg.src.is_empty() && s != seg.src.start) {
                if seg.exact {
                    return seg.disp.start + (s - seg.src.start);
                }
                if s == seg.src.end && !seg.src.is_empty() {
                    return seg.disp.end;
                }
                return seg.disp.start;
            }
            if seg.src.end <= s {
                last_end = seg.disp.end;
            }
        }
        last_end.min(self.display.len())
    }

    /// 显示范围内每个字都有某种样式
    pub fn all_have(&self, range: Range<usize>, f: impl Fn(&Style) -> bool) -> bool {
        if range.is_empty() {
            return false;
        }
        let mut covered = range.start;
        for (r, s) in &self.runs {
            if r.end <= range.start || r.start >= range.end {
                continue;
            }
            if r.start > covered || !(f(s) || s.marker) {
                return false;
            }
            covered = covered.max(r.end);
        }
        covered >= range.end
    }

    pub fn any_have(&self, range: Range<usize>, f: impl Fn(&Style) -> bool) -> bool {
        self.runs
            .iter()
            .any(|(r, s)| r.start < range.end && range.start < r.end && f(s))
    }

    /// 显示文字里的原子换成文字（大纲、统计、搜索用）
    pub fn plain(&self) -> String {
        let mut out = String::new();
        let mut last = 0;
        for (at, atom) in &self.atoms {
            out.push_str(&self.display[last..*at]);
            out.push_str(&atom.plain());
            last = at + ATOM_LEN;
        }
        out.push_str(&self.display[last.min(self.display.len())..]);
        out
    }

    /// 判断显示偏移 `d` 是否落在零源码宽度的合成预览片段内（例如露出图片源码后附加的换行与图片预览原子）。
    pub fn is_synthetic_offset(&self, d: usize) -> bool {
        if d == 0 {
            return false;
        }
        let touches_real = self
            .segs
            .iter()
            .any(|s| !s.src.is_empty() && s.disp.start <= d && d <= s.disp.end);
        !touches_real
            && self
                .segs
                .iter()
                .any(|s| s.src.is_empty() && s.disp.start <= d && d <= s.disp.end)
    }
}

