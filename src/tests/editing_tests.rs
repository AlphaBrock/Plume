//! 撤销分组与跨块选区。

use crate::markdown::richtext::{DocPos, InlineFormat, LeafAddr, RichBlock, RichDoc};
use crate::markdown::style::AlertKind;

fn text_of(doc: &RichDoc, idx: usize) -> String {
    doc.blocks[idx].rich_text().map(|rt| rt.plain_text()).unwrap_or_default()
}

/// 像键盘一样一个字一个字地敲进第 idx 块末尾。
fn type_chars(doc: &mut RichDoc, idx: usize, text: &str) {
    for ch in text.chars() {
        let addr = LeafAddr::Block(idx);
        let end = doc.leaf_rendered_text(addr).len();
        doc.type_in_leaf(addr, end..end, &ch.to_string(), true, false);
    }
}

#[test]
fn typing_is_undone_word_by_word() {
    let mut doc = RichDoc::from_markdown("开头\n", None);
    type_chars(&mut doc, 0, " hello world");
    assert_eq!(text_of(&doc, 0), "开头 hello world");
    doc.undo();
    assert_eq!(text_of(&doc, 0), "开头 hello");
    doc.undo();
    assert_eq!(text_of(&doc, 0), "开头");
    assert!(!doc.can_undo());
    doc.redo();
    doc.redo();
    assert_eq!(text_of(&doc, 0), "开头 hello world");
}

#[test]
fn backspaces_are_undone_together() {
    let mut doc = RichDoc::from_markdown("abcdef\n", None);
    let addr = LeafAddr::Block(0);
    for _ in 0..3 {
        let end = doc.leaf_rendered_text(addr).len();
        doc.type_in_leaf(addr, end - 1..end, "", false, false);
    }
    assert_eq!(text_of(&doc, 0), "abc");
    doc.undo();
    assert_eq!(text_of(&doc, 0), "abcdef");
}

#[test]
fn ime_composition_never_shows_up_in_undo() {
    let mut doc = RichDoc::from_markdown("段落\n", None);
    let addr = LeafAddr::Block(0);
    let start = doc.leaf_rendered_text(addr).len();
    // 组合开始：记一步撤销；之后拼音每次变化都不记
    let mut end = doc.type_in_leaf(addr, start..start, "n", false, false).0;
    for pinyin in ["ni", "nih", "niha", "nihao"] {
        end = doc.replace_in_leaf_silent(addr, start..end, pinyin);
    }
    // 上屏
    doc.type_in_leaf(addr, start..end, "你好", true, true);
    assert_eq!(text_of(&doc, 0), "段落你好");
    doc.undo();
    assert_eq!(text_of(&doc, 0), "段落");
}

#[test]
fn typed_syntax_becomes_formatting_and_is_saved_as_typed() {
    let mut doc = RichDoc::from_markdown("x\n", None);
    type_chars(&mut doc, 0, " **粗**");
    let rt = doc.blocks[0].rich_text().unwrap();
    assert_eq!(rt.texts_where(|s| s.bold), ["粗"]);
    assert_eq!(text_of(&doc, 0), "x 粗");
    assert_eq!(doc.to_markdown(), "x **粗**\n");
}

#[test]
fn moving_the_caret_starts_a_new_undo_step() {
    let mut doc = RichDoc::from_markdown("abc\n", None);
    let addr = LeafAddr::Block(0);
    doc.type_in_leaf(addr, 3..3, "d", true, false);
    // 光标跳回开头输入
    doc.type_in_leaf(addr, 0..0, "z", true, false);
    assert_eq!(text_of(&doc, 0), "zabcd");
    doc.undo();
    assert_eq!(text_of(&doc, 0), "abcd");
}

fn pos(idx: usize, offset: usize) -> DocPos {
    DocPos {
        leaf: LeafAddr::Block(idx),
        offset,
    }
}

#[test]
fn deleting_across_paragraphs_merges_the_ends() {
    let mut doc = RichDoc::from_markdown("# 第一段标题\n\n中间段落\n\n- 第三项内容\n\n末尾\n", None);
    // 从标题“第一”之后选到列表项“第三”之后
    let start = pos(0, "第一".len());
    let end = pos(2, "第三".len());
    let caret = doc.delete_across(start, end);
    assert_eq!(caret, start);
    assert_eq!(doc.blocks.len(), 2);
    assert!(matches!(&doc.blocks[0], RichBlock::Heading { .. }));
    assert_eq!(text_of(&doc, 0), "第一项内容");
    assert_eq!(text_of(&doc, 1), "末尾");
    doc.undo();
    assert_eq!(doc.blocks.len(), 4);
    assert_eq!(text_of(&doc, 1), "中间段落");
}

#[test]
fn deleting_into_a_code_block_keeps_it_separate() {
    let mut doc = RichDoc::from_markdown("段落一\n\n```\nline1\nline2\n```\n", None);
    doc.delete_across(pos(0, "段落".len()), pos(1, "line1\n".len()));
    assert_eq!(text_of(&doc, 0), "段落");
    assert!(matches!(&doc.blocks[1], RichBlock::CodeBlock { code, .. } if code == "line2"));
}

#[test]
fn deleting_across_table_cells_only_clears_selected_text() {
    let mut doc = RichDoc::from_markdown("| A | B |\n| --- | --- |\n| 甲乙 | 丙丁 |\n\n后面\n", None);
    let start = DocPos {
        leaf: LeafAddr::TableCell {
            block: 0,
            row: Some(0),
            col: 0,
        },
        offset: "甲".len(),
    };
    let end = DocPos {
        leaf: LeafAddr::TableCell {
            block: 0,
            row: Some(0),
            col: 1,
        },
        offset: "丙".len(),
    };
    doc.delete_across(start, end);
    let RichBlock::Table { rows, headers, .. } = &doc.blocks[0] else {
        panic!()
    };
    assert_eq!(rows[0][0].plain_text(), "甲");
    assert_eq!(rows[0][1].plain_text(), "丁");
    assert_eq!(headers[1].plain_text(), "B");
    assert_eq!(text_of(&doc, 1), "后面");
}

#[test]
fn selection_markdown_keeps_structure() {
    let doc = RichDoc::from_markdown("# 标题\n\n段落 **粗体** 文字\n\n---\n\n- 一\n- 二\n", None);
    let md = doc.selection_markdown(pos(0, 0), pos(4, "二".len()));
    assert_eq!(md, "# 标题\n\n段落 **粗体** 文字\n\n---\n\n- 一\n- 二");
    let partial = doc.selection_markdown(pos(1, "段落 ".len()), pos(3, 0));
    assert_eq!(partial, "**粗体** 文字\n\n---\n\n- ");
}

#[test]
fn format_applies_to_the_whole_cross_block_selection() {
    let mut doc = RichDoc::from_markdown("第一段\n\n第二段\n", None);
    doc.toggle_format_across(pos(0, "第一".len()), pos(1, "第二".len()), InlineFormat::Bold);
    assert_eq!(doc.to_markdown(), "第一**段**\n\n**第二**段\n");
    doc.toggle_format_across(pos(0, "第一".len()), pos(1, "第二".len()), InlineFormat::Bold);
    assert_eq!(doc.to_markdown(), "第一段\n\n第二段\n");
}

#[test]
fn order_positions_sorts_by_document_order() {
    let doc = RichDoc::from_markdown("a\n\nb\n", None);
    let (first, second) = doc.order_positions(pos(1, 0), pos(0, 1)).unwrap();
    assert_eq!((first, second), (pos(0, 1), pos(1, 0)));
}

#[test]
fn caret_inside_bold_reveals_markers_and_typing_stays_inside() {
    let mut doc = RichDoc::from_markdown("前 **粗体** 后\n", None);
    let leaf = LeafAddr::Block(0);
    assert_eq!(doc.leaf_rendered_text(leaf), "前 粗体 后");
    // 点在“粗”后面：加粗露出符号，光标换算到露出后的位置
    let click = "前 粗".len();
    let (_, head) = doc.sync_reveal(Some(leaf), click, None, click);
    assert_eq!(doc.leaf_rendered_text(leaf), "前 **粗体** 后");
    assert_eq!(head, "前 **粗".len());
    let (caret, _) = doc.type_in_leaf(leaf, head..head, "大", true, false);
    assert_eq!(doc.to_markdown(), "前 **粗大体** 后\n");
    assert_eq!(caret, "前 **粗大".len());
    // 光标移到别处，符号收起
    doc.sync_reveal(Some(leaf), 0, None, 0);
    assert_eq!(doc.leaf_rendered_text(leaf), "前 粗大体 后");
}

#[test]
fn double_clicking_word_inside_revealed_sub_keeps_source_expanded_for_editing() {
    // 1) 长说明段 `<sub>...</sub>` 未聚焦时以可自动换行的普通行内文本展示（避免单行原子溢出右边界），
    //    单击与双击选中单词仍正常展开 `<sub>` 源码并保持精确选区
    let md = "<sub>Apple M5 Pro / 48 GiB，macOS 26.5，Release 构建。测试见 [docs/PERFORMANCE.md](docs/PERFORMANCE.md)。</sub>\n";
    let mut doc = RichDoc::from_markdown(md, None);
    let leaf = LeafAddr::Block(0);
    assert_eq!(
        doc.leaf_rendered_text(leaf),
        "Apple M5 Pro / 48 GiB，macOS 26.5，Release 构建。测试见 docs/PERFORMANCE.md。"
    );

    let (_, head) = doc.sync_reveal(Some(leaf), 0, None, 0);
    let expanded = doc.leaf_rendered_text(leaf);
    assert!(expanded.starts_with("<sub>Apple M5 Pro"), "got: {expanded}");
    assert!(head <= expanded.len());

    let word_start = expanded.find("Release").unwrap();
    let word_range = doc.leaf_rich_text(leaf).unwrap().word_range_at(word_start + 2);
    assert_eq!(&expanded[word_range.clone()], "Release");
    let (new_anchor, new_head) =
        doc.sync_reveal(Some(leaf), word_range.end, Some(leaf), word_range.start);
    let after_dbl = doc.leaf_rendered_text(leaf);
    assert!(after_dbl.starts_with("<sub>Apple M5 Pro"), "collapsed on double click: {after_dbl}");
    assert_eq!(&after_dbl[new_anchor..new_head], "Release");

    // 2) 短纯文本下标（如 `<sub>alpha</sub>`）未聚焦时保持原子视图 `\u{FFFC}`，
    //    单击展开后双击选中其中单词必须保持展开态，不得塌回原子视图
    let mut short_doc = RichDoc::from_markdown("<sub>alpha</sub>\n", None);
    assert_eq!(short_doc.leaf_rendered_text(leaf), "\u{FFFC}");
    short_doc.sync_reveal(Some(leaf), 0, None, 0);
    let short_exp = short_doc.leaf_rendered_text(leaf);
    assert_eq!(short_exp, "<sub>alpha</sub>");
    let a_start = short_exp.find("alpha").unwrap();
    let a_range = short_doc.leaf_rich_text(leaf).unwrap().word_range_at(a_start + 2);
    let (sa, sh) = short_doc.sync_reveal(Some(leaf), a_range.end, Some(leaf), a_range.start);
    let after_short_dbl = short_doc.leaf_rendered_text(leaf);
    assert_eq!(after_short_dbl, "<sub>alpha</sub>");
    assert_eq!(&after_short_dbl[sa..sh], "alpha");
}

