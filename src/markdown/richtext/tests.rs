use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::base::text::editor_host::BlockNode;

use crate::markdown::TableAlign;
use crate::markdown::blocks::Ctn;
use crate::markdown::inline::Atom;
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::{RichText, shift_offset};
use crate::markdown::richtext::text_util::{
    extract_video_src, next_word_in_str, prev_word_in_str, utf8_to_utf16_in, utf16_to_utf8_in,
};
use crate::markdown::richtext::{IMAGE_ATOM_LEN, InlineFormat, RichDoc};
use crate::markdown::style::AlertKind;
use crate::search::{Matcher, SearchOptions};

fn matcher(query: &str, whole_word: bool, regex: bool) -> Matcher {
    Matcher::new(query, &SearchOptions { whole_word, regex, ..Default::default() }).unwrap().unwrap()
}

fn find(query: &str) -> Matcher {
    matcher(query, false, false)
}

fn word(query: &str) -> Matcher {
    matcher(query, true, false)
}

fn regex(query: &str) -> Matcher {
    matcher(query, false, true)
}

fn replace_all(doc: &mut RichDoc, matcher: &Matcher, with: &str) -> usize {
    let hits = doc.search_with(matcher);
    doc.replace_hits(&hits, matcher, with)
}

/// 全部替换后的 Markdown。写出来再读回去，看得见的文字要和内存里的一样，也就是没有弄坏格式符号
fn replaced(src: &str, matcher: &Matcher, with: &str) -> String {
    let texts = |doc: &RichDoc| -> Vec<String> {
        doc.ordered_leaves().iter().map(|(_, addr)| doc.find_text(*addr).into_owned()).collect()
    };
    let mut doc = RichDoc::from_markdown(src, None);
    replace_all(&mut doc, matcher, with);
    let out = doc.to_markdown();
    assert_eq!(texts(&RichDoc::from_markdown(&out, None)), texts(&doc), "{out:?}");
    out.trim_end_matches('\n').to_string()
}

#[test]
fn parses_html_img_and_markdown_img_in_tables() {
    let src = r#"| 单日文件数 | 采集资源消耗 |
| --- | --- |
| <img src="https://img.example.com/img/a.png" alt="运行图" width="320" /> | ![现场运行截图](https://img.example.com/img/b.png) |"#;
    let doc = RichDoc::from_markdown(src, None);
    let RichBlock::Table { rows, .. } = &doc.blocks[0] else {
        panic!("expected table");
    };
    assert_eq!(rows.len(), 1);
    assert!(matches!(
        &rows[0][0].atoms()[0],
        Atom::Image { url, alt, width: Some(320), .. }
        if url == "https://img.example.com/img/a.png" && alt == "运行图"
    ));
    assert!(matches!(
        &rows[0][1].atoms()[0],
        Atom::Image { url, alt, .. }
        if url == "https://img.example.com/img/b.png" && alt == "现场运行截图"
    ));
    // 图片在 rendered_text 中占 3 字节 U+FFFC
    assert_eq!(rows[0][0].rendered_len(), IMAGE_ATOM_LEN);
}

#[test]
fn underscores_in_identifiers_and_urls_are_not_italicized() {
    let rt = RichText::from_markdown("file_name_2026 and https://example.com/a_b_c.png");
    assert!(rt.texts_where(|s| s.italic).is_empty());
    assert_eq!(
        rt.plain_text(),
        "file_name_2026 and https://example.com/a_b_c.png"
    );
    assert_eq!(
        rt.to_markdown(),
        "file_name_2026 and https://example.com/a_b_c.png"
    );
}

#[test]
fn undo_redo_replace_and_table_mutations_work() {
    let mut doc = RichDoc::from_markdown("# Title\n\nHello world", None);
    doc.set_cursor_snapshot(Some(LeafAddr::Block(1)), 6, 11);
    doc.replace_in_leaf(LeafAddr::Block(1), 6..11, "Plume");
    doc.set_cursor_snapshot(Some(LeafAddr::Block(1)), 12, 12);
    assert!(doc.can_undo());
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(1)), "Hello Plume");
    let undone_cursor = doc.undo().expect("undo returns saved cursor");
    assert_eq!(undone_cursor.leaf, Some(LeafAddr::Block(1)));
    assert_eq!(undone_cursor.anchor, 6);
    assert_eq!(undone_cursor.head, 11);
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(1)), "Hello world");
    let redone_cursor = doc.redo().expect("redo returns saved cursor");
    assert_eq!(redone_cursor.leaf, Some(LeafAddr::Block(1)));
    assert_eq!(redone_cursor.head, 12);
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(1)), "Hello Plume");

    let count = replace_all(&mut doc, &find("Plume"), "GPUI");
    assert_eq!(count, 1);
    assert!(doc.to_markdown().contains("Hello GPUI"));

    let tbl_idx = doc.insert_default_table(1);
    doc.table_add_row(tbl_idx);
    doc.table_insert_col(tbl_idx, usize::MAX);
    if let RichBlock::Table { headers, rows, .. } = &doc.blocks[tbl_idx] {
        assert_eq!(headers.len(), 4);
        assert_eq!(rows.len(), 3);
    } else {
        panic!("expected table");
    }
}

#[test]
fn image_markdown_handles_balanced_parens_angles_and_titles() {
    let rt = RichText::from_markdown(
        r#"![wiki](https://upload.wikimedia.org/File_(1).png "Title") and ![local](<./my folder/截图 1.png>)"#,
    );
    let imgs: Vec<String> = rt
        .atoms()
        .into_iter()
        .filter_map(|a| match a {
            Atom::Image { url, .. } => Some(url),
            _ => None,
        })
        .collect();
    assert_eq!(
        imgs,
        vec![
            "https://upload.wikimedia.org/File_(1).png",
            "./my folder/截图 1.png"
        ]
    );
}

#[test]
fn code_block_language_changes_by_id_and_undoes_cleanly() {
    let mut doc = RichDoc::from_markdown("```rust\nfn main() {}\n```", None);
    let blk_id = doc.blocks[0].id();
    doc.set_cursor_snapshot(Some(LeafAddr::Block(0)), 3, 3);
    assert!(doc.set_code_block_lang_by_id(blk_id, "python".to_string()));
    assert!(doc.to_markdown().starts_with("```python\n"));
    assert!(doc.set_code_block_lang_by_id(blk_id, "mermaid".to_string()));
    assert!(doc.blocks[0].is_mermaid());
    let cur = doc.undo().expect("undo lang change");
    assert_eq!(cur.leaf, Some(LeafAddr::Block(0)));
    assert!(doc.to_markdown().starts_with("```python\n"));
}

#[test]
fn inline_and_block_shortcuts_work_in_rich_text() {
    let mut doc = RichDoc::from_markdown("", None);
    let (caret, transformed) = doc.replace_in_leaf(LeafAddr::Block(0), 0..0, "## ");
    assert!(transformed);
    assert_eq!(caret, 0);
    assert!(matches!(doc.blocks[0], RichBlock::Heading { level: 2, .. }));

    let (caret, _) = doc.replace_in_leaf(LeafAddr::Block(0), 0..0, "Hello **Plume**");
    let rt = doc.leaf_rich_text(LeafAddr::Block(0)).unwrap();
    assert_eq!(rt.plain_text(), "Hello Plume");
    assert_eq!(caret, "Hello Plume".len());
    assert!(rt.to_markdown().contains("**Plume**"));
}

#[test]
fn rich_text_split_toggle_and_utf16_work() {
    let mut rt = RichText::from_markdown("你好 **世界** `code`");
    assert_eq!(rt.plain_text(), "你好 世界 code");
    // Toggle bold on "你好"
    rt.toggle_format(0.."你好".len(), InlineFormat::Bold);
    assert!(rt.to_markdown().starts_with("**你好**"));
    // UTF-16 roundtrip for Chinese IME
    let b = "你好 ".len();
    let shown = rt.rendered_text();
    let u16_off = utf8_to_utf16_in(&shown, b);
    assert_eq!(u16_off, 3);
    assert_eq!(utf16_to_utf8_in(&shown, u16_off), b);
}

#[test]
fn alert_blocks_parse_to_rich_alert_variant() {
    let doc = RichDoc::from_markdown("> [!TIP]\n> Hello **world**", None);
    assert!(matches!(
        &doc.blocks[0],
        RichBlock::Alert { kind: AlertKind::Tip, content, .. }
        if content.plain_text() == "Hello world"
    ));
    let md = doc.to_markdown();
    assert!(md.starts_with("> [!TIP]\n> Hello **world**"));
}

