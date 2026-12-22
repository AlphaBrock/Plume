use super::*;

const DOC: &str = "---\ntitle: x\n---\n\n# Title\n\nIntro *para*.\n\n> q1\n>\n> q2\n\n- a\n- b\n  - c\n\n1. one\n2. two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn x() {}\n```\n\nText[^1]\n\n## Section\n\nBody.\n\n[^1]: note\n";

fn layout(norm: &str) -> Layout<'static> {
    Layout::parse(norm).expect("the sample round-trips")
}

fn ref_of(l: &Layout<'_>, i: usize) -> String {
    block_ref(i, &l.doc.blocks[i])
}

fn index_of(l: &Layout<'_>, norm: &str, text: &str) -> usize {
    (0..l.spans.len()).find(|&i| l.block_markdown(norm, i) == text).unwrap_or_else(|| panic!("no block `{text}`"))
}

/// 在 LF 文本上按块编辑，返回新文本
fn edit(norm: &str, edits: &[BlockEdit]) -> String {
    let src = Source::from_text(norm.to_string());
    let l = layout(&src.norm);
    let splices = block_edits_to_splices(&l, &src.norm, edits).unwrap();
    src.apply(&splices).1
}

fn by(norm: &str, text: &str) -> String {
    let l = layout(norm);
    ref_of(&l, index_of(&l, norm, text))
}

#[test]
fn sample_documents_round_trip_so_spans_are_exact() {
    let l = layout(DOC);
    assert_eq!(l.spans.len(), l.doc.blocks.len());
    assert_eq!(l.block_markdown(DOC, 0), "---\ntitle: x\n---");
    assert!(l.spans.windows(2).all(|w| w[0].end <= w[1].start));
}

#[test]
fn refs_resolve_by_position_then_by_fingerprint() {
    let l = layout(DOC);
    let body = index_of(&l, DOC, "Body.");
    let r = ref_of(&l, body);
    assert_eq!(l.resolve_ref(DOC, &r), Ok(body));

    // 用户在前面插入了一段：位置变了，指纹唯一，照样命中
    let shifted = DOC.replace("# Title\n", "# Title\n\nNew paragraph.\n");
    let l2 = layout(&shifted);
    assert_eq!(l2.resolve_ref(&shifted, &r), Ok(body + 1));

    // 目标块本身被改了：stale_ref，并附上该位置当前的内容
    let changed = DOC.replace("Body.", "Body changed.");
    let l3 = layout(&changed);
    let err = l3.resolve_ref(&changed, &r).unwrap_err();
    assert_eq!(err.code, "stale_ref");
    assert!(err.message.contains("Body changed."), "{}", err.message);

    assert_eq!(l.resolve_ref(DOC, "nonsense").unwrap_err().code, "invalid_arguments");
}

#[test]
fn duplicate_fingerprints_are_stale_when_position_moves() {
    let doc = "Same\n\nSame\n\nOther\n";
    let l = layout(doc);
    let r = ref_of(&l, 1);
    assert_eq!(l.resolve_ref(doc, &r), Ok(1));
    let moved = format!("Top\n\n{doc}");
    let l2 = layout(&moved);
    // 序号 1 现在是第一个 Same（指纹相同，按位置命中），这是预期行为；
    // 序号越界且有两个同指纹块时才报错
    let far = format!("b9~{}", r.split('~').nth(1).unwrap());
    assert_eq!(l2.resolve_ref(&moved, &far).unwrap_err().code, "stale_ref");
}

