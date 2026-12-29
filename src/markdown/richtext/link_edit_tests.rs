//! 链接编辑的测试：每种写法 × 语法露出 / 收起 × 改文字 / 改地址 / 都改 / 都不改。

use std::sync::Arc;

use crate::markdown::inline::{Elem, Kind, build_shared};
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::{LinkChange, LinkDraft, RichDoc, RichText};

const DEFS: &str = "[ref]: https://r.com \"引\"\n[key]: https://k.com\n[^1]: 注释\n";

/// 前文、链接源码、后文、对话框里的文字和地址、标题
struct Case(&'static str, &'static str, &'static str, &'static str, &'static str, Option<&'static str>);

const CASES: &[Case] = &[
    Case("看 ", "[English](CHANGELOG.md)", " 这里", "English", "CHANGELOG.md", None),
    Case("", "[English](CHANGELOG.md)", "", "English", "CHANGELOG.md", None),
    Case("**粗** ", "[a](u.md \"标题\")", "尾", "a", "u.md", Some("标题")),
    Case("x ", "[**粗** 和 `code` 尾](u.md 'T')", " y", "粗 和 code 尾", "u.md", Some("T")),
    Case("x ", "[转\\[义\\]](<a b.md>)", " y", "转[义]", "a b.md", None),
    Case("x ", "[![图](i.png)](u.md)", " y", "图", "u.md", None),
    Case("x ", "[[笔记]]", " y", "笔记", "[[笔记]]", None),
    Case("x ", "[[笔记#小节]]", " y", "笔记#小节", "[[笔记#小节]]", None),
    Case("x ", "[[笔记|叫法]]", " y", "叫法", "[[笔记]]", None),
    Case("x ", "[文字][ref]", " y", "文字", "https://r.com", Some("引")),
    Case("x ", "[key][]", " y", "key", "https://k.com", None),
    Case("x ", "[key]", " y", "key", "https://k.com", None),
    Case("x ", "[https://a.com](u.md)", " y", "https://a.com", "u.md", None),
    Case("x ", "<https://a.com/p>", " y", "https://a.com/p", "https://a.com/p", None),
    Case("x ", "https://a.com/p", " y", "https://a.com/p", "https://a.com/p", None),
    Case("x ", "<a href=\"u.md\" target=\"_blank\">字</a>", " y", "字", "u.md", None),
    // 一行里多个，紧挨着的、文字和地址都一样的也要分得清
    Case("[a](1.md)", "[b](2.md)", "[c](3.md)", "b", "2.md", None),
    Case("[同](x.md) ", "[同](x.md)", " [同](x.md)", "同", "x.md", None),
    Case("[[甲]] [q](q.md) ", "[[乙|z]]", " <https://t.com>", "z", "[[乙]]", None),
];

fn defs() -> Arc<str> {
    Arc::from(DEFS)
}

fn rich(src: &str, reveal: Option<usize>) -> RichText {
    let mut rt = RichText::from_markdown(src);
    rt.set_defs(&defs());
    rt.set_reveal(reveal);
    rt
}

fn links(src: &str) -> Vec<Elem> {
    build_shared(src, &defs(), None).elems.into_iter().filter(|e| e.kind == Kind::Link).collect()
}

fn plain(src: &str) -> String {
    rich(src, None).plain_text()
}

/// 光标放在链接文字开头，打开对话框（和前一个链接紧挨着时，交界处算后一个的）
fn draft_in(rt: &RichText, case: &Case) -> LinkDraft {
    let start = case.0.len();
    let e = links(rt.src()).into_iter().find(|e| e.src.start == start).expect("case is a link");
    let caret = rt.to_disp(e.inner.start);
    rt.link_draft(caret..caret, caret)
}

#[track_caller]
fn replaced(change: LinkChange) -> (String, usize) {
    match change {
        LinkChange::Replace { src, caret } => (src, caret),
        other => panic!("expected a change, got {other:?}"),
    }
}

