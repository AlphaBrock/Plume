//! 行内富文本 `RichText` 包装：基于 `crate::markdown::inline` 的解析缓存、光标露出与 `editor_host` 节点转换。

use std::ops::Range;
use std::sync::{Arc, OnceLock};

use gpui_kit::{AbsoluteLength, DefiniteLength, SharedString, SharedUri, px};
use gpui_kit::base::text::editor_host::{ImageNode, InlineNode, LinkMark, Paragraph, TextMark};
use gpui_kit::component::text::MarkdownNode;

use crate::markdown::inline::build_shared as build_inline;
use crate::markdown::inline::{self, ATOM_LEN, Atom, Elem, InlineView, Kind, Style, link_dest};
use crate::markdown::richtext::{HARD_BREAK, InlineContext, InlineFormat};
use crate::markdown::richtext::text_util::{
    clamp_str_boundary, escape_link_text, next_word_in_str, prev_word_in_str, set_html_attr,
    word_range_in,
};

/// 行内内容：以 Markdown 源码为准，显示时用 markdown-rs 解析。
/// 光标所在的元素露出语法符号；外部用的偏移都是“显示偏移”，和 `LeafGeometry` 的字节索引一一对应。
#[derive(Clone, Default)]
pub struct RichText {
    src: String,
    /// 光标的源码偏移：包含它的行内元素露出符号
    reveal: Option<usize>,
    /// 文档里的链接定义、脚注定义原文，引用式链接和脚注编号靠它解析
    defs: Arc<str>,
    view: OnceLock<Arc<InlineView>>,
    /// 缓存纯文本（用于大纲、统计、搜索），仅在 `src` 或 `defs` 变动时失效，不受光标露出影响
    plain: OnceLock<Arc<str>>,
    /// 缓存不露出符号的显示文字（查找用）。离屏段落的 `view` 随时会释放，它小得多，留着免得每次按键重新解析
    hidden: OnceLock<Arc<str>>,
    /// 只由 `src` 决定的派生信息，仅在 `src` 变动时失效（见 [`TextFacts`]）
    facts: OnceLock<TextFacts>,
}

/// 源码里没有任何可能是语法的字符，显示出来就是它本身，不用解析
fn is_literal(src: &str) -> bool {
    src.trim() == src
        && !src.starts_with('-')
        && src.chars().all(|c| match c {
            ' ' | ',' | '.' | ';' | '?' | '\'' | '"' | '(' | ')' | '/' | '%' | '-' => true,
            c if c.is_ascii() => c.is_ascii_alphanumeric(),
            c => !c.is_whitespace() && !c.is_control(),
        })
}

/// 源码里换掉的一段：原来的范围和换后的长度
pub type SrcEdit = (Range<usize>, usize);

/// 按 `edits`（从前往后、互不重叠）改过源码后，原来的偏移现在在哪：
/// 改动之后的照样移，正在被换掉的那段里的不超出新内容
pub fn shift_offset(at: usize, edits: &[SrcEdit]) -> usize {
    let mut shifted = at;
    for (range, new_len) in edits.iter().rev() {
        if at >= range.end {
            shifted = shifted - range.len() + new_len;
        } else if at > range.start {
            shifted = shifted.min(range.start + new_len);
        }
    }
    shifted
}

/// 源码偏移 `at` 是否在行内代码或公式里面
fn in_code(view: &InlineView, at: usize) -> bool {
    view.elems
        .iter()
        .any(|e| matches!(e.kind, Kind::Code | Kind::Math) && e.src.start < at && at < e.src.end)
}

/// 只由源码决定、每帧虚拟化规划都要用的派生信息。
///
/// 规划每帧要对全部块算指纹、判断异步内容与引用、粗估高度；以前每次都逐字节扫描源码，
/// 大文档滚动时每帧都是 O(全文字节)。现在每段文本只在源码变化后算一次。
#[derive(Clone)]
pub(crate) struct TextFacts {
    /// 源码的 128 位内容哈希（块指纹用）
    pub(crate) src_hash: u128,
    /// 粗估高度用的“含图片”：`![`、`<img`、`<IMG`
    pub(crate) has_image_hint: bool,
    /// 含异步渲染内容：图片（`![`、不区分大小写的 `<img`）或行内公式（`$`）
    pub(crate) has_async: bool,
    /// 含脚注引用或引用式链接（`[^`、`][`），排版随文档定义变化
    pub(crate) has_ref: bool,
    /// 按字节长度与显式换行粗估的行数（零解析）
    pub(crate) est_lines: f32,
    /// 每处脚注引用 `[^label]` 去掉首尾空白的标签（不含定义 `[^label]:`）
    footnote_refs: Box<[Box<str>]>,
}

impl TextFacts {
    fn compute(src: &str) -> Self {
        let mut hasher = super::block::Hasher128::new();
        hasher.write_str(src);
        let est_lines = src
            .split('\n')
            .map(|line| ((line.len() / 2).max(1) as f32 / 40.0).ceil().max(1.0))
            .sum::<f32>()
            .max(1.0);
        let has_img_tag_ci = src.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"<img"));
        Self {
            src_hash: hasher.finish(),
            has_image_hint: src.contains("![") || src.contains("<img") || src.contains("<IMG"),
            has_async: src.contains("![") || src.contains('$') || has_img_tag_ci,
            has_ref: src.contains("[^") || src.contains("]["),
            est_lines,
            footnote_refs: scan_footnote_refs(src),
        }
    }
}

/// 扫出正文里每处脚注引用 `[^label]` 的标签（排除定义 `[^label]:`，标签里不能有方括号或换行）
fn scan_footnote_refs(src: &str) -> Box<[Box<str>]> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'^'
            && let Some(rel_close) = src[i + 2..].find(']')
        {
            let end = i + 2 + rel_close + 1;
            let is_def = bytes.get(end) == Some(&b':');
            let inner = &src[i + 2..end - 1];
            if !is_def && !inner.contains(['[', ']', '\n', '\r']) {
                out.push(Box::from(inner.trim()));
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out.into_boxed_slice()
}

impl std::fmt::Debug for RichText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RichText({:?})", self.src)
    }
}

impl PartialEq for RichText {
    fn eq(&self, other: &Self) -> bool {
        self.src == other.src
    }
}

impl Eq for RichText {}


impl RichText {
    /// 纯文字（不含 Markdown 语法）
    pub fn plain(text: impl Into<String>) -> Self {
        Self::from_markdown(&text.into())
    }

    pub fn from_markdown(input: &str) -> Self {
        Self {
            src: input.to_string(),
            ..Default::default()
        }
    }

    pub fn src(&self) -> &str {
        &self.src
    }