#[test]
fn word_boundaries_links_block_ops_and_multiline_paste_work() {
    let rt = RichText::from_markdown("Hello [Plume](https://example.com) 世界");
    let link = rt.link_at(8).expect("link found");
    assert_eq!(link.1, "Plume");
    assert_eq!(link.2, "https://example.com");
    assert_eq!(prev_word_in_str("hello world", 11), 6);
    assert_eq!(prev_word_in_str("hello world", 6), 0);
    assert_eq!(next_word_in_str("hello world", 0), 6);

    let mut doc = RichDoc::from_markdown("# One\n\nTwo\n\n## Three", None);
    assert_eq!(doc.block_start_line(0), 0);
    assert_eq!(doc.block_start_line(1), 2);
    assert_eq!(doc.block_start_line(2), 4);

    doc.toggle_ordered_list(1);
    assert!(matches!(doc.blocks[1], RichBlock::OrderedListItem { number: 1, .. }));

    let moved = doc.move_block_down(1);
    assert_eq!(moved, Some(2));
    let dup = doc.duplicate_block(2).unwrap();
    assert_eq!(dup, 3);
    let after_del = doc.delete_block(3);
    assert_eq!(after_del, 2);

    let (addr, _) = doc.paste_markdown_blocks(0, 0..0, "## Sub\n\n- A\n- B");
    assert!(matches!(addr, LeafAddr::Block(_)));
    assert!(doc.to_markdown().contains("- A"));
}

#[test]
fn table_sized_insert_resize_and_alignment_work() {
    let mut doc = RichDoc::from_markdown("Intro", None);
    let tbl = doc.insert_table_sized(0, 3, 4);
    if let RichBlock::Table { headers, rows, .. } = &doc.blocks[tbl] {
        assert_eq!(headers.len(), 3);
        assert_eq!(rows.len(), 3);
    } else {
        panic!("expected table");
    }
    doc.replace_in_leaf(
        LeafAddr::TableCell { block: tbl, row: None, col: 0 },
        0..0,
        "Name",
    );
    doc.replace_in_leaf(
        LeafAddr::TableCell { block: tbl, row: Some(0), col: 1 },
        0..0,
        "Val",
    );
    assert!(doc.table_resize(tbl, 5, 6));
    if let RichBlock::Table { headers, rows, .. } = &doc.blocks[tbl] {
        assert_eq!(headers.len(), 5);
        assert_eq!(rows.len(), 5);
        assert_eq!(headers[0].plain_text(), "Name");
        assert_eq!(rows[0][1].plain_text(), "Val");
    } else {
        panic!("expected resized table");
    }
    assert!(doc.table_resize(tbl, 2, 2));
    if let RichBlock::Table { headers, rows, .. } = &doc.blocks[tbl] {
        assert_eq!(headers.len(), 2);
        assert_eq!(rows.len(), 1);
        assert_eq!(headers[0].plain_text(), "Name");
        assert_eq!(rows[0][1].plain_text(), "Val");
    } else {
        panic!("expected shrunk table");
    }
    assert!(doc.table_set_cols_align(tbl, &[1], TableAlign::Center));
    assert!(doc.to_markdown().contains(":---:"));
    assert!(doc.table_set_cols_align(tbl, &[1], TableAlign::Center));
    assert!(!doc.to_markdown().contains(":---:"));
}

#[test]
fn bracket_checkbox_shortcuts_convert_paragraphs_and_bullets() {
    // 1. Direct `[]` on empty paragraph
    let mut doc = RichDoc::from_markdown("", None);
    let (c1, t1) = doc.replace_in_leaf(LeafAddr::Block(0), 0..0, "[");
    assert!(!t1);
    let (c2, t2) = doc.replace_in_leaf(LeafAddr::Block(0), c1..c1, "]");
    assert!(t2);
    assert_eq!(c2, 0);
    assert!(matches!(
        doc.blocks[0],
        RichBlock::TaskListItem { checked: false, .. }
    ));

    // 2. Fullwidth Chinese `【】`
    let mut doc_zh = RichDoc::from_markdown("", None);
    let (_, t_zh) = doc_zh.replace_in_leaf(LeafAddr::Block(0), 0..0, "【】");
    assert!(t_zh);
    assert!(matches!(
        doc_zh.blocks[0],
        RichBlock::TaskListItem { checked: false, .. }
    ));

    // 3. `[x] ` checked shortcut
    let mut doc_x = RichDoc::from_markdown("", None);
    let (_, t_x) = doc_x.replace_in_leaf(LeafAddr::Block(0), 0..0, "[x] ");
    assert!(t_x);
    assert!(matches!(
        doc_x.blocks[0],
        RichBlock::TaskListItem { checked: true, .. }
    ));

    // 4. `- ` followed by `[]` inside BulletListItem preserves indent
    let mut doc_b = RichDoc::from_markdown("", None);
    let (_, tb) = doc_b.replace_in_leaf(LeafAddr::Block(0), 0..0, "- ");
    assert!(tb);
    assert!(matches!(doc_b.blocks[0], RichBlock::BulletListItem { .. }));
    // 第一项上面没有列表项，Tab 不让缩进；这里直接把层级设成 1，只测转换时保留层级
    if let RichBlock::BulletListItem { indent, .. } = &mut doc_b.blocks[0] {
        *indent = 1;
    }
    let (_, tt) = doc_b.replace_in_leaf(LeafAddr::Block(0), 0..0, "[]");
    assert!(tt);
    assert!(matches!(
        doc_b.blocks[0],
        RichBlock::TaskListItem {
            indent: 1,
            checked: false,
            ..
        }
    ));
}

#[test]
fn alert_custom_emoji_roundtrips_cleanly() {
    let mut doc = RichDoc::from_markdown("> [!TIP] 🔥\n> Hot tip", None);
    assert!(matches!(
        &doc.blocks[0],
        RichBlock::Alert {
            kind: AlertKind::Tip,
            emoji: Some(em),
            content,
            ..
        } if em == "🔥" && content.plain_text() == "Hot tip"
    ));
    assert_eq!(doc.to_markdown(), "> [!TIP] 🔥\n> Hot tip");

    doc.set_alert_emoji(0, None);
    assert_eq!(doc.to_markdown(), "> [!TIP]\n> Hot tip");
}

#[test]
fn checked_task_item_adds_strikethrough_without_mutating_markdown() {
    let mut doc = RichDoc::from_markdown("- [x] Finish **report** today", None);
    assert_eq!(doc.to_markdown(), "- [x] Finish **report** today");
    let Some(BlockNode::Paragraph(p)) = doc.blocks[0].to_gpui_block() else {
        panic!("expected paragraph block for TaskListItem");
    };
    assert!(!p.children().is_empty());
    // 取消勾选后保留原始 Markdown 且不带额外删除线标记
    doc.set_task_checked(0, false);
    assert_eq!(doc.to_markdown(), "- [ ] Finish **report** today");
}

