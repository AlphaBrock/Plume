use crate::markdown::inline::{
    ATOM_CHAR, ATOM_LEN, Atom, InlineView, Kind, build, build_shared, relevant_defs,
};
use crate::markdown::inline::ops::{delete, merge, slice, split, unwrap_kind, wrap_range};

fn disp(src: &str) -> String {
    build(src, "", None).display
}

#[test]
fn hides_markers_and_styles_content() {
    let v = build("a **b *c* d** e", "", None);
    assert_eq!(v.display, "a b c d e");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "c" && s.bold && s.italic));
}

#[test]
fn reveals_markers_around_caret() {
    let src = "x **ab** y";
    assert_eq!(build(src, "", Some(4)).display, "x **ab** y");
    assert_eq!(build(src, "", Some(0)).display, "x ab y");
    // 紧挨着元素也露出
    assert_eq!(build(src, "", Some(2)).display, "x **ab** y");
}

#[test]
fn offsets_round_trip_through_hidden_markers() {
    let src = "x **ab** y";
    let v = build(src, "", None);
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
    // 软换行无论是否聚焦均按换行渲染（与 Typora 一致），避免单击聚焦时出现重刷新换行
    assert_eq!(disp("line1\nline2"), "line1\nline2");
    assert_eq!(build("line1\nline2", "", Some(0)).display, "line1\nline2");
    assert_eq!(disp("**title**\nbody"), "title\nbody");
    assert_eq!(disp("`a\nb`"), "a\nb");
    assert_eq!(build("`a\nb`", "", Some(2)).display, "`a\nb`");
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
    let v = build("[t][ref]", "[ref]: http://x", None);
    assert_eq!(v.display, "t");
    assert_eq!(v.elems[0].url.as_deref(), Some("http://x"));
    let v = build("[**粗**](u)", "", None);
    assert!(v.runs.iter().any(|(_, s)| s.bold && s.link.as_deref() == Some("u")));
}

#[test]
fn atoms_for_images_math_footnotes_and_sup() {
    let v = build("a ![i](p.png) $x^2$ b[^1] ^2^", "[^1]: note", None);
    let kinds: Vec<_> = v.atoms.iter().map(|(_, a)| std::mem::discriminant(a)).collect();
    assert_eq!(kinds.len(), 4);
    assert!(matches!(v.atoms[1].1, Atom::Math { ref tex } if tex == "x^2"));
    assert!(matches!(v.atoms[2].1, Atom::FootnoteRef { number: 1, .. }));
}

#[test]
fn html_inline_tags_style_content() {
    let v = build("a <kbd>K</kbd> <u>u</u> <mark>m</mark> <!-- c --> z", "", None);
    assert_eq!(v.display, "a K u m  z");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "u" && s.underline));
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "m" && s.highlight));
}

#[test]
fn highlight_extension() {
    let v = build("a ==hi== b", "", None);
    assert_eq!(v.display, "a hi b");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "hi" && s.highlight));
}

#[test]
fn split_and_merge_keep_formatting_balanced() {
    let src = "**abcd**";
    let v = build(src, "", None);
    let (l, r) = split(src, &v, 4);
    assert_eq!((l.as_str(), r.as_str()), ("**ab**", "**cd**"));
    assert_eq!(merge(&l, &r), "**abcd**");
}

#[test]
fn delete_across_formatting() {
    let src = "**abcd** ef";
    let v = build(src, "", None);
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
    let v = build(src, "", None);
    assert_eq!(unwrap_kind(src, &v, 3, 5, Kind::Strong), "**a**bc**d**");
    assert_eq!(wrap_range("a bc d", 1, 5, "**", "**").0, "a **bc** d");
}

#[test]
fn slice_is_balanced() {
    let src = "x **abcd** y";
    let v = build(src, "", None);
    assert_eq!(slice(src, &v, 5, 12), "**bcd** y");
}