#[test]
fn deleting_a_revealed_marker_turns_formatting_back_into_text() {
    let mut doc = RichDoc::from_markdown("**ab**\n", None);
    let leaf = LeafAddr::Block(0);
    let (_, head) = doc.sync_reveal(Some(leaf), 1, None, 1);
    assert_eq!(doc.leaf_rendered_text(leaf), "**ab**");
    // 光标在 “**a” 后面，退格两次删掉 a 和一个星号 → 不再是加粗
    let mut caret = head;
    for _ in 0..2 {
        let prev = caret - 1;
        caret = doc.type_in_leaf(leaf, prev..caret, "", true, false).0;
    }
    assert_eq!(doc.to_markdown(), "*b**\n");
}

#[test]
fn shift_enter_inserts_a_backslash_hard_break() {
    let mut doc = RichDoc::from_markdown("第一行\n", None);
    let leaf = LeafAddr::Block(0);
    let end = doc.leaf_rendered_text(leaf).len();
    let (caret, _) = doc.type_in_leaf(leaf, end..end, "\r", false, false);
    doc.type_in_leaf(leaf, caret..caret, "第二行", true, false);
    assert_eq!(doc.to_markdown(), "第一行\\\n第二行\n");
    assert_eq!(doc.leaf_rendered_text(leaf), "第一行\n第二行");
}

#[test]
fn replace_all_never_touches_revealed_syntax() {
    let mut doc = RichDoc::from_markdown("[链接](https://a.com) a.com\n", None);
    let leaf = LeafAddr::Block(0);
    doc.sync_reveal(Some(leaf), 2, None, 2);
    assert!(doc.leaf_rendered_text(leaf).contains("https://a.com"));
    let matcher = crate::search::Matcher::new("a.com", &Default::default()).unwrap().unwrap();
    let hits = doc.search_with(&matcher);
    assert_eq!(doc.replace_hits(&hits, &matcher, "b.org"), 1);
    assert_eq!(doc.to_markdown(), "[链接](https://a.com) b.org\n");
}

#[test]
fn ordered_list_numbers_follow_position() {
    let mut doc = RichDoc::from_markdown("1. 一\n1. 二\n1. 三\n", None);
    let nums = doc.display_numbers();
    assert_eq!((nums[&0], nums[&1], nums[&2]), (1, 2, 3));
    // 删掉中间一项，后面的编号接上
    doc.delete_block(1);
    let nums = doc.display_numbers();
    assert_eq!((nums[&0], nums[&1]), (1, 2));
    // 文件里原来的写法不动
    assert!(doc.to_markdown().starts_with("1. 一\n"));
}

#[test]
fn table_rows_and_columns_change_at_any_position() {
    let mut doc = RichDoc::from_markdown("| A | B |\n|---|:-:|\n| 1 | 2 |\n| 3 | 4 |\n", None);
    doc.table_insert_row(0, 1);
    doc.table_insert_col(0, 1);
    assert_eq!(
        doc.to_markdown(),
        "| A | Column 3 | B |\n| --- | --- | :---: |\n| 1 |  | 2 |\n|  |  |  |\n| 3 |  | 4 |\n"
    );
    assert!(doc.table_remove_rows(0, 0..1));
    assert!(doc.table_remove_cols(0, 0..1));
    assert_eq!(doc.to_markdown(), "| Column 3 | B |\n| --- | :---: |\n|  |  |\n|  | 4 |\n");
    // 一步撤销回到上一步
    doc.undo();
    assert!(doc.to_markdown().starts_with("| A | Column 3 | B |"));
}

#[test]
fn trailing_empty_paragraphs_are_not_saved() {
    for src in [
        "正文\n",
        "```\ncode\n```\n",
        "| A |\n|---|\n| 1 |\n\n\n",
        "没有换行结尾",
        "> 引用\n> 第二行\n",
        "- 列表\n\n  续段\n",
    ] {
        let mut doc = RichDoc::from_markdown(src, None);
        let idx = doc.append_trailing_paragraph();
        doc.append_trailing_paragraph();
        assert_eq!(doc.to_markdown(), src, "{src:?}");
        assert!(!doc.dirty, "{src:?}");
        // 写了字就照常保存
        type_chars(&mut doc, idx, "新段落");
        assert!(doc.to_markdown().contains("新段落"), "{src:?}");
    }
}

#[test]
fn intraword_underscores_stay_literal() {
    let mut doc = RichDoc::from_markdown("中文_下划线_中文\n", None);
    assert_eq!(text_of(&doc, 0), "中文_下划线_中文");
    type_chars(&mut doc, 0, "。");
    assert_eq!(doc.to_markdown(), "中文_下划线_中文。\n");
}

#[test]
fn block_shortcuts_fire_only_right_after_the_prefix() {
    // 段落本来就以这些字开头，在句尾补字不能把它改成任务或列表
    for line in ["[x] 表示已完成", "[ ] 未勾选的写法", "[] 空括号", r"1\. 不是列表", r"\- 不是列表"] {
        let src = &format!("{line}\n");
        let mut doc = RichDoc::from_markdown(src, None);
        type_chars(&mut doc, 0, "。");
        assert!(matches!(doc.blocks[0], RichBlock::Paragraph { .. }), "{src:?}");
        assert_eq!(doc.to_markdown(), format!("{}。\n", src.trim_end()), "{src:?}");
    }
    let mut doc = RichDoc::from_markdown(concat!(r"- \[x] 列表里的普通文字", "\n"), None);
    type_chars(&mut doc, 0, "。");
    assert!(matches!(doc.blocks[0], RichBlock::BulletListItem { .. }));

    // 刚敲完前缀照常转换
    let fresh = |doc: &mut RichDoc| {
        let p = doc.new_empty_paragraph();
        doc.insert_block_after(0, p)
    };
    let mut doc = RichDoc::from_markdown("占位\n", None);
    let idx = fresh(&mut doc);
    type_chars(&mut doc, idx, "[]待办");
    assert!(matches!(doc.blocks[idx], RichBlock::TaskListItem { checked: false, .. }));
    assert_eq!(text_of(&doc, idx), "待办");
    let idx = fresh(&mut doc);
    type_chars(&mut doc, idx, "[x] 已办");
    assert!(matches!(doc.blocks[idx], RichBlock::TaskListItem { checked: true, .. }));
    assert_eq!(text_of(&doc, idx), "已办");
    let idx = fresh(&mut doc);
    type_chars(&mut doc, idx, "## 标题");
    assert!(matches!(doc.blocks[idx], RichBlock::Heading { level: 2, .. }));
    let idx = fresh(&mut doc);
    type_chars(&mut doc, idx, "【】");
    assert!(matches!(doc.blocks[idx], RichBlock::TaskListItem { .. }));

    // 删掉后面的字剩下 `[]`，不算刚敲完前缀
    let idx = fresh(&mut doc);
    type_chars(&mut doc, idx, "[");
    doc.type_in_leaf(LeafAddr::Block(idx), 1..1, "]x", false, false);
    doc.type_in_leaf(LeafAddr::Block(idx), 2..3, "", true, false);
    assert!(matches!(doc.blocks[idx], RichBlock::Paragraph { .. }));
    assert_eq!(text_of(&doc, idx), "[]");
}

#[test]
fn table_multi_column_align_applies_to_all_selected_columns_in_one_undo() {
    use crate::markdown::TableAlign;

    let mut doc = RichDoc::from_markdown(
        "| # | 问题 | 主要依据 |\n| --- | --- | --- |\n| 1 | 账号 | 4740 |\n| 2 | 来源 | 4625 |\n",
        None,
    );
    // 选中三列（点列把手或跨格拖选）
    let cols = vec![0, 1, 2];

    // 先仅把最右列设为居中，再对全选三列点居中：三列都应居中，而不是把第 3 列反切回 None
    assert!(doc.table_set_cols_align(0, &[2], TableAlign::Center));
    assert!(doc.table_set_cols_align(0, &cols, TableAlign::Center));
    let aligns = |d: &RichDoc| match &d.blocks[0] {
        RichBlock::Table { alignments, .. } => alignments.clone(),
        _ => unreachable!(),
    };
    assert_eq!(
        aligns(&doc),
        vec![TableAlign::Center, TableAlign::Center, TableAlign::Center]
    );

    // 全部已居中时再点一次居中，统一恢复 None
    assert!(doc.table_set_cols_align(0, &cols, TableAlign::Center));
    assert_eq!(
        aligns(&doc),
        vec![TableAlign::None, TableAlign::None, TableAlign::None]
    );

    // 单步撤销回到全居中，再撤销回到仅第 3 列居中
    assert!(doc.undo().is_some());
    assert_eq!(
        aligns(&doc),
        vec![TableAlign::Center, TableAlign::Center, TableAlign::Center]
    );
    assert!(doc.undo().is_some());
    assert_eq!(
        aligns(&doc),
        vec![TableAlign::None, TableAlign::None, TableAlign::Center]
    );

}

fn table_cells(doc: &RichDoc) -> Vec<Vec<String>> {
    match &doc.blocks[0] {
        RichBlock::Table { headers, rows, .. } => std::iter::once(headers)
            .chain(rows.iter())
            .map(|line| line.iter().map(|c| c.to_markdown()).collect())
            .collect(),
        _ => unreachable!(),
    }
}

#[test]
fn table_move_rows_and_cols_keep_header_and_alignment() {
    use crate::markdown::TableAlign;

    let mut doc = RichDoc::from_markdown("| a | b | c |
| --- | :---: | ---: |
| 1 | 2 | 3 |
| 4 | 5 | 6 |
| 7 | 8 | 9 |
", None);
    // 第 0 个数据行挪到末尾
    assert_eq!(doc.table_move_rows(0, 0..1, 3), Some(2));
    assert_eq!(table_cells(&doc)[1..], [vec!["4", "5", "6"], vec!["7", "8", "9"], vec!["1", "2", "3"]]);
    // 落点在原位置两头算没挪，不记撤销
    assert_eq!(doc.table_move_rows(0, 1..2, 1), None);
    assert_eq!(doc.table_move_rows(0, 1..2, 2), None);
    // 后两行挪到最前
    assert_eq!(doc.table_move_rows(0, 1..3, 0), Some(0));
    assert_eq!(table_cells(&doc)[1..], [vec!["7", "8", "9"], vec!["1", "2", "3"], vec!["4", "5", "6"]]);

    // 第 2 列挪到最前，对齐方式跟着走
    assert_eq!(doc.table_move_cols(0, 2..3, 0), Some(0));
    assert_eq!(table_cells(&doc)[0], ["c", "a", "b"]);
    match &doc.blocks[0] {
        RichBlock::Table { alignments, .. } => {
            assert_eq!(alignments, &[TableAlign::Right, TableAlign::None, TableAlign::Center]);
        }
        _ => unreachable!(),
    }
    assert!(doc.undo().is_some());
    assert_eq!(table_cells(&doc)[0], ["a", "b", "c"]);
}

#[test]
fn moving_several_columns_keeps_their_alignment_and_undoes_in_one_step() {
    use crate::markdown::TableAlign::{Center, Left, None as Plain, Right};

    let md = "| a | b | c | d |\n| --- | :---: | ---: | :--- |\n| 1 | **2** | `3` | 4 |\n";
    let mut doc = RichDoc::from_markdown(md, None);
    let before = doc.to_markdown();
    let depth = doc.undo_depth();
    // 中间两列一起挪到最后
    assert_eq!(doc.table_move_cols(0, 1..3, 4), Some(2));
    assert_eq!(doc.undo_depth(), depth + 1);
    assert_eq!(table_cells(&doc), [vec!["a", "d", "b", "c"], vec!["1", "4", "**2**", "`3`"]]);
    let RichBlock::Table { alignments, .. } = &doc.blocks[0] else { unreachable!() };
    assert_eq!(alignments, &[Plain, Left, Center, Right]);
    doc.undo();
    assert_eq!(doc.to_markdown(), before);
    // 越界、落在原处都不改文档
    assert_eq!(doc.table_move_cols(0, 1..3, 2), None);
    assert_eq!(doc.table_move_cols(0, 1..3, 9), None);
    assert_eq!(doc.table_move_rows(0, 0..1, 9), None);
    assert_eq!((doc.to_markdown(), doc.undo_depth()), (before, depth));
}

#[test]
fn steps_after_a_depth_merge_into_one_undo_step() {
    let mut doc = RichDoc::from_markdown("a", None);
    let depth = doc.undo_depth();
    let idx = doc.append_trailing_paragraph();
    doc.set_heading_level(idx, 2);
    doc.merge_undo_since(depth);
    doc.undo();
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.undo_depth(), depth);
    doc.redo();
    assert!(matches!(doc.blocks[1], RichBlock::Heading { level: 2, .. }));
}