#[test]
fn video_html_block_extracts_src_and_roundtrips() {
    assert_eq!(
        extract_video_src(r#"<video src="C:/videos/demo.mp4" controls></video>"#).as_deref(),
        Some("C:/videos/demo.mp4")
    );
    assert_eq!(
        extract_video_src(
            r#"<video controls><source src="assets/clip.webm" type="video/webm"></video>"#
        )
        .as_deref(),
        Some("assets/clip.webm")
    );
    assert_eq!(extract_video_src("<div>hello</div>"), None);

    let mut doc = RichDoc::from_markdown("", None);
    let idx = doc.insert_video_block(0, "C:/Users/demo/videos/2026-12-01/clip.mp4");
    assert_eq!(
        doc.blocks[idx].video_src().as_deref(),
        Some("C:/Users/demo/videos/2026-12-01/clip.mp4")
    );
    let md = doc.to_markdown();
    assert_eq!(
        md,
        r#"<video src="C:/Users/demo/videos/2026-12-01/clip.mp4" controls></video>"#
    );
    let reparsed = RichDoc::from_markdown(&md, None);
    assert_eq!(
        reparsed.blocks[0].video_src().as_deref(),
        Some("C:/Users/demo/videos/2026-12-01/clip.mp4")
    );
}

#[test]
fn revealed_image_boundaries_skip_synthetic_preview_lines() {
    // 单独图片露出源码后，末尾按右方向键/Delete 返回 None（可顺滑跨到下一块），退格/左键从 ')' 退回
    let mut rt = RichText::from_markdown("![截图](a.png)");
    let src_len = "![截图](a.png)".len();
    rt.set_reveal(Some(src_len));
    assert!(rt.rendered_text().contains("\n\u{FFFC}"));
    assert_eq!(rt.next_boundary(src_len), None);
    assert_eq!(rt.prev_boundary(src_len), src_len - 1);
    assert_eq!(rt.prev_boundary(rt.rendered_text().len()), src_len - 1);
    assert!(!rt.is_synthetic_offset(src_len));
    assert!(rt.is_synthetic_offset(src_len + 1));

    // 图片后还有同行文字时，next_boundary 直接越过合成换行和预览图跳到后续正文
    let mut rt2 = RichText::from_markdown("![图](a.png) hi");
    let img_len = "![图](a.png)".len();
    rt2.set_reveal(Some(img_len));
    let next = rt2
        .next_boundary(img_len)
        .expect("should advance into trailing text");
    assert_eq!(rt2.to_src(next, false), img_len + 1);
}

#[test]
fn inserting_blocks_on_empty_paragraph_replaces_in_place_without_blank_line() {
    // 1) Alert 替换空行而不是另起一行
    let mut doc = RichDoc::from_markdown("Intro", None);
    let empty = doc.new_empty_paragraph();
    let blank = doc.insert_block_after(0, empty);
    assert_eq!(doc.blocks.len(), 2);
    let idx = doc.insert_alert_block(blank, AlertKind::Tip, "note");
    assert_eq!(idx, 1);
    assert_eq!(doc.blocks.len(), 2);
    assert!(matches!(doc.blocks[1], RichBlock::Alert { kind: AlertKind::Tip, .. }));
    assert!(doc.undo().is_some());
    assert!(matches!(&doc.blocks[1], RichBlock::Paragraph { content, .. } if content.is_empty()));

    // 2) CodeBlock / MathBlock / Table / Mermaid / Toc / Footnote / HtmlBlock 全部原地替换空段落
    let check_in_place = |insert: fn(&mut RichDoc, usize) -> usize| {
        let mut d = RichDoc::from_markdown("", None);
        let at = insert(&mut d, 0);
        assert_eq!(at, 0);
        assert_eq!(d.blocks.len(), 1);
    };
    check_in_place(|d, i| d.insert_code_block(i, "rust"));
    check_in_place(|d, i| d.insert_math_block(i));
    check_in_place(|d, i| d.insert_table_sized(i, 2, 2));
    check_in_place(|d, i| d.insert_mermaid_block(i, "pie\n    \"A\" : 1"));
    check_in_place(|d, i| d.insert_toc_block(i));
    check_in_place(|d, i| d.insert_footnote_block(i, "fn"));
    check_in_place(|d, i| d.insert_html_block(i));

    // 3) 分割线替换当前空行并在下方补一行可继续输入的空段落（上方不留空行）
    let mut hr_doc = RichDoc::from_markdown("", None);
    let para_after = hr_doc.insert_thematic_break(0);
    assert_eq!(para_after, 1);
    assert_eq!(hr_doc.blocks.len(), 2);
    assert!(matches!(hr_doc.blocks[0], RichBlock::ThematicBreak { .. }));
    assert!(matches!(&hr_doc.blocks[1], RichBlock::Paragraph { content, .. } if content.is_empty()));

    // 4) 非空段落保持原内容，把新块插在后面
    let mut non_empty = RichDoc::from_markdown("Keep me", None);
    let after = non_empty.insert_alert_block(0, AlertKind::Note, "tip");
    assert_eq!(after, 1);
    assert_eq!(non_empty.blocks.len(), 2);
    assert_eq!(non_empty.blocks[0].rich_text().unwrap().plain_text(), "Keep me");
}

#[test]
fn undo_and_adopt_preserve_container_nesting() {
    let md = "> first line\n>\n> second line";
    let mut doc = RichDoc::from_markdown(md, None);
    assert_eq!(doc.blocks.len(), 2);
    let second_id = doc.blocks[1].id();
    assert_eq!(doc.nest_of(1), &[Ctn::Quote]);

    // 模拟退出引用层后撤销，应完整恢复 nest
    doc.push_undo();
    doc.nest.remove(&second_id);
    assert!(doc.nest_of(1).is_empty());
    assert!(doc.undo().is_some());
    assert_eq!(doc.nest_of(1), &[Ctn::Quote]);
    assert!(doc.redo().is_some());
    assert!(doc.nest_of(1).is_empty());

    // adopt_content 应完整迁移新文档的 nest 与 revision
    let rebuilt = RichDoc::from_markdown(md, None);
    let prev_rev = doc.revision;
    doc.adopt_content(rebuilt);
    assert_eq!(doc.nest_of(1), &[Ctn::Quote]);
    assert_ne!(doc.revision, prev_rev);
}

#[test]
fn footnote_repeated_updates_sync_target_and_defs_revision() {
    let md = "正文引用了脚注[^1]。\n\n[^1]: 初始说明";
    let mut doc = RichDoc::from_markdown(md, None);
    let def_id = doc.find_footnote_def("1").expect("footnote 1 exists").1;
    let rev0 = doc.defs_revision;

    // 第一次更新：通过 update_footnote_by_id 把 1 → 2 并修改说明
    assert!(doc.update_footnote_by_id(def_id, "2", Some("第一次更新")));
    assert_ne!(doc.defs_revision, rev0);
    let rev1 = doc.defs_revision;
    assert_eq!(doc.blocks[0].rich_text().unwrap().src(), "正文引用了脚注[^2]。");
    assert_eq!(doc.find_footnote_def("2").unwrap().3, "第一次更新");
    assert!(doc.find_footnote_def("1").is_none());

    // 第二次更新：把 2 → note 并再次修改说明，目标区与正文引用均必须同步更新
    assert!(doc.update_footnote_by_id(def_id, "note", Some("第二次更新")));
    assert_ne!(doc.defs_revision, rev1);
    let rev2 = doc.defs_revision;
    assert_eq!(doc.blocks[0].rich_text().unwrap().src(), "正文引用了脚注[^note]。");
    assert_eq!(doc.find_footnote_def("note").unwrap().3, "第二次更新");
    assert_eq!(doc.footnote_ref_count("note"), 1);
    assert_eq!(doc.footnote_ref_locations("note"), vec![LeafAddr::Block(0)]);

    // 模拟正文行内直接把 [^note] 改为 [^ref3] 后调用 rename_footnote_label_only
    doc.blocks[0]
        .rich_text_mut()
        .unwrap()
        .rename_footnote_refs("note", "ref3");
    assert_eq!(doc.footnote_ref_count("note"), 0);
    assert!(doc.rename_footnote_label_only(def_id, "ref3"));
    assert_ne!(doc.defs_revision, rev2);
    assert_eq!(doc.find_footnote_def("ref3").unwrap().2, "ref3");

    // 插入新脚注块应立即刷新 defs_revision；撤销/重做同样刷新 defs_revision
    let rev3 = doc.defs_revision;
    let added = doc.insert_footnote_block(1, "新增脚注");
    assert_eq!(added, 2);
    assert_ne!(doc.defs_revision, rev3);
    let rev4 = doc.defs_revision;
    assert!(doc.undo().is_some());
    assert_ne!(doc.defs_revision, rev4);
}

#[test]
fn footnote_atom_at_matches_only_footnote_atoms_not_adjacent_sup() {
    let md = "质能方程 x^2^[^1] 后文\n\n[^1]: 说明文本";
    let doc = RichDoc::from_markdown(md, None);
    let rt = doc.blocks[0].rich_text().unwrap();
    let disp = rt.rendered_text();
    let atom_offsets: Vec<usize> = disp.match_indices('\u{FFFC}').map(|(i, _)| i).collect();
    assert_eq!(atom_offsets.len(), 2);
    // 第一个原子是上标 `^2^`，不能误判为脚注
    assert!(rt.footnote_atom_at(atom_offsets[0]).is_none());
    // 第二个原子才是脚注 `[^1]`
    assert_eq!(
        rt.footnote_atom_at(atom_offsets[1]),
        Some((atom_offsets[1]..atom_offsets[1] + 3, "1".to_string()))
    );
    // 脚注右侧偏移不在原子范围内
    assert!(rt.footnote_atom_at(atom_offsets[1] + 3).is_none());
}

#[test]
fn unicode_case_fold_search_replace_and_block_safety_and_fence_roundtrip() {
    // `İ` (2B -> 3B) 与 `ẞ` (3B -> 2B) 同行长度抵消但内部偏移变化：search/replace_all 不得 panic
    let mut doc = RichDoc::from_markdown("İ foo ẞ bar foo\n", None);
    let hits = doc.search_with(&find("foo"));
    assert_eq!(hits.iter().map(|h| h.byte_range.clone()).collect::<Vec<_>>(), vec![3..6, 15..18]);
    assert_eq!(replace_all(&mut doc, &find("foo"), "baz"), 2);
    assert_eq!(doc.to_markdown(), "İ baz ẞ bar baz\n");

    // 对表格与代码块执行列表切换不得清空块内容
    let mut tbl_doc = RichDoc::from_markdown("| A | B |\n| - | - |\n| 1 | 2 |\n\n```rust\nfn x() {}\n```\n", None);
    tbl_doc.toggle_bullet_list(0);
    assert!(matches!(tbl_doc.blocks[0], RichBlock::Table { .. }));
    tbl_doc.toggle_ordered_list(1);
    assert!(matches!(tbl_doc.blocks[1], RichBlock::CodeBlock { .. }));

    // 同时包含 ``` 和 ~~~ 的代码块必须动态升级围栏长度，往返不截断
    let mut code_doc = RichDoc::from_markdown("", None);
    code_doc.blocks = vec![RichBlock::CodeBlock {
        id: 1,
        lang: "md".into(),
        code: "```\nfoo\n```\n~~~\nbar\n~~~".into(),
    }];
    let serialized = code_doc.to_markdown();
    assert!(
        serialized.starts_with("````md\n") || serialized.starts_with("~~~~md\n"),
        "expected 4-char fence, got:\n{serialized}"
    );
    let reparsed = RichDoc::from_markdown(&serialized, None);
    assert_eq!(reparsed.blocks.len(), 1);
    assert!(matches!(&reparsed.blocks[0], RichBlock::CodeBlock { code, .. } if code.contains("~~~")));

    // 引用块内嵌多级列表往返不丢缩进
    let quoted_list = "> - outer\n>   - inner\n";
    let mut ql_doc = RichDoc::from_markdown(quoted_list, None);
    ql_doc.blocks[1].rich_text_mut().unwrap().insert_str(5, "!");
    let out = ql_doc.to_markdown();
    let ql_reparsed = RichDoc::from_markdown(&out, None);
    assert_eq!(ql_reparsed.blocks[0].list_indent(), Some(0));
    assert_eq!(ql_reparsed.blocks[1].list_indent(), Some(1));

    // 粘贴含嵌套引用的 Markdown 保留 nest 归属
    let mut paste_doc = RichDoc::from_markdown("top\n", None);
    let _ = paste_doc.paste_markdown_blocks(0, 3..3, "> quoted\n>\n> - item\n");
    let pasted_md = paste_doc.to_markdown();
    assert!(pasted_md.contains("> - item"), "got:\n{pasted_md}");
}

#[test]
fn ordered_list_multiline_items_keep_line_breaks_before_and_after_click() {
    let md = "1. 第一项标题\n   第一项续行说明内容，用于验证软换行与缩进对齐。\n2. 第二项标题\n第二项无缩进续行说明内容，用于验证点击聚焦不重排。\n";
    let mut doc = RichDoc::from_markdown(md, None);
    assert_eq!(doc.blocks.len(), 2);

    // 未点击（非聚焦）态下即必须保留软换行，不得合并为空格导致与 Typora 排版不一致
    let expected0 = "第一项标题\n第一项续行说明内容，用于验证软换行与缩进对齐。";
    let expected1 = "第二项标题\n第二项无缩进续行说明内容，用于验证点击聚焦不重排。";
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(0)), expected0);
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(1)), expected1);

    // 单击第 1 项首行与续行、再切换到第 2 项、再清焦：两项渲染文本全程不变，零重刷新跳动
    let click_line1 = "第一项".len();
    let (a1, h1) = doc.sync_reveal(Some(LeafAddr::Block(0)), click_line1, None, click_line1);
    assert_eq!((a1, h1), (click_line1, click_line1));
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(0)), expected0);

    let click_line2 = "第一项标题\n第一项续行".len();
    let (a2, h2) = doc.sync_reveal(Some(LeafAddr::Block(0)), click_line2, None, click_line2);
    assert_eq!((a2, h2), (click_line2, click_line2));
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(0)), expected0);

    doc.sync_reveal(Some(LeafAddr::Block(1)), 0, None, 0);
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(0)), expected0);
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(1)), expected1);

    doc.clear_reveal();
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(0)), expected0);
    assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(1)), expected1);

    // 未修改时逐字节无损往返；编辑续行后仍保留正确缩进与换行结构
    assert_eq!(doc.to_markdown(), md);
    let end0 = doc.leaf_rendered_text(LeafAddr::Block(0)).len();
    doc.replace_in_leaf(LeafAddr::Block(0), end0..end0, "（已验证）");
    assert_eq!(
        doc.to_markdown(),
        "1. 第一项标题\n   第一项续行说明内容，用于验证软换行与缩进对齐。（已验证）\n2. 第二项标题\n第二项无缩进续行说明内容，用于验证点击聚焦不重排。\n"
    );
}

