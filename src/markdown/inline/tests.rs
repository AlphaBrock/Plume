use super::*;

fn disp(src: &str) -> String {
    build(src, "", None, false).display
}

#[test]
fn hides_markers_and_styles_content() {
    let v = build("a **b *c* d** e", "", None, false);
    assert_eq!(v.display, "a b c d e");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "c" && s.bold && s.italic));
}

#[test]
fn reveals_markers_around_caret() {
    let src = "x **ab** y";
    assert_eq!(build(src, "", Some(4), true).display, "x **ab** y");
    assert_eq!(build(src, "", Some(0), true).display, "x ab y");
    // 紧挨着元素也露出
    assert_eq!(build(src, "", Some(2), true).display, "x **ab** y");
}

#[test]
fn offsets_round_trip_through_hidden_markers() {
    let src = "x **ab** y";
    let v = build(src, "", None, false);
    assert_eq!(v.display, "x ab y");
    assert_eq!(v.to_src(2, false), 2);
    assert_eq!(v.to_src(2, true), 4);
    assert_eq!(v.to_src(3, false), 5);
    assert_eq!(v.to_src(4, false), 6);
    assert_eq!(v.to_src(4, true), 8);
    assert_eq!(v.to_disp(5), 3);
    assert_eq!(v.to_disp(7), 4);
}

#[test]
fn entities_escapes_and_soft_breaks() {
    assert_eq!(disp("a &copy; b \\* c"), "a © b * c");
    assert_eq!(disp("line1\nline2"), "line1 line2");
    assert_eq!(build("line1\nline2", "", None, true).display, "line1\nline2");
    assert_eq!(disp("a\\\nb"), "a\nb");
}

#[test]
fn escape_at_text_start_is_hidden() {
    assert_eq!(disp(r"\# 不是标题"), "# 不是标题");
    assert_eq!(disp(r"**a**\*b"), "a*b");
}

#[test]
fn links_autolinks_and_references() {
    assert_eq!(disp("[t](http://x) <http://a.com> http://b.com"), "t http://a.com http://b.com");
    let v = build("[t][ref]", "[ref]: http://x", None, false);
    assert_eq!(v.display, "t");
    assert_eq!(v.elems[0].url.as_deref(), Some("http://x"));
    let v = build("[**粗**](u)", "", None, false);
    assert!(v.runs.iter().any(|(_, s)| s.bold && s.link.as_deref() == Some("u")));
}

#[test]
fn atoms_for_images_math_footnotes_and_sup() {
    let v = build("a ![i](p.png) $x^2$ b[^1] ^2^", "[^1]: note", None, false);
    let kinds: Vec<_> = v.atoms.iter().map(|(_, a)| std::mem::discriminant(a)).collect();
    assert_eq!(kinds.len(), 4);
    assert!(matches!(v.atoms[1].1, Atom::Math { ref tex } if tex == "x^2"));
    assert!(matches!(v.atoms[2].1, Atom::FootnoteRef { number: 1, .. }));
}

#[test]
fn html_inline_tags_style_content() {
    let v = build("a <kbd>K</kbd> <u>u</u> <mark>m</mark> <!-- c --> z", "", None, false);
    assert_eq!(v.display, "a K u m  z");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "u" && s.underline));
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "m" && s.highlight));
}

#[test]
fn highlight_extension() {
    let v = build("a ==hi== b", "", None, false);
    assert_eq!(v.display, "a hi b");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "hi" && s.highlight));
}

#[test]
fn split_and_merge_keep_formatting_balanced() {
    let src = "**abcd**";
    let v = build(src, "", None, false);
    let (l, r) = split(src, &v, 4);
    assert_eq!((l.as_str(), r.as_str()), ("**ab**", "**cd**"));
    assert_eq!(merge(&l, &r), "**abcd**");
}

#[test]
fn delete_across_formatting() {
    let src = "**abcd** ef";
    let v = build(src, "", None, false);
    let (out, at) = delete(src, &v, 4, 10);
    assert_eq!(out, "**ab**f");
    assert_eq!(at, 4);
    // 删掉整个加粗内容连符号一起删
    let (out, _) = delete(src, &v, v.to_src(0, false), v.to_src(4, true));
    assert_eq!(out, " ef");
}

#[test]
fn unwrap_and_wrap() {
    let src = "**abcd**";
    let v = build(src, "", None, false);
    assert_eq!(unwrap_kind(src, &v, 3, 5, Kind::Strong), "**a**bc**d**");
    assert_eq!(wrap_range("a bc d", 1, 5, "**", "**").0, "a **bc** d");
}

#[test]
fn slice_is_balanced() {
    let src = "x **abcd** y";
    let v = build(src, "", None, false);
    assert_eq!(slice(src, &v, 5, 12), "**bcd** y");
}

#[test]
fn revealed_image_separates_source_and_preview_with_newlines() {
    // 单独图片露出源码时，源码与预览图片之间必须强制换行，避免路径末尾文字与大图挤在同一行
    let src = "![截图](C:/long/path/img-dcaab794.png)";
    let v = build(src, "", Some(src.len()), true);
    assert_eq!(v.display, format!("{src}\n{ATOM_CHAR}"));
    assert_eq!(v.atoms.len(), 1);
    assert_eq!(v.atoms[0].0, src.len() + 1);
    assert_eq!(v.to_disp(src.len()), src.len());
    assert_eq!(v.to_src(src.len(), false), src.len());
    assert_eq!(v.to_src(v.display.len(), false), src.len());
    assert!(!v.is_synthetic_offset(src.len()));
    assert!(v.is_synthetic_offset(src.len() + 1));
    assert!(v.is_synthetic_offset(v.display.len()));

    // 图片后面仍有同行文字时，预览图片前后都换行，不把后续文字挤在图片右侧
    let inline_src = "前 ![图](a.png) 后";
    let img_start = "前 ".len();
    let img_end = img_start + "![图](a.png)".len();
    let v2 = build(inline_src, "", Some(img_start + 1), true);
    assert_eq!(v2.display, format!("前 ![图](a.png)\n{ATOM_CHAR}\n 后"));
    assert_eq!(v2.to_disp(img_end), img_end);
    assert_eq!(v2.to_disp(img_end + 1), img_end + 1 + ATOM_LEN + 1 + 1);
    assert_eq!(v2.to_src(img_end, false), img_end);
    assert_eq!(v2.to_src(img_end + 1 + ATOM_LEN + 1, false), img_end);
    assert!(!v2.is_synthetic_offset(img_end));
    assert!(v2.is_synthetic_offset(img_end + 1));
    assert!(!v2.is_synthetic_offset(img_end + 1 + ATOM_LEN + 1));
}