#[test]
fn revealed_image_separates_source_and_preview_with_newlines() {
    // 单独图片露出源码时，源码与预览图片之间必须强制换行，避免路径末尾文字与大图挤在同一行
    let src = "![截图](C:/long/path/img-dcaab794.png)";
    let v = build(src, "", Some(src.len()));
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
    let v2 = build(inline_src, "", Some(img_start + 1));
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
    let v = build(src, "", None);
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
    let v2 = build(nested, "", None);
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
    let short = build("H<sub>2</sub>O 与 x<sup>2n+1</sup>", "", None);
    assert_eq!(short.atoms.len(), 2);
    assert!(matches!(&short.atoms[0].1, Atom::Sub { text } if text == "2"));
    assert!(matches!(&short.atoms[1].1, Atom::Sup { text } if text == "2n+1"));

    // 长 <sub> 说明段或内含行内代码/链接时转为可自动换行的普通行内文本，绝不溢出编辑器右边界
    let long_src = "<sub>Intel Core i5-12600KF (10C/16T) / 31.8 GB RAM，复现命令：`cargo test` 详见 [性能报告](docs/PERF.md)</sub>";
    let long = build(long_src, "", None);
    assert!(long.atoms.is_empty(), "long <sub> must not become an unbreakable inline atom");
    assert!(long.display.starts_with("Intel Core i5-12600KF"));
    assert!(long.display.contains("cargo test"));
    assert!(long.runs.iter().any(|(r, s)| &long.display[r.clone()] == "cargo test" && s.code && s.dimmed));
    assert!(long.runs.iter().any(|(r, s)| {
        &long.display[r.clone()] == "性能报告" && s.link.as_deref() == Some("docs/PERF.md")
    }));
}

#[test]
fn inline_code_backslashes_and_cjk_delete_seam_and_nested_unwrap() {
    // 行内代码中的 `\\` 不得按 Markdown 转义跳过，确保 Windows 路径对齐与显示一致
    let v = build(r"`C:\\Users\test`", "", None);
    assert_eq!(v.display, r"C:\\Users\test");
    assert_eq!(v.to_src(4, false), 5, "'U' in display[4] must align to source[5]");
    assert_eq!(v.to_disp(5), 4);

    // 跨 CJK 粗体区间删除后合并接缝偏移必须落在合法 UTF-8 字符边界上
    let src = "**中文** 和 **世界**";
    let v = build(src, "", None);
    let mid_start = v.display.find(" 和 ").unwrap();
    let mid_end = mid_start + " 和 ".len();
    let src_a = v.to_src(mid_start, false);
    let src_b = v.to_src(mid_end, true);
    let (new_src, seam) = delete(src, &v, src_a, src_b);
    assert!(new_src.is_char_boundary(seam), "seam {seam} must be valid UTF-8 boundary in {new_src:?}");
    assert_eq!(new_src, "**中文世界**");
    assert_eq!(&new_src[..seam], "**中文");

    // 嵌套同类标记解包不得触发 panic 或乱序切片
    let nested = "**a **b** c**";
    let vn = build(nested, "", None);
    let unwrapped = unwrap_kind(nested, &vn, 0, nested.len(), Kind::Strong);
    assert!(unwrapped.contains('a') && unwrapped.contains('b') && unwrapped.contains('c'));
}

#[test]
fn defs_are_filtered_per_leaf_but_footnote_numbers_follow_document_order() {
    let defs = "[^a]: one\n[^A]: duplicate\n[^b]: two\n[^c]: three\n[link]: http://x\n";
    // 没有 `[` 的段落不带任何定义
    let (kept, numbers) = relevant_defs("plain text", defs);
    assert!(kept.is_empty() && numbers.is_empty());
    // 只保留被引用的脚注，编号仍按全文出现顺序（重复标签只算一次）
    let (kept, numbers) = relevant_defs("see[^c]", defs);
    assert_eq!(kept, "[^c]: three\n");
    assert_eq!(numbers.get("c"), Some(&3));
    let v = build("x[^b] y[^c]", defs, None);
    let nums: Vec<_> = v
        .atoms
        .iter()
        .filter_map(|(_, a)| match a {
            Atom::FootnoteRef { number, .. } => Some(*number),
            _ => None,
        })
        .collect();
    assert_eq!(nums, vec![2, 3]);
}

#[test]
fn filtered_defs_keep_link_refs_matching_case_whitespace_and_continuations() {
    let v = build("[t][Foo\n  Bar]", "[other]: http://o\n[foo bar]: http://x\n", None);
    assert_eq!(v.elems[0].url.as_deref(), Some("http://x"));
    let (kept, _) = relevant_defs("[t][r]", "[r]: http://x\n  \"Title\"\n[s]: http://y\n");
    assert_eq!(kept, "[r]: http://x\n  \"Title\"\n");
    // 标签里有转义的条目宁多勿少地保留
    let (kept, _) = relevant_defs(r"[t][a\]b]", "[a\\]b]: http://z\n");
    assert_eq!(kept, "[a\\]b]: http://z\n");
}

#[test]
fn shared_defs_index_follows_arc_identity_and_content_changes() {
    let first: std::sync::Arc<str> = std::sync::Arc::from("[^a]: one\n[^b]: two\n");
    let number = |v: &InlineView| {
        v.atoms.iter().find_map(|(_, a)| match a {
            Atom::FootnoteRef { number, .. } => Some(*number),
            _ => None,
        })
    };
    assert_eq!(number(&build_shared("x[^b]", &first, None)), Some(2));
    // 定义变了（新的 Arc）就重建索引，编号随之更新
    let second: std::sync::Arc<str> = std::sync::Arc::from("[^b]: two\n[^a]: one\n");
    assert_eq!(number(&build_shared("x[^b]", &second, None)), Some(1));
    assert_eq!(number(&build_shared("x[^b]", &first, None)), Some(2));
    // 引用了不存在的脚注：保持原样文本
    assert_eq!(build_shared("x[^zz]", &first, None).display, "x[^zz]");
}