    pub(super) fn defs(&self) -> &Arc<str> {
        &self.defs
    }

    pub(super) fn view(&self) -> &InlineView {
        self.view
            .get_or_init(|| Arc::new(build_inline(&self.src, &self.defs, self.reveal)))
    }

    fn touch(&mut self) {
        self.view = OnceLock::new();
        self.plain = OnceLock::new();
        self.hidden = OnceLock::new();
    }

    /// 换源码；光标原来在这一段时，露出跟着新的光标位置（确保落在合法 UTF-8 字符边界）
    fn set_src(&mut self, src: String, caret: usize) {
        self.src = src;
        if self.reveal.is_some() {
            self.reveal = Some(clamp_str_boundary(&self.src, caret));
        }
        self.facts = OnceLock::new();
        self.touch();
    }

    /// 丢掉缓存的行内解析结果（用到时再按源码重建），返回原来是否有缓存。
    /// 离屏块的解析结果占内存不小（每段约 2KB），只在可见附近保留。
    pub(crate) fn release_view(&mut self) -> bool {
        self.view.take().is_some()
    }

    /// 只由源码决定的派生信息（按源码变化失效的缓存）
    pub(crate) fn facts(&self) -> &TextFacts {
        self.facts.get_or_init(|| TextFacts::compute(&self.src))
    }

    /// 正文里每处脚注引用 `[^label]` 去掉首尾空白的标签（不含定义）
    pub(crate) fn footnote_ref_labels(&self) -> impl Iterator<Item = &str> {
        self.facts().footnote_refs.iter().map(|label| &**label)
    }

    pub fn set_reveal(&mut self, reveal: Option<usize>) {
        if self.reveal != reveal {
            self.reveal = reveal;
            // 光标露出状态不影响纯文本结果，只失效 view 保留 plain 缓存
            self.view = OnceLock::new();
        }
    }

    pub fn reveal_offset(&self) -> Option<usize> {
        self.reveal
    }

    /// 判断选区源码范围 `[lo, hi]` 是否完全落在此前由 `prev_rev` 展开的某个行内语法元素内
    /// （如 `<sub>`、`<sup>`、行内公式、脚注、粗体、链接等），用于在双击选词/拖选时保持展开态不回缩。
    pub fn selection_inside_revealed_elem(&self, prev_rev: usize, lo: usize, hi: usize) -> bool {
        self.view().elems.iter().any(|e| {
            e.src.start <= prev_rev
                && prev_rev <= e.src.end
                && e.src.start <= lo
                && hi <= e.src.end
        })
    }

    pub fn set_defs(&mut self, defs: &Arc<str>) {
        if *self.defs != **defs {
            self.defs = defs.clone();
            self.touch();
        }
    }

    /// 显示偏移 → 源码偏移（`right` 见 `InlineView::to_src`）
    pub fn to_src(&self, offset: usize, right: bool) -> usize {
        self.view().to_src(offset, right)
    }

    pub fn to_disp(&self, src_offset: usize) -> usize {
        self.view().to_disp(src_offset)
    }

    pub fn is_empty(&self) -> bool {
        self.src.is_empty()
    }

    /// 显示文本（图片等原子占一个 U+FFFC），与 `LeafGeometry` 的字节索引严格一一对应。
    pub fn rendered_text(&self) -> String {
        self.view().display.clone()
    }

    /// 不露出符号时的显示文字：查找按它来，光标停在哪里结果都一样
    pub(super) fn hidden_text(&self) -> &str {
        if is_literal(&self.src) {
            return &self.src;
        }
        match self.view.get() {
            Some(view) if self.reveal.is_none() => &view.display,
            _ => self.hidden.get_or_init(|| build_inline(&self.src, &self.defs, None).display.into()),
        }
    }

    /// 不露出符号时的显示范围，换算成现在（露出符号）的显示范围
    pub(super) fn shown_ranges(&self, ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
        let hidden = build_inline(&self.src, &self.defs, None);
        ranges
            .into_iter()
            .map(|r| {
                let src = hidden.src_covering(r);
                let start = self.to_disp(src.start);
                start..self.to_disp(src.end).max(start)
            })
            .collect()
    }

    pub fn rendered_len(&self) -> usize {
        self.view().display.len()
    }

    /// 同 [`Self::plain_text`]，但现算的结果不缓存
    pub(super) fn plain_text_once(&self) -> String {
        if let Some(plain) = self.plain.get() {
            return plain.to_string();
        }
        match self.view.get() {
            Some(view) if self.reveal.is_none() => view.plain().to_string(),
            _ => build_inline(&self.src, &self.defs, None).plain().to_string(),
        }
    }

    /// 纯文本内容（用于大纲、字数统计、搜索）：符号全部隐藏，原子换成文字。
    /// 经 `OnceLock<Arc<str>>` 缓存，避免每帧大纲/目录/统计重复触发 `markdown::to_mdast`。
    pub fn plain_text(&self) -> String {
        self.plain
            .get_or_init(|| {
                if self.reveal.is_none() {
                    Arc::from(self.view().plain())
                } else {
                    Arc::from(build_inline(&self.src, &self.defs, None).plain())
                }
            })
            .to_string()
    }

    /// 上一个字符边界，自动跳过零源码宽度的合成预览片段（如露出图片源码后附加的换行与图片预览原子）。
    pub fn prev_boundary(&self, offset: usize) -> usize {
        let v = self.view();
        let text = &v.display;
        let mut pos = clamp_str_boundary(text, offset);
        let start_src = v.to_src(pos, false);
        while pos > 0 {
            let prev = text[..pos].char_indices().next_back().map_or(0, |(idx, _)| idx);
            pos = prev;
            if v.to_src(pos, false) < start_src || pos == 0 {
                break;
            }
        }
        pos
    }

    /// 下一个字符边界，自动跳过零源码宽度的合成预览片段；若已到源码末尾则返回 `None`。
    pub fn next_boundary(&self, offset: usize) -> Option<usize> {
        let v = self.view();
        let text = &v.display;
        let mut pos = clamp_str_boundary(text, offset);
        let start_src = v.to_src(pos, true);
        if start_src >= self.src.len() {
            return None;
        }
        while pos < text.len() {
            let next = pos + text[pos..].chars().next().map_or(0, char::len_utf8);
            pos = next;
            if v.to_src(pos, false) > start_src || v.to_src(pos, true) > start_src {
                return Some(pos);
            }
        }
        None
    }

    /// 判断显示偏移是否落在零源码宽度的合成预览片段内（如露出图片源码后的换行/预览图行）。
    pub fn is_synthetic_offset(&self, offset: usize) -> bool {
        self.view().is_synthetic_offset(offset)
    }