#[test]
fn replace_insert_delete_keep_other_bytes() {
    let r = by(DOC, "Body.");
    let out = edit(DOC, &[BlockEdit::Replace { r: r.clone(), markdown: "New body.\n\nSecond.\n".into() }]);
    assert_eq!(out, DOC.replace("Body.", "New body.\n\nSecond."));

    let out = edit(DOC, &[BlockEdit::InsertAfter { r: r.clone(), markdown: "After.".into() }]);
    assert_eq!(out, DOC.replace("Body.\n", "Body.\n\nAfter.\n"));

    let out = edit(DOC, &[BlockEdit::InsertBefore { r: r.clone(), markdown: "Before.".into() }]);
    assert_eq!(out, DOC.replace("Body.\n", "Before.\n\nBody.\n"));

    let out = edit(DOC, &[BlockEdit::Delete { r }]);
    assert_eq!(out, DOC.replace("Body.\n\n", ""));

    // 删除最后一块：连同前面的分隔一起删，结尾换行保留
    let last = by(DOC, "[^1]: note");
    let out = edit(DOC, &[BlockEdit::Delete { r: last }]);
    assert_eq!(out, DOC.replace("\n\n[^1]: note", ""));
}

#[test]
fn list_inserts_keep_tight_lists_tight() {
    let out = edit(DOC, &[BlockEdit::InsertAfter { r: by(DOC, "- a"), markdown: "- a2".into() }]);
    assert_eq!(out, DOC.replace("- a\n", "- a\n- a2\n"));
    // 列表最后一项之后再加一项：下一块是段落，仍按列表项之间的单换行
    let out = edit(DOC, &[BlockEdit::InsertAfter { r: by(DOC, "2. two"), markdown: "3. three".into() }]);
    assert_eq!(out, DOC.replace("2. two\n", "2. two\n3. three\n"));
    // 普通段落插在列表项后：空一行，避免懒续行并进列表项
    let out = edit(DOC, &[BlockEdit::InsertAfter { r: by(DOC, "2. two"), markdown: "Para".into() }]);
    assert_eq!(out, DOC.replace("2. two\n", "2. two\n\nPara\n"));
    let l = layout(&out);
    assert!(!l.doc.blocks[index_of(&l, &out, "Para")].is_list_item());
}

#[test]
fn quote_inserts_stay_inside_the_quote() {
    let out = edit(DOC, &[BlockEdit::InsertAfter { r: by(DOC, "> q1"), markdown: "> q1b".into() }]);
    assert_eq!(out, DOC.replace("> q1\n", "> q1\n>\n> q1b\n"));
    let out = edit(DOC, &[BlockEdit::InsertAfter { r: by(DOC, "> q2"), markdown: "> q3".into() }]);
    assert_eq!(out, DOC.replace("> q2\n", "> q2\n>\n> q3\n"));
}