#[test]
fn block_fingerprint_and_cow_undo_share_unchanged_blocks() {
    // 1. content_fingerprint 必须对任意字段变化与长度边界敏感
    let a = RichBlock::CodeBlock {
        id: 7,
        lang: "ab".into(),
        code: "c".into(),
    };
    let b = RichBlock::CodeBlock {
        id: 7,
        lang: "a".into(),
        code: "bc".into(),
    };
    assert_ne!(
        a.content_fingerprint(),
        b.content_fingerprint(),
        "length-prefixed fields must not collide"
    );
    let mut c = a.clone();
    assert_eq!(a.content_fingerprint(), c.content_fingerprint());
    if let RichBlock::CodeBlock { id, .. } = &mut c {
        *id = 8;
    }
    assert_ne!(a.content_fingerprint(), c.content_fingerprint());

    // 2. 20 块文档仅编辑第 1 块并多次推入撤销快照：相邻快照间 19 个未改动的块必须通过 Arc 指针共享
    let mut md = String::new();
    for i in 0..20 {
        md.push_str(&format!("Paragraph number {i} with sample text.\n\n"));
    }
    let mut doc = RichDoc::from_markdown(&md, None);
    assert_eq!(doc.blocks.len(), 20);

    doc.replace_in_leaf(LeafAddr::Block(0), 0..0, "Edit1 ");
    doc.replace_in_leaf(LeafAddr::Block(0), 0..0, "Edit2 ");
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(
        doc.undo_shared_block_count(),
        19,
        "19 untouched blocks must share the exact same Arc<RichBlock> across snapshots"
    );

    // 3. 连续撤销与重做必须精准还原内容与结构，且未改动块在原样写回时保持 pristine
    assert!(doc.undo().is_some());
    assert!(doc.leaf_rendered_text(LeafAddr::Block(0)).starts_with("Edit1 "));
    assert!(doc.undo().is_some());
    assert_eq!(doc.to_markdown(), md, "undoing back to pristine must round-trip byte-identically");
    assert!(doc.redo().is_some());
    assert!(doc.redo().is_some());
    assert!(doc.leaf_rendered_text(LeafAddr::Block(0)).starts_with("Edit2 Edit1 "));
}

#[test]
fn replace_image_url_replaces_local_placeholder_including_spaces_and_preserves_other_images() {
    let local_placeholder = "C:/Users/Jack Chen/Pictures/Plume/2026/12/07/paste-001.png";
    let remote_url = "https://cdn.example.com/img/paste-001.png";
    let mut doc = RichDoc::from_markdown("", None);
    if let Some(rt) = doc.leaf_rich_text_mut(LeafAddr::Block(0)) {
        rt.insert_str(0, "before ");
        let pos = rt.rendered_text().len();
        rt.insert_image(pos, "shot".to_string(), local_placeholder.to_string());
        let pos2 = rt.rendered_text().len();
        rt.insert_str(pos2, " middle ");
        let pos3 = rt.rendered_text().len();
        rt.insert_image(pos3, "keep".to_string(), "https://keep.example.com/a.png".to_string());
    }
    assert!(doc.to_markdown().contains(local_placeholder));
    assert!(doc.replace_image_url(local_placeholder, remote_url, &mut []));
    let md = doc.to_markdown();
    assert!(md.contains(&format!("![shot]({remote_url})")), "got: {md}");
    assert!(md.contains("![keep](https://keep.example.com/a.png)"), "got: {md}");
    assert!(!md.contains(local_placeholder), "placeholder should be gone: {md}");
    assert!(!doc.replace_image_url(local_placeholder, remote_url, &mut []));
}