#[test]
fn strikethrough_requires_double_tilde() {
    let single = build("它在同城（~1 ms）下被低延迟掩盖，放大 20~60 倍", "", None);
    assert_eq!(single.display, "它在同城（~1 ms）下被低延迟掩盖，放大 20~60 倍");
    assert!(single.runs.iter().all(|(_, s)| !s.strike));
    assert!(single.elems.iter().all(|e| e.kind != Kind::Delete));

    let double = build("真正 ~~删除线~~ 文本", "", None);
    assert_eq!(double.display, "真正 删除线 文本");
    assert!(double.runs.iter().any(|(r, s)| &double.display[r.clone()] == "删除线" && s.strike));
}

#[test]
fn wikilinks_hide_brackets_and_reveal_at_the_caret() {
    let src = "看 [[笔记#标题|别名]] 和 [[文件_a_b]]";
    let v = build(src, "", None);
    assert_eq!(v.display, "看 别名 和 文件_a_b");
    let links: Vec<_> = v.elems.iter().filter(|e| e.kind == Kind::Link).collect();
    assert_eq!(links.iter().map(|e| e.url.as_deref().unwrap()).collect::<Vec<_>>(), ["[[笔记#标题]]", "[[文件_a_b]]"]);
    assert!(links.iter().all(|e| e.is_wiki()));
    assert_eq!(&src[links[0].inner.clone()], "别名");
    assert!(v.runs.iter().any(|(r, s)| &v.display[r.clone()] == "别名" && s.link.as_deref() == Some("[[笔记#标题]]")));
    // 光标在里面时整个露出来，另一个仍然隐藏
    let v = build(src, "", Some(6));
    assert_eq!(v.display, "看 [[笔记#标题|别名]] 和 文件_a_b");
    for (s, d) in [(0, 0), (4, 4), (6, 6), (src.len(), v.display.len())] {
        assert_eq!(v.to_disp(s), d);
    }
}

#[test]
fn wikilinks_survive_same_named_definitions_and_inline_syntax() {
    let defs = "[a]: https://e.com\n";
    let v = build("[[a]] 与 [a]", defs, None);
    assert_eq!(v.display, "a 与 a");
    let urls: Vec<_> = v.elems.iter().filter_map(|e| e.url.clone()).collect();
    assert_eq!(urls, ["[[a]]", "https://e.com"]);
    // 文件名里的强调符号、表情、网址都按原样
    for name in ["a*b*c", "x :smile: y", "www.example.com", "a==b==c", "甲^乙丙^"] {
        let src = format!("前 [[{name}]] **后**");
        let v = build(&src, "", None);
        assert_eq!(v.display, format!("前 {name} 后"), "{name}");
        assert_eq!(v.elems.iter().filter(|e| e.is_wiki()).count(), 1, "{name}");
    }
    // 代码里的不是双链
    let v = build("`[[a]]`", "", None);
    assert_eq!(v.display, "[[a]]");
    assert!(v.elems.iter().all(|e| !e.is_wiki()));
    // 表格单元格里转义的竖线
    let v = build("[[a\\|字]]", "", None);
    assert_eq!(v.display, "字");
}

#[test]
fn splitting_keeps_wikilinks_whole_unless_they_have_a_label() {
    let src = "x [[文件]] y";
    let v = build(src, "", None);
    let (l, r) = split(src, &v, src.find("件").unwrap());
    assert_eq!(l + &r, src);
    let src = "[[f|甲乙]]";
    let v = build(src, "", None);
    assert_eq!(split(src, &v, src.find("乙").unwrap()), ("[[f|甲]]".into(), "[[f|乙]]".into()));
}