/// 前后文一个字节不变，中间正好是一个链接，文字、地址、标题都对。返回它的新源码
#[track_caller]
fn check(case: &Case, change: LinkChange, text: &str, url: &str, title: Option<&str>) -> String {
    let (new, caret) = replaced(change);
    let (before, after) = (case.0, case.2);
    assert!(new.starts_with(before) && new.ends_with(after), "{new}");
    let link = before.len()..new.len() - after.len();
    assert_eq!(caret, link.end, "{new}");
    let all = links(&new);
    let hit: Vec<_> = all.iter().filter(|e| e.src.start < link.end && link.start < e.src.end).collect();
    assert_eq!(hit.len(), 1, "{new}");
    assert_eq!(hit[0].src, link, "{new}");
    assert_eq!(hit[0].url.as_deref(), Some(url), "{new}");
    assert_eq!(hit[0].title.as_deref(), title, "{new}");
    assert_eq!(plain(&new[link.clone()]), text, "{new}");
    new[link].to_string()
}

#[test]
fn every_form_edits_whole_link_revealed_or_not() {
    for case in CASES {
        let Case(before, link, after, text, url, title) = *case;
        let src = format!("{before}{link}{after}");
        let mut drafts = Vec::new();
        for reveal in [None, Some(before.len() + 2)] {
            let rt = rich(&src, reveal);
            let draft = draft_in(&rt, case);
            assert_eq!((draft.text.as_str(), draft.url.as_str()), (text, url), "{src}");
            assert_eq!(rt.link_change(&draft, text, url), LinkChange::Unchanged, "{src}");
            drafts.push(draft);
        }
        assert_eq!(drafts[0], drafts[1], "{src}");
        // 打开时露出、提交时收起（和反过来）也一样
        for (reveal, draft) in [(Some(before.len() + 2), &drafts[0]), (None, &drafts[1])] {
            let rt = rich(&src, reveal);
            let wiki = link.starts_with("[[");
            check(case, rt.link_change(draft, "新文字", url), "新文字", url, title);
            let bare = text == url;
            let new_url = "https://n.com/x";
            let shown = if bare { new_url } else { text };
            check(case, rt.link_change(draft, text, new_url), shown, new_url, title);
            check(case, rt.link_change(draft, "新", new_url), "新", new_url, title);
            // 像格式符号的文字要原样显示
            if !wiki {
                check(case, rt.link_change(draft, "a*b*_c_ [d] `e`", url), "a*b*_c_ [d] `e`", url, title);
            }
        }
    }
}

#[track_caller]
fn edit(src: &str, caret_after: &str, text: &str, url: &str) -> String {
    let rt = rich(src, None);
    let at = rt.to_disp(src.find(caret_after).unwrap() + caret_after.len());
    let draft = rt.link_draft(at..at, at);
    let text = if text == "=" { draft.text.clone() } else { text.to_string() };
    let url = if url == "=" { draft.url.clone() } else { url.to_string() };
    replaced(rt.link_change(&draft, &text, &url)).0
}

#[test]
fn keeps_the_way_it_was_written() {
    // 用户报的那个：不会套进旧链接
    assert_eq!(edit("[English](CHANGELOG.md)", "Eng", "=", "NEW.md"), "[English](NEW.md)");
    assert_eq!(edit("[English](CHANGELOG.md)", "Eng", "中文", "="), "[中文](CHANGELOG.md)");
    assert_eq!(edit("[**粗** 和 `c`](u.md 'T')", "粗", "=", "v.md"), "[**粗** 和 `c`](v.md \"T\")");
    assert_eq!(edit("[**粗** 和 `c`](u.md 'T')", "粗", "粗 或 c", "="), "[**粗** 或 `c`](u.md 'T')");
    assert_eq!(edit("[**粗**](u.md)", "粗", "粗体", "="), "[**粗体**](u.md)");
    assert_eq!(edit("[文字][ref]", "文", "新字", "="), "[新字][ref]");
    assert_eq!(edit("[key][]", "ke", "新字", "="), "[新字][key]");
    assert_eq!(edit("[key]", "ke", "新字", "="), "[新字][key]");
    assert_eq!(edit("[文字][ref]", "文", "=", "n.md"), "[文字](n.md \"引\")");
    assert_eq!(edit("[[a]]", "[[a", "=", "[[b]]"), "[[b]]");
    assert_eq!(edit("[[a|字]]", "字", "=", "[[b]]"), "[[b|字]]");
    assert_eq!(edit("[[a|字]]", "字", "", "="), "[[a]]");
    assert_eq!(edit("[字](a.md)", "字", "=", "[[b]]"), "[[b|字]]");
    assert_eq!(edit("<https://a.com>", "a.com", "=", "https://b.com"), "<https://b.com>");
    assert_eq!(edit("<https://a.com>", "a.com", "站", "="), "[站](https://a.com)");
    // 没有文字的链接只有露出语法时才点得到
    let rt = rich("[](u.md)x", Some(4));
    let d = rt.link_draft(4..4, 4);
    assert_eq!((d.text.as_str(), d.url.as_str()), ("", "u.md"));
    assert_eq!(rt.link_change(&d, "", "u.md"), LinkChange::Unchanged);
    assert_eq!(replaced(rt.link_change(&d, "", "v.md")).0, "[v.md](v.md)x");
    // 点在只有一个字的链接上，露出语法后光标落在整个链接外侧
    for caret in [0, "[x](u.md)".len()] {
        let rt = rich("[x](u.md)", Some(caret));
        let d = rt.link_draft(caret..caret, caret);
        assert_eq!(replaced(rt.link_change(&d, "x", "v.md")).0, "[x](v.md)");
        assert_eq!(rt.unlink_change(caret).unwrap().0, "x");
    }
    // 没有替代文字的图片不会被地址顶掉
    assert_eq!(edit("[![](i.png)](u.md)", "[", "=", "v.md"), "[![](i.png)](v.md)");
    // 显示文字写不进双链
    let rt = rich("[[a]]", None);
    let d = rt.link_draft(1..1, 1);
    assert_eq!(rt.link_change(&d, "x]y", "[[a]]"), LinkChange::BadText);
}