#[test]
fn batch_is_atomic_and_rejects_overlaps() {
    let src = Source::from_text(DOC.to_string());
    let l = layout(DOC);
    let good = by(DOC, "Body.");
    let err = block_edits_to_splices(
        &l,
        DOC,
        &[
            BlockEdit::Replace { r: good.clone(), markdown: "X".into() },
            BlockEdit::Delete { r: "b2~00000000".into() },
        ],
    )
    .unwrap_err();
    assert_eq!(err.code, "stale_ref");
    let err = block_edits_to_splices(
        &l,
        DOC,
        &[BlockEdit::Replace { r: good.clone(), markdown: "X".into() }, BlockEdit::Delete { r: good.clone() }],
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_arguments");
    // 同一位置的两次插入按给出的顺序排
    let splices = block_edits_to_splices(
        &l,
        DOC,
        &[
            BlockEdit::InsertAfter { r: good.clone(), markdown: "One".into() },
            BlockEdit::InsertAfter { r: good, markdown: "Two".into() },
        ],
    )
    .unwrap();
    assert_eq!(src.apply(&splices).1, DOC.replace("Body.\n", "Body.\n\nOne\n\nTwo\n"));
}

#[test]
fn untouched_bytes_survive_bom_and_crlf() {
    let crlf = DOC.replace('\n', "\r\n");
    let raw = format!("\u{feff}{crlf}");
    let src = Source::from_bytes(raw.clone().into_bytes()).unwrap();
    assert!(src.has_bom() && src.is_crlf());
    assert_eq!(src.norm, DOC);
    let l = layout(&src.norm);
    let r = ref_of(&l, index_of(&l, &src.norm, "Body."));
    let splices = block_edits_to_splices(&l, &src.norm, &[BlockEdit::Replace { r, markdown: "A\nB".into() }]).unwrap();
    let (bytes, norm) = src.apply(&splices);
    let out = String::from_utf8(bytes).unwrap();
    assert_eq!(out, raw.replace("Body.", "A\r\nB"));
    assert_eq!(norm, DOC.replace("Body.", "A\nB"));
}

#[test]
fn mixed_line_endings_are_preserved_outside_the_edit() {
    let raw = "# T\r\n\r\nkeep\n\nchange me\r\n\r\ntail\n";
    let src = Source::from_text(raw.to_string());
    let splices = replace_text_splices(&src.norm, "change me", "changed", 1).unwrap();
    let (bytes, _) = src.apply(&splices);
    assert_eq!(String::from_utf8(bytes).unwrap(), "# T\r\n\r\nkeep\n\nchanged\r\n\r\ntail\n");
}

#[test]
fn replace_text_counts_matches() {
    let doc = "a x b x c\n";
    assert_eq!(replace_text_splices(doc, "x", "y", 1).unwrap_err().code, "ambiguous");
    assert_eq!(replace_text_splices(doc, "zzz", "y", 1).unwrap_err().code, "not_found");
    let s = replace_text_splices(doc, "x", "y", 2).unwrap();
    assert_eq!(Source::from_text(doc.into()).apply(&s).1, "a y b y c\n");
    assert_eq!(replace_text_splices(doc, "", "y", 1).unwrap_err().code, "invalid_arguments");
}

#[test]
fn append_to_end_or_section() {
    let l = layout(DOC);
    let s = append_splice(&l, DOC, "Appended.", None).unwrap();
    assert_eq!(Source::from_text(DOC.into()).apply(&[s]).1, format!("{}\n\nAppended.\n", DOC.trim_end()));

    // `# Title` 这一节一直到文末（`## Section` 是它的子节）
    let s = append_splice(&l, DOC, "In title.", Some("Title")).unwrap();
    assert!(Source::from_text(DOC.into()).apply(&[s]).1.ends_with("[^1]: note\n\nIn title.\n"));
    let s = append_splice(&l, DOC, "In section.", Some("## Section")).unwrap();
    assert!(Source::from_text(DOC.into()).apply(&[s]).1.ends_with("[^1]: note\n\nIn section.\n"));

    let doc = "# A\n\na\n\n# B\n\nb\n";
    let l = layout(doc);
    let s = append_splice(&l, doc, "more a", Some("a")).unwrap();
    assert_eq!(Source::from_text(doc.into()).apply(&[s]).1, "# A\n\na\n\nmore a\n\n# B\n\nb\n");
    assert_eq!(append_splice(&l, doc, "x", Some("Z")).unwrap_err().code, "not_found");

    let empty = layout("");
    let s = append_splice(&empty, "", "First", None).unwrap();
    assert_eq!(Source::from_text(String::new()).apply(&[s]).1, "First\n");
}

#[test]
fn block_matching_keeps_every_untouched_block() {
    let l = layout(DOC);
    let r = by(DOC, "Body.");
    let out = edit(DOC, &[BlockEdit::Replace { r, markdown: "Changed.".into() }]);
    let new = RichDoc::from_markdown(&out, None);
    let pairs = match_blocks(&l.doc.blocks, &new.blocks);
    assert_eq!(pairs.len(), l.doc.blocks.len() - 1);
    let summary = change_summary(&l.doc, &out);
    assert_eq!(summary["changed_count"], 1);
    assert_eq!(summary["removed_count"], 1);
    assert_eq!(summary["changed_blocks"][0]["markdown"], "Changed.");
}

#[test]
fn block_matching_aligns_big_documents_with_scattered_edits() {
    let blocks = |text: &str| RichDoc::from_markdown(text, None).blocks;
    // 首尾和中间都改过，中间部分超过做最长公共子序列的上限；夹着重复的段落
    let text = |edited: bool| -> String {
        (0..2_600)
            .map(|i| match i {
                _ if edited && (i == 1_300 || i == 1_301) => String::new(),
                _ if edited && i % 650 == 0 || i == 2_599 && edited => format!("edited {i}\n\n"),
                _ if i % 10 == 3 => "same everywhere\n\n".to_string(),
                _ => format!("paragraph {i}\n\n"),
            })
            .collect()
    };
    let (old, new) = (blocks(&text(false)), blocks(&text(true)));
    let pairs = match_blocks(&old, &new);
    // 改掉 0、650、1950、2599，删掉 1300、1301
    assert_eq!(pairs.len(), 2_600 - 6);
    assert!(pairs.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
    assert!(pairs.iter().all(|&(o, n)| {
        old[o].content_fingerprint_ignoring_id() == new[n].content_fingerprint_ignoring_id()
    }));
    // 完全不同的大文档没有锚点，当作全部改变
    let other = (0..2_600).map(|i| format!("other {i}\n\n")).collect::<String>();
    assert!(match_blocks(&old, &blocks(&other)).is_empty());
}

#[test]
fn rebuild_keeps_ids_of_untouched_blocks() {
    let doc = RichDoc::from_markdown(DOC, None);
    let (l, norm) = Layout::from_doc(doc.clone());
    assert_eq!(norm, DOC);
    let r = ref_of(&l, index_of(&l, &norm, "Body."));
    let intro = ref_of(&l, index_of(&l, &norm, "Intro *para*."));
    let splices = block_edits_to_splices(
        &l,
        &norm,
        &[
            BlockEdit::Replace { r, markdown: "Changed.".into() },
            BlockEdit::InsertBefore { r: intro, markdown: "New first.".into() },
        ],
    )
    .unwrap();
    let (rebuilt, new_norm, pairs) = rebuild(&doc, &norm, &splices);
    assert_eq!(rebuilt.to_markdown(), new_norm);
    let old_ids: std::collections::HashSet<u64> = doc.blocks.iter().map(RichBlock::id).collect();
    let kept = rebuilt.blocks.iter().filter(|b| old_ids.contains(&b.id())).count();
    assert_eq!(kept, doc.blocks.len() - 1, "every block except the replaced one keeps its id");
    assert_eq!(pairs.len(), kept);
    // 容器路径跟着新 ID 走：引用里的块还在引用里
    let q2 = rebuilt.blocks.iter().position(|b| b.to_markdown().contains("q2")).unwrap();
    assert_eq!(rebuilt.blocks[q2].id(), doc.blocks[doc.blocks.iter().position(|b| b.to_markdown().contains("q2")).unwrap()].id());
    assert!(!rebuilt.nest.get(&rebuilt.blocks[q2].id()).is_none_or(Vec::is_empty));
    let summary = change_summary_with(&doc, &rebuilt, &pairs);
    assert_eq!(summary["changed_count"], 2);
}

    #[test]
    fn deleting_a_run_of_blocks_at_the_end_works() {
        let doc = RichDoc::from_markdown("# A\n\none\n\ntwo\n\nthree\n", None);
        let (layout, norm) = Layout::from_doc_ref(&doc);
        let del = |i: usize| BlockEdit::Delete { r: block_ref(i, &doc.blocks[i]) };
        let run = |edits: &[BlockEdit]| {
            let splices = block_edits_to_splices(&layout, &norm, edits).unwrap();
            Source::from_text(norm.clone()).apply(&splices).1
        };
        assert_eq!(run(&[del(2), del(3)]), "# A\n\none\n");
        assert_eq!(run(&[del(3), del(1), del(2)]), "# A\n");
        assert_eq!(run(&[del(1), del(3)]), "# A\n\ntwo\n");
        assert_eq!(run(&[del(0), del(1), del(2), del(3)]).trim(), "");
        let keep = BlockEdit::Replace { r: block_ref(1, &doc.blocks[1]), markdown: "ONE".into() };
        assert_eq!(run(&[keep, del(2), del(3)]), "# A\n\nONE\n");
    }
