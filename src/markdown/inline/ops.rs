//! 行内源码的切分、合并、删除、切片、包裹与去格式化操作。

use super::*;

/// 把 `at` 移出原子元素、移出符号内部，落在“元素之外”或“内容之内”。
fn normalize_split(view: &InlineView, mut at: usize) -> usize {
    for _ in 0..8 {
        let before = at;
        for e in &view.elems {
            if !(e.src.start < at && at < e.src.end) {
                continue;
            }
            if !e.kind.splittable() || e.inner == e.src {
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
        .filter(|e| e.kind.splittable() && e.inner.start < at && at < e.inner.end)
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

/// 拼接两段源码，首尾正好是同一种格式时去掉中间多余的一对符号（`**a**` + `**b**` → `**ab**`）
pub fn merge(left: &str, right: &str) -> String {
    let mut l = left.to_string();
    let mut r = right.to_string();
    for _ in 0..6 {
        if l.is_empty() || r.is_empty() {
            break;
        }
        let lv = build(&l, "", None, true);
        let rv = build(&r, "", None, true);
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
            }
            None => break,
        }
    }
    l + &r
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
    (merge(&left, &right), at)
}

/// 取一段源码，两端补齐符号，单独成立
pub fn slice(src: &str, view: &InlineView, a: usize, b: usize) -> String {
    let a = normalize_split(view, a);
    let b = normalize_split(view, b.max(a));
    let mut out = String::new();
    for e in view.elems.iter().filter(|e| e.kind.splittable() && e.inner.start < a && a < e.inner.end) {
        out.push_str(&src[e.src.start..e.inner.start]);
    }
    out.push_str(&src[a..b]);
    let closing: Vec<&Elem> = view
        .elems
        .iter()
        .filter(|e| e.kind.splittable() && e.inner.start < b && b < e.inner.end)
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
    hits.sort_by_key(|e| std::cmp::Reverse(e.src.start));
    for e in hits {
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

