//! 撤销分组与跨块选区。

use crate::markdown::richtext::{DocPos, InlineFormat, LeafAddr, RichBlock, RichDoc};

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
    assert_eq!(doc.replace_all("a.com", "b.org"), 1);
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
    assert!(doc.table_remove_row(0, 0));
    assert!(doc.table_remove_col(0, 0));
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