#[test]
fn caret_stays_put_when_an_image_address_changes_length() {
    let (old, new) = ("C:/Users/me/Pictures/Plume/2026/12/23/paste-1.png", "https://i.example/1.png");
    let md = format!(
        "甲![a]({old})乙![b]({old})丙\n\n| h |\n| --- |\n| x![c]({old})y |\n\n<p>\n<img src=\"{old}\">尾\n</p>\n"
    );
    let mut doc = RichDoc::from_markdown(&md, None);
    let text_at = |doc: &RichDoc, leaf: LeafAddr| match leaf {
        LeafAddr::Block(i) if doc.leaf_rich_text(leaf).is_none() => doc.blocks[i].raw_text().unwrap().to_string(),
        _ => doc.leaf_rich_text(leaf).unwrap().src().to_string(),
    };
    let cell = LeafAddr::TableCell { block: 1, row: Some(0), col: 0 };
    // 每个位置后面的那个字，换完地址后还应该是它
    let spots = [(LeafAddr::Block(0), '乙'), (LeafAddr::Block(0), '丙'), (cell, 'y'), (LeafAddr::Block(2), '尾')];
    let mut marks = spots.map(|(leaf, ch)| (leaf, text_at(&doc, leaf).find(ch).unwrap()));
    if let Some(rt) = doc.leaf_rich_text_mut(LeafAddr::Block(0)) {
        rt.set_reveal(Some(marks[1].1));
    }
    assert!(doc.replace_image_url(old, new, &mut marks));
    for ((leaf, at), (_, ch)) in marks.into_iter().zip(spots) {
        assert!(text_at(&doc, leaf)[at..].starts_with(ch), "{leaf:?} {ch}");
    }
    assert_eq!(doc.leaf_rich_text(LeafAddr::Block(0)).unwrap().reveal_offset(), Some(marks[1].1));
    assert_eq!(doc.to_markdown(), md.replace(old, new));
    assert_eq!(doc.image_urls(), [new; 4]);
}

#[test]
fn offsets_inside_a_replaced_piece_stay_inside_it() {
    let edits = [(2..10, 3), (20..24, 9)];
    let moved = [0, 2, 4, 9, 10, 15, 20, 22, 24, 30].map(|at| shift_offset(at, &edits));
    assert_eq!(moved, [0, 2, 4, 5, 5, 10, 15, 17, 24, 30]);
}

#[test]
fn source_position_and_block_index_round_trip_across_blocks() {
    let md = "# Title\n\nParagraph line 1\n\n```rust\nlet a = 1;\nlet b = 2;\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\nFinal paragraph\n";
    let doc = RichDoc::from_markdown(md, None);
    // 代码块内第 2 行 (`let b = 2;`)
    let code_idx = doc
        .blocks
        .iter()
        .position(|b| matches!(b, RichBlock::CodeBlock { .. }))
        .unwrap();
    let (code_line, code_col, _) = doc.source_position_for_leaf(
        LeafAddr::Block(code_idx),
        "let a = 1;\nlet ".len(),
    );
    let out = doc.to_markdown();
    let lines: Vec<&str> = out.split('\n').collect();
    assert_eq!(lines[code_line], "let b = 2;");
    assert_eq!(code_col, 4);
    assert_eq!(doc.block_index_for_source_line(code_line), code_idx);

    // 表格数据行 (`| 1 | 2 |`)
    let table_idx = doc
        .blocks
        .iter()
        .position(|b| matches!(b, RichBlock::Table { .. }))
        .unwrap();
    let (tbl_line, _, _) = doc.source_position_for_leaf(
        LeafAddr::TableCell {
            block: table_idx,
            row: Some(0),
            col: 1,
        },
        0,
    );
    assert_eq!(lines[tbl_line], "| 1 | 2 |");
    assert_eq!(doc.block_index_for_source_line(tbl_line), table_idx);

    // 末尾段落
    let last_idx = doc.blocks.len() - 1;
    let (last_line, _, _) = doc.source_position_for_leaf(LeafAddr::Block(last_idx), 0);
    assert_eq!(lines[last_line], "Final paragraph");
    assert_eq!(doc.block_index_for_source_line(last_line), last_idx);
}

#[test]
fn source_sync_preserves_markdown_prefixes_table_columns_block_progress_and_reverse_roundtrip() {
    let md = concat!(
        "## Section **Alpha**\n\n",
        "> - [x] Finish report\n\n",
        "```rust\n",
        "line0\n",
        "line1\n",
        "line2\n",
        "line3\n",
        "```\n\n",
        "| Col1 | Col2 | Col3 |\n",
        "| --- | --- | --- |\n",
        "| left | mid value | right |\n",
        "| a\\|b | second | end |\n\n",
        "### Tail Heading\n",
    );
    let doc = RichDoc::from_markdown(md, None);
    let emitted = doc.to_markdown();
    let lines: Vec<&str> = emitted.split('\n').collect();

    // 1. 标题前缀 `## ` 计入列号，且双向反查还原到同一字符
    let h_idx = 0;
    let h_disp = "Section ".len();
    let h_sync = doc.emit_with_source_sync(LeafAddr::Block(h_idx), h_disp, None);
    assert_eq!(lines[h_sync.line], "## Section **Alpha**");
    assert_eq!(
        &lines[h_sync.line][..h_sync.col],
        "## Section ",
        "heading col should include `## ` prefix"
    );
    let (rev_addr, rev_off) = doc.wysiwyg_target_for_source_position(h_sync.line, h_sync.col);
    assert_eq!(rev_addr, LeafAddr::Block(h_idx));
    assert_eq!(rev_off, h_disp);

    // 2. 引用内任务列表 `> - [x] ` 前缀计入列号并精确往返
    let task_idx = doc
        .blocks
        .iter()
        .position(|b| matches!(b, RichBlock::TaskListItem { .. }))
        .unwrap();
    let task_disp = "Finish ".len();
    let task_sync = doc.emit_with_source_sync(LeafAddr::Block(task_idx), task_disp, None);
    assert_eq!(lines[task_sync.line], "> - [x] Finish report");
    assert_eq!(&lines[task_sync.line][..task_sync.col], "> - [x] Finish ");
    let (rev_task_addr, rev_task_off) =
        doc.wysiwyg_target_for_source_position(task_sync.line, task_sync.col);
    assert_eq!(rev_task_addr, LeafAddr::Block(task_idx));
    assert_eq!(rev_task_off, task_disp);

    // 3. 多行代码块在无光标滚动阅读态按 block_progress 插值落到内部行，并给出准确 block_lines 区间
    let code_idx = doc
        .blocks
        .iter()
        .position(|b| matches!(b, RichBlock::CodeBlock { .. }))
        .unwrap();
    let code_mid = doc.emit_with_source_sync(LeafAddr::Block(code_idx), 0, Some(0.5));
    assert_eq!(code_mid.block_lines.len(), 6); // ``` + 4 lines + ```
    assert!(
        code_mid.line > code_mid.block_lines.start && code_mid.line < code_mid.block_lines.end,
        "mid progress should land inside code block: {:?}",
        code_mid.line
    );

    // 4. 表格单元格精确列与单元格内偏移映射（含转义管道符 `a\|b`）
    let tbl_idx = doc
        .blocks
        .iter()
        .position(|b| matches!(b, RichBlock::Table { .. }))
        .unwrap();
    let tbl_addr = LeafAddr::TableCell {
        block: tbl_idx,
        row: Some(0),
        col: 1,
    };
    let tbl_sync = doc.emit_with_source_sync(tbl_addr, "mid ".len(), None);
    assert_eq!(lines[tbl_sync.line], "| left | mid value | right |");
    assert_eq!(&lines[tbl_sync.line][..tbl_sync.col], "| left | mid ");
    let (rev_tbl_addr, rev_tbl_off) =
        doc.wysiwyg_target_for_source_position(tbl_sync.line, tbl_sync.col);
    assert_eq!(rev_tbl_addr, tbl_addr);
    assert_eq!(rev_tbl_off, "mid ".len());

    // 含 `\|` 的第 2 行第 1 列（`second`）不能被转义管道符错位
    let esc_addr = LeafAddr::TableCell {
        block: tbl_idx,
        row: Some(1),
        col: 1,
    };
    let esc_sync = doc.emit_with_source_sync(esc_addr, 0, None);
    assert_eq!(lines[esc_sync.line], "| a\\|b | second | end |");
    assert_eq!(&lines[esc_sync.line][..esc_sync.col], "| a\\|b | ");
    let (rev_esc_addr, rev_esc_off) =
        doc.wysiwyg_target_for_source_position(esc_sync.line, esc_sync.col);
    assert_eq!(rev_esc_addr, esc_addr);
    assert_eq!(rev_esc_off, 0);

    // 5. 全篇标题行索引准确对应源码行号
    assert_eq!(h_sync.heading_lines.len(), 2);
    assert_eq!(lines[h_sync.heading_lines[0].1], "## Section **Alpha**");
    assert_eq!(lines[h_sync.heading_lines[1].1], "### Tail Heading");
}

#[test]
fn cached_text_facts_follow_source_edits() {
    let mut rt = RichText::from_markdown("see [^a] and [^ A ] but not [^a]: def");
    assert_eq!(rt.count_footnote_refs("a"), 2);
    assert!(rt.facts().has_ref && !rt.facts().has_async);
    let before = RichBlock::Paragraph { id: 1, content: rt.clone() }.content_fingerprint();
    // 改了源码：缓存的派生信息和块指纹都要跟着变
    rt.append(RichText::from_markdown(" ![i](p.png) [^a]"));
    assert_eq!(rt.count_footnote_refs("A"), 3);
    assert!(rt.facts().has_async && rt.facts().has_image_hint);
    let after = RichBlock::Paragraph { id: 1, content: rt.clone() }.content_fingerprint();
    assert_ne!(before, after);
    // 内容相同的文本指纹相同，与缓存是否已经算过无关
    let fresh = RichText::from_markdown(rt.src());
    assert_eq!(after, RichBlock::Paragraph { id: 1, content: fresh }.content_fingerprint());
}