/// 选中源码里 `pick` 这一段，把地址改成 n.md（文字不动）
#[track_caller]
fn select(src: &str, pick: &str) -> String {
    let at = src.find(pick).unwrap();
    let mut out = Vec::new();
    for reveal in [None, Some(at + pick.len() / 2)] {
        let reveal = reveal.map(|r| (0..=r).rev().find(|i| src.is_char_boundary(*i)).unwrap());
        let rt = rich(src, reveal);
        let sel = rt.to_disp(at)..rt.to_disp(at + pick.len());
        let draft = rt.link_draft(sel.clone(), sel.end);
        let new = replaced(rt.link_change(&draft, &draft.text, "n.md")).0;
        let all = links(&new);
        assert!(all.iter().enumerate().all(|(i, a)| all[i + 1..].iter().all(|b| a.src.end <= b.src.start)), "nested: {new}");
        assert_eq!(plain(&new), plain(src), "{new}");
        out.push(new);
    }
    assert_eq!(out[0], out[1], "revealed state changed the result");
    out.remove(0)
}

#[test]
fn selections_never_nest() {
    let src = "前 [abc](u.md \"T\") 后";
    assert_eq!(select(src, "b"), "前 [abc](n.md \"T\") 后");
    assert_eq!(select(src, "abc"), "前 [abc](n.md \"T\") 后");
    assert_eq!(select(src, "abc](u.md \"T\") "), "前 [abc](n.md \"T\") 后");
    assert_eq!(select(src, " [abc](u.md \"T\") "), "前 [abc](n.md \"T\") 后");
    assert_eq!(select(src, "前 [ab"), "[前 abc](n.md) 后");
    assert_eq!(select(src, "bc](u.md \"T\") 后"), "前 [abc 后](n.md)");
    assert_eq!(select("[a](1) 和 [[b|c]] 尾", "[a](1) 和 [[b|c]]"), "[a 和 c](n.md) 尾");
    assert_eq!(select("普通 **粗体** 字", "**粗体**"), "普通 **[粗体](n.md)** 字");
    assert_eq!(select("普通文字", "通文"), "普[通文](n.md)字");
    // CJK-friendly 规则下 `中文**[粗体](n.md)**中文` 合法，直接放内侧；非 CJK 紧挨方括号时仍回退放外侧
    assert_eq!(select("中文**粗体**中文", "粗体"), "中文**[粗体](n.md)**中文");
    assert_eq!(select("中文**粗体**中文", "粗"), "中文**[粗](n.md)体**中文");
    assert_eq!(select("a**bold**b", "bold"), "a[**bold**](n.md)b");
    assert_eq!(select("a**bold**b", "bo"), "a[**bo**](n.md)**ld**b");
    let out = select("普通 **粗体** 字", "通 **粗");
    assert_eq!(links(&out).len(), 1, "{out}");
}