#[test]
fn typing_an_alert_tag_in_a_quote_makes_a_callout() {
    for kind in AlertKind::ALL {
        let mut doc = RichDoc::from_markdown("", None);
        type_chars(&mut doc, 0, &format!("> [!{}] 正文", kind.label().to_lowercase()));
        assert!(matches!(&doc.blocks[0], RichBlock::Alert { kind: k, .. } if *k == kind), "{kind:?}");
        assert_eq!(doc.to_markdown().trim_end(), format!("> [!{}]\n> 正文", kind.label()));
    }

    // 撤销先退回敲出来的原文，接着打字不再转换
    let mut doc = RichDoc::from_markdown("", None);
    type_chars(&mut doc, 0, "> [!TIP] ");
    doc.undo();
    assert!(matches!(doc.blocks[0], RichBlock::Blockquote { .. }));
    assert_eq!(text_of(&doc, 0), "[!TIP] ");
    type_chars(&mut doc, 0, " 原文");
    assert!(matches!(doc.blocks[0], RichBlock::Blockquote { .. }));

    // 标记不在开头、不认识的标记、普通引用都不动
    for text in ["> 说明 [!TIP] x", "> [!ABC] x", "> 普通 引用"] {
        let mut doc = RichDoc::from_markdown("", None);
        type_chars(&mut doc, 0, text);
        assert!(matches!(doc.blocks[0], RichBlock::Blockquote { .. }), "{text}");
    }

    // 只写了标记就回车，也变成提示块
    let mut doc = RichDoc::from_markdown("", None);
    type_chars(&mut doc, 0, "> [!WARNING]");
    assert!(doc.convert_alert_tag_on_enter(0));
    assert!(matches!(&doc.blocks[0], RichBlock::Alert { kind: AlertKind::Warning, content, .. } if content.is_empty()));
    doc.undo();
    assert_eq!(text_of(&doc, 0), "[!WARNING]");
    let mut doc = RichDoc::from_markdown("> 引用", None);
    assert!(!doc.convert_alert_tag_on_enter(0));
}

#[test]
fn alert_tags_stay_plain_text_in_code_and_tables() {
    let mut doc = RichDoc::from_markdown("```\n\n```\n\n| a |\n| --- |\n| b |\n", None);
    for leaf in [LeafAddr::Block(0), LeafAddr::TableCell { block: 1, row: Some(0), col: 0 }] {
        for ch in "> [!TIP] x".chars() {
            let end = doc.leaf_rendered_text(leaf).len();
            doc.type_in_leaf(leaf, end..end, &ch.to_string(), true, false);
        }
        assert!(doc.leaf_rendered_text(leaf).ends_with("> [!TIP] x"), "{leaf:?}");
    }
    assert!(!doc.blocks.iter().any(|b| matches!(b, RichBlock::Alert { .. } | RichBlock::Blockquote { .. })));
}

#[test]
fn leaving_a_callout_drops_the_whole_hard_break() {
    let leaf = LeafAddr::Block(0);
    for body in ["正文", "第一行\\\n第二行", r"路径 C:\\", r"路径 C:\\\\", "**粗体**"] {
        for reveal in [false, true] {
            let src = format!("> [!TIP]\n> {}", body.replace('\n', "\n> "));
            let mut doc = RichDoc::from_markdown(&src, None);
            let before = doc.to_markdown();
            let end = doc.leaf_rendered_text(leaf).len();
            let (caret, _) = doc.type_in_leaf(leaf, end..end, "\r", false, false);
            if reveal {
                doc.sync_reveal(Some(leaf), caret, None, caret);
            }
            doc.remove_trailing_empty_line(leaf);
            assert_eq!(doc.to_markdown(), before, "{body:?} {reveal}");
        }
    }
}

#[test]
fn converting_a_callout_to_a_quote_keeps_it_a_quote() {
    let mut doc = RichDoc::from_markdown("> [!NOTE]\n> hi", None);
    doc.convert_to_blockquote(0);
    assert!(matches!(doc.blocks[0], RichBlock::Blockquote { .. }));
    doc.undo();
    assert!(matches!(doc.blocks[0], RichBlock::Alert { .. }));
}

#[test]
fn inserting_several_table_rows_or_cols_is_one_undo_step() {
    let mut doc = RichDoc::from_markdown("| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |", None);
    let size = |doc: &RichDoc| match &doc.blocks[0] {
        RichBlock::Table { alignments, headers, rows, .. } => {
            assert!(alignments.len() == headers.len() && rows.iter().all(|r| r.len() == headers.len()));
            (rows.len(), headers.len())
        }
        _ => panic!("expected table"),
    };
    doc.table_insert_rows(0, 1, 3);
    assert_eq!(size(&doc), (5, 2));
    if let RichBlock::Table { rows, .. } = &doc.blocks[0] {
        assert_eq!((rows[0][0].to_markdown(), rows[4][0].to_markdown()), ("1".into(), "3".into()));
        assert!(rows[1..4].iter().flatten().all(|c| c.is_empty()));
    }
    doc.undo();
    assert_eq!(size(&doc), (2, 2));
    doc.table_insert_cols(0, 1, 2);
    assert_eq!(size(&doc), (2, 4));
    if let RichBlock::Table { headers, .. } = &doc.blocks[0] {
        assert_eq!((headers[0].to_markdown(), headers[3].to_markdown()), ("a".into(), "b".into()));
    }
    doc.undo();
    assert_eq!(size(&doc), (2, 2));
}

#[test]
fn table_remove_and_clear_selected_cells() {
    let mut doc = RichDoc::from_markdown("| a | b | c |
| --- | --- | --- |
| 1 | 2 | 3 |
| 4 | 5 | 6 |
", None);
    // 删光所有数据行不行，至少留一行
    assert!(!doc.table_remove_rows(0, 0..2));
    assert!(doc.table_remove_rows(0, 0..1));
    assert_eq!(table_cells(&doc), [vec!["a", "b", "c"], vec!["4", "5", "6"]]);
    // 删列同理，至少留一列
    assert!(!doc.table_remove_cols(0, 0..3));
    assert!(doc.table_remove_cols(0, 1..3));
    assert_eq!(table_cells(&doc), [vec!["a"], vec!["4"]]);
    assert!(doc.undo().is_some());
    assert_eq!(table_cells(&doc), [vec!["a", "b", "c"], vec!["4", "5", "6"]]);

    // 清空区域（网格行 0 是表头）；已经全空时不记撤销
    assert!(doc.table_clear_cells(0, 0..2, 1..3));
    assert_eq!(table_cells(&doc), [vec!["a", "", ""], vec!["4", "", ""]]);
    assert!(!doc.table_clear_cells(0, 0..2, 1..3));
}

#[test]
fn table_cells_markdown_turns_a_selection_into_a_table() {
    let doc = RichDoc::from_markdown("| a | b | c |
| --- | :---: | --- |
| 1 | **2** | 3 |
| 4 | 5 | 6 |
", None);
    // 不含表头时第一行当表头，对齐方式跟着列
    let md = doc.table_cells_markdown(0, 1..3, 1..3).unwrap();
    let back = RichDoc::from_markdown(&md, None);
    assert_eq!(table_cells(&back), [vec!["**2**", "3"], vec!["5", "6"]]);
    match &back.blocks[0] {
        RichBlock::Table { alignments, .. } => {
            assert_eq!(alignments[0], crate::markdown::TableAlign::Center);
        }
        _ => unreachable!(),
    }
}

#[test]
fn move_blocks_carries_list_children_and_undoes_in_one_step() {
    let md = "# 标题

段落一

- 父项
  - 子项
- 兄弟

| a |
| --- |
| 1 |
";
    let mut doc = RichDoc::from_markdown(md, None);
    let kinds = |d: &RichDoc| d.blocks.iter().map(|b| b.to_markdown().lines().next().unwrap_or("").trim().to_string()).collect::<Vec<_>>();
    let before = kinds(&doc);
    // 父项带上子项，兄弟不跟着
    assert_eq!(doc.drag_span(2), 2..4);
    assert_eq!(doc.drag_span(4), 4..5);
    assert_eq!(doc.drag_span(0), 0..1);
    // 列表项下面缩进的续段也跟着走，到下一个同级项为止
    let nested = RichDoc::from_markdown("1. 安装

   说明段落

   - 子项

2. 配置

顶层段落
", None);
    assert_eq!(nested.drag_span(0), 0..3);
    assert_eq!(nested.drag_span(3), 3..4);
    // 整张表格拖到最前
    let table = doc.blocks.len() - 1;
    assert_eq!(doc.move_blocks(table..table + 1, 0), Some(0));
    assert!(matches!(doc.blocks[0], RichBlock::Table { .. }));
    // 父项和子项一起拖到末尾
    assert_eq!(doc.move_blocks(3..5, doc.blocks.len()), Some(doc.blocks.len() - 2));
    let after = kinds(&doc);
    assert_eq!(after[after.len() - 2..], ["- 父项".to_string(), "- 子项".to_string()]);
    // 落在原位置两头不算挪
    assert_eq!(doc.move_blocks(1..2, 1), None);
    assert_eq!(doc.move_blocks(1..2, 2), None);
    assert!(doc.undo().is_some());
    assert!(doc.undo().is_some());
    assert_eq!(kinds(&doc), before);
}

#[test]
fn moving_the_first_numbered_item_keeps_the_list_starting_at_one() {
    let mut doc = RichDoc::from_markdown("1. 安装

   说明

2. 配置
   - 子项

3. 启动
", None);
    let span = doc.drag_span(0);
    assert_eq!(span, 0..2);
    // 第 1 项（带续段）拖到「配置」的子项后面
    assert_eq!(doc.move_blocks(span, 4), Some(2));
    let md = doc.to_markdown();
    assert!(md.starts_with("1. 配置"), "{md}");
    // 显示编号按第一项往下数：配置 1、安装 2、启动 3
    let nums = doc.display_numbers();
    let order: Vec<u32> = doc
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| matches!(b, RichBlock::OrderedListItem { .. }))
        .map(|(i, _)| nums[&i])
        .collect();
    assert_eq!(order, [1, 2, 3]);
    // Alt+↑ 把「启动」往上挪一格也一样
    let last = doc.blocks.len() - 1;
    assert!(doc.move_block_up(last).is_some());
    assert!(doc.to_markdown().starts_with("1. 配置"));
}

/// 有序项按显示顺序的编号
fn ordered_numbers(doc: &RichDoc) -> Vec<(u8, u32)> {
    let nums = doc.display_numbers();
    doc.blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| match b {
            RichBlock::OrderedListItem { indent, .. } => Some((*indent, nums[&i])),
            _ => None,
        })
        .collect()
}

#[test]
fn tab_indents_a_numbered_item_under_the_one_above_and_renumbers() {
    let mut doc = RichDoc::from_markdown("1. a\n2. b\n3. c\n4. d\n", None);
    // 第一项上面没有列表项，不能缩进
    assert!(!doc.indent_list_items(0, 0, 1));
    // c 缩进成 b 的子项：子列表从 1 开始，外层 d 接着变成 3
    assert!(doc.indent_list_items(2, 2, 1));
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (1, 1), (0, 3)]);
    // 最多比上一项深一层：再按一次不动
    assert!(!doc.indent_list_items(2, 2, 1));
    // d 也缩进：并进 c 那段子列表，编号 2
    assert!(doc.indent_list_items(3, 3, 1));
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (1, 1), (1, 2)]);
    // Shift+Tab 退回去，外层重新接着数
    assert!(doc.indent_list_items(2, 3, -1));
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3), (0, 4)]);
    // 一次 Tab 一次撤销
    doc.undo();
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (1, 1), (1, 2)]);
}