#[test]
fn footnote_ref_index_matches_per_label_scan() {
    let src = "Intro[^a] and [^B] and [^a] again.\n\n| h[^b] | x |\n| --- | --- |\n| [^A] | [^c] |\n\n- item [^c]\n\n[^a]: Def a [^b]\n[^b]: Def b\n[^c]: Def c\n";
    let doc = RichDoc::from_markdown(src, None);
    let index = doc.footnote_ref_index();
    for label in ["a", "b", "c", "A", "missing"] {
        let expected = doc.footnote_ref_locations(label);
        let got = index
            .get(&label.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default();
        assert_eq!(got, expected, "label {label}");
    }
    assert_eq!(index.get("a").map(Vec::len), Some(2));
    assert!(!index.contains_key("missing"));
}

#[test]
fn released_inline_views_rebuild_on_demand_and_keep_window() {
    let mut doc = RichDoc::from_markdown("# T\n\nA **b** c\n\n| x | *y* |\n| --- | --- |\n| 1 | 2 |\n\nTail [l](u)\n", None);
    let before: Vec<String> = doc
        .ordered_leaves()
        .iter()
        .map(|(_, addr)| doc.leaf_rich_text(*addr).unwrap().rendered_text())
        .collect();
    // 保留第 0 块，其余（段落、表格 4 格、尾段）都已建过解析结果
    assert_eq!(doc.release_inline_views(|i| i == 0), 6);
    assert_eq!(doc.release_inline_views(|_| false), 1);
    assert_eq!(doc.release_inline_views(|_| false), 0);
    let after: Vec<String> = doc
        .ordered_leaves()
        .iter()
        .map(|(_, addr)| doc.leaf_rich_text(*addr).unwrap().rendered_text())
        .collect();
    assert_eq!(before, after);
    // 记撤销快照（快照副本不带解析结果）不影响正文的解析缓存
    doc.push_undo();
    assert_eq!(doc.release_inline_views(|_| false), 7);
}

#[test]
fn search_keeps_leading_and_trailing_spaces_in_the_query() {
    let doc = RichDoc::from_markdown("ab c\n\nab\n\nx ab c y\n", None);
    assert_eq!(doc.search_with(&find("ab")).len(), 3);
    // 带空格的查询只命中真的带空格的位置
    assert_eq!(doc.search_with(&find("ab ")).len(), 2);
    assert_eq!(doc.search_with(&find(" ab ")).len(), 1);
    }

#[test]
fn whole_word_search_and_replace() {
    let mut doc = RichDoc::from_markdown("cat concat Cat_x cats\n\n(cat) aaa aa\n", None);
    assert_eq!(doc.search_with(&find("cat")).len(), 5);
    let hits = doc.search_with(&word("cat"));
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].byte_range, 0..3);
    // 前一处不是整词时不吞掉后面的整词命中
    assert_eq!(doc.search_with(&word("aa")).len(), 1);
    assert_eq!(replace_all(&mut doc, &word("cat"), "dog"), 2);
    assert_eq!(doc.to_markdown(), "dog concat Cat_x cats\n\n(dog) aaa aa\n");
}


/// 列表项里写 ```lang 回车：代码块挂到同层上一项下，保存再读回来结构不变
#[test]
fn fence_in_list_item_becomes_code_block_under_previous_item() {
    fn convert(src: &str, idx: usize, lang: &str, code: &str) -> (RichDoc, String) {
        let mut doc = RichDoc::from_markdown(src, None);
        assert!(doc.fence_into_code_block(idx, lang.to_string()), "{src:?}");
        if let RichBlock::CodeBlock { code: c, .. } = &mut doc.blocks[idx] {
            *c = code.to_string();
        }
        let md = doc.to_markdown();
        (doc, md)
    }
    let shape = |doc: &RichDoc| -> Vec<String> {
        (0..doc.blocks.len())
            .map(|i| {
                let kind = match &doc.blocks[i] {
                    RichBlock::CodeBlock { lang, code, .. } => format!("code({lang}:{code})"),
                    RichBlock::OrderedListItem { indent, number, content, .. } => {
                        format!("ol{indent}#{number}({})", content.rendered_text())
                    }
                    RichBlock::BulletListItem { indent, content, .. } => {
                        format!("ul{indent}({})", content.rendered_text())
                    }
                    RichBlock::Paragraph { content, .. } => format!("p({})", content.rendered_text()),
                    other => format!("{other:?}"),
                };
                format!("{kind}{:?}", doc.nest_of(i))
            })
            .collect()
    };

    // 有序列表：第二项换成挂在第一项下的代码块，第三项编号顺延成 2
    // 编辑器里那一项的文字就是 ```rust（这里用占位文字起手：真写进 Markdown 的话未闭合围栏会吞掉后面的项）
    let (doc, md) = convert("1. a\n2. x\n3. c\n", 1, "rust", "let x = 1;");
    assert_eq!(shape(&doc), ["ol0#1(a)[]", "code(rust:let x = 1;)[Item(0)]", "ol0#2(c)[]"]);
    assert_eq!(shape(&RichDoc::from_markdown(&md, None)), shape(&doc), "{md:?}");

    // 无序子列表：挂到同层的 b 下
    let (doc, md) = convert("- a\n  - b\n  - x\n- d\n", 2, "", "y");
    assert_eq!(shape(&RichDoc::from_markdown(&md, None)), shape(&doc), "{md:?}");
    assert!(matches!(doc.blocks[2], RichBlock::CodeBlock { .. }));
    assert_eq!(doc.nest_of(2), [Ctn::Item(1)]);

    // 列表第一项前面没有可挂的项：变成列表外的代码块
    let (doc, md) = convert("- x\n- b\n", 0, "", "z");
    assert!(doc.nest_of(0).is_empty());
    assert_eq!(shape(&RichDoc::from_markdown(&md, None)), shape(&doc), "{md:?}");

    // 普通段落照旧原地变代码块
    let (doc, _) = convert("text\n\nfoo\n", 1, "py", "");
    assert!(matches!(doc.blocks[1], RichBlock::CodeBlock { .. }));
}

#[test]
fn stats_cache_hits_across_reparse_with_new_block_ids() {
    // 源码模式每次重新解析都换一批块 ID：字数统计缓存按不含 ID 的内容指纹存，内容没变就整篇命中
    let md = "# 标题\n\n第一段 some words\n\n- 列表项\n\n```rust\nfn a() {}\n```\n";
    let first = RichDoc::from_markdown(md, None);
    let second = RichDoc::from_markdown(md, None);
    assert_ne!(first.blocks[0].id(), second.blocks[0].id());
    for (a, b) in first.blocks.iter().zip(&second.blocks) {
        assert_eq!(a.content_fingerprint_ignoring_id(), b.content_fingerprint_ignoring_id());
        assert_ne!(a.content_fingerprint(), b.content_fingerprint());
    }
    let mut cache = HashMap::new();
    let cold = first.stats_with(&mut cache);
    let entries = cache.len();
    let warm = second.stats_with(&mut cache);
    assert_eq!((cold.words, cold.chars, cold.lines), (warm.words, warm.chars, warm.lines));
    assert_eq!(cache.len(), entries);
}

/// 重新打开后每块的种类、层级、容器和文字，用来核对保存结果和内存里的文档是不是一回事
fn shape(doc: &RichDoc) -> Vec<String> {
    doc.blocks
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let kind = format!("{b:?}");
            let kind = kind.split([' ', '{']).next().unwrap_or_default();
            let text = b.rich_text().map_or_else(
                || b.raw_text().cloned().unwrap_or_default(),
                |rt| rt.src().to_string(),
            );
            format!("{kind} {:?} {:?} {text}", b.list_indent(), doc.nest_of(i))
        })
        .collect()
}

fn assert_reopens_same(doc: &RichDoc, what: &str) {
    let md = doc.to_markdown();
    let reopened = RichDoc::from_markdown(&md, None);
    assert_eq!(shape(&reopened), shape(doc), "{what}: {md:?}");
}

const MESSY: &str = "Setext\n===\n\n* a\n* b\n   + c\n\n\nPara __bold__\n\n| a|b |\n|:-|-|\n|1|2|\n";