    pub fn word_range_at(&self, offset: usize) -> Range<usize> {
        word_range_in(&self.view().display, offset)
    }

    pub fn prev_word_boundary(&self, offset: usize) -> usize {
        prev_word_in_str(&self.view().display, offset)
    }

    pub fn next_word_boundary(&self, offset: usize) -> usize {
        next_word_in_str(&self.view().display, offset)
    }

    /// 指定显示偏移处是否为折叠态脚注引用原子（`Atom::FootnoteRef`），若是则返回 `(原子显示范围, label)`。
    pub fn footnote_atom_at(&self, offset: usize) -> Option<(Range<usize>, String)> {
        let v = self.view();
        for (at, atom) in &v.atoms {
            if let Atom::FootnoteRef { label, .. } = atom
                && offset >= *at && offset < at + ATOM_LEN
            {
                return Some((*at..at + ATOM_LEN, label.clone()));
            }
        }
        None
    }

    /// 偏移位于脚注引用 `[^label]` 内或紧邻其边界时，返回 `(显示范围, label)`；
    /// 同时兼容尚未存在对应定义的 `[^label]` 与编辑中途临时为空的 `[^]`，用于实时同步目标脚注和显示浮动操作条。
    pub fn footnote_syntax_at(&self, offset: usize) -> Option<(Range<usize>, String)> {
        let v = self.view();
        let pos = clamp_str_boundary(&v.display, offset);
        // 1. 优先命中已解析的 FootnoteRef 元素（光标在内部或紧贴原子边界）
        for e in v.elems.iter().rev().filter(|e| e.kind == Kind::FootnoteRef) {
            let r = v.to_disp(e.src.start)..v.to_disp(e.src.end);
            if r.start <= pos && pos <= r.end {
                let raw = &self.src[e.src.clone()];
                let label = raw
                    .strip_prefix("[^")
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                return Some((r, label));
            }
        }
        // 2. 扫描源码中光标附近的 `[^...]`（兼容正在输入/修改标签、目标定义尚未建立的场景）
        let src_pos = v.to_src(pos, false).min(self.src.len());
        let bytes = self.src.as_bytes();
        let mut i = 0;
        while i + 2 <= bytes.len() {
            if bytes[i] == b'[' && bytes[i + 1] == b'^'
                && let Some(rel_close) = self.src[i + 2..].find(']')
            {
                let end = i + 2 + rel_close + 1;
                let is_def = bytes.get(end) == Some(&b':');
                let inner = &self.src[i + 2..end - 1];
                let valid_inner = !inner.contains(['[', ']', '\n', '\r']);
                if !is_def && valid_inner && i <= src_pos && src_pos <= end {
                    let r = v.to_disp(i)..v.to_disp(end);
                    return Some((r, inner.trim().to_string()));
                }
                i = end;
                continue;
            }
            i += 1;
        }
        None
    }

    /// 统计当前富文本中引用 `[^label]`（大小写不敏感、排除 `[^label]:` 定义）的次数。
    pub fn count_footnote_refs(&self, target_label: &str) -> usize {
        if target_label.is_empty() {
            return 0;
        }
        self.facts()
            .footnote_refs
            .iter()
            .filter(|label| label.eq_ignore_ascii_case(target_label))
            .count()
    }

    /// 将当前富文本中所有引用 `[^old_label]`（大小写不敏感、排除定义行）批量替换为 `[^new_label]`。
    pub fn rename_footnote_refs(&mut self, old_label: &str, new_label: &str) -> bool {
        if old_label.is_empty() || new_label.is_empty() || old_label == new_label {
            return false;
        }
        let mut out = String::with_capacity(self.src.len());
        let bytes = self.src.as_bytes();
        let mut i = 0;
        let mut last = 0;
        let mut changed = false;
        while i + 3 <= bytes.len() {
            if bytes[i] == b'[' && bytes[i + 1] == b'^'
                && let Some(rel_close) = self.src[i + 2..].find(']')
            {
                let end = i + 2 + rel_close + 1;
                let is_def = bytes.get(end) == Some(&b':');
                let inner = &self.src[i + 2..end - 1];
                if !is_def
                    && !inner.contains(['[', ']', '\n', '\r'])
                    && inner.trim().eq_ignore_ascii_case(old_label)
                {
                    out.push_str(&self.src[last..i]);
                    out.push_str("[^");
                    out.push_str(new_label);
                    out.push(']');
                    last = end;
                    changed = true;
                }
                i = end;
                continue;
            }
            i += 1;
        }
        if !changed {
            return false;
        }
        out.push_str(&self.src[last..]);
        let caret = self.reveal.unwrap_or(0).min(out.len());
        self.set_src(out, caret);
        true
    }

    /// 偏移在链接文字内部或边界时，返回 `(显示范围, 显示文字, 地址)`。
    pub fn link_at(&self, offset: usize) -> Option<(Range<usize>, String, String)> {
        let v = self.view();
        let pos = clamp_str_boundary(&v.display, offset);
        v.elems.iter().rev().filter(|e| e.kind == Kind::Link).find_map(|e| {
            let r = v.to_disp(e.inner.start)..v.to_disp(e.inner.end);
            (r.start <= pos && pos <= r.end && !r.is_empty())
                .then(|| (r.clone(), v.display[r].to_string(), e.url.clone().unwrap_or_default()))
        })
    }

    /// 偏移所在的链接现在占着的显示范围：光标在里面时露出来的 `[`、`](网址)` 也算在内。
    pub fn link_shown_range(&self, offset: usize) -> Option<Range<usize>> {
        let v = self.view();
        let pos = clamp_str_boundary(&v.display, offset);
        v.elems.iter().rev().filter(|e| e.kind == Kind::Link).find_map(|e| {
            let text = v.to_disp(e.inner.start)..v.to_disp(e.inner.end);
            (text.start <= pos && pos <= text.end && !text.is_empty())
                .then(|| v.to_disp(e.src.start)..v.to_disp(e.src.end))
        })
    }

    /// 偏移在行内公式内部或边界时，返回 `(显示范围, 公式源码)`，源码不含两侧的 `$`。
    pub fn math_at(&self, offset: usize) -> Option<(Range<usize>, String)> {
        let v = self.view();
        let pos = clamp_str_boundary(&v.display, offset);
        v.elems.iter().rev().filter(|e| e.kind == Kind::Math).find_map(|e| {
            let r = v.to_disp(e.src.start)..v.to_disp(e.src.end);
            (r.start <= pos && pos <= r.end)
                .then(|| (r, self.src[e.src.clone()].trim_matches('$').trim().to_string()))
        })
    }

    fn images(&self) -> Vec<&Elem> {
        self.view().elems.iter().filter(|e| e.kind == Kind::Image).collect()
    }

