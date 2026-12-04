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

#[test]
fn inline_font_and_span_render_colors_backgrounds_and_nested_tags() {
    let src = r#"正文 <font color="red">红色</font> 与 <span style="color:#2563eb; background-color:#eff6ff; font-weight:bold">蓝字</span>"#;
    let v = build(src, "", None, false);
    assert_eq!(v.display, "正文 红色 与 蓝字");
    assert!(v.runs.iter().any(|(r, s)| {
        &v.display[r.clone()] == "红色" && s.fg_color == Some([255, 0, 0, 255])
    }));
    assert!(v.runs.iter().any(|(r, s)| {
        &v.display[r.clone()] == "蓝字"
            && s.fg_color == Some([37, 99, 235, 255])
            && s.bg_color == Some([239, 246, 255, 255])
            && s.bold
    }));

    // 同名嵌套 `<span>` 正确配对
    let nested = r#"<span style="color:green">外 <span style="color:red">内</span> 外</span>"#;
    let v2 = build(nested, "", None, false);
    assert_eq!(v2.display, "外 内 外");
    assert!(v2.runs.iter().any(|(r, s)| {
        &v2.display[r.clone()] == "内" && s.fg_color == Some([255, 0, 0, 255])
    }));
    assert!(v2.runs.iter().any(|(r, s)| {
        &v2.display[r.clone()] == "外 " && s.fg_color == Some([0, 128, 0, 255])
    }));
}

#[test]
fn short_sub_stays_atom_while_long_or_rich_sub_wraps_inline() {
    // 短纯文本上下标保持原子基线偏移（如 H₂O、x²）
    let short = build("H<sub>2</sub>O 与 x<sup>2n+1</sup>", "", None, false);
    assert_eq!(short.atoms.len(), 2);
    assert!(matches!(&short.atoms[0].1, Atom::Sub { text } if text == "2"));
    assert!(matches!(&short.atoms[1].1, Atom::Sup { text } if text == "2n+1"));

    // 长 <sub> 说明段或内含行内代码/链接时转为可自动换行的普通行内文本，绝不溢出编辑器右边界
    let long_src = "<sub>Intel Core i5-12600KF (10C/16T) / 31.8 GB RAM，复现命令：`cargo test` 详见 [性能报告](docs/PERF.md)</sub>";
    let long = build(long_src, "", None, false);
    assert!(long.atoms.is_empty(), "long <sub> must not become an unbreakable inline atom");
    assert!(long.display.starts_with("Intel Core i5-12600KF"));
    assert!(long.display.contains("cargo test"));
    assert!(long.runs.iter().any(|(r, s)| &long.display[r.clone()] == "cargo test" && s.code && s.dimmed));
    assert!(long.runs.iter().any(|(r, s)| {
        &long.display[r.clone()] == "性能报告" && s.link.as_deref() == Some("docs/PERF.md")
    }));
}