#[test]
fn undo_after_whole_document_replacement_keeps_original_bytes() {
    let edited = MESSY.replace("Para", "PARA");
    let mut doc = RichDoc::from_markdown(MESSY, None);
    doc.replace_from_markdown(&edited);
    doc.undo();
    assert_eq!(doc.to_markdown(), MESSY);
    doc.redo();
    assert_eq!(doc.to_markdown(), edited);
    doc.undo();
    assert_eq!(doc.to_markdown(), MESSY);

    // 源码模式、AI 编辑走的是 adopt_content
    let mut doc = RichDoc::from_markdown(MESSY, None);
    doc.push_undo();
    doc.adopt_content(RichDoc::from_markdown(&edited, None));
    doc.undo();
    assert_eq!(doc.to_markdown(), MESSY);
}

#[test]
fn ai_edits_share_the_original_text_of_untouched_blocks_between_undo_steps() {
    use crate::agent::doc_ops::match_blocks;
    let original = format!("{MESSY}\n{}", (0..40).map(|i| format!("Line {i}  \nwrapped *{i}*\n\n")).collect::<String>());
    let mut doc = RichDoc::from_markdown(&original, None);
    let mut versions = vec![original];
    for step in 0..12 {
        // 轮流在中间插入、改中间一段、在末尾追加
        let last = versions.last().unwrap();
        let next = match step % 3 {
            0 => last.replacen("Line 20", &format!("New {step}\n\nLine 20"), 1),
            1 => last.replacen("Line 10", &format!("Line 10 edit {step}"), 1),
            _ => format!("{last}Tail {step}\n\n"),
        };
        let mut rebuilt = RichDoc::from_markdown(&next, None);
        let pairs = match_blocks(&doc.blocks, &rebuilt.blocks);
        rebuilt.reuse_block_ids(&doc, &pairs);
        let known: HashSet<_> = doc.source.origins.iter().map(Arc::as_ptr).collect();
        let fresh = rebuilt.source.origins.iter().filter(|o| !known.contains(&Arc::as_ptr(o))).count();
        assert!(fresh <= 2, "step {step}: {fresh} blocks stored again");
        doc.push_undo();
        doc.adopt_content(rebuilt);
        assert_eq!(doc.to_markdown(), next);
        versions.push(next);
    }
    for version in versions.iter().rev().skip(1) {
        doc.undo();
        assert_eq!(&doc.to_markdown(), version);
    }
    for version in &versions[1..] {
        doc.redo();
        assert_eq!(&doc.to_markdown(), version);
    }
}

#[test]
fn unclosed_leading_rule_does_not_flatten_the_document() {
    let body = "\n- a\n- b\n\n> q\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [ ] t\n";
    let expected = shape(&RichDoc::from_markdown(&format!("***\n{body}"), None));
    for fence in ["---", "+++"] {
        let src = format!("{fence}\n{body}");
        let doc = RichDoc::from_markdown(&src, None);
        assert_eq!(shape(&doc)[1..], expected[1..], "{fence}");
        assert_eq!(doc.to_markdown(), src);
    }
}

#[test]
fn frontmatter_check_agrees_with_the_parser() {
    use crate::markdown::blocks::{block_options, has_frontmatter};
    use markdown::mdast::Node;
    let mut cases = Vec::new();
    for open in ["---", "+++", "--- ", "---\t", "----", "--", " ---", "---x", "\u{feff}---"] {
        for middle in ["", "a: 1\n", "a: 1\n\n# c\n", "- x\n", "----\n", " ---\n", "+++x\n"] {
            for close in ["---", "---\n", "--- \t\n\ntext", "+++\n", "----\n", "--- x\n", "---\u{a0}\n", "", "text\n"] {
                let lf = format!("{open}\n{middle}{close}");
                cases.push(lf.replace('\n', "\r\n"));
                cases.push(lf);
            }
        }
        cases.push(open.to_string());
    }
    for src in cases {
        let root = markdown::to_mdast(&src, &block_options()).unwrap();
        let parsed = matches!(root.children().unwrap().first(), Some(Node::Yaml(_) | Node::Toml(_)));
        assert_eq!(has_frontmatter(&src), parsed, "{src:?}");
    }
}

#[test]
fn restructuring_a_middle_list_item_keeps_its_children_as_list_items() {
    let sources = [
        "- p\n  - q\n    - r\n",
        "- p\n  - q\n    - r\n      - s\n    - t\n  - u\n- v\n",
        "1. p\n   1. q\n      1. r\n",
        "- p\n  1. q\n     - r\n",
        "> - p\n>   - q\n>     - r\n",
    ];
    type Op = fn(&mut RichDoc, usize);
    let ops: [(&str, Op); 6] = [
        ("heading", |d, i| d.set_heading_level(i, 2)),
        ("paragraph", |d, i| d.set_heading_level(i, 0)),
        ("quote", |d, i| d.toggle_blockquote(i)),
        ("bullet", |d, i| d.toggle_bullet_list(i)),
        ("task", |d, i| d.toggle_task_list(i)),
        ("delete", |d, i| {
            d.delete_block(i);
        }),
    ];
    for src in sources {
        for (name, op) in ops {
            for i in 0..2 {
                let mut doc = RichDoc::from_markdown(src, None);
                op(&mut doc, i);
                assert_reopens_same(&doc, &format!("{name} {i} of {src:?}"));
            }
        }
    }
}

#[test]
fn unquoting_inside_a_list_item_does_not_merge_into_the_item() {
    for (src, i) in [("1. x\n2. y\n   > q\n3. z\n", 2), ("- y\n  > q\n", 1), ("# h\npara\n", 0), ("para\n# h\n", 1)] {
        let mut doc = RichDoc::from_markdown(src, None);
        assert_eq!(doc.to_markdown(), src);
        if doc.blocks[i].rich_text().unwrap().src() == "q" {
            doc.toggle_blockquote(i);
        } else {
            doc.set_heading_level(i, 0);
        }
        assert_reopens_same(&doc, src);
    }
}

#[test]
fn literal_hashes_at_the_start_of_a_heading_survive() {
    for (src, text) in [
        ("# #1 foo\n", "#1 foo"),
        ("## # foo\n", "# foo"),
        ("# C# lang\n", "C# lang"),
        ("#  foo ##  \n", "foo"),
        ("# foo#\n", "foo#"),
        ("# foo \\#\n", "foo \\#"),
        ("#\n", ""),
        ("## ##\n", ""),
        ("> # #1 q\n>\n> x\n", "#1 q"),
        ("a #\n===\n", "a #"),
    ] {
        let mut doc = RichDoc::from_markdown(src, None);
        assert_eq!(doc.blocks[0].rich_text().unwrap().src(), text, "{src:?}");
        assert_eq!(doc.to_markdown(), src);
        let len = doc.leaf_rendered_text(LeafAddr::Block(0)).len();
        doc.replace_in_leaf(LeafAddr::Block(0), len..len, "x");
        assert_reopens_same(&doc, src);
    }
}

#[test]
fn table_cells_keep_backslashes_next_to_pipes() {
    let cell = |row, col| LeafAddr::TableCell { block: 0, row: Some(row), col };
    for typed in ["a|b", "a\\|b", "a\\\\|b", "\\", "\\\\"] {
        let mut doc = RichDoc::from_markdown("| h | k |\n|---|---|\n| c | d |\n", None);
        doc.replace_in_leaf(cell(0, 0), 0..1, typed);
        let reopened = RichDoc::from_markdown(&doc.to_markdown(), None);
        assert_eq!(reopened.leaf_rendered_text(cell(0, 1)), "d", "{typed:?}");
        assert_eq!(reopened.leaf_rendered_text(cell(0, 0)), doc.leaf_rendered_text(cell(0, 0)), "{typed:?}");
    }
}

#[test]
fn an_empty_task_item_is_still_a_task_after_reopening() {
    for src in ["- [ ] \n", "- [ ]\n- [x]\n- [x] done\n", "- a\n  - [ ]\n"] {
        let doc = RichDoc::from_markdown(src, None);
        assert!(matches!(doc.blocks.last(), Some(RichBlock::TaskListItem { .. })), "{src:?} {:?}", doc.blocks);
        assert_eq!(doc.to_markdown(), src);
        assert_eq!(doc.regenerate_all().matches("- [").count(), src.matches("- [").count());
    }
    // 转义过的方括号仍是文字
    let doc = RichDoc::from_markdown("- \\[ ]\n", None);
    assert!(matches!(doc.blocks[0], RichBlock::BulletListItem { .. }), "{:?}", doc.blocks);
}