    /// 收集当前富文本中引用的全部图片 URI（用于关闭标签时精确保留其他打开文档的图片缓存）。
    pub fn image_urls(&self) -> Vec<String> {
        self.images()
            .into_iter()
            .filter_map(|e| e.url.clone())
            .filter(|u| !u.is_empty())
            .collect()
    }

    /// 指定偏移处的图片：`(第几张, 替代文字, 地址)`（点击图片时显示浮动编辑栏）。
    pub fn image_at(&self, offset: usize) -> Option<(usize, &str, &str)> {
        let v = self.view();
        let mut ordinal = 0;
        for (at, atom) in &v.atoms {
            if let Atom::Image { alt, url, .. } = atom {
                if offset >= *at && offset < at + ATOM_LEN {
                    return Some((ordinal, alt.as_str(), url.as_str()));
                }
                ordinal += 1;
            }
        }
        None
    }

    /// 第 `ordinal` 张图片在显示文本中的字节范围（与 `image_at` 同一套计数，供浮动栏按几何定位）。
    pub fn image_display_range(&self, ordinal: usize) -> Option<Range<usize>> {
        self.view()
            .atoms
            .iter()
            .filter(|(_, atom)| matches!(atom, Atom::Image { .. }))
            .nth(ordinal)
            .map(|(at, _)| *at..*at + ATOM_LEN)
    }

    pub fn image_by_piece(&self, ordinal: usize) -> Option<(&str, &str)> {
        let e = self.images().into_iter().nth(ordinal)?;
        Some((e.alt.as_deref().unwrap_or(""), e.url.as_deref().unwrap_or("")))
    }

    /// 整段只有一张图片（前后至多空白）时返回 `(替代文字, 地址)`；没有图片的段落零开销返回。
    pub fn sole_image(&self) -> Option<(&str, &str)> {
        if !self.facts().has_image_hint {
            return None;
        }
        let imgs = self.images();
        let [e] = imgs.as_slice() else {
            return None;
        };
        let url = e.url.as_deref().filter(|u| !u.is_empty())?;
        (self.src[..e.src.start].trim().is_empty() && self.src[e.src.end..].trim().is_empty())
            .then(|| (e.alt.as_deref().unwrap_or(""), url))
    }

    /// 段落是否仅包含地址为 `url` 的这一张图片（图片前后至多有空白）。
    pub fn is_standalone_image(&self, url: &str) -> bool {
        let imgs = self.images();
        imgs.len() == 1
            && imgs[0].url.as_deref() == Some(url)
            && self.src[..imgs[0].src.start].trim().is_empty()
            && self.src[imgs[0].src.end..].trim().is_empty()
    }

    /// 改图片的替代文字和地址：`<img>` 只改这两个属性，引用式图片地址没变时只改替代文字
    pub fn update_image(&mut self, ordinal: usize, alt: String, url: String) {
        let Some(e) = self.images().into_iter().nth(ordinal).cloned() else {
            return;
        };
        let old = &self.src[e.src.clone()];
        let replacement = if old.starts_with('<') {
            set_html_attr(&set_html_attr(old, "src", &url), "alt", &alt)
        } else if e.label.is_some() && e.url.as_deref() == Some(url.as_str()) && e.inner != e.src {
            let mut s = old.to_string();
            s.replace_range(e.inner.start - e.src.start..e.inner.end - e.src.start, &escape_link_text(&alt));
            s
        } else {
            format!("![{}]({})", escape_link_text(&alt), link_dest(&url, e.title.as_deref()))
        };
        let mut src = self.src.clone();
        src.replace_range(e.src.clone(), &replacement);
        let caret = e.src.start + replacement.len();
        self.set_src(src, caret);
    }

    /// 将所有图片地址精确等于 `old_url` 的图片替换为 `new_url`（异步图床上传完成后无损替换占位链接）。
    /// 返回换掉的每一段（原来的源码范围、换后的长度）；露出的符号跟着光标平移。
    pub fn replace_image_url(&mut self, old_url: &str, new_url: &str) -> Vec<SrcEdit> {
        let saved_reveal = self.reveal;
        let matches: Vec<usize> = self
            .images()
            .into_iter()
            .enumerate()
            .filter_map(|(i, e)| (e.url.as_deref() == Some(old_url)).then_some(i))
            .collect();
        let mut edits = Vec::new();
        for ordinal in matches.into_iter().rev() {
            let Some((range, alt)) = self.images().get(ordinal).map(|e| (e.src.clone(), e.alt.clone())) else {
                continue;
            };
            let rest = self.src.len() - range.len();
            self.update_image(ordinal, alt.unwrap_or_default(), new_url.to_string());
            edits.push((range, self.src.len() - rest));
        }
        edits.reverse();
        if !edits.is_empty() {
            let reveal = saved_reveal.map(|r| clamp_str_boundary(&self.src, shift_offset(r, &edits)));
            self.set_reveal(reveal);
        }
        edits
    }

    /// `at` 前面是用户写的反斜杠、后面紧跟换行时，把它写成 `\\`：
    /// 否则两者会合成一个硬换行（或把 `<br>` 转义掉），反斜杠就不见了。返回修正后的 `at`
    fn keep_backslash_before_break(&self, src: &mut String, at: usize) -> usize {
        if !inline::ends_with_lone_backslash(&src[..at]) || !inline::starts_with_break(&src[at..]) {
            return at;
        }
        if in_code(&build_inline(src, &self.defs, None), at) {
            return at;
        }
        src.insert(at, '\\');
        at + 1
    }

    /// 硬换行插在哪个源码偏移：光标贴着粗体、链接、代码等内容的头尾时移到符号外面，
    /// 否则 `**甲\⏎**` 的结尾符号前面是换行，整个元素就不成立了
    fn hard_break_src(&self, offset: usize, single_line: bool) -> usize {
        let mut at = self.to_src(offset, false);
        // 由内到外，嵌套的元素一层层移出去
        let mut elems: Vec<&Elem> = self.view().elems.iter().collect();
        elems.sort_by_key(|e| e.src.len());
        for e in elems {
            // 只能写一行的地方，公式里也放不了：`<br>` 会变成公式的内容
            let holds = e.holds_break(&self.src) && !(single_line && e.kind == Kind::Math);
            let bare = e.inner == e.src || e.inner.is_empty();
            if bare && holds {
                continue;
            }
            // 光标在两侧符号里或挨着内容的边：移到近的那一侧；在放不了换行的元素中间：移到后面
            let inner = if e.kind == Kind::Code { inline::code_text(&self.src, e) } else { e.inner.clone() };
            if inner.end <= at && at < e.src.end {
                at = e.src.end;
            } else if !bare && e.src.start < at && at <= inner.start {
                at = e.src.start;
            } else if !holds && e.src.start < at && at < e.src.end {
                at = e.src.end;
            }
        }
        at
    }