#[test]
fn tab_on_a_bullet_item_carries_its_sub_items() {
    let mut doc = RichDoc::from_markdown("- a\n- b\n  - c\n- d\n", None);
    assert!(doc.indent_list_items(1, 1, 1));
    let indents: Vec<u8> = doc.blocks.iter().filter_map(RichBlock::list_indent).collect();
    assert_eq!(indents, [0, 1, 2, 0]);
    // 新写出的嵌套列表每层 4 个空格
    assert!(doc.to_markdown().contains("- a\n    - b\n        - c\n- d"), "{}", doc.to_markdown());
}

#[test]
fn nested_ordered_items_are_written_with_four_space_indent() {
    let mut doc = RichDoc::from_markdown("1. a\n2. b\n3. c\n", None);
    assert!(doc.indent_list_items(1, 2, 1));
    assert!(doc.indent_list_items(2, 2, 1));
    let md = doc.to_markdown();
    assert_eq!(md, "1. a\n    1. b\n        1. c\n", "{md}");
    // 写出去再读回来层级不变
    let back = RichDoc::from_markdown(&md, None);
    let indents: Vec<u8> = back.blocks.iter().filter_map(RichBlock::list_indent).collect();
    assert_eq!(indents, [0, 1, 2]);
}

/// 每块的 (源码文字, 列表层级；不是列表项记 9)
fn list_shape(doc: &RichDoc) -> Vec<(String, u8)> {
    doc.blocks
        .iter()
        .map(|b| (b.rich_text().map(|t| t.src().to_string()).unwrap_or_default(), b.list_indent().unwrap_or(9)))
        .collect()
}

#[test]
fn enter_on_an_empty_nested_item_steps_up_one_level_and_keeps_counting() {
    let mut doc = RichDoc::from_markdown("1. a\n    - b\n        1. c\n        2. x\n", None);
    let last = doc.blocks.len() - 1;
    if let Some(rt) = doc.blocks[last].rich_text_mut() {
        *rt = Default::default();
    }
    // 第三层的空项回车：退到第二层，跟着那层变成无序项
    assert!(doc.outdent_empty_list_item(last));
    assert!(matches!(doc.blocks[last], RichBlock::BulletListItem { indent: 1, .. }));
    // 再回车：退到第一层，变回有序项接着编 2
    assert!(doc.outdent_empty_list_item(last));
    assert!(matches!(doc.blocks[last], RichBlock::OrderedListItem { indent: 0, .. }));
    assert_eq!(ordered_numbers(&doc), [(0, 1), (2, 1), (0, 2)]);
    // 已在最外层：交给调用方退出列表
    assert!(!doc.outdent_empty_list_item(last));
    // 一次回车一次撤销
    doc.undo();
    assert!(matches!(doc.blocks[last], RichBlock::BulletListItem { indent: 1, .. }));
}

#[test]
fn dragged_list_items_take_the_level_and_numbering_of_where_they_land() {
    let mut doc = RichDoc::from_markdown("1. a\n2. b\n    1. b1\n    2. b2\n3. c\n\n- d\n    - d1\n", None);
    // 无序的 d（带子项 d1）拖到 b1 和 b2 之间：成了第二层有序项编号 2，d1 跟着到第三层，b2 变成 3
    let d = doc.blocks.iter().position(|b| b.rich_text().is_some_and(|t| t.src() == "d")).unwrap();
    let span = doc.drag_span(d);
    assert_eq!(span.len(), 2);
    assert_eq!(doc.drop_level_delta(&span, 3), 1);
    assert_eq!(doc.move_blocks(span, 3), Some(3));
    let expect = [("a", 0), ("b", 0), ("b1", 1), ("d", 1), ("d1", 2), ("b2", 1), ("c", 0)];
    assert_eq!(list_shape(&doc), expect.map(|(s, l)| (s.to_string(), l)));
    assert!(matches!(doc.blocks[3], RichBlock::OrderedListItem { .. }));
    assert!(matches!(doc.blocks[4], RichBlock::BulletListItem { .. }));
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (1, 1), (1, 2), (1, 3), (0, 3)]);
    // 第二层的 b1 拖到最外层 c 后面：回到第一层编号 4（a b c b1）
    let end = doc.blocks.len();
    assert_eq!(doc.move_blocks(2..3, end), Some(end - 1));
    assert_eq!(doc.blocks.last().and_then(RichBlock::list_indent), Some(0));
    assert_eq!(ordered_numbers(&doc).last(), Some(&(0, 4)));
    // 拖到列表外的段落前面：回到最外层
    let mut doc = RichDoc::from_markdown("段落\n\n- a\n    - b\n", None);
    assert_eq!(doc.move_blocks(2..3, 0), Some(0));
    assert_eq!(doc.blocks[0].list_indent(), Some(0));
}

#[test]
fn ordered_markers_follow_multilevel_numbering() {
    use crate::markdown::richtext::ordered_marker;
    // 第一层数字、第二层小写字母、第三层小写罗马数字，再往下三层一轮
    assert_eq!(ordered_marker(3, 0), "3.");
    assert_eq!(ordered_marker(2, 1), "b.");
    assert_eq!(ordered_marker(1, 2), "i.");
    assert_eq!(ordered_marker(4, 2), "iv.");
    assert_eq!(ordered_marker(14, 2), "xiv.");
    assert_eq!(ordered_marker(1, 3), "1.");
    assert_eq!(ordered_marker(1, 4), "a.");
    // 超过 z 后进位为 aa、bb
    assert_eq!(ordered_marker(26, 1), "z.");
    assert_eq!(ordered_marker(27, 1), "aa.");
    assert_eq!(ordered_marker(28, 1), "bb.");
    // 列表从 0 开始编号时没有对应的字母/罗马数字，照写数字
    assert_eq!(ordered_marker(0, 1), "0.");
    // 编辑器里各层的实际编号：3. 下面 a. b.，b. 下面 i.
    let doc = RichDoc::from_markdown("1. 大大\n2. 大大大\n3. 大大\n    1. 大大\n    2. 大大\n        1. 大大\n", None);
    let marks: Vec<String> = ordered_numbers(&doc).into_iter().map(|(l, n)| ordered_marker(n, l)).collect();
    assert_eq!(marks, ["1.", "2.", "3.", "a.", "b.", "i."]);
}

#[test]
fn enter_at_start_of_h1_to_h6_moves_heading_style_down_and_leaves_plain_paragraph() {
    for level in 1u8..=6 {
        let hashes = "#".repeat(level as usize);
        let md = format!("{hashes} 标题内容\n");
        let mut doc = RichDoc::from_markdown(&md, None);
        let orig_id = doc.blocks[0].id();
        let rt = doc.blocks[0].rich_text().unwrap().clone();
        let (left, right) = rt.split_at(0);
        let next_idx = doc.split_block_on_enter(0, left, right);

        assert_eq!(next_idx, 1);
        assert_eq!(doc.blocks.len(), 2);
        assert!(
            matches!(&doc.blocks[0], RichBlock::Paragraph { content, .. } if content.is_empty()),
            "H{level} 原行应成为不带标题样式的空段落"
        );
        assert!(
            matches!(&doc.blocks[1], RichBlock::Heading { id, level: lv, .. } if *id == orig_id && *lv == level),
            "H{level} 样式和块 ID 应随文本整体下移到新行"
        );
        assert_eq!(text_of(&doc, 1), "标题内容");

        // 撤销应一步还原为单个标题块
        doc.undo();
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(&doc.blocks[0], RichBlock::Heading { level: lv, .. } if *lv == level));
        assert_eq!(text_of(&doc, 0), "标题内容");
    }
}

#[test]
fn enter_in_middle_or_end_of_heading_keeps_heading_on_original_line() {
    let mut doc = RichDoc::from_markdown("## Hello World\n", None);
    let rt = doc.blocks[0].rich_text().unwrap().clone();
    let (left, right) = rt.split_at(5);
    let next_idx = doc.split_block_on_enter(0, left, right);
    assert_eq!(next_idx, 1);
    assert!(matches!(&doc.blocks[0], RichBlock::Heading { level: 2, .. }));
    assert_eq!(text_of(&doc, 0), "Hello");
    assert!(matches!(&doc.blocks[1], RichBlock::Paragraph { .. }));
    assert_eq!(text_of(&doc, 1), " World");
}

#[test]
fn toc_block_can_be_edited_and_converted_back_with_undo() {
    let mut doc = RichDoc::from_markdown("# 第一章\n\n[TOC]\n\n正文\n", None);
    assert!(matches!(doc.blocks[1], RichBlock::Toc { .. }));
    let orig_id = doc.blocks[1].id();

    let (addr, offset) = doc.edit_toc_as_paragraph(1).expect("toc should turn editable");
    assert_eq!(addr, LeafAddr::Block(1));
    assert_eq!(offset, 5);
    assert!(matches!(&doc.blocks[1], RichBlock::Paragraph { id, .. } if *id == orig_id));
    assert_eq!(text_of(&doc, 1), "[TOC]");

    // 按回车把 [TOC] 段落还原为目录块，并在下方补一个空段落
    let next = doc
        .convert_toc_paragraph_on_enter(1)
        .expect("[TOC] should convert back to Toc block");
    assert_eq!(next, LeafAddr::Block(2));
    assert!(matches!(doc.blocks[1], RichBlock::Toc { .. }));
    assert!(matches!(&doc.blocks[2], RichBlock::Paragraph { content, .. } if content.is_empty()));

    // 一步撤销还原为 [TOC] 段落，再撤销还原为原目录块
    doc.undo();
    assert_eq!(doc.blocks.len(), 3);
    assert_eq!(text_of(&doc, 1), "[TOC]");
    doc.undo();
    assert!(matches!(doc.blocks[1], RichBlock::Toc { .. }));
}

