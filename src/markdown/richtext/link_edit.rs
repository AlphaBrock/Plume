//! 链接对话框和“取消链接”改源码的部分。
//!
//! 一律按源码范围算：显示偏移会随语法露出、收起而变，还分不清紧挨着的两个链接。范围在打开对话框时记下，
//! 提交时先核对原文，对不上就不改。

use std::ops::Range;
use std::sync::Arc;

use crate::markdown::inline::{self, ATOM_LEN, Elem, InlineView, Kind, build_shared, link_dest};
use crate::markdown::richtext::RichText;
use crate::markdown::richtext::text_util::{escape_link_text, set_html_attr};
use crate::markdown::wikilink;

/// 链接对话框打开时记下的内容
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkDraft {
    /// 当时整段的源码
    before: String,
    /// 要替换的源码范围；`editing` 时正好是一个链接，否则是选中的内容（空的表示插入）
    range: Range<usize>,
    editing: bool,
    /// 填进对话框的文字和地址
    pub text: String,
    pub url: String,
}

/// 对话框提交后要做的事
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkChange {
    /// 什么都没改
    Unchanged,
    /// 原文已经变了，找不到原来那处
    Stale,
    /// 写不成链接：双链的显示文字里有方括号，或者选中的内容里有脚注
    BadText,
    /// 换成新的源码；光标放在源码偏移 `caret`
    Replace { src: String, caret: usize },
}

/// 链接在源码里的写法
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// `[文字](地址 "标题")`
    Inline,
    /// `[文字][标签]`、`[标签][]`、`[标签]`
    Reference,
    /// `[[文件名#标题|文字]]`
    Wiki,
    /// `<https://…>`
    Autolink,
    /// 直接写在正文里的网址
    Bare,
    /// `<a href="…">文字</a>`
    Html,
}

