//! 行内源码的切分、合并、删除、切片、包裹与去格式化操作。

use std::ops::Range;

use crate::markdown::inline::{Elem, InlineView, Kind, build};

/// 把 `at` 移出原子元素、移出符号内部，落在“元素之外”或“内容之内”。
fn normalize_split(view: &InlineView, mut at: usize) -> usize {
    for _ in 0..8 {
        let before = at;
        for e in &view.elems {
            if !(e.src.start < at && at < e.src.end) {
                continue;
            }
            if !e.splittable() || e.inner == e.src {
                // 原子：落到离得近的一侧
                at = if at - e.src.start <= e.src.end - at { e.src.start } else { e.src.end };
            } else if at <= e.inner.start {
                at = e.src.start;
            } else if at >= e.inner.end {
                at = e.src.end;
            }
        }
        if at == before {
            break;
        }
    }
    at
}

/// 在 `at` 处断开：左边补上未闭合元素的结尾符号，右边补上开头符号
fn split_parts(src: &str, view: &InlineView, at: usize) -> (String, String, usize) {
    let at = normalize_split(view, at);
    let open: Vec<&Elem> = view
        .elems
        .iter()
        .filter(|e| e.splittable() && e.inner.start < at && at < e.inner.end)
        .collect();
    let mut left = src[..at].to_string();
    for e in open.iter().rev() {
        left.push_str(&src[e.inner.end..e.src.end]);
    }
    let mut right = String::new();
    for e in &open {
        right.push_str(&src[e.src.start..e.inner.start]);
    }
    right.push_str(&src[at..]);
    (left, right, at)
}

/// 行内代码里文字的源码范围：首尾都有空格时，规范规定各去掉一个，不算文字
pub fn code_text(src: &str, e: &Elem) -> Range<usize> {
    let text = &src[e.inner.clone()];
    let blank = [' ', '\n'];
    if text.len() > 2 && text.starts_with(blank) && text.ends_with(blank) && !text.trim_matches(blank).is_empty() {
        e.inner.start + 1..e.inner.end - 1
    } else {
        e.inner.clone()
    }
}

/// 把文字写成行内代码。优先用 `ticks` 个反引号，文字里正好有这么长的一串时改用更长的；
/// `padded` 是原来两边就垫了空格。返回 (源码, 文字在其中的起点)
fn write_code(text: &str, ticks: usize, padded: bool) -> (String, usize) {
    let runs = || text.split(|c| c != '`').map(str::len);
    let ticks = if runs().any(|n| n == ticks) { runs().max().unwrap_or(0) + 1 } else { ticks };
    let blank = [' ', '\n'];
    let pad = !text.trim_matches(blank).is_empty()
        && (padded || text.starts_with('`') || text.ends_with('`') || text.starts_with(blank) && text.ends_with(blank));
    let (fence, pad) = ("`".repeat(ticks), if pad { " " } else { "" });
    (format!("{fence}{pad}{text}{pad}{fence}"), ticks + pad.len())
}

/// 从源码偏移 `at` 处把一段行内代码拆成两段，每段单独成立
pub fn split_code(src: &str, e: &Elem, at: usize) -> (String, String) {
    let text = code_text(src, e);
    let at = at.clamp(text.start, text.end);
    let write = |part: Range<usize>| write_code(&src[part], e.inner.start - e.src.start, text != e.inner).0;
    (write(text.start..at), write(at..text.end))
}

/// 把两段行内代码接成一段（`split_code` 的反过来）。直接挨着写时中间的反引号会变成文字。
/// 返回 (源码, 接缝在其中的位置)
pub fn join_code(left: (&str, &Elem), right: (&str, &Elem)) -> (String, usize) {
    let (l, r) = (code_text(left.0, left.1), code_text(right.0, right.1));
    let ticks = |e: &Elem| e.inner.start - e.src.start;
    let padded = l != left.1.inner && r != right.1.inner;
    let text = format!("{}{}", &left.0[l.clone()], &right.0[r]);
    let (code, start) = write_code(&text, ticks(left.1).max(ticks(right.1)), padded);
    (code, start + l.len())
}

/// 拼接两段源码，首尾正好是同一种格式时去掉中间多余的一对符号（`**a**` + `**b**` → `**ab**`），
/// 同时同步修正接缝光标偏移 `seam`，避免剥离闭合符号后偏移落入右侧多字节 UTF-8 字符内部。
fn merge_with_seam(left: &str, right: &str, mut seam: usize) -> (String, usize) {
    let mut l = left.to_string();
    let mut r = right.to_string();
    seam = seam.min(l.len());
    for _ in 0..6 {
        if l.is_empty() || r.is_empty() {
            break;
        }
        let lv = build(&l, "", None);
        let rv = build(&r, "", None);
        let code = |v: &InlineView, f: &dyn Fn(&Elem) -> bool| v.elems.iter().find(|e| e.kind == Kind::Code && f(e)).cloned();
        if let (Some(le), Some(re)) = (code(&lv, &|e| e.src.end == l.len()), code(&rv, &|e| e.src.start == 0)) {
            let (code, at) = join_code((&l, &le), (&r, &re));
            return (format!("{}{code}{}", &l[..le.src.start], &r[re.src.end..]), le.src.start + at);
        }
        let pair = lv.elems.iter().filter(|e| e.kind.mergeable() && e.src.end == l.len() && !e.inner.is_empty()).find_map(|le| {
            let lopen = &l[le.src.start..le.inner.start];
            let lclose = &l[le.inner.end..le.src.end];
            rv.elems
                .iter()
                .find(|re| {
                    re.kind == le.kind
                        && re.src.start == 0
                        && !re.inner.is_empty()
                        && &r[re.src.start..re.inner.start] == lopen
                })
                .map(|re| (lclose.len(), re.inner.start))
        });
        match pair {
            Some((lc, ro)) => {
                l.truncate(l.len() - lc);
                r.drain(..ro);
                seam = seam.min(l.len());
            }
            None => break,
        }
    }
    (l + &r, seam)
}