#[test]
fn toc_outline_and_revision_refresh_when_headings_are_added_or_edited() {
    let mut doc = RichDoc::from_markdown("[TOC]\n\n", None);
    assert!(doc.outline().is_empty());
    let rev0 = doc.revision;

    // 在目录下方新增一个空段落并输入 "## 新章节"
    let p_idx = doc.append_trailing_paragraph();
    type_chars(&mut doc, p_idx, "## 新章节");
    assert_ne!(doc.revision, rev0);
    let outline = doc.outline();
    assert_eq!(outline.len(), 1);
    assert_eq!(outline[0].level, 2);
    assert_eq!(outline[0].title, "新章节");

    // 继续追加文本，目录标题与 revision 同步更新
    let rev1 = doc.revision;
    type_chars(&mut doc, p_idx, " 补充");
    assert_ne!(doc.revision, rev1);
    assert_eq!(doc.outline()[0].title, "新章节 补充");
}

#[test]
fn typing_triple_backticks_keeps_literal_fence_prefix() {
    let mut doc = RichDoc::from_markdown("", None);
    type_chars(&mut doc, 0, "```");
    assert_eq!(text_of(&doc, 0), "```");
    type_chars(&mut doc, 0, "py");
    assert_eq!(text_of(&doc, 0), "```py");
}

#[test]
fn typora_ordered_list_backspace_creates_subcontent_and_renumbers() {
    use crate::markdown::blocks::Ctn;

    let mut doc = RichDoc::from_markdown("1. 第一项\n2. 第二项\n3. 第三项\n", None);
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3)]);

    // 1. 在序号 1 末尾回车：插入新序号 2，原序号 2/3 自动重排为 3/4
    let rt0 = doc.blocks[0].rich_text().unwrap().clone();
    let (l0, r0) = rt0.split_at(rt0.rendered_len());
    let new_idx = doc.split_block_on_enter(0, l0, r0);
    assert_eq!(new_idx, 1);
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3), (0, 4)]);
    assert_eq!(doc.to_markdown(), "1. 第一项\n2. \n3. 第二项\n4. 第三项\n");

    // 2. 在空的序号 2 行首按 Backspace（Typora 行为）：删掉序号样式变为序号 1 的子内容，后续重排回 2/3
    assert!(doc.backspace_at_start_of_list_item(1));
    assert!(matches!(doc.blocks[1], RichBlock::Paragraph { .. }));
    assert_eq!(doc.nest_of(1), &[Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3)]);

    // 3. 输入第一行子内容并回车：新增另一行同级子内容段落
    type_chars(&mut doc, 1, "子内容第一行");
    let rt1 = doc.blocks[1].rich_text().unwrap().clone();
    let (l1, r1) = rt1.split_at(rt1.rendered_len());
    let sub2_idx = doc.split_block_on_enter(1, l1, r1);
    assert_eq!(sub2_idx, 2);
    assert!(matches!(doc.blocks[2], RichBlock::Paragraph { .. }));
    assert_eq!(doc.nest_of(2), &[Ctn::Item(0)]);
    type_chars(&mut doc, 2, "子内容第二行");
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3)]);

    // 序列化与重新解析往返一致
    let saved = doc.to_markdown();
    assert_eq!(
        saved,
        "1. 第一项\n\n   子内容第一行\n\n   子内容第二行\n\n2. 第二项\n3. 第三项\n"
    );
    let reparsed = RichDoc::from_markdown(&saved, None);
    assert_eq!(reparsed.blocks.len(), 5);
    assert_eq!(reparsed.nest_of(1), &[Ctn::Item(0)]);
    assert_eq!(reparsed.nest_of(2), &[Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&reparsed), [(0, 1), (0, 2), (0, 3)]);

    // 4. 在子内容第二行末尾回车得到空子内容行，再次回车（Typora 双回车）自动升级为序号 2，后续重排为 3/4
    let rt2 = doc.blocks[2].rich_text().unwrap().clone();
    let (l2, r2) = rt2.split_at(rt2.rendered_len());
    let empty_sub = doc.split_block_on_enter(2, l2, r2);
    assert_eq!(empty_sub, 3);
    assert_eq!(doc.nest_of(3), &[Ctn::Item(0)]);
    assert!(doc.enter_on_empty_list_continuation(3));
    assert!(matches!(
        doc.blocks[3],
        RichBlock::OrderedListItem {
            indent: 0,
            number: 2,
            ..
        }
    ));
    assert!(doc.nest_of(3).is_empty());
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3), (0, 4)]);

    // 5. 在空的序号 2 上再回车：退出有序列表回到普通段落，下方新列表从 1 开始重新编号
    assert!(doc.exit_empty_top_level_list_item(3));
    assert!(matches!(doc.blocks[3], RichBlock::Paragraph { .. }));
    assert!(doc.nest_of(3).is_empty());
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 1), (0, 2)]);

    // 6. 连续撤销逐步还原
    doc.undo();
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3), (0, 4)]);
    doc.undo();
    assert_eq!(doc.nest_of(3), &[Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2), (0, 3)]);
}

#[test]
fn typora_backspace_handles_nonempty_first_nested_and_quoted_list_items() {
    use crate::markdown::blocks::Ctn;

    // 1. 非空第 2 项行首退格变为第 1 项子内容并重排第 3 项，再退格合并回第 1 项
    let mut doc = RichDoc::from_markdown("1. 标题\n2. 补充说明\n3. 下项\n", None);
    assert!(doc.backspace_at_start_of_list_item(1));
    assert_eq!(doc.nest_of(1), &[Ctn::Item(0)]);
    assert_eq!(text_of(&doc, 1), "补充说明");
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2)]);
    let md = doc.to_markdown();
    assert_eq!(md, "1. 标题\n\n   补充说明\n\n2. 下项\n");
    let back = RichDoc::from_markdown(&md, None);
    assert_eq!(back.blocks.len(), 3);
    assert_eq!(back.nest_of(1), &[Ctn::Item(0)]);

    let join = doc.merge_paragraph_into_prev(1).expect("should merge into item 1");
    assert_eq!(join, "标题".len());
    assert_eq!(text_of(&doc, 0), "标题补充说明");
    assert_eq!(ordered_numbers(&doc), [(0, 1), (0, 2)]);

    // 2. 第 1 项行首退格：退为顶层普通段落，剩余列表从 1 重排且保存时带空行不触发懒续行合并
    let mut doc2 = RichDoc::from_markdown("1. 首项\n2. 次项\n3. 末项\n", None);
    assert!(doc2.backspace_at_start_of_list_item(0));
    assert!(matches!(doc2.blocks[0], RichBlock::Paragraph { .. }));
    assert!(doc2.nest_of(0).is_empty());
    assert_eq!(ordered_numbers(&doc2), [(0, 1), (0, 2)]);
    let md2 = doc2.to_markdown();
    assert_eq!(md2, "首项\n\n1. 次项\n2. 末项\n");
    let back2 = RichDoc::from_markdown(&md2, None);
    assert_eq!(back2.blocks.len(), 3);
    assert!(matches!(back2.blocks[0], RichBlock::Paragraph { .. }));

    // 3. 嵌套列表退格：子列表第 2 项退为 Ctn::Item(1)，子列表第 1 项退为父项 Ctn::Item(0)
    let mut doc3 = RichDoc::from_markdown("1. a\n    1. a1\n    2. a2\n    3. a3\n2. b\n", None);
    assert!(doc3.backspace_at_start_of_list_item(2));
    assert_eq!(doc3.nest_of(2), &[Ctn::Item(1)]);
    assert_eq!(ordered_numbers(&doc3), [(0, 1), (1, 1), (1, 2), (0, 2)]);

    assert!(doc3.backspace_at_start_of_list_item(1));
    assert_eq!(doc3.nest_of(1), &[Ctn::Item(0)]);
    // a1 原下的子内容 a2 跟随降级到 Ctn::Item(0)，后续 a3 重新从 1 开始
    assert_eq!(doc3.nest_of(2), &[Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&doc3), [(0, 1), (1, 1), (0, 2)]);

    // 4. 引用块内有序列表与块外有序列表互不串号，退格保留外层 Ctn::Quote
    let mut doc4 = RichDoc::from_markdown("> 1. q1\n> 2. q2\n> 3. q3\n\n1. out\n", None);
    assert_eq!(ordered_numbers(&doc4), [(0, 1), (0, 2), (0, 3), (0, 1)]);
    assert!(doc4.backspace_at_start_of_list_item(1));
    assert_eq!(doc4.nest_of(1), &[Ctn::Quote, Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&doc4), [(0, 1), (0, 2), (0, 1)]);
    let md4 = doc4.to_markdown();
    let back4 = RichDoc::from_markdown(&md4, None);
    assert_eq!(back4.nest_of(1), &[Ctn::Quote, Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&back4), [(0, 1), (0, 2), (0, 1)]);
}