    /// 在显示偏移处插入文字，其中的 `HARD_BREAK` 换成硬换行的写法，返回插入后的显示偏移。
    pub fn insert_with_breaks(&mut self, offset: usize, inserted: &str, single_line: bool) -> usize {
        if !inserted.contains(HARD_BREAK) {
            return self.insert_str(offset, inserted);
        }
        let at = if inserted.starts_with(HARD_BREAK) {
            self.hard_break_src(offset, single_line)
        } else {
            self.to_src(offset, false)
        };
        let inside = |e: &&Elem| e.src.start < at && at < e.src.end;
        let around = |kind: Kind| self.view().elems.iter().filter(|e| e.kind == kind).find(inside).cloned();
        let code = around(Kind::Code);
        // 公式里反斜杠是公式的内容，只能用普通换行
        let line_break = if single_line {
            "<br>"
        } else if code.is_none() && in_code(self.view(), at) {
            "\n"
        } else {
            "\\\n"
        };
        let inserted = inserted.replace(HARD_BREAK, line_break);
        // 行内代码里写不了硬换行（`\` 和 `<br>` 都是文字），`==高亮==` 不能跨行：拆成两段，换行放在中间
        let halves = code.map(|e| (inline::split_code(&self.src, &e, at), e)).or_else(|| {
            let e = around(Kind::Highlight)?;
            let (open, close) = (&self.src[e.src.start..e.inner.start], &self.src[e.inner.end..e.src.end]);
            let halves = (format!("{}{close}", &self.src[e.src.start..at]), format!("{open}{}", &self.src[at..e.src.end]));
            Some((halves, e))
        });
        if let Some(((left, right), e)) = halves {
            let mut src = self.src.clone();
            src.replace_range(e.src.clone(), &format!("{left}{inserted}{right}"));
            let caret = e.src.start + left.len() + inserted.len();
            self.set_src(src, caret);
            return self.to_disp(caret);
        }
        self.insert_at_src(at, &inserted)
    }

    /// 在显示偏移处插入源码，返回插入后的显示偏移。
    pub fn insert_str(&mut self, offset: usize, inserted: &str) -> usize {
        self.insert_at_src(self.to_src(offset, false), inserted)
    }

    fn insert_at_src(&mut self, at: usize, inserted: &str) -> usize {
        if inserted.is_empty() {
            return self.to_disp(at);
        }
        let mut src = self.src.clone();
        src.insert_str(at, inserted);
        let at = self.keep_backslash_before_break(&mut src, at);
        let caret = self.keep_backslash_before_break(&mut src, at + inserted.len());
        self.set_src(src, caret);
        self.to_disp(caret)
    }

    pub fn insert_image(&mut self, offset: usize, alt: String, url: String) -> usize {
        let md = format!("![{}]({})", escape_link_text(&alt), link_dest(&url, None));
        let at = self.to_src(offset, false);
        let mut src = self.src.clone();
        src.insert_str(at, &md);
        let caret = at + md.len();
        self.set_src(src, caret);
        self.to_disp(caret)
    }

    /// 元素的符号正露着（硬换行从不露出符号）
    fn is_revealed(&self, e: &Elem) -> bool {
        e.kind != Kind::Break && self.reveal.is_some_and(|at| e.src.start <= at && at <= e.src.end)
    }

    /// 显示范围对应的源码，不带两边隐藏着的符号；内容整个在范围里的元素，隐藏的符号一起算
    fn visible_src(&self, s: usize, e: usize) -> Range<usize> {
        let mut r = self.to_src(s, true)..self.to_src(e, false);
        for el in self.view().elems.iter().rev() {
            if !self.is_revealed(el) && r.start <= el.inner.start && el.inner.end <= r.end && !el.inner.is_empty() {
                r = r.start.min(el.src.start)..r.end.max(el.src.end);
            }
        }
        r.start..r.end.max(r.start)
    }

    /// 删除显示范围，返回删除点的显示偏移。碰到露出符号的元素时按看到的源码删；
    /// 其余情况两侧补齐被切断的格式符号。
    pub fn delete_range(&mut self, range: Range<usize>) -> usize {
        let (s, e) = (range.start.min(range.end), range.start.max(range.end));
        let a = self.to_src(s, false);
        if s == e {
            return self.to_disp(a);
        }
        let b = self.to_src(e, true).max(a);
        // 两段代码或两段高亮中间的内容（多半是拆开时放的换行）整个删掉：接回一段，否则中间的符号会变成文字
        let gap = self.visible_src(s, e);
        let joined = [Kind::Code, Kind::Highlight].into_iter().find_map(|kind| {
            let find = |f: &dyn Fn(&Elem) -> bool| self.view().elems.iter().find(|e| e.kind == kind && f(e));
            Some((find(&|e| e.src.end == gap.start)?, find(&|e| e.src.start == gap.end)?))
        });
        if let Some((l, r)) = joined {
            let (code, at) = if l.kind == Kind::Code {
                inline::join_code((&self.src, l), (&self.src, r))
            } else {
                let left = &self.src[l.src.start..l.inner.end];
                (format!("{left}{}", &self.src[r.inner.start..r.src.end]), left.len())
            };
            let (whole, at) = (l.src.start..r.src.end, l.src.start + at);
            let mut src = self.src.clone();
            src.replace_range(whole, &code);
            self.set_src(src, at);
            return self.to_disp(at);
        }
        let on_revealed = self.view().elems.iter().any(|e| self.is_revealed(e) && e.src.start < b && a < e.src.end);
        let (mut src, at) = if on_revealed {
            let r = self.visible_src(s, e);
            let mut src = self.src.clone();
            src.replace_range(r.clone(), "");
            (src, r.start)
        } else {
            inline::delete(&self.src, self.view(), a, b)
        };
        let at = self.keep_backslash_before_break(&mut src, at);
        self.set_src(src, at);
        self.to_disp(at)
    }

    pub fn slice(&self, range: Range<usize>) -> RichText {
        let a = self.to_src(range.start, false);
        let b = self.to_src(range.end, true).max(a);
        RichText::from_markdown(&inline::slice(&self.src, self.view(), a, b))
    }

    /// 去掉末尾的换行；硬换行是一个整体，反斜杠或 `<br>` 一起去掉。
    pub fn remove_trailing_break(&mut self) {
        let end = self.rendered_len();
        if self.view().display.ends_with('\n') {
            self.delete_range(end - 1..end);
        }
    }