#[test]
fn an_escape_at_the_start_of_a_block_stays_escaped() {
    for (src, shown) in [
        ("\\[link](http://x)\n", "[link](http://x)"),
        ("\\*a* b\n", "*a* b"),
        ("> \\[l](u)\n", "[l](u)"),
        ("- \\*a*\n", "*a*"),
        ("\\\\x\n", "\\x"),
        ("a\\\n===\n", "a\\"),
    ] {
        let doc = RichDoc::from_markdown(src, None);
        assert_eq!(doc.leaf_rendered_text(LeafAddr::Block(0)), shown, "{src:?}");
        assert_eq!(doc.to_markdown(), src);
        assert_reopens_same(&RichDoc::from_markdown(&doc.regenerate_all(), None), src);
    }
}

#[test]
fn replacing_keeps_the_format_around_the_match() {
    // 命中正好是整段格式的内容
    assert_eq!(replaced("**foo**\n", &find("foo"), "bar"), "**bar**");
    assert_eq!(replaced("[foo](https://a.b) x\n", &find("foo"), "bar"), "[bar](https://a.b) x");
    assert_eq!(replaced("***foo*** `foo` ~~foo~~ ==foo==\n", &find("foo"), "bar"), "***bar*** `bar` ~~bar~~ ==bar==");
    assert_eq!(replaced("x **a foo b** y\n", &find("foo"), "bar"), "x **a bar b** y");
    // 命中跨出格式：切断的部分补上符号
    assert_eq!(replaced("x a **b** c\n", &find("a b"), "Y"), "x Y c");
    assert_eq!(replaced("x a **b c** d\n", &find("a b"), "Y"), "x Y **c** d");
    assert_eq!(replaced("x **a b** c d\n", &find("b c"), "Y"), "x **a** Y d");
    assert_eq!(replaced("x a [b c](u) d\n", &find("a b"), "Y"), "x Y [c](u) d");
    assert_eq!(replaced("a **b c** d\n", &regex("a b|c d"), "Y"), "Y Y");
    // 双链的文件名不能从中间断开，这一处不换
    assert_eq!(replaced("see [[My Note]] now\n", &find("see My"), "Y"), "see [[My Note]] now");
    // 换空：内容没了的格式不留空符号，剩下的空白不留在符号里侧
    assert_eq!(replaced("x **foo** y\n", &find("foo"), ""), "x  y");
    assert_eq!(replaced("x [foo](u) y\n", &find("foo"), ""), "x  y");
    assert_eq!(replaced("x **a foo** y\n", &find("foo"), ""), "x **a**  y");
    assert_eq!(replaced("x **foo a** y\n", &find("foo"), ""), "x  **a** y");
    assert_eq!(replaced("x **foo** y\n", &find("foo"), " bar "), "x  **bar**  y");
}

#[test]
fn regex_replacement_in_rich_text_carries_groups_with_their_format() {
    assert_eq!(replaced("**foo** bar\n", &regex(r"(\w+) (\w+)"), "$2 $1"), "bar **foo**");
    assert_eq!(replaced("**foo bar**\n", &regex(r"(\w+) (\w+)"), "$2 $1"), "**bar foo**");
    assert_eq!(replaced("a ![pic](p.png) [b](u) c\n", &regex("^(.+)$"), "<$1>"), "<a ![pic](p.png) [b](u) c>");
    assert_eq!(replaced("use `a*b*c` now\n", &regex(r"(a\S+)"), "$1!"), "use `a*b*c!` now");
    assert_eq!(replaced("| a | **x** b |\n| --- | --- |\n| 1 | 2 |\n", &regex("(x) (b)"), "$2 $1"),
        "| a | b **x** |\n| --- | --- |\n| 1 | 2 |");
    // 换行按所在位置写，表格和标题不会断开
    assert_eq!(replaced("a,b\n", &regex(","), r"\n"), "a\\\nb");
    assert_eq!(replaced("# a,b\n", &regex(","), r"\n"), "# a<br>b");
    assert_eq!(replaced("| a,b |\n| --- |\n", &regex(","), r"\n"), "| a<br>b |\n| --- |");
    assert_eq!(replaced("```\na,b\n```\n", &regex(","), r"\n"), "```\na\nb\n```");
    assert_eq!(replaced("| a |\n| --- |\n", &find("a"), "x|y"), "| x\\|y |\n| --- |");
}

#[test]
fn regex_search_in_rich_text() {
    let count = |src: &str, query: &str| RichDoc::from_markdown(src, None).search_with(&regex(query)).len();
    // 每块各自匹配，不跨块；代码块里 `^` `$` 按行
    assert_eq!(count("foo\n\nbar\n", "^."), 2);
    assert_eq!(count("foo\n\nbar\n", r"foo\s+bar"), 0);
    assert_eq!(count("```\nab\nac\n\nb\n```\n", "^a.$"), 2);
    assert_eq!(count("a **b** c\n", "a b c"), 1);
    assert_eq!(count("abc\n\nd\n", "x*"), 0);
    // 图片、公式只是占位字符，单独碰上不算命中，`\W+` 之类的替换不会把它们删掉
    assert_eq!(count("a ![p](p.png) b $x$ c\n", r"\W+"), 0);
    assert_eq!(count("a ![p](p.png) b\n", "^.+$"), 1);
}

#[test]
fn find_text_is_what_is_shown() {
    // 纯文字走捷径不解析，结果要和解析出来的一样
    for src in [
        "", "plain text", "1. a", "1) a", "a - b", "www.a.com/b?c", "中文，标点。（括号）", "a  b", "50% off; \"x\" 'y'",
        "a **b** c", "a\\*b", "&amp; b", ":smile: x", "==h==", "- a", " a", "a ", "a\nb", "a\u{a0}b", "http://a.b x", "a@b.c",
    ] {
        let rt = RichText::from_markdown(src);
        assert_eq!(rt.hidden_text(), rt.rendered_text(), "{src:?}");
    }
}

#[test]
fn hits_do_not_depend_on_the_caret() {
    let mut doc = RichDoc::from_markdown("**foo** x [foo](https://foo.com)\n\nfoo\n", None);
    let hits = doc.search_with(&find("foo"));
    assert_eq!(hits.iter().map(|h| h.byte_range.clone()).collect::<Vec<_>>(), vec![0..3, 6..9, 0..3]);
    let ranges = vec![0..3, 6..9];
    assert_eq!(doc.shown_hit_ranges(LeafAddr::Block(0), ranges.clone()), ranges);
    // 光标在粗体、链接里露出了符号和地址
    for (at, shown) in [(1, vec![2..5, 10..13]), (7, vec![0..3, 7..10])] {
        doc.clear_reveal();
        doc.sync_reveal(Some(LeafAddr::Block(0)), at, None, at);
        assert_eq!(doc.search_with(&find("foo")), hits);
        let moved = doc.shown_hit_ranges(LeafAddr::Block(0), ranges.clone());
        assert_eq!(moved, shown);
        let text = doc.leaf_rendered_text(LeafAddr::Block(0));
        assert!(moved.iter().all(|r| &text[r.clone()] == "foo"), "{text}");
    }
    assert_eq!(doc.replace_hits(&hits, &find("foo"), "bar"), 3);
    assert_eq!(doc.to_markdown(), "**bar** x [bar](https://foo.com)\n\nbar\n");
}

#[test]
fn replace_all_is_one_undo_step() {
    let src = "a **a** a\n\n| a |\n| --- |\n| a |\n\n```\na\n```\n";
    let mut doc = RichDoc::from_markdown(src, None);
    // 换进去的文字又符合查询，只换一遍
    assert_eq!(replace_all(&mut doc, &find("a"), "aa"), 6);
    assert_eq!(doc.to_markdown(), "aa **aa** aa\n\n| aa |\n| --- |\n| aa |\n\n```\naa\n```\n");
    doc.undo().unwrap();
    assert_eq!(doc.to_markdown(), src);
    assert!(doc.undo().is_none());
    // 什么都没换时不记撤销
    assert_eq!(replace_all(&mut doc, &find("zzz"), "a"), 0);
    assert!(doc.undo().is_none());
}

#[test]
fn a_link_under_the_caret_covers_its_revealed_address() {
    let src = "| a |\n| --- |\n| 看 [文档](https://a.b/c) 吧 |\n";
    let mut doc = RichDoc::from_markdown(src, None);
    let addr = LeafAddr::TableCell { block: 0, row: Some(0), col: 0 };
    let shown = |doc: &RichDoc, at: usize| {
        let range = doc.leaf_rich_text(addr).unwrap().link_shown_range(at)?;
        Some(doc.leaf_rendered_text(addr)[range].to_string())
    };
    assert_eq!(shown(&doc, "看 文".len()).as_deref(), Some("文档"));
    assert_eq!(shown(&doc, 0), None);
    let caret = "看 [文".len();
    doc.sync_reveal(Some(addr), "看 文".len(), None, "看 文".len());
    assert_eq!(shown(&doc, caret).as_deref(), Some("[文档](https://a.b/c)"));
}