#[test]
fn typora_bullet_task_subcontent_and_tab_shift_tab_paragraphs() {
    use crate::markdown::blocks::Ctn;

    // 1. 无序列表与任务列表同样支持退格转子内容 + 空子内容回车恢复列表项
    let mut bdoc = RichDoc::from_markdown("- 项目一\n- \n", None);
    assert!(bdoc.backspace_at_start_of_list_item(1));
    assert_eq!(bdoc.nest_of(1), &[Ctn::Item(0)]);
    assert!(bdoc.enter_on_empty_list_continuation(1));
    assert!(matches!(bdoc.blocks[1], RichBlock::BulletListItem { indent: 0, .. }));

    let mut tdoc = RichDoc::from_markdown("- [x] 已完成\n", None);
    let trt0 = tdoc.blocks[0].rich_text().unwrap().clone();
    let (tl0, tr0) = trt0.split_at(trt0.rendered_len());
    let next_task = tdoc.split_block_on_enter(0, tl0, tr0);
    assert_eq!(next_task, 1);
    assert!(matches!(
        tdoc.blocks[1],
        RichBlock::TaskListItem {
            indent: 0,
            checked: false,
            ..
        }
    ));
    assert!(tdoc.backspace_at_start_of_list_item(1));
    assert_eq!(tdoc.nest_of(1), &[Ctn::Item(0)]);
    type_chars(&mut tdoc, 1, "备注细节");
    let tmd = tdoc.to_markdown();
    assert_eq!(tmd, "- [x] 已完成\n\n  备注细节\n");
    let tback = RichDoc::from_markdown(&tmd, None);
    assert_eq!(tback.blocks.len(), 2);
    assert_eq!(tback.nest_of(1), &[Ctn::Item(0)]);

    let rt = tdoc.blocks[1].rich_text().unwrap().clone();
    let (l, r) = rt.split_at(rt.rendered_len());
    let empty_sub = tdoc.split_block_on_enter(1, l, r);
    assert!(tdoc.enter_on_empty_list_continuation(empty_sub));
    assert!(matches!(
        tdoc.blocks[empty_sub],
        RichBlock::TaskListItem {
            indent: 0,
            checked: false,
            ..
        }
    ));

    // 2. Tab / Shift+Tab 自由拉入与退出列表子内容，并自动合并/拆分前后有序列表编号
    let mut pdoc = RichDoc::from_markdown("1. 一\n\n普通段落\n\n1. 二\n", None);
    assert_eq!(ordered_numbers(&pdoc), [(0, 1), (0, 1)]);
    assert!(pdoc.indent_paragraph_in_list(1, 1));
    assert_eq!(pdoc.nest_of(1), &[Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&pdoc), [(0, 1), (0, 2)]);
    assert!(!pdoc.indent_paragraph_in_list(1, 1)); // 上方只有 0 级，不能再缩进

    assert!(pdoc.indent_paragraph_in_list(1, -1));
    assert!(pdoc.nest_of(1).is_empty());
    assert_eq!(ordered_numbers(&pdoc), [(0, 1), (0, 1)]);

    // 3. 嵌套列表下的段落逐级 Tab：无 -> Item(0) -> Item(1)，Shift+Tab 逐级退回
    let mut ndoc = RichDoc::from_markdown("1. a\n    1. a1\n\n说明\n", None);
    assert!(ndoc.indent_paragraph_in_list(2, 1));
    assert_eq!(ndoc.nest_of(2), &[Ctn::Item(0)]);
    assert!(ndoc.indent_paragraph_in_list(2, 1));
    assert_eq!(ndoc.nest_of(2), &[Ctn::Item(1)]);
    assert!(!ndoc.indent_paragraph_in_list(2, 1));
    assert!(ndoc.indent_paragraph_in_list(2, -1));
    assert_eq!(ndoc.nest_of(2), &[Ctn::Item(0)]);
    assert!(ndoc.indent_paragraph_in_list(2, -1));
    assert!(ndoc.nest_of(2).is_empty());
}

#[test]
fn typora_subcontent_shortcuts_enter_with_children_and_orphan_safety() {
    use crate::markdown::blocks::Ctn;

    // 1. 在列表子内容段落里输入 `- ` / `1. ` / `[]` 自动升为干净的下一层子列表项，且撤销同时恢复 nest
    let mut doc = RichDoc::from_markdown("1. 主项\n2. \n", None);
    assert!(doc.backspace_at_start_of_list_item(1));
    assert_eq!(doc.nest_of(1), &[Ctn::Item(0)]);
    type_chars(&mut doc, 1, "- ");
    assert!(matches!(doc.blocks[1], RichBlock::BulletListItem { indent: 1, .. }));
    assert!(doc.nest_of(1).is_empty(), "list item must not retain Ctn::Item in nest");
    doc.undo();
    assert!(matches!(doc.blocks[1], RichBlock::Paragraph { .. }));
    assert_eq!(doc.nest_of(1), &[Ctn::Item(0)]);

    // 输入 `5. ` 在普通段落应保留自定义起始号 5
    let mut custom = RichDoc::from_markdown("", None);
    type_chars(&mut custom, 0, "5. ");
    assert!(matches!(
        custom.blocks[0],
        RichBlock::OrderedListItem {
            indent: 0,
            number: 5,
            ..
        }
    ));

    // 2. 列表项下方已有子内容时，在非空列表项末尾按 Enter 应插入同层子内容而非抢走原有子内容
    let mut with_sub = RichDoc::from_markdown("1. 标题\n\n   既有子内容\n\n2. 下一项\n", None);
    let rt0 = with_sub.blocks[0].rich_text().unwrap().clone();
    let (l0, r0) = rt0.split_at(rt0.rendered_len());
    let inserted = with_sub.split_block_on_enter(0, l0, r0);
    assert_eq!(inserted, 1);
    assert!(matches!(with_sub.blocks[1], RichBlock::Paragraph { .. }));
    assert_eq!(with_sub.nest_of(1), &[Ctn::Item(0)]);
    assert_eq!(with_sub.nest_of(2), &[Ctn::Item(0)]);
    assert_eq!(ordered_numbers(&with_sub), [(0, 1), (0, 2)]);

    // 3. 删除带子内容的顶层第 1 项或 Delete 向上合并时，不得残留孤儿 Ctn::Item，且后续自动重排
    let mut del_doc = RichDoc::from_markdown("1. 首项\n\n   子说明\n\n2. 次项\n3. 末项\n", None);
    del_doc.delete_block(0);
    assert!(matches!(del_doc.blocks[0], RichBlock::Paragraph { .. }));
    assert!(del_doc.nest_of(0).is_empty());
    assert_eq!(ordered_numbers(&del_doc), [(0, 1), (0, 2)]);

    let mut merge_doc = RichDoc::from_markdown("正文\n\n1. 首项\n\n   子说明\n\n2. 次项\n", None);
    assert!(merge_doc.merge_next_into_block(0));
    assert_eq!(text_of(&merge_doc, 0), "正文首项");
    assert!(merge_doc.nest_of(1).is_empty());
    assert_eq!(ordered_numbers(&merge_doc), [(0, 1)]);
    let _ = doc;
}

#[test]
fn copied_video_replaces_only_the_tag_that_was_inserted() {
    let handmade = "<video src=\"C:/v/a.mp4\" width=\"300\" controls></video>";
    let mut doc = RichDoc::from_markdown(&format!("开头\n\n{handmade}\n"), None);
    let at = doc.insert_video_block(0, "C:/v/a.mp4");
    let revision = doc.revision;
    assert!(doc.replace_video_src("C:/v/a.mp4", "C:/lib/a & b.mp4"));
    assert_ne!(doc.revision, revision);
    let text = doc.to_markdown();
    assert!(text.contains("<video src=\"C:/lib/a &amp; b.mp4\" controls></video>"), "{text}");
    assert!(text.contains(handmade), "{text}");
    assert!(!doc.replace_video_src("C:/v/a.mp4", "C:/lib/b.mp4"));
    // 撤销的是整次插入，换地址不算一步
    assert!(doc.undo().is_some());
    assert!(!doc.to_markdown().contains("C:/lib/"));
    let _ = at;
}

/// 会产生硬换行的几种位置：`(只有 body 的文档, 叶子)`
fn break_places(body: &str) -> Vec<(String, LeafAddr)> {
    let leaf = LeafAddr::Block(0);
    vec![
        (format!("> [!TIP]\n> {body}"), leaf),
        (format!("> {body}"), leaf),
        (format!("- {body}"), leaf),
        (format!("1. {body}"), leaf),
        (format!("- [ ] {body}"), leaf),
        (body.to_string(), leaf),
        (format!("# {body}"), leaf),
        (format!("| h |\n| --- |\n| {body} |"), LeafAddr::TableCell { block: 0, row: Some(0), col: 0 }),
    ]
}

/// 像界面那样放光标：先露出光标处的符号，再返回新的光标位置
fn put_caret(doc: &mut RichDoc, leaf: LeafAddr, at: usize) -> usize {
    doc.sync_reveal(Some(leaf), at, None, at).1
}

fn press_shift_enter(doc: &mut RichDoc, leaf: LeafAddr, at: usize) -> usize {
    let at = put_caret(doc, leaf, at);
    let (caret, _) = doc.type_in_leaf(leaf, at..at, "\r", false, false);
    put_caret(doc, leaf, caret)
}

fn press_backspace(doc: &mut RichDoc, leaf: LeafAddr, at: usize) -> usize {
    let at = put_caret(doc, leaf, at);
    let prev = doc.leaf_rich_text(leaf).unwrap().prev_boundary(at);
    let (caret, _) = doc.type_in_leaf(leaf, prev..at, "", false, false);
    put_caret(doc, leaf, caret)
}

fn press_delete(doc: &mut RichDoc, leaf: LeafAddr, at: usize) -> usize {
    let at = put_caret(doc, leaf, at);
    let next = doc.leaf_rich_text(leaf).unwrap().next_boundary(at).unwrap();
    let (caret, _) = doc.type_in_leaf(leaf, at..next, "", false, false);
    put_caret(doc, leaf, caret)
}

fn select_and_delete(doc: &mut RichDoc, leaf: LeafAddr, range: std::ops::Range<usize>) {
    doc.clear_reveal();
    let (start, end) = doc.sync_reveal(Some(leaf), range.end, Some(leaf), range.start);
    doc.replace_in_leaf(leaf, start..end, "");
}

#[test]
fn deleting_a_hard_break_leaves_nothing_behind() {
    for body in ["甲乙", "**甲**乙", r"甲\*乙", r"C:\\乙", "`甲`乙", "[甲](u)乙", "***甲***乙"] {
        for (src, leaf) in break_places(body) {
            let doc = RichDoc::from_markdown(&src, None);
            let before = doc.to_markdown();
            let shown = doc.leaf_rendered_text(leaf);
            // 中间和末尾各换一次行
            for at in [shown.len() - "乙".len(), shown.len()] {
                let with_break = format!("{}\n{}", &shown[..at], &shown[at..]);
                let fresh = || {
                    let mut doc = RichDoc::from_markdown(&src, None);
                    press_shift_enter(&mut doc, leaf, at);
                    doc.clear_reveal();
                    assert_eq!(doc.leaf_rendered_text(leaf), with_break, "{src:?} {at}");
                    doc
                };

                let mut doc = fresh();
                let caret = press_backspace(&mut doc, leaf, at + 1);
                if body == "甲乙" {
                    assert_eq!(caret, at);
                }
                assert_eq!(doc.to_markdown(), before, "backspace {src:?} {at}");

                let mut doc = fresh();
                // 光标贴着格式末尾时会露出结尾符号，挪到符号后面、换行前面再按
                put_caret(&mut doc, leaf, at);
                let end = doc.leaf_rendered_text(leaf).find('\n').unwrap();
                press_delete(&mut doc, leaf, end);
                assert_eq!(doc.to_markdown(), before, "delete {src:?} {at}");

                // 选中后删除和剪切走同一个入口
                let mut doc = fresh();
                let with = doc.to_markdown();
                select_and_delete(&mut doc, leaf, at..at + 1);
                assert_eq!(doc.to_markdown(), before, "selection {src:?} {at}");

                doc.undo();
                assert_eq!(doc.to_markdown(), with, "undo {src:?} {at}");
                doc.redo();
                assert_eq!(doc.to_markdown(), before, "redo {src:?} {at}");
                doc.undo();
                doc.undo();
                assert_eq!(doc.to_markdown(), before, "undo the break too {src:?} {at}");
            }
        }
    }
}