    /// 在显示偏移处拆成两段，被切开的格式两边各自补齐。
    pub fn split_at(&self, offset: usize) -> (RichText, RichText) {
        let at = self.to_src(offset, false);
        let (l, r) = inline::split(&self.src, self.view(), at);
        let mut left = RichText::from_markdown(&l);
        let mut right = RichText::from_markdown(&r);
        left.defs = self.defs.clone();
        right.defs = self.defs.clone();
        (left, right)
    }

    /// 接上另一段；接缝两边是同一种格式时合并成一个（`**a**` + `**b**` → `**ab**`）。
    pub fn append(&mut self, other: RichText) {
        let caret = self.src.len();
        let mut left = self.src.clone();
        if inline::ends_with_lone_backslash(&left) && inline::starts_with_break(&other.src) {
            left.push('\\');
        }
        let merged = inline::merge(&left, &other.src);
        self.set_src(merged, caret);
    }

    pub fn toggle_format(&mut self, range: Range<usize>, format: InlineFormat) -> Range<usize> {
        let target = !self.has_format(range.clone(), format);
        self.set_format(range, format, target)
    }

    pub fn has_format(&self, range: Range<usize>, format: InlineFormat) -> bool {
        self.view().all_have(range, |s| format.test(s))
    }

    pub fn set_format(
        &mut self,
        range: Range<usize>,
        format: InlineFormat,
        target_val: bool,
    ) -> Range<usize> {
        let range = range.start.min(range.end)..range.start.max(range.end);
        if range.is_empty() {
            return range;
        }
        let a = clamp_str_boundary(&self.src, self.to_src(range.start, false));
        let b = clamp_str_boundary(&self.src, self.to_src(range.end, true).max(a));
        let kind = format.kind();
        // 先去掉范围里已有的同种格式，加的时候再整体包一次，避免嵌套
        let any = self.view().any_have(range.clone(), |s| format.test(s));
        let mut src = self.src.clone();
        let mut next_a = a;
        let mut next_b = b;
        if any {
            let before_len = src.len();
            src = inline::unwrap_kind(&self.src, self.view(), a, b, kind);
            let removed = before_len.saturating_sub(src.len());
            next_b = b.saturating_sub(removed).max(a.min(src.len()));
            next_a = a.min(next_b);
        }
        let caret = clamp_str_boundary(&src, next_b);
        self.set_src(src, caret);
        if target_val {
            // 按最新显示范围重新算源码范围并确保落在字符边界，避免露出状态变化导致偏移错位
            let disp_len = self.rendered_len();
            let d_start = if any {
                self.to_disp(next_a).min(disp_len)
            } else {
                range.start.min(disp_len)
            };
            let d_end = if any {
                self.to_disp(next_b).clamp(d_start, disp_len)
            } else {
                range.end.clamp(d_start, disp_len)
            };
            let a = clamp_str_boundary(&self.src, self.to_src(d_start, true));
            let b = clamp_str_boundary(&self.src, self.to_src(d_end, false).max(a));
            let content = self.src[a..b].to_string();
            let (open, close) = format.markers(&content);
            let (src, inner_r) = inline::wrap_range(&self.src, a, b, &open, &close);
            let caret = clamp_str_boundary(&src, inner_r.end);
            self.set_src(src, caret);
            let new_start = self.to_disp(inner_r.start);
            let new_end = self.to_disp(inner_r.end).max(new_start);
            return new_start..new_end;
        }
        let new_start = self.to_disp(next_a);
        let new_end = self.to_disp(next_b).max(new_start);
        new_start..new_end
    }

    /// 换成新的源码，光标放在源码偏移 `caret`，返回它的显示偏移
    pub fn replace_source(&mut self, src: String, caret: usize) -> usize {
        self.set_src(src, caret);
        self.to_disp(caret)
    }

    pub fn to_markdown(&self) -> String {
        self.to_markdown_in(InlineContext::Block)
    }

    /// 露出的语法符号的显示范围（画成灰色）
    pub fn marker_ranges(&self) -> Vec<Range<usize>> {
        self.view()
            .runs
            .iter()
            .filter(|(_, s)| s.marker)
            .map(|(r, _)| r.clone())
            .collect()
    }

    /// 按所在位置写出源码：标题只能一行；表格单元格里 `|` 要转义、换行写成 `<br>`。
    pub fn to_markdown_in(&self, ctx: InlineContext) -> String {
        match ctx {
            // 段落最后的反斜杠换行不算硬换行，会原样显示成反斜杠，写成 `<br>`
            InlineContext::Block => {
                let mut out = self.src.clone();
                if let Some(r) = inline::trailing_break(&out) {
                    out.replace_range(r, "<br>");
                }
                out
            }
            InlineContext::SingleLine => {
                let mut out = self.src.clone();
                if out.contains("\\\n") {
                    let breaks = self.view().elems.iter().filter(|e| e.kind == Kind::Break);
                    for e in breaks.rev().filter(|e| self.src[e.src.clone()].starts_with('\\')) {
                        out.replace_range(e.src.clone(), "<br>");
                    }
                }
                out.replace('\n', " ")
            }
            InlineContext::TableCell => {
                let mut out = String::with_capacity(self.src.len());
                // 前面有奇数个反斜杠才算已经转义；`\\\\|` 是一个反斜杠加一个没转义的竖线
                let mut escaped = false;
                for c in self.src.chars() {
                    match c {
                        '|' if !escaped => out.push_str("\\|"),
                        '\n' => out.push_str("<br>"),
                        _ => out.push(c),
                    }
                    escaped = c == '\\' && !escaped;
                }
                out
            }
        }
    }

    /// 返回带行内 HTML 前景色（`<font color="...">` / `<span style="color:...">`）的显示范围与 RGBA 颜色。
    pub fn color_ranges(&self) -> Vec<(Range<usize>, [u8; 4])> {
        // 快路径：源码里没有 `<` 时不可能含行内 HTML 颜色标签，零开销跳过
        if !self.src.contains('<') {
            return Vec::new();
        }
        self.view()
            .runs
            .iter()
            .filter_map(|(r, s)| (!s.marker).then_some(s.fg_color)?.map(|c| (r.clone(), c)))
            .collect()
    }