#[test]
fn stale_text_is_never_edited_in_the_wrong_place() {
    let rt = rich("看 [a](u.md) 尾", None);
    let at = "看 ".len() + 1;
    let draft = rt.link_draft(at..at, at);
    // 前面多了字，仍能找到唯一的那处
    assert_eq!(replaced(rich("新加 看 [a](u.md) 尾", None).link_change(&draft, "a", "n.md")).0, "新加 看 [a](n.md) 尾");
    for changed in ["看 [b](u.md) 尾", "看 尾", "", "[a](u.md) 看 [a](u.md) 尾", "看 `[a](u.md)` 尾"] {
        assert_eq!(rich(changed, None).link_change(&draft, "a", "n.md"), LinkChange::Stale, "{changed}");
    }
    // 插入点没有原文可以核对，变了就不插
    let draft = rich("ab", None).link_draft(1..1, 1);
    assert_eq!(rich("xab", None).link_change(&draft, "t", "u"), LinkChange::Stale);
    assert_eq!(replaced(rich("ab", None).link_change(&draft, "t", "u")).0, "a[t](u)b");
}

#[test]
fn unlink_leaves_plain_text_and_other_links() {
    for case in CASES {
        let Case(before, link, after, text, ..) = *case;
        let src = format!("{before}{link}{after}");
        for reveal in [None, Some(before.len() + 2)] {
            let rt = rich(&src, reveal);
            let e = links(&src).into_iter().find(|e| e.src.start == before.len()).unwrap();
            let caret = rt.to_disp(e.inner.start);
            let (new, at) = rt.unlink_change(caret).expect("in a link");
            assert!(new.starts_with(before) && new.ends_with(after), "{src} -> {new}");
            assert_eq!(links(&new).len(), links(&src).len() - 1, "{src} -> {new}");
            assert_eq!(plain(&new[before.len()..new.len() - after.len()]), text, "{new}");
            assert!(new.is_char_boundary(at) && at >= before.len() && at <= new.len() - after.len(), "{new} {at}");
        }
    }
    let rt = rich("[https://x.com](https://x.com) 尾", None);
    let (new, _) = rt.unlink_change(3).unwrap();
    assert!(links(&new).is_empty(), "{new}");
    assert!(rich("没有链接", None).unlink_change(1).is_none());
}

#[test]
fn table_cells_keep_their_columns() {
    let md = "| a | b |\n| --- | --- |\n| [x](u.md) 和 [[n\\|叫]] | 尾 |\n";
    let addr = LeafAddr::TableCell { block: 0, row: Some(0), col: 0 };
    for (caret_on, text, url, want) in [
        ("x", "x", "v.md", "| [x](v.md) 和 [[n\\|叫]] | 尾 |"),
        ("x", "a|b", "u.md", "| [a\\|b](u.md) 和 [[n\\|叫]] | 尾 |"),
        ("叫", "新", "[[n]]", "| [x](u.md) 和 [[n\\|新]] | 尾 |"),
        ("叫", "叫", "[[m]]", "| [x](u.md) 和 [[m\\|叫]] | 尾 |"),
        ("x", "x", "[[m]]", "| [[m\\|x]] 和 [[n\\|叫]] | 尾 |"),
    ] {
        for reveal in [false, true] {
            let mut doc = RichDoc::from_markdown(md, None);
            let rt = doc.leaf_rich_text_mut(addr).unwrap();
            let at = rt.src().find(caret_on).unwrap();
            rt.set_reveal(reveal.then_some(at));
            let caret = rt.to_disp(at);
            let draft = rt.link_draft(caret..caret, caret);
            assert_eq!(rt.link_change(&draft, &draft.text, &draft.url), LinkChange::Unchanged);
            let (src, caret) = replaced(rt.link_change(&draft, text, url));
            rt.replace_source(src, caret);
            doc.dirty = true;
            doc.bump_revision();
            let out = doc.to_markdown();
            assert!(out.contains(want), "{out}");
            let again = RichDoc::from_markdown(&out, None);
            let RichBlock::Table { rows, .. } = &again.blocks[0] else { panic!("{out}") };
            assert_eq!((rows.len(), rows[0].len()), (1, 2), "{out}");
        }
    }
}

#[test]
fn unlinks_bare_addresses() {
    for src in ["看 www.x.com 尾", "写给 me@x.com 吧", "<me@x.com> 尾", "http://a.b/c?d=1&e=2"] {
        let before = links(src);
        if before.is_empty() {
            continue;
        }
        let rt = rich(src, None);
        let (new, _) = rt.unlink_change(rt.to_disp(before[0].inner.start + 1)).unwrap();
        assert!(links(&new).is_empty(), "{src} -> {new}");
        assert_eq!(plain(&new), plain(src), "{new}");
    }
}