/// 拼接两段源码，首尾正好是同一种格式时去掉中间多余的一对符号（`**a**` + `**b**` → `**ab**`）
pub fn merge(left: &str, right: &str) -> String {
    merge_with_seam(left, right, left.len()).0
}

/// 拆段落：返回 (左边, 右边)
pub fn split(src: &str, view: &InlineView, at: usize) -> (String, String) {
    let (l, r, _) = split_parts(src, view, at);
    (l, r)
}

/// 删除源码区间 [a, b)，两侧补齐被切断的格式符号。返回 (新源码, 删除点)
pub fn delete(src: &str, view: &InlineView, a: usize, b: usize) -> (String, usize) {
    let (left, _, at) = split_parts(src, view, a);
    let (_, right, _) = split_parts(src, view, b.max(a));
    merge_with_seam(&left, &right, at)
}

/// 取一段源码，两端补齐符号，单独成立
pub fn slice(src: &str, view: &InlineView, a: usize, b: usize) -> String {
    let a = normalize_split(view, a);
    let b = normalize_split(view, b.max(a));
    let mut out = String::new();
    for e in view.elems.iter().filter(|e| e.splittable() && e.inner.start < a && a < e.inner.end) {
        out.push_str(&src[e.src.start..e.inner.start]);
    }
    out.push_str(&src[a..b]);
    let closing: Vec<&Elem> = view
        .elems
        .iter()
        .filter(|e| e.splittable() && e.inner.start < b && b < e.inner.end)
        .collect();
    for e in closing.iter().rev() {
        out.push_str(&src[e.inner.end..e.src.end]);
    }
    out
}

/// 去掉 [a, b) 范围里某种格式：元素被切开的部分保留原格式
pub fn unwrap_kind(src: &str, view: &InlineView, a: usize, b: usize, kind: Kind) -> String {
    let mut out = src.to_string();
    let mut hits: Vec<&Elem> = view
        .elems
        .iter()
        .filter(|e| e.kind == kind && e.src.start < b.max(a + 1) && a < e.src.end)
        .collect();
    // 过滤被外层覆盖的嵌套同类元素（如 `**a **b** c**`、`<span>a <span>b</span> c</span>`），
    // 避免内层先替换缩短字符串后，外层再用旧 `e.src` 范围切片触发越界/UTF-8 边界 panic。
    hits.sort_by_key(|e| (e.src.start, std::cmp::Reverse(e.src.end)));
    let mut disjoint: Vec<&Elem> = Vec::with_capacity(hits.len());
    for e in hits {
        if disjoint.last().is_some_and(|prev| e.src.start < prev.src.end) {
            continue;
        }
        disjoint.push(e);
    }
    for e in disjoint.into_iter().rev() {
        let open = &src[e.src.start..e.inner.start];
        let close = &src[e.inner.end..e.src.end];
        let ia = a.clamp(e.inner.start, e.inner.end);
        let ib = b.clamp(e.inner.start, e.inner.end);
        let mut rep = String::new();
        if ia > e.inner.start {
            rep.push_str(open);
            rep.push_str(&src[e.inner.start..ia]);
            rep.push_str(close);
        }
        rep.push_str(&src[ia..ib]);
        if ib < e.inner.end {
            rep.push_str(open);
            rep.push_str(&src[ib..e.inner.end]);
            rep.push_str(close);
        }
        out.replace_range(e.src.clone(), &rep);
    }
    out
}

/// 用符号包住 [a, b)，两端的空白留在外面。返回 (新源码, 内容新范围)
pub fn wrap_range(src: &str, a: usize, b: usize, open: &str, close: &str) -> (String, Range<usize>) {
    let mut a = a;
    let mut b = b.max(a);
    while a < b && src[a..].starts_with(char::is_whitespace) {
        a += src[a..].chars().next().map_or(1, char::len_utf8);
    }
    while b > a && src[..b].ends_with(char::is_whitespace) {
        b -= src[..b].chars().next_back().map_or(1, char::len_utf8);
    }
    let mut out = String::with_capacity(src.len() + open.len() + close.len());
    out.push_str(&src[..a]);
    out.push_str(open);
    out.push_str(&src[a..b]);
    out.push_str(close);
    out.push_str(&src[b..]);
    (out, a + open.len()..b + open.len())
}

/// 链接或图片地址：有空格或括号不平衡时用尖括号包起来
pub fn link_dest(url: &str, title: Option<&str>) -> String {
    let mut depth = 0i32;
    let mut balanced = true;
    for c in url.chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    balanced = false;
                }
            }
            _ => {}
        }
    }
    let needs_angle = url.is_empty() && title.is_some()
        || url.contains(char::is_whitespace)
        || depth != 0
        || !balanced;
    let mut out = if needs_angle {
        format!("<{}>", url.replace('<', "%3C").replace('>', "%3E"))
    } else {
        url.to_string()
    };
    if let Some(t) = title {
        out.push_str(" \"");
        out.push_str(&t.replace('"', "\\\""));
        out.push('"');
    }
    out
}