    /// 返回需要以柔和弱化前景色渲染的显示范围（例如可自动换行的长 `<sub>...</sub>` 说明块）。
    /// 不算正文的显示范围：代码、公式、露出的语法符号，以及显示的就是地址或文件名的链接
    pub fn non_prose_ranges(&self) -> Vec<Range<usize>> {
        let v = self.view();
        let runs = v.runs.iter().filter(|(r, s)| {
            s.code || s.marker || s.link.as_deref().is_some_and(|url| url.contains(&v.display[r.clone()]))
        });
        let elems = v.elems.iter().filter(|e| {
            matches!(e.kind, Kind::Code | Kind::Math | Kind::Image | Kind::Comment | Kind::FootnoteRef | Kind::Emoji)
        });
        runs.map(|(r, _)| r.clone())
            .chain(elems.map(|e| v.to_disp(e.src.start)..v.to_disp(e.src.end)))
            .filter(|r| r.start < r.end)
            .collect()
    }

    pub fn dimmed_ranges(&self) -> Vec<Range<usize>> {
        if !self.src.contains('<') {
            return Vec::new();
        }
        self.view()
            .runs
            .iter()
            .filter(|(_, s)| !s.marker && s.dimmed && s.fg_color.is_none() && s.link.is_none())
            .map(|(r, _)| r.clone())
            .collect()
    }

    pub fn to_gpui_paragraph_with_images(
        &self,
        leaf_key: u64,
        in_table: bool,
        strike_all: bool,
        image_base_dir: Option<Option<&std::path::Path>>,
        zoom: f32,
    ) -> Paragraph {
        let zoom = if zoom.is_finite() { zoom.clamp(0.5, 2.0) } else { 1.0 };
        self.paragraph_at(leaf_key, in_table, strike_all, image_base_dir, zoom, ImageDecode::Column)
    }

    /// 放大查看时的一个表格单元格：图片跟着 `zoom` 走，不受正文缩放范围和列宽的限制。
    /// 还在缩放的途中（`settled` 为假）先用手头的图，停下来才按显示的大小重新解码。
    pub fn to_enlarged_cell(&self, leaf_key: u64, image_base_dir: Option<&std::path::Path>, zoom: f32, settled: bool) -> Paragraph {
        let decode = if settled { ImageDecode::Shown } else { ImageDecode::Keep };
        self.paragraph_at(leaf_key, true, false, Some(image_base_dir), zoom, decode)
    }

    /// 有没有大小不跟着字号走、或者要等加载的内容（图片、公式、上下标、脚注）
    pub fn has_atoms(&self) -> bool {
        !self.view().atoms.is_empty()
    }

    fn paragraph_at(
        &self,
        leaf_key: u64,
        in_table: bool,
        strike_all: bool,
        image_base_dir: Option<Option<&std::path::Path>>,
        zoom: f32,
        decode: ImageDecode,
    ) -> Paragraph {
        let v = self.view();
        let mut para = Paragraph::default();
        if v.display.is_empty() {
            para.push(InlineNode::new(""));
            return para.with_leaf_key(leaf_key);
        }
        let is_standalone_image =
            !in_table && v.atoms.len() == 1 && v.display.trim() == "\u{FFFC}";
        let mut last = 0;
        for (at, atom) in &v.atoms {
            if *at > last {
                para.push(text_node(v, last..*at, strike_all));
            }
            para.push(atom_node(
                atom,
                in_table,
                is_standalone_image,
                leaf_key.wrapping_mul(31).wrapping_add(*at as u64),
                image_base_dir,
                zoom,
                decode,
            ));
            last = at + ATOM_LEN;
        }
        if last < v.display.len() {
            para.push(text_node(v, last..v.display.len(), strike_all));
        }
        para.with_leaf_key(leaf_key)
    }
}

#[cfg(test)]
impl RichText {
    /// 不露出符号时，满足条件的样式片段的显示文字（相邻片段合并）
    pub fn texts_where(&self, f: impl Fn(&Style) -> bool) -> Vec<String> {
        let v = build_inline(&self.src, &self.defs, None);
        let mut out: Vec<String> = Vec::new();
        let mut last_end = usize::MAX;
        for (r, s) in &v.runs {
            if f(s) {
                if r.start == last_end {
                    out.last_mut().unwrap().push_str(&v.display[r.clone()]);
                } else {
                    out.push(v.display[r.clone()].to_string());
                }
                last_end = r.end;
            }
        }
        out
    }

    pub fn atoms(&self) -> Vec<Atom> {
        build_inline(&self.src, &self.defs, None)
            .atoms
            .into_iter()
            .map(|(_, a)| a)
            .collect()
    }
}