/// 每一对显示位置都试一遍：不越界、不嵌套、文字不丢
#[test]
fn any_selection_in_tricky_text_is_safe() {
    const TRICKY: &[&str] = &[
        "中文😀**粗*斜*体**尾",
        "**a [b*c*](u.md) d** e",
        "`co de` 和 ``a`b`` 尾",
        "图 ![替代](i.png \"t\") 后",
        "[![图](i.png)](u.md)x",
        "注[^1] 与 $x^2$ 和 H~2~O",
        "没有定义的 [^9] 和 [方括号] 尾",
        "<a href=\"u\">**字**</a> <b>粗</b>",
        "转\\*义\\[ [\\]a](u) \\_",
        "[a](1)[b](2)[[c]][[d|e]]",
        "==高亮 [x](y)== ~~删~~",
        "<https://a.com> https://b.com/c 完",
        "上行 [跨\n行](u) 下\n行",
        "[文字][ref] [key][] [key]",
        "[](u) a [b](<c d>)",
    ];
    let mut lost = Vec::new();
    for src in TRICKY {
        for reveal in std::iter::once(None).chain((0..=src.len()).filter(|i| src.is_char_boundary(*i)).step_by(5).map(Some)) {
            let rt = rich(src, reveal);
            let shown = rt.rendered_text();
            let stops: Vec<usize> = (0..=shown.len()).filter(|i| shown.is_char_boundary(*i)).collect();
            for (i, &a) in stops.iter().enumerate() {
                if let Some((new, at)) = rt.unlink_change(a) {
                    assert!(new.is_char_boundary(at), "{src} -> {new}");
                }
                for &b in &stops[i..] {
                    let draft = rt.link_draft(a..b, b);
                    for text in [draft.text.clone(), "新".to_string()] {
                        let (new, at) = match rt.link_change(&draft, &text, "n.md") {
                            LinkChange::Replace { src, caret } => (src, caret),
                            LinkChange::Unchanged => continue,
                            // 链接里不能有脚注，不改
                            LinkChange::BadText if src.contains("[^1]") && text == draft.text => continue,
                            other => panic!("{src:?} {reveal:?} {a}..{b}: {other:?}"),
                        };
                        let what = format!("{src:?} {reveal:?} {a}..{b} {text:?} -> {new:?}");
                        assert!(new.is_char_boundary(at), "{what}");
                        let all = links(&new);
                        assert!(all.iter().any(|e| e.url.as_deref() == Some("n.md")), "no link: {what}");
                        for (k, x) in all.iter().enumerate() {
                            assert!(all[k + 1..].iter().all(|y| x.src.end <= y.src.start || y.src.end <= x.src.start), "nested: {what}");
                        }
                        // 自动链接改地址时文字跟着变；空的地方会插入文字
                        if text == draft.text && !text.is_empty() && !text.contains("://")
                            // `==` 里夹着链接时本来不算高亮，去掉里面的链接后才算
                            && plain(&new).replace("==", "") != plain(src).replace("==", "")
                        {
                            lost.push(what);
                        }
                    }
                }
            }
        }
    }
    let sample: Vec<_> = lost.iter().step_by(lost.len() / 24 + 1).cloned().collect();
    assert!(lost.is_empty(), "{} changed text, e.g.\n{}", lost.len(), sample.join("\n"));
}

#[test]
fn image_edit_keeps_one_image() {
    for src in ["前 ![a\\]b](u.png) 后", "![a](u.png 'T')", "![a*b*](u.png)", "[![图](i.png)](u.md)", "![x][ref]", "![](u.png)", "![反\\\\](u.png)"] {
        let mut rt = rich(src, None);
        let alt = rt.image_by_piece(0).unwrap().0.to_string();
        rt.update_image(0, alt.clone(), "n.png".into());
        assert_eq!(rt.image_by_piece(0), Some((alt.as_str(), "n.png")), "{src} -> {}", rt.src());
        assert!(rt.image_by_piece(1).is_none());
        rt.update_image(0, "x]y[".into(), "n.png".into());
        assert_eq!(rt.image_by_piece(0), Some(("x]y[", "n.png")), "{src} -> {}", rt.src());
    }
}