#[test]
fn deleting_next_to_hidden_markers_keeps_the_formatting() {
    let leaf = LeafAddr::Block(0);
    // 光标在字后面退格；`**`、反引号、链接地址隐藏着，不能跟着没了
    for (src, at, after) in [
        ("**a**x", 2, "**a**"),
        ("**a**xy", 2, "**a**y"),
        ("`a`x", 2, "`a`"),
        ("[a](u)x", 2, "[a](u)"),
        ("**a** b", 2, "**a**b"),
        ("**a**\\\nb", 2, "**a**b"),
        ("**a *b* c**", 4, "**a *b*c**"),
    ] {
        let mut doc = RichDoc::from_markdown(src, None);
        press_backspace(&mut doc, leaf, at);
        assert_eq!(doc.to_markdown().trim_end(), after, "{src:?}");
    }
    let mut doc = RichDoc::from_markdown("xy**a**", None);
    press_delete(&mut doc, leaf, 1);
    assert_eq!(doc.to_markdown().trim_end(), "x**a**");
    // 符号露着时照样按看到的源码删：删光里面的字，两边的符号留着接着打字
    let mut doc = RichDoc::from_markdown("**a**x", None);
    press_backspace(&mut doc, leaf, 1);
    assert_eq!(doc.to_markdown().trim_end(), "****x");
}

#[test]
fn a_hard_break_at_the_edge_of_formatting_goes_outside_it() {
    let leaf = LeafAddr::Block(0);
    // (源码, 没露出符号时的光标位置, 换行后的源码)
    for (src, at, after) in [
        ("**ab**c", 2, "**ab**\\\nc"),
        ("*ab*c", 2, "*ab*\\\nc"),
        ("~~ab~~c", 2, "~~ab~~\\\nc"),
        ("==ab==c", 2, "==ab==\\\nc"),
        ("`ab`c", 2, "`ab`\\\nc"),
        ("[ab](u)c", 2, "[ab](u)\\\nc"),
        ("<u>ab</u>c", 2, "<u>ab</u>\\\nc"),
        ("***ab***c", 2, "***ab***\\\nc"),
        ("**x*ab***c", 3, "**x*ab***\\\nc"),
        ("x**ab**", 1, "x\\\n**ab**"),
        // 在里面换行，两边都还是粗体
        ("**ab**c", 1, "**a\\\nb**c"),
        ("**x*ab*y**c", 3, "**x*ab*\\\ny**c"),
    ] {
        let mut doc = RichDoc::from_markdown(src, None);
        let caret = press_shift_enter(&mut doc, leaf, at);
        assert_eq!(doc.to_markdown().trim_end(), after, "{src:?}");
        press_backspace(&mut doc, leaf, caret);
        assert_eq!(doc.to_markdown().trim_end(), src, "{src:?}");
    }
    // 光标露出符号后停在开头符号里侧、结尾符号中间
    for (src, at, after) in [("x**ab**", 3, "x\\\n**ab**"), ("**ab**c", 5, "**ab**\\\nc")] {
        let mut doc = RichDoc::from_markdown(src, None);
        put_caret(&mut doc, leaf, if src.starts_with('x') { 1 } else { 2 });
        doc.type_in_leaf(leaf, at..at, "\r", false, false);
        assert_eq!(doc.to_markdown().trim_end(), after, "{src:?}");
    }
    let cell = LeafAddr::TableCell { block: 0, row: Some(0), col: 0 };
    let mut doc = RichDoc::from_markdown("| h |\n| --- |\n| `a`**b**c |\n", None);
    press_shift_enter(&mut doc, cell, 1);
    doc.clear_reveal();
    press_shift_enter(&mut doc, cell, 3);
    assert!(doc.to_markdown().contains("| `a`<br>**b**<br>c |"), "{}", doc.to_markdown());
}

#[test]
fn a_hard_break_inside_code_splits_the_code() {
    // (代码的写法, 光标在第几个字节, 拆开后的左半, 右半)
    for (code, at, left, right) in [
        ("`abcd`", 2, "`ab`", "`cd`"),
        ("``a`bc``", 3, "``a`b``", "``c``"),
        ("``a`bc``", 2, "`` a` ``", "``bc``"),
        ("`` `ab` ``", 2, "`` `a ``", "`` b` ``"),
        ("`` a`b ``", 2, "`` a` ``", "`` b ``"),
        ("`a``b`", 2, "`` a` ``", "`` `b ``"),
        ("` a b `", 2, "` a  `", "` b `"),
        ("` ab`", 2, "` a`", "`b`"),
        ("`中文`", 3, "`中`", "`文`"),
        ("`C:\\d`", 3, "`C:\\`", "`d`"),
        ("**`abcd`**", 2, "**`ab`", "`cd`**"),
        ("[`abcd`](u)", 2, "[`ab`", "`cd`](u)"),
        ("*x **`abcd`** y*", 4, "*x **`ab`", "`cd`** y*"),
    ] {
        for (src, leaf) in break_places(&format!("甲 {code} 乙")) {
            let doc = RichDoc::from_markdown(&src, None);
            let shown = doc.leaf_rendered_text(leaf);
            let at = "甲 ".len() + at;
            let line_break = if src.starts_with(['#', '|']) { "<br>" } else { "\\\n" };
            let mut doc = RichDoc::from_markdown(&src, None);
            let before = doc.to_markdown();
            // 界面里点进代码：露出反引号后偏移会变
            let caret = press_shift_enter(&mut doc, leaf, at);
            let raw = doc.leaf_rich_text(leaf).unwrap().src().to_string();
            assert_eq!(raw, format!("甲 {left}{line_break}{right} 乙"), "{src:?}");
            let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
            assert_eq!(reread.leaf_rendered_text(leaf), format!("{}\n{}", &shown[..at], &shown[at..]), "{src:?}");
            let with = doc.to_markdown();
            press_backspace(&mut doc, leaf, caret);
            let again = RichDoc::from_markdown(&doc.to_markdown(), None);
            assert_eq!(again.leaf_rendered_text(leaf), shown, "{src:?} {:?}", doc.to_markdown());
            if !code.contains("a``b") && !code.contains("` ab`") {
                assert_eq!(doc.to_markdown(), before, "{src:?}");
            }
            doc.undo();
            assert_eq!(doc.to_markdown(), with, "{src:?}");
            doc.undo();
            assert_eq!(doc.to_markdown(), before, "undo {src:?}");

            // 选中换行后删除（符号没露出）
            let mut doc = RichDoc::from_markdown(&with, None);
            select_and_delete(&mut doc, leaf, at..at + 1);
            let again = RichDoc::from_markdown(&doc.to_markdown(), None);
            assert_eq!(again.leaf_rendered_text(leaf), shown, "selection {src:?} {:?}", doc.to_markdown());
        }
    }
    // 拆开后再删：在前一段末尾按 Delete，选中跨过换行的一段
    for (src, joined, across) in [
        ("`ab`\\\n`cd`", "`abcd`", "`ad`"),
        ("**`ab`\\\n`cd`**", "**`abcd`**", "**`ad`**"),
        ("# `ab`<br>`cd`", "# `abcd`", "# `ad`"),
    ] {
        let leaf = LeafAddr::Block(0);
        let mut doc = RichDoc::from_markdown(src, None);
        put_caret(&mut doc, leaf, 2);
        let at = doc.leaf_rendered_text(leaf).find('\n').unwrap();
        press_delete(&mut doc, leaf, at);
        assert_eq!(doc.to_markdown().trim_end(), joined, "{src:?}");
        let mut doc = RichDoc::from_markdown(src, None);
        select_and_delete(&mut doc, leaf, 1..4);
        assert_eq!(doc.to_markdown().trim_end(), across, "{src:?}");
    }
    // 单元格的代码里有转义的竖线：拆开不能多出一列，退格后回到原样
    let cell = LeafAddr::TableCell { block: 0, row: Some(0), col: 0 };
    let table = "| h | k |\n| --- | --- |\n| `a\\|bc` | z |";
    for at in 1..=3 {
        let mut doc = RichDoc::from_markdown(table, None);
        let caret = press_shift_enter(&mut doc, cell, at);
        let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
        let last = LeafAddr::TableCell { block: 0, row: Some(0), col: 1 };
        assert_eq!(reread.leaf_rendered_text(last), "z", "{:?}", doc.to_markdown());
        press_backspace(&mut doc, cell, caret);
        assert_eq!(doc.to_markdown().trim_end(), table);
    }
    // 紧挨着的两段代码：删掉中间的字、合并段落都接成一段
    let leaf = LeafAddr::Block(0);
    let mut doc = RichDoc::from_markdown("`a` `b`", None);
    press_backspace(&mut doc, leaf, 2);
    assert_eq!(doc.to_markdown().trim_end(), "`ab`");
    let mut doc = RichDoc::from_markdown("`a`\n\n`b`", None);
    doc.merge_paragraph_into_prev(1);
    assert_eq!(doc.to_markdown().trim_end(), "`ab`");
}

#[test]
fn a_hard_break_inside_a_formula_never_writes_br_into_it() {
    for (src, leaf) in break_places("x $a+b$ y") {
        let mut doc = RichDoc::from_markdown(&src, None);
        let before = doc.to_markdown();
        // 光标碰到公式就露出源码，再往里走两格
        let at = put_caret(&mut doc, leaf, 2) + 2;
        doc.type_in_leaf(leaf, at..at, "\r", false, false);
        let raw = doc.leaf_rich_text(leaf).unwrap().src();
        let expected = if src.starts_with(['#', '|']) { "x $a+b$<br> y" } else { "x $a\n+b$ y" };
        assert_eq!(raw, expected, "{src:?}");
        doc.undo();
        assert_eq!(doc.to_markdown(), before);
    }
}

#[test]
fn a_hard_break_never_breaks_links_and_other_whole_elements() {
    // 光标碰到这些元素会露出源码；停在源码里任何一处换行，元素都要保持原样
    for (whole, rest) in [
        ("[[ab|cd]]", ""),
        ("[[abcd]]", ""),
        ("<https://a.bc>", ""),
        ("<me@a.bc>", ""),
        ("[ab]", "\n\n[ab]: u"),
        ("[ab][]", "\n\n[ab]: u"),
        ("[^1]", "\n\n[^1]: n"),
        (":smile:", ""),
        ("![al](u.png)", ""),
        ("<!-- c -->", ""),
        ("<img src=\"a.png\">", ""),
        ("&amp;", ""),
        ("^ab^", ""),
    ] {
        for (open, close) in [("", ""), ("**", "**")] {
            let whole = format!("{open}{whole}{close}");
            let cases = break_places(&format!("x {}z", whole.replace('|', "\\|") + " "));
            for (src, leaf) in cases.into_iter().map(|(s, l)| (s + rest, l)) {
                let src = if src.starts_with('|') { src } else { src.replace("\\|", "|") };
                let fresh = |touch: usize| {
                    let mut doc = RichDoc::from_markdown(&src, None);
                    put_caret(&mut doc, leaf, touch);
                    doc
                };
                let before = fresh(0).to_markdown();
                let plain = fresh(0).leaf_rich_text(leaf).unwrap().src().to_string();
                let places = fresh(0).leaf_rendered_text(leaf);
                for touch in (0..=places.len()).filter(|&t| places.is_char_boundary(t)) {
                    let shown = fresh(touch).leaf_rendered_text(leaf);
                    for at in (0..=shown.len()).filter(|&a| shown.is_char_boundary(a)) {
                        let mut doc = fresh(touch);
                        doc.type_in_leaf(leaf, at..at, "\r", false, false);
                        let raw = doc.leaf_rich_text(leaf).unwrap().src().to_string();
                        let whole = &plain["x ".len()..plain.len() - " z".len()];
                        assert!(raw.contains(whole), "{src:?} {touch} {at}: {raw:?}");
                        doc.undo();
                        assert_eq!(doc.to_markdown(), before);
                    }
                }
            }
        }
    }
    // 中间换行放到链接后面，光标跟到下一行
    let leaf = LeafAddr::Block(0);
    for (src, at, expected) in [
        ("x [[ab|cdef]] y", 4, "x [[ab|cdef]]\\\n! y"),
        ("**[[abcd]]** y", 2, "**[[abcd]]**\\\n! y"),
        ("# x <https://a.bc> y", 6, "# x <https://a.bc><br>! y"),
        // 直接写在正文里的网址就是文字，从光标处断开
        ("https://a.bc/de y", 14, "https://a.bc/d\\\n!e y"),
        ("[abcd](u) y", 2, "[ab\\\n!cd](u) y"),
    ] {
        let mut doc = RichDoc::from_markdown(src, None);
        let caret = press_shift_enter(&mut doc, leaf, at);
        doc.type_in_leaf(leaf, caret..caret, "!", false, false);
        assert_eq!(doc.to_markdown().trim_end(), expected, "{src:?}");
    }
}