fn text_mark(style: &Style) -> TextMark {
    let mut mark = TextMark::default();
    if style.bold {
        mark = mark.bold();
    }
    if style.italic {
        mark = mark.italic();
    }
    if style.strike {
        mark = mark.strikethrough();
    }
    if style.code {
        mark = mark.code();
    }
    if style.underline {
        mark = mark.underline();
    }
    // 露出的语法符号由工作区用前景色画成灰色（RenderContext::with_foreground_ranges）
    if !style.marker {
        if let Some([r, g, b, a]) = style.bg_color {
            if a > 0 {
                let hex = ((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32);
                mark = mark.highlight(gpui_kit::rgba(hex).into());
            }
        } else if style.highlight {
            mark = mark.highlight(gpui_kit::hsla(48. / 360., 0.96, 0.53, 0.38));
        }
    }
    if let Some(url) = &style.link {
        mark = mark.link(LinkMark {
            url: SharedString::from(url.clone()),
            identifier: None,
            title: None,
        });
    }
    mark
}

fn text_node(v: &InlineView, range: Range<usize>, strike_all: bool) -> InlineNode {
    let text = &v.display[range.clone()];
    let mut marks: Vec<(Range<usize>, TextMark)> = Vec::new();
    if !strike_all {
        for (r, s) in &v.runs {
            if r.start < range.end && range.start < r.end {
                let a = r.start.max(range.start) - range.start;
                let b = r.end.min(range.end) - range.start;
                marks.push((a..b, text_mark(s)));
            }
        }
    } else {
        let len = text.len();
        let mut cursor = 0usize;
        for (r, s) in &v.runs {
            if r.end <= range.start {
                continue;
            }
            if r.start >= range.end {
                break;
            }
            let a = r.start.max(range.start) - range.start;
            let b = r.end.min(range.end) - range.start;
            if a > cursor {
                marks.push((cursor..a, TextMark::default().strikethrough()));
            }
            let mut st = s.clone();
            if !st.marker {
                st.strike = true;
            }
            marks.push((a..b, text_mark(&st)));
            cursor = b;
        }
        if cursor < len {
            marks.push((cursor..len, TextMark::default().strikethrough()));
        }
    }
    InlineNode::new(SharedString::from(text.to_string())).marks(marks)
}


/// 图片按多宽解码
#[derive(Clone, Copy, PartialEq)]
enum ImageDecode {
    /// 按画出来的宽度，最多到正文列宽
    Column,
    /// 按画出来的宽度，不管正文列多宽
    Shown,
    /// 先不重新解码
    Keep,
}

fn atom_node(
    atom: &Atom,
    in_table: bool,
    is_standalone_image: bool,
    id_seed: u64,
    image_base_dir: Option<Option<&std::path::Path>>,
    z: f32,
    decode: ImageDecode,
) -> InlineNode {
    match atom {
        Atom::Image {
            alt,
            url,
            width,
            height,
        } => {
            let mut ready_logical_w: Option<f32> = None;
            // 内嵌白板场景的 SVG（图床/本地 .excalidraw.svg）：按白板卡片同一套尺寸约束显示
            let mut board_size: Option<(f32, f32)> = None;
            if let Some(base_dir) = image_base_dir {
                match crate::media::image_cache::lookup_image_or_load(url, base_dir) {
                    crate::media::image_cache::ImageLookup::Ready(cached) => {
                        ready_logical_w = Some(cached.logical_width);
                        if cached.has_embedded_scene {
                            board_size = Some((cached.logical_width, cached.logical_height));
                        }
                    }
                    status => {
                        let loading =
                            matches!(status, crate::media::image_cache::ImageLookup::Loading);
                        let (pw, ph, compact) = if in_table {
                            let w = width
                                .map(|w| (w as f32).clamp(80.0, 220.0))
                                .unwrap_or(160.0);
                            let h = height
                                .map(|h| (h as f32).clamp(56.0, 130.0))
                                .unwrap_or_else(|| (w * 0.6).clamp(72.0, 112.0));
                            (w, h, false)
                        } else if is_standalone_image {
                            let w = width
                                .map(|w| (w as f32).clamp(140.0, 480.0))
                                .unwrap_or(320.0);
                            let h = height
                                .map(|h| (h as f32).clamp(64.0, 260.0))
                                .unwrap_or_else(|| (w * 0.56).clamp(120.0, 196.0));
                            (w, h, false)
                        } else if width.is_some_and(|w| w >= 120)
                            || height.is_some_and(|h| h >= 60)
                        {
                            let w = width
                                .map(|w| (w as f32).clamp(110.0, 320.0))
                                .unwrap_or(180.0);
                            let h = height
                                .map(|h| (h as f32).clamp(56.0, 180.0))
                                .unwrap_or_else(|| (w * 0.58).clamp(72.0, 140.0));
                            (w, h, false)
                        } else {
                            let w = width
                                .map(|w| (w as f32).clamp(36.0, 140.0))
                                .unwrap_or(88.0);
                            let h = height
                                .map(|h| (h as f32).clamp(20.0, 36.0))
                                .unwrap_or(24.0);
                            (w, h, true)
                        };
                        let spec = crate::markdown::style::ImagePlaceholderSpec {
                            width: (pw * z).round(),
                            height: (ph * z).round(),
                            compact,
                            id_seed,
                            alt: alt.clone(),
                        };
                        let node_name = if loading {
                            crate::markdown::style::IMAGE_LOADING_NODE
                        } else {
                            crate::markdown::style::IMAGE_FAILED_NODE
                        };
                        return InlineNode::custom(
                            MarkdownNode::new(node_name, spec).text(alt.clone()),
                        );
                    }
                }
            }

            // 图片尺寸随编辑器缩放倍率等比联动，与正文列宽保持一致观感
            let board_width = match (board_size, width, height, in_table) {
                (Some((lw, lh)), None, None, false) => {
                    let fit = (704.0 / lw.max(1.0))
                        .min(crate::media::whiteboard_engine::BOARD_MAX_VIEW_HEIGHT / lh.max(1.0))
                        .min(1.0);
                    Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(
                        (lw * fit * z).round().max(1.0),
                    ))))
                }
                _ => None,
            };
            let img_width = board_width.or(match (width, in_table) {
                (Some(w), true) => Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(
                    ((*w as f32).min(340.0) * z).round(),
                )))),
                (Some(w), false) => Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(
                    ((*w as f32).min(760.0) * z).round(),
                )))),
                (None, true) => Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(
                    (280.0 * z).round(),
                )))),
                (None, false) if (z - 1.0).abs() > 0.01 => ready_logical_w.map(|lw| {
                    DefiniteLength::Absolute(AbsoluteLength::Pixels(px(
                        (lw.min(704.0) * z).round(),
                    )))
                }),
                (None, false) => None,
            });
            let img_height = height.map(|h| {
                DefiniteLength::Absolute(AbsoluteLength::Pixels(px(
                    ((h as f32).min(520.0) * z).round(),
                )))
            });
            // 告诉图片缓存这张图实际画多宽，按这个宽度解码，GPU 才能一比一地画、不再缩小发虚。
            // 没写宽度时图片撑满正文列（原图更小时缓存不会放大重解）；只写了高度的宽度由宽高比决定，先不管
            if let (Some(base_dir), Some(_), None) = (image_base_dir, ready_logical_w, board_width) {
                let content_w = crate::media::image_cache::content_width().filter(|_| decode == ImageDecode::Column);
                let shown_w = match (img_width, img_height) {
                    (Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(w))), _) => {
                        let w = f32::from(w);
                        Some(content_w.map_or(w, |c| w.min(c)))
                    }
                    (None, None) => content_w,
                    _ => None,
                };
                if let Some(w) = shown_w.filter(|_| decode != ImageDecode::Keep) {
                    crate::media::image_cache::fit_display_width(url, base_dir, w);
                }
            }
            let mut node = ImageNode::default();
            node.url = SharedUri::from(url.clone());
            node.alt = (!alt.is_empty()).then(|| SharedString::from(alt.clone()));
            node.width = img_width;
            node.height = img_height;
            InlineNode::image(node)
        }
        Atom::Math { tex } => InlineNode::custom(
            MarkdownNode::new(crate::markdown::style::INLINE_MATH_NODE, tex.clone()).text(tex.clone()),
        ),
        Atom::Sup { text } => InlineNode::custom(
            MarkdownNode::new(crate::markdown::style::SUP_NODE, text.clone()).text(text.clone()),
        ),
        Atom::Sub { text } => InlineNode::custom(
            MarkdownNode::new(crate::markdown::style::SUB_NODE, text.clone()).text(text.clone()),
        ),
        Atom::FootnoteRef { label, number } => {
            let shown = if !label.is_empty() {
                label.clone()
            } else if *number > 0 {
                number.to_string()
            } else {
                "?".into()
            };
            let spec = crate::markdown::style::FootnoteRefSpec {
                shown: shown.clone(),
                id_seed,
            };
            InlineNode::custom(
                MarkdownNode::new(crate::markdown::style::FOOTNOTE_REF_NODE, spec)
                    .text(shown),
            )
        }
    }
}