#[test]
fn cjk_friendly_emphasis_and_strikethrough_across_punctuation() {
    // 中文紧贴 `**` 且内侧紧贴中文引号 `“”`（含数字、英文、顿号混排）
    let quoted = "本方案采用**“100% 原生内置组件、零外部脚本、共享数据库异步重试”**模式，由多个独立模块协同工作：";
    let v = build(quoted, "", None);
    let inner = "“100% 原生内置组件、零外部脚本、共享数据库异步重试”";
    assert_eq!(
        v.display,
        format!("本方案采用{inner}模式，由多个独立模块协同工作：")
    );
    assert!(
        v.runs.iter().any(|(r, s)| &v.display[r.clone()] == inner && s.bold),
        "quoted strong text must be bold: {:?}",
        v.runs
    );
    assert!(v.elems.iter().any(|e| e.kind == Kind::Strong));

    // 光标落入内部时正确露出 `**`，在非空白处拆分再合并后仍保持合法加粗
    let caret = quoted.find("组件").unwrap();
    let revealed = build(quoted, "", Some(caret));
    assert_eq!(revealed.display, quoted);
    let (l, r) = split(quoted, &v, caret);
    assert_eq!(merge(&l, &r), quoted);
    assert!(build(&l, "", None).runs.iter().any(|(_, s)| s.bold));
    assert!(build(&r, "", None).runs.iter().any(|(_, s)| s.bold));

    // 各类 CJK 标点与半角标点紧邻 CJK 字符的加粗
    for (src, expected_disp, bold_piece) in [
        ("中文**（括号说明）**中文", "中文（括号说明）中文", "（括号说明）"),
        ("Rust**（零开销抽象）**API", "Rust（零开销抽象）API", "（零开销抽象）"),
        ("中文**《书名》**中文", "中文《书名》中文", "《书名》"),
        ("中文**「引用」**中文", "中文「引用」中文", "「引用」"),
        ("中文**【重点】**中文", "中文【重点】中文", "【重点】"),
        ("这是**测试。**继续", "这是测试。继续", "测试。"),
        ("提升**100%**效率", "提升100%效率", "100%"),
        ("支持**C++**语言", "支持C++语言", "C++"),
        ("耗时**<5s**达标", "耗时<5s达标", "<5s"),
        ("これは**テスト。**テスト", "これはテスト。テスト", "テスト。"),
        ("한국어**（설명）**텍스트", "한국어（설명）텍스트", "（설명）"),
        ("葛\u{E0100}**\"異体字\"**テスト", "葛\u{E0100}\"異体字\"テスト", "\"異体字\""),
        ("a**“\u{FE01}全角”\u{FE01}**b", "a“\u{FE01}全角”\u{FE01}b", "“\u{FE01}全角”\u{FE01}"),
    ] {
        let view = build(src, "", None);
        assert_eq!(view.display, expected_disp, "display mismatch for {src:?}");
        assert!(
            view.runs.iter().any(|(r, s)| &view.display[r.clone()] == bold_piece && s.bold),
            "expected {bold_piece:?} bold in {src:?}, got {:?}",
            view.runs
        );
    }

    // 粗体包行内代码且外侧紧贴中文
    let bold_code = build("使用**`code`**片段", "", None);
    assert_eq!(bold_code.display, "使用code片段");
    assert!(bold_code.runs.iter().any(|(r, s)| &bold_code.display[r.clone()] == "code" && s.bold && s.code));

    // 斜体 `*` 与删除线 `~~` 同样生效
    let em = build("包含*“斜体引号”*内容", "", None);
    assert_eq!(em.display, "包含“斜体引号”内容");
    assert!(em.runs.iter().any(|(r, s)| &em.display[r.clone()] == "“斜体引号”" && s.italic));

    let del = build("包含~~“删除内容”~~正文与~~（补充）~~后文", "", None);
    assert_eq!(del.display, "包含“删除内容”正文与（补充）后文");
    assert!(del.runs.iter().any(|(r, s)| &del.display[r.clone()] == "“删除内容”" && s.strike));
    assert!(del.runs.iter().any(|(r, s)| &del.display[r.clone()] == "（补充）" && s.strike));

    // 下划线：两侧为 CJK 标点时生效，词内下划线保持原样不误判
    let under_ok = build("（_斜体_）", "", None);
    assert_eq!(under_ok.display, "（斜体）");
    assert!(under_ok.runs.iter().any(|(r, s)| &under_ok.display[r.clone()] == "斜体" && s.italic));
    for literal in ["foo_bar_baz", "中文_变量_名", "中文_（不斜体）_中文"] {
        let view = build(literal, "", None);
        assert_eq!(view.display, literal, "{literal:?} must remain literal");
        assert!(view.runs.iter().all(|(_, s)| !s.italic), "{literal:?} must not italicize");
    }

    // 英文 CommonMark 语义保持完全兼容，不回归
    for literal in [r#"a*"foo"*"#, r#"*"foo"*b"#, r#"a**"foo"**b"#, r#"a~~"foo"~~b"#] {
        let view = build(literal, "", None);
        assert_eq!(view.display, literal, "{literal:?} must preserve CommonMark behavior");
        assert!(
            view.runs.iter().all(|(_, s)| !s.bold && !s.italic && !s.strike),
            "{literal:?} must not gain emphasis"
        );
    }
}