#[test]
fn a_hard_break_inside_a_highlight_splits_it() {
    for (body, left, right) in [("==abcd==", "==ab==", "==cd=="), ("**==abcd==**", "**==ab==", "==cd==**")] {
        for (src, leaf) in break_places(&format!("x {body} y")) {
            let mut doc = RichDoc::from_markdown(&src, None);
            let before = doc.to_markdown();
            let caret = press_shift_enter(&mut doc, leaf, 4);
            let line_break = if src.starts_with(['#', '|']) { "<br>" } else { "\\\n" };
            assert_eq!(doc.leaf_rich_text(leaf).unwrap().src(), format!("x {left}{line_break}{right} y"));
            let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
            assert_eq!(reread.leaf_rendered_text(leaf), "x ab\ncd y", "{src:?}");
            press_backspace(&mut doc, leaf, caret);
            assert_eq!(doc.to_markdown(), before);
            doc.undo();
            doc.undo();
            assert_eq!(doc.to_markdown(), before);
        }
    }
}

#[test]
fn typing_after_an_encoded_ampersand_keeps_it() {
    let leaf = LeafAddr::Block(0);
    for amp in ["&amp;", "&#38;", "&#x26;"] {
        let src = format!("AT{amp}T & b; c");
        let mut doc = RichDoc::from_markdown(&src, None);
        assert_eq!(doc.leaf_rendered_text(leaf), "AT&T & b; c");
        let at = put_caret(&mut doc, leaf, 3);
        doc.type_in_leaf(leaf, at..at, "Z", false, false);
        assert_eq!(doc.to_markdown().trim_end(), format!("AT{amp}ZT & b; c"));
        // 退格把它整个删掉
        let mut doc = RichDoc::from_markdown(&src, None);
        press_backspace(&mut doc, leaf, 3);
        assert_eq!(doc.to_markdown().trim_end(), "ATT & b; c");
    }
}

#[test]
fn the_caret_never_stops_inside_a_hard_break() {
    for (src, leaf) in break_places("甲乙") {
        for at in [3, 6] {
            let mut doc = RichDoc::from_markdown(&src, None);
            assert_eq!(press_shift_enter(&mut doc, leaf, at), at + 1, "{src:?}");
            let text = doc.leaf_rendered_text(leaf);
            assert_eq!(text, format!("{}\n{}", &"甲乙"[..at], &"甲乙"[at..]), "{src:?}");
            // 从换行后面往左一步就到上一行末尾，在那里打字留在上一行，换行还在
            let end = doc.leaf_rich_text(leaf).unwrap().prev_boundary(at + 1);
            assert_eq!(end, at);
            let end = put_caret(&mut doc, leaf, end);
            doc.type_in_leaf(leaf, end..end, "x", true, false);
            let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
            assert_eq!(reread.leaf_rendered_text(leaf), format!("{}x\n{}", &"甲乙"[..at], &"甲乙"[at..]), "{src:?}");
        }
    }
}

#[test]
fn hard_breaks_survive_saving_and_reopening() {
    // 没改过、改了别处，三种写法都原样保留
    for src in ["> [!TIP]\n> 甲\\\n> 乙\n", "> 甲\\\n> 乙\n", "甲\\\n乙\n", "甲<br>乙\n", "甲  \n乙\n"] {
        let leaf = LeafAddr::Block(0);
        let mut doc = RichDoc::from_markdown(src, None);
        assert_eq!(doc.leaf_rendered_text(leaf), "甲\n乙", "{src:?}");
        let caret = put_caret(&mut doc, leaf, 4);
        doc.type_in_leaf(leaf, caret..caret, "x", true, false);
        assert_eq!(doc.to_markdown().trim_end(), src.replace('乙', "x乙").trim_end());
        press_backspace(&mut doc, leaf, 5);
        assert_eq!(doc.to_markdown().trim_end(), src.trim_end());
        // 重新打开后再删换行，也不留下符号
        let mut doc = RichDoc::from_markdown(src, None);
        press_backspace(&mut doc, leaf, 4);
        assert_eq!(doc.to_markdown().trim_end(), src.replace("\\\n> ", "").replace("\\\n", "").replace("<br>", "").replace("  \n", "").trim_end());
    }

    // 末尾的换行（后面有没有空格、有几个）存成 `<br>`，重新打开后还能干净地删掉
    for (src, leaf) in break_places("甲") {
        for (extra, breaks) in [("", 1), (" ", 1), ("", 2)] {
            let mut doc = RichDoc::from_markdown(&src, None);
            let before = doc.to_markdown();
            let mut caret = 3;
            for _ in 0..breaks {
                caret = press_shift_enter(&mut doc, leaf, caret);
            }
            doc.type_in_leaf(leaf, caret..caret, extra, true, false);
            let saved = doc.to_markdown();
            let mut reread = RichDoc::from_markdown(&saved, None);
            assert_eq!(reread.leaf_rendered_text(leaf).trim_end_matches(' '), format!("甲{}", "\n".repeat(breaks)), "{saved:?}");
            for _ in 0..breaks {
                let end = reread.leaf_rendered_text(leaf).trim_end_matches(' ').len();
                press_backspace(&mut reread, leaf, end);
            }
            assert_eq!(reread.to_markdown().trim_end(), before.trim_end(), "{saved:?}");
        }
    }
}

#[test]
fn backslashes_the_user_typed_survive_next_to_breaks() {
    for (src, leaf) in break_places("甲") {
        // 敲 `C:\` 再换行、再删掉换行
        let mut doc = RichDoc::from_markdown(&src, None);
        let mut end = 3;
        for ch in [" ", "C", ":", "\\"] {
            let at = put_caret(&mut doc, leaf, end);
            end = doc.type_in_leaf(leaf, at..at, ch, true, false).0;
        }
        let caret = press_shift_enter(&mut doc, leaf, end);
        doc.clear_reveal();
        assert_eq!(doc.leaf_rendered_text(leaf), "甲 C:\\\n", "{src:?}");
        let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
        assert_eq!(reread.leaf_rendered_text(leaf), "甲 C:\\\n", "{src:?} {:?}", doc.to_markdown());
        press_backspace(&mut doc, leaf, caret);
        let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
        assert_eq!(reread.leaf_rendered_text(leaf), "甲 C:\\", "{src:?}");

        // 已有换行的行末敲反斜杠，以及删到反斜杠紧挨换行，反斜杠和换行都还在
        let mut doc = RichDoc::from_markdown(&src, None);
        press_shift_enter(&mut doc, leaf, 3);
        let at = put_caret(&mut doc, leaf, 3);
        let (at, _) = doc.type_in_leaf(leaf, at..at, "\\", true, false);
        assert_eq!(doc.leaf_rendered_text(leaf), "甲\\\n", "{src:?}");
        assert_eq!(at, 4);
        doc.type_in_leaf(leaf, at..at, "u", true, false);
        press_backspace(&mut doc, leaf, 5);
        let reread = RichDoc::from_markdown(&doc.to_markdown(), None);
        assert_eq!(reread.leaf_rendered_text(leaf), "甲\\\n", "{src:?} {:?}", doc.to_markdown());
    }

    // 反斜杠后面是软换行：删换行不动反斜杠
    let leaf = LeafAddr::Block(0);
    let mut doc = RichDoc::from_markdown("x\\\\\n*y*\n", None);
    press_backspace(&mut doc, leaf, 3);
    assert_eq!(doc.to_markdown(), "x\\\\*y*\n");

    // 代码里的反斜杠是文字
    let mut doc = RichDoc::from_markdown("`a\\\nb` c\n", None);
    let at = doc.leaf_rendered_text(leaf).find('b').unwrap();
    press_backspace(&mut doc, leaf, at);
    assert_eq!(doc.to_markdown(), "`a\\b` c\n");
    let mut doc = RichDoc::from_markdown("`ab` c\n", None);
    let caret = press_shift_enter(&mut doc, leaf, 1);
    assert_eq!(doc.to_markdown(), "`a`\\\n`b` c\n");
    press_backspace(&mut doc, leaf, caret);
    assert_eq!(doc.to_markdown(), "`ab` c\n");
}

#[test]
fn hard_breaks_go_away_whole_in_wider_deletions() {
    let leaf = LeafAddr::Block(0);
    for (src, _) in break_places("甲").into_iter().take(6) {
        // 选区跨到下一块：换行在选区里
        let mut doc = RichDoc::from_markdown(&format!("{src}\n\n尾巴"), None);
        press_shift_enter(&mut doc, leaf, 3);
        let with = doc.to_markdown();
        let start = DocPos { leaf, offset: 3 };
        doc.delete_across(start, DocPos { leaf: LeafAddr::Block(1), offset: 3 });
        assert_eq!(doc.to_markdown().trim_end(), src.replace('甲', "甲巴"));
        doc.undo();
        assert_eq!(doc.to_markdown(), with);

        // 退格一直按到底
        let mut doc = RichDoc::from_markdown(&src, None);
        let mut caret = press_shift_enter(&mut doc, leaf, 3);
        caret = press_shift_enter(&mut doc, leaf, caret);
        for _ in 0..3 {
            caret = press_backspace(&mut doc, leaf, caret);
        }
        assert_eq!((caret, doc.leaf_rich_text(leaf).unwrap().src()), (0, ""), "{src:?}");
    }
}

#[test]
fn turning_a_paragraph_with_a_break_into_a_heading_keeps_the_break() {
    let leaf = LeafAddr::Block(0);
    let mut doc = RichDoc::from_markdown("甲\\\n乙 `c\\\nd`\n", None);
    for ch in ["#", " "] {
        let at = put_caret(&mut doc, leaf, if ch == "#" { 0 } else { 1 });
        doc.type_in_leaf(leaf, at..at, ch, true, false);
    }
    assert!(matches!(doc.blocks[0], RichBlock::Heading { .. }));
    assert_eq!(doc.to_markdown(), "# 甲<br>乙 `c\\ d`\n");
}

#[test]
fn leaving_a_reopened_callout_drops_its_br() {
    let mut doc = RichDoc::from_markdown("> [!TIP]\n> 正文<br>\n", None);
    doc.remove_trailing_empty_line(LeafAddr::Block(0));
    assert_eq!(doc.to_markdown().trim_end(), "> [!TIP]\n> 正文");
}