fn escaped(src: &str, at: usize) -> bool {
    src[..at].bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

/// 元素内容的源码范围。语法树里以转义开头的文字不含那个反斜杠，这里补上
fn inner_of(src: &str, e: &Elem) -> Range<usize> {
    let start = if e.inner.start > e.src.start && escaped(src, e.inner.start) { e.inner.start - 1 } else { e.inner.start };
    start..e.inner.end
}

fn form_of(src: &str, e: &Elem) -> Form {
    let raw = &src[e.src.clone()];
    if raw.starts_with("[[") && e.is_wiki() {
        Form::Wiki
    } else if raw.starts_with('<') {
        if e.label.as_deref() == Some("a") { Form::Html } else { Form::Autolink }
    } else if raw.starts_with('[') {
        if src[link_text(src, e).end..e.src.end].starts_with("](") { Form::Inline } else { Form::Reference }
    } else {
        Form::Bare
    }
}

/// 链接文字的源码范围。没有文字的链接，语法树给的内容范围不可用
fn link_text(src: &str, e: &Elem) -> Range<usize> {
    if e.inner.is_empty() && src[e.src.clone()].starts_with("[]") {
        return e.src.start + 1..e.src.start + 1;
    }
    inner_of(src, e)
}

fn links_in(v: &InlineView, range: &Range<usize>) -> Vec<Elem> {
    let hit = |e: &&Elem| e.kind == Kind::Link && e.src.start < range.end && range.start < e.src.end;
    v.elems.iter().filter(hit).cloned().collect()
}

/// 能在里面放别的格式的元素；其余的（代码、公式、图片、脚注……）只能整个选中
fn is_container(e: &Elem) -> bool {
    matches!(e.kind, Kind::Strong | Kind::Emphasis | Kind::Delete | Kind::Highlight | Kind::HtmlPair | Kind::Sup | Kind::Sub)
        && e.inner != e.src
}

/// 调整要替换的范围：不停在语法符号中间；正好包住一层格式时缩到它里面；
/// 切到链接、代码、图片时扩到整个。`into_code` 时代码也算可以进去的格式。
/// 两端跨着格式时停在原处，由 [`cut`] 补齐符号
fn tidy(src: &str, v: &InlineView, range: Range<usize>, into_code: bool) -> Range<usize> {
    let (mut a, mut b) = (range.start, range.end);
    for _ in 0..32 {
        let before = (a, b);
        for e in &v.elems {
            let inner = inner_of(src, e);
            if e.src.start >= b || a >= e.src.end {
                continue;
            }
            if !(is_container(e) || into_code && e.kind == Kind::Code) {
                if a > e.src.start || b < e.src.end {
                    (a, b) = (a.min(e.src.start), b.max(e.src.end));
                }
                continue;
            }
            let exact = a == e.src.start && b == e.src.end;
            if exact && !inner.is_empty() {
                (a, b) = (inner.start, inner.end);
                continue;
            }
            // 停在符号里的一端：另一端也在元素里就收进内容，否则移到元素外面
            if e.src.start <= a && a < inner.start && b < e.src.end {
                a = inner.start;
            } else if e.src.start < a && a < inner.start {
                a = e.src.start;
            } else if inner.end <= a {
                a = e.src.end;
            }
            if inner.end < b && b <= e.src.end && e.src.start < a {
                b = inner.end;
            } else if inner.end < b && b < e.src.end {
                b = e.src.end;
            } else if e.src.start < b && b <= inner.start {
                b = e.src.start;
            }
        }
        b = b.max(a);
        if (a, b) == before {
            break;
        }
    }
    a..b
}

/// 按 `range` 切成三段，被切断的格式各自补齐符号。`outside` 时包着 `range` 的格式也切开，中间一段自带全部格式
fn cut(src: &str, defs: &Arc<str>, v: &InlineView, range: &Range<usize>, outside: bool) -> (String, String, String) {
    let crossed = |at: usize, e: &Elem| e.src.start < at && at < e.src.end;
    if !outside && v.elems.iter().all(|e| crossed(range.start, e) == crossed(range.end, e)) {
        return (src[..range.start].into(), src[range.clone()].into(), src[range.end..].into());
    }
    // 切口旁边的空白留在格式外面：`**a **` 这样收尾不算加粗
    let gap_start = src[..range.start].trim_end().len();
    let gap_end = src.len() - src[range.end..].trim_start().len();
    let right = src[range.end..gap_end].to_string() + &inline::split(src, v, gap_end).1;
    let (whole, _) = inline::split(src, v, range.end);
    let whole_view = build_shared(&whole, defs, None);
    // 切点会让到符号外面，`whole` 可能比 `range.start` 还短
    let left = inline::split(&whole, &whole_view, gap_start.min(whole.len())).0 + &src[gap_start..range.start];
    let mid = if range.is_empty() { String::new() } else { inline::split(&whole, &whole_view, range.start.min(whole.len())).1 };
    (left, mid, right)
}

/// 显示文字的一个单位：一个字，或者一张图片、一处公式；`disp` 是显示范围
struct Unit {
    text: String,
    disp: Range<usize>,
}

fn units(v: &InlineView) -> Vec<Unit> {
    let mut atoms = v.atoms.iter().peekable();
    let mut out = Vec::new();
    for (i, c) in v.display.char_indices() {
        let atom = atoms.next_if(|(at, _)| *at == i);
        let (text, len) = match atom {
            Some((_, atom)) => (atom.plain(), ATOM_LEN),
            None if c == '\n' => (" ".to_string(), 1),
            None => (c.to_string(), c.len_utf8()),
        };
        out.push(Unit { text, disp: i..i + len });
    }
    out
}

fn shown(src: &str, defs: &Arc<str>) -> String {
    units(&build_shared(src, defs, None)).into_iter().map(|u| u.text).collect()
}

/// 普通文字写进源码：先只转义方括号和反斜杠；显示出来不对时再把标点全转义
fn escape_all(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// 把一段带格式的源码的显示文字改成 `text`：只动变了的部分，其余格式原样保留
fn retype(src: &str, defs: &Arc<str>, text: &str, escape: fn(&str) -> String) -> String {
    let v = build_shared(src, defs, None);
    let all = units(&v);
    let blank = |u: &Unit| u.text.trim().is_empty();
    let from = all.iter().take_while(|u| blank(u)).count();
    let to = all.len() - all[from..].iter().rev().take_while(|u| blank(u)).count();
    let old = &all[from..to];
    let (mut rest, mut head, mut tail) = (text, 0, old.len());
    while head < tail && let Some(r) = rest.strip_prefix(old[head].text.as_str()) {
        (rest, head) = (r, head + 1);
    }
    while tail > head && let Some(r) = rest.strip_suffix(old[tail - 1].text.as_str()) {
        (rest, tail) = (r, tail - 1);
    }
    let in_code = |at: usize| v.elems.iter().any(|e| e.kind == Kind::Code && e.inner.start <= at && at <= e.inner.end);
    let insert = |mut out: String, at: usize| {
        let new = if in_code(at) { rest.to_string() } else { escape(rest) };
        out.insert_str(at, &new);
        out
    };
    if head < tail {
        let range = v.to_src(old[head].disp.start, true)..v.to_src(old[tail - 1].disp.end, false);
        let range = tidy(src, &v, range, true);
        let crossed = |at: usize, e: &Elem| e.src.start < at && at < e.src.end;
        if v.elems.iter().all(|e| crossed(range.start, e) == crossed(range.end, e)) {
            let mut out = src.to_string();
            out.replace_range(range.clone(), "");
            return insert(out, range.start);
        }
        let (out, at) = inline::delete(src, &v, range.start, range.end);
        return insert(out, at);
    }
    // 纯插入：接在前一个字后面，留在它的格式里
    let mut at = match (head, old.first()) {
        (0, Some(first)) => v.to_src(first.disp.start, true),
        (0, None) => src.len(),
        _ => v.to_src(old[head - 1].disp.end, false),
    };
    for _ in 0..16 {
        let before = at;
        for e in v.elems.iter().filter(|e| is_container(e) || e.kind == Kind::Code) {
            let inner = inner_of(src, e);
            if head > 0 && at == e.src.end {
                at = inner.end;
            } else if head == 0 && at == e.src.start {
                at = inner.start;
            }
        }
        if at == before {
            break;
        }
    }
    insert(src.to_string(), at)
}

/// 去掉 `src` 里 `range` 碰到的全部链接，留下文字。返回新源码和 `caret` 对应的位置
fn strip_links(src: &str, defs: &Arc<str>, range: Range<usize>, caret: usize) -> (String, usize) {
    let v = build_shared(src, defs, None);
    let mut out = src.to_string();
    let mut caret = caret;
    let mut end = range.end;
    for e in links_in(&v, &range).iter().rev() {
        let text = link_text(src, e);
        if caret > e.src.start {
            let inside = caret.clamp(text.start, text.end) - text.start;
            caret = if caret > e.src.end { caret - e.src.len() + text.len() } else { e.src.start + inside };
        }
        end = end.max(e.src.end) - e.src.len() + text.len();
        out.replace_range(e.src.clone(), &src[text]);
    }
    // 留下的文字本身是网址时会被自动认成链接，转义一个字符让它保持普通文字
    let mut from = range.start;
    while from < end {
        let v = build_shared(&out, defs, None);
        let Some(e) = links_in(&v, &(from..end)).into_iter().find(|e| form_of(&out, e) == Form::Bare) else {
            break;
        };
        let raw = &out[e.src.clone()];
        let Some(rel) = raw.find("://").or_else(|| raw.find('@')).or_else(|| raw.find('.')) else {
            break;
        };
        let at = e.src.start + rel;
        out.insert(at, '\\');
        end += 1;
        if caret > at {
            caret += 1;
        }
        from = e.src.end + 1;
    }
    (out, caret)
}

/// 自动链接改了地址：文字跟着变，仍用原来的写法
fn autolink_text(old_url: &str, old_text: &str, url: &str) -> String {
    match old_url.strip_suffix(old_text) {
        Some(prefix) => url.strip_prefix(prefix).unwrap_or(url).to_string(),
        None => url.to_string(),
    }
}

/// 改一个已有的链接，返回它的新源码；写不出来返回 `None`
fn rewrite(src: &str, defs: &Arc<str>, e: &Elem, draft: &LinkDraft, text: &str, url: &str, escape: fn(&str) -> String) -> Option<String> {
    let (same_text, same_url) = (text == draft.text.trim(), url == draft.url.trim());
    let old_url = e.url.as_deref().unwrap_or("");
    let form = form_of(src, e);
    let range = link_text(src, e);
    let raw = &src[range.clone()];
    if form == Form::Wiki && wikilink::parse_url(url).is_some() {
        let label = match (same_text, raw.trim() == old_url.trim_start_matches("[[").trim_end_matches("]]").trim()) {
            // 只显示文件名时，改了目标文字也跟着变
            (true, true) => "",
            (true, false) => raw,
            (false, _) => text,
        };
        return wikilink::write(url, label);
    }
    if !same_url && wikilink::parse_url(url).is_some() {
        return wikilink::write(url, text);
    }
    let label = match form {
        Form::Wiki | Form::Autolink | Form::Bare => escape(text),
        _ if same_text => raw.to_string(),
        _ => retype(raw, defs, text, escape),
    };
    let title = e.title.as_deref();
    Some(match form {
        Form::Html => {
            let open = &src[e.src.start..range.start];
            let open = if same_url { open.to_string() } else { set_html_attr(open, "href", url) };
            format!("{open}{label}{}", &src[range.end..e.src.end])
        }
        Form::Autolink | Form::Bare if same_text => {
            let new = autolink_text(old_url, raw, url);
            let auto = if form == Form::Autolink { format!("<{new}>") } else { new };
            let v = build_shared(&auto, defs, None);
            let ok = v.elems.iter().any(|n| n.kind == Kind::Link && n.src == (0..auto.len()) && n.url.as_deref() == Some(url));
            if ok { auto } else { format!("[{label}]({})", link_dest(url, None)) }
        }
        Form::Inline if same_url => format!("[{label}{}", &src[range.end..e.src.end]),
        Form::Reference if same_url => {
            // `[标签][]` 和 `[标签]` 的文字就是标签，改文字时把标签单独写出来
            let tail = &src[range.end..e.src.end];
            if tail.len() > 3 { format!("[{label}{tail}") } else { format!("[{label}][{raw}]") }
        }
        _ => format!("[{label}]({})", link_dest(if same_url { old_url } else { url }, title)),
    })
}

impl RichText {
    fn plain_view(&self) -> InlineView {
        build_shared(self.src(), self.defs(), None)
    }

    /// 光标所在的链接。光标在文字上（含两端）、在露出的地址里，或者紧挨在整个链接外面都算
    /// （点在链接边上时，光标就落在外面）
    fn link_elem_at(&self, offset: usize) -> Option<Elem> {
        let v = self.plain_view();
        let links = || v.elems.iter().rev().filter(|e| e.kind == Kind::Link);
        let on_text = links().find(|e| {
            let r = self.to_disp(e.inner.start)..self.to_disp(e.inner.end);
            !r.is_empty() && r.start <= offset && offset <= r.end
        });
        let at = self.to_src(offset, false);
        on_text
            .or_else(|| links().find(|e| e.src.start < at && at < e.src.end))
            .or_else(|| links().find(|e| e.src.start == at || at == e.src.end))
            .cloned()
    }

    fn draft_of_link(&self, e: &Elem) -> LinkDraft {
        let raw = &self.src()[link_text(self.src(), e)];
        let text = match form_of(self.src(), e) {
            Form::Wiki | Form::Autolink | Form::Bare => raw.to_string(),
            _ => shown(raw, self.defs()),
        };
        LinkDraft {
            before: self.src().to_string(),
            range: e.src.clone(),
            editing: true,
            text: text.trim().to_string(),
            url: e.url.clone().unwrap_or_default(),
        }
    }

    /// 打开链接对话框：`sel` 是选中的显示范围，没有选区时看光标 `caret`。
    /// 选区在一个链接里（一部分或整个）就是编辑它；选区跨出链接时扩到整个链接，合成一个新链接
    pub fn link_draft(&self, sel: Range<usize>, caret: usize) -> LinkDraft {
        let src = self.src();
        if sel.is_empty() {
            if let Some(e) = self.link_elem_at(caret) {
                return self.draft_of_link(&e);
            }
            let mut at = self.to_src(caret, false);
            // 代码、公式里写不了链接，插到它后面
            for e in &self.plain_view().elems {
                if e.src.start < at && at < e.src.end && !is_container(e) {
                    at = e.src.end;
                }
            }
            return LinkDraft { before: src.to_string(), range: at..at, editing: false, text: String::new(), url: String::new() };
        }
        let v = self.plain_view();
        let a = self.to_src(sel.start, true);
        let b = self.to_src(sel.end, false).max(a);
        let inside = |r: &Range<usize>| links_in(&v, r).into_iter().find(|e| e.src.start <= r.start && r.end <= e.src.end);
        if let Some(e) = inside(&(a..b)) {
            return self.draft_of_link(&e);
        }
        let mut range = tidy(src, &v, a..b, false);
        if let Some(e) = inside(&range) {
            return self.draft_of_link(&e);
        }
        // 两头的空白不放进链接；只选了空白时当作在它后面插入
        let picked = &src[range.clone()];
        if picked.trim().is_empty() {
            range.start = range.end;
        } else {
            range = range.start + (picked.len() - picked.trim_start().len())..range.end - (picked.len() - picked.trim_end().len());
            if let Some(e) = inside(&range) {
                return self.draft_of_link(&e);
            }
        }
        let links = links_in(&v, &range);
        let url = if let [only] = links.as_slice() { only.url.clone().unwrap_or_default() } else { String::new() };
        let text = shown(&cut(src, self.defs(), &v, &range, false).1, self.defs()).trim().to_string();
        LinkDraft { before: src.to_string(), range, editing: false, text, url }
    }

    /// 对话框里填的是 `text` 和 `url`（都已去掉首尾空白）时，源码该怎么改。`text` 为空时用地址当文字
    pub fn link_change(&self, draft: &LinkDraft, text: &str, url: &str) -> LinkChange {
        if draft.editing && text == draft.text.trim() && url == draft.url.trim() {
            return LinkChange::Unchanged;
        }
        let (src, defs) = (self.src(), self.defs());
        let mut range = draft.range.clone();
        if src != draft.before {
            // 别处变了：那段原文前后都只出现一次才能确定是同一处
            let picked = &draft.before[range.clone()];
            let once = |s: &str| !picked.is_empty() && s.matches(picked).count() == 1;
            match src.find(picked) {
                Some(at) if once(&draft.before) && once(src) => range = at..at + picked.len(),
                _ => return LinkChange::Stale,
            }
        }
        let v = self.plain_view();
        let edited = v.elems.iter().find(|e| draft.editing && e.kind == Kind::Link && e.src == range);
        if draft.editing && edited.is_none() {
            return LinkChange::Stale;
        }
        // 文字本来就显示为空（比如没有替代文字的图片）时照原样留着，不用地址顶替
        let blank_kept = text == draft.text.trim() && edited.is_some_and(|e| !link_text(src, e).is_empty());
        let text = if text.is_empty() && !blank_kept && wikilink::parse_url(url).is_none() { url } else { text };
        // 改完后链接前后应该显示的文字，用来核对写出来的源码
        let shown_units = units(&v);
        let part = |keep: &dyn Fn(&Unit) -> bool| shown_units.iter().filter(|u| keep(u)).map(|u| u.text.as_str()).collect::<String>();
        let (from, to) = (v.to_disp(range.start), v.to_disp(range.end));
        let (before, after) = (part(&|u| u.disp.end <= from), part(&|u| u.disp.start >= to));
        // 文字没改时，选中的脚注也得留着
        let kept = |e: &&Elem| e.kind == Kind::FootnoteRef && (text == draft.text.trim() || e.src.end <= range.start || range.end <= e.src.start);
        let footnotes = v.elems.iter().filter(kept).count();
        let mut last = LinkChange::BadText;
        // 先用最省事的写法。`a**[bold](u)**b` 这样非 CJK 字符夹着 `**` 与方括号时不算加粗，就把链接放到格式外面；
        // 文字里的符号被当成格式时，把标点全部转义
        for (strict, outside) in [(false, false), (false, true), (true, false), (true, true)] {
            let escape = if strict { escape_all } else { escape_link_text };
            let (left, link, right) = if let Some(e) = edited {
                let Some(link) = rewrite(src, defs, e, draft, text, url, escape) else {
                    return LinkChange::BadText;
                };
                (src[..range.start].to_string(), link, src[range.end..].to_string())
            } else {
                let (left, mid, right) = cut(src, defs, &v, &range, outside);
                let link = if wikilink::parse_url(url).is_some() {
                    match wikilink::write(url, text) {
                        Some(link) => link,
                        None => return LinkChange::BadText,
                    }
                } else {
                    let flat = strip_links(&mid, defs, 0..mid.len(), 0).0;
                    let label = if range.is_empty() || strict && build_shared(&flat, defs, None).elems.is_empty() {
                        escape(text)
                    } else if text == draft.text.trim() {
                        flat
                    } else {
                        retype(&flat, defs, text, escape)
                    };
                    format!("[{label}]({})", link_dest(url, None))
                };
                (left, link, right)
            };
            let caret = left.len() + link.len();
            let new = format!("{left}{link}{right}");
            if new == src {
                return LinkChange::Unchanged;
            }
            let new_view = build_shared(&new, defs, None);
            let Some(e) = new_view.elems.iter().find(|e| e.kind == Kind::Link && e.src == (left.len()..caret)) else {
                continue;
            };
            // 脚注外面套链接会散成普通文字
            if new_view.elems.iter().filter(|e| e.kind == Kind::FootnoteRef).count() < footnotes {
                continue;
            }
            let label = shown(&new[link_text(&new, e)], defs);
            let fine = (!matches!(form_of(&new, e), Form::Inline | Form::Reference | Form::Html) || label.trim() == text)
                && shown(&new, defs) == format!("{before}{label}{after}");
            let change = LinkChange::Replace { src: new, caret };
            if fine {
                return change;
            }
            if last == LinkChange::BadText {
                last = change;
            }
        }
        last
    }

    /// 去掉光标处的链接、保留文字：返回新源码和光标的源码偏移；光标不在链接里时返回 `None`
    pub fn unlink_change(&self, caret: usize) -> Option<(String, usize)> {
        let e = self.link_elem_at(caret)?;
        let mut range = e.src.clone();
        // 紧挨着的下一个链接不算在内
        range.end = range.end.max(range.start + 1);
        let caret = self.to_src(caret, false).clamp(e.src.start, e.src.end);
        let (src, at) = strip_links(self.src(), self.defs(), range, caret);
        (src != self.src()).then_some((src, at))
    }
}
