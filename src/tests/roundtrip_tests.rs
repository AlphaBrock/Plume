//! 保存不能改坏原文：没改动的内容逐字节写回，改过的块重新生成时不丢语义。

use std::path::{Path, PathBuf};

use crate::storage::fileio;
use crate::markdown::TableAlign;
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, RichText};

/// 编辑器以前会改坏的写法都放在这里。
const STRESS: &str = r#"# 往返测试

普通段落，含 **粗体**、*斜体*、`代码`、~~删除线~~ 和 [带标题的链接](https://example.com "标题")。

转义字符：\*不是斜体\*，以及 \# 不是标题，2 \* 3 \* 4，路径 C:\Users\demo。

硬换行用反斜杠\
第二行，用 br<br>第三行，行尾两个空格
第四行。

嵌套强调：**粗体里有 *斜体* 文字**，链接里有 [**粗体链接**](https://a.com)。

- 列表项第一行
  续行（同一个列表项）
- 第二项

* 星号列表
+ 加号列表

1. 有序项
   - 三空格缩进的子项
2. 第二个有序项

   ```bash
   echo 在列表里的代码块
   ```

| 列 A | 列 B |
| :--- | --- |
| `a\|b` | 普通 \| 竖线 |
| 第一行<br>第二行 | x |

<div align="center">
  <img src="logo.png" alt="logo" style="width:40%">
</div>

<!-- 注释 -->

> 引用第一段
>
> - 引用里的列表
> ```js
> let a = 1;
> ```

标题二
------

$$
E = mc^2
$$

``含 ` 反引号的代码`` 和 [文字][ref]、<https://example.com>、脚注[^1]。

[^1]: 脚注内容。

[ref]: https://example.com



"#;

fn round_trip(text: &str) -> String {
    RichDoc::from_markdown(text, None).to_markdown()
}

#[test]
fn unedited_stress_document_is_unchanged() {
    assert_eq!(round_trip(STRESS), STRESS);
}

#[test]
fn unedited_edge_documents_are_unchanged() {
    for text in [
        "",
        "\n",
        "\n\n\n",
        "# 只有标题",
        "\n\n# 开头有空行\n\n\n段落\n\n\n",
        "---\ntitle: x\n---\n正文\n",
        "```\n没有闭合的代码块\n",
        "- a\n- b\n\n\n- c\n",
    ] {
        assert_eq!(round_trip(text), text, "{text:?}");
    }
}

/// 仓库里所有 Markdown 文件与内置示例文档：按字节读入、解析、写出、按原格式编码，必须和原文件完全一致。
#[test]
fn repository_markdown_files_are_unchanged() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_markdown(root, &mut files);
    assert!(!files.is_empty(), "expected at least one markdown file in repository");
    for path in files {
        let bytes = std::fs::read(&path).unwrap();
        let Ok((text, format)) = fileio::decode(bytes.clone()) else {
            continue;
        };
        // 混用 CRLF 和 LF 的文件会统一成一种换行，不在逐字节比较的范围内
        let lf_only = !text.contains('\r');
        let mixed = bytes.windows(2).any(|w| w == b"\r\n")
            && bytes.iter().enumerate().any(|(i, &b)| b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'));
        if !lf_only || mixed {
            continue;
        }
        let out = fileio::encode(&round_trip(&text), format);
        assert!(out == bytes, "{} changed after open and save", path.display());
    }
}

fn collect_markdown(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(
                name.as_str(),
                ".git" | ".claude" | "venv" | ".venv" | "node_modules" | "target" | "build" | "dist" | "vendor" | "__pycache__"
            ) {
                collect_markdown(&path, out);
            }
        } else if name.ends_with(".md") && entry.metadata().is_ok_and(|m| m.len() < 4 << 20) {
            out.push(path);
        }
    }
}

fn paragraph_index(doc: &RichDoc, starts_with: &str) -> usize {
    doc.blocks
        .iter()
        .position(|b| {
            matches!(b, RichBlock::Paragraph { content, .. } if content.plain_text().starts_with(starts_with))
        })
        .unwrap_or_else(|| {
            let texts: Vec<String> = doc.blocks.iter().map(|b| format!("{b:?} => {:?}", b.searchable_text())).collect();
            panic!("no paragraph starting with {starts_with:?}: {texts:?}")
        })
}

#[test]
fn editing_one_block_leaves_the_rest_unchanged() {
    let mut doc = RichDoc::from_markdown(STRESS, None);
    let idx = paragraph_index(&doc, "嵌套强调");
    if let Some(rt) = doc.blocks[idx].rich_text_mut() {
        let end = rt.rendered_len();
        rt.insert_str(end, "追加");
    }
    let out = doc.to_markdown();
    let expected = STRESS.replace(
        "[**粗体链接**](https://a.com)。\n",
        "[**粗体链接**](https://a.com)。追加\n",
    );
    assert_eq!(out, expected);
}

#[test]
fn undo_back_to_original_is_unchanged() {
    let mut doc = RichDoc::from_markdown(STRESS, None);
    let idx = paragraph_index(&doc, "普通段落");
    doc.push_undo();
    *doc.blocks[idx].rich_text_mut().unwrap() = RichText::plain("改掉");
    assert_ne!(doc.to_markdown(), STRESS);
    doc.undo();
    assert_eq!(doc.to_markdown(), STRESS);
}

#[test]
fn inserted_and_deleted_blocks_keep_neighbours_verbatim() {
    let mut doc = RichDoc::from_markdown("# 标题\n\n段落 \\*一\\*\n\n\n段落二\n", None);
    let p = doc.new_empty_paragraph();
    doc.insert_block_after(0, p);
    if let Some(rt) = doc.blocks[1].rich_text_mut() {
        rt.insert_str(0, "新段落");
    }
    assert_eq!(doc.to_markdown(), "# 标题\n\n新段落\n\n段落 \\*一\\*\n\n\n段落二\n");
    doc.blocks.remove(1);
    doc.blocks.remove(1);
    assert_eq!(doc.to_markdown(), "# 标题\n\n段落二\n");
}

#[test]
fn source_mode_round_trip_keeps_text() {
    // 源码模式切回所见即所得：重新解析后的原文划分要一起换上
    let mut doc = RichDoc::from_markdown("# 旧\n", None);
    doc.adopt_content(RichDoc::from_markdown(STRESS, None));
    assert_eq!(doc.to_markdown(), STRESS);
}

#[test]
fn block_start_line_matches_output() {
    let doc = RichDoc::from_markdown(STRESS, None);
    let out = doc.to_markdown();
    let lines: Vec<&str> = out.split('\n').collect();
    let idx = paragraph_index(&doc, "嵌套强调");
    assert!(lines[doc.block_start_line(idx)].starts_with("嵌套强调"));
}

#[test]
fn replace_all_changes_only_visible_text() {
    let src = "看 [example 站点](https://example.com) 和 **Example** 加粗，`example` 代码。\n\n```\nexample\n```\n";
    let mut doc = RichDoc::from_markdown(src, None);
    let matcher = crate::search::Matcher::new("example", &Default::default()).unwrap().unwrap();
    let hits = doc.search_with(&matcher);
    assert_eq!(doc.replace_hits(&hits, &matcher, "样例"), hits.len());
    assert_eq!(
        doc.to_markdown(),
        "看 [样例 站点](https://example.com) 和 **样例** 加粗，`样例` 代码。\n\n```\n样例\n```\n"
    );
    // 整次替换一步撤销
    doc.undo();
    assert_eq!(doc.to_markdown(), src);
}

// ---------- 用 pulldown-cmark 对照：改过一块后语义有没有变 ----------

fn html_of(markdown: &str) -> String {
    use pulldown_cmark::{Options, Parser, html};
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM;
    let mut out = String::new();
    html::push_html(&mut out, Parser::new_ext(markdown, options));
    normalize_html(&out)
}

/// 同义写法统一（<b> 与 <strong>、<br> 各种写法），<pre> 外的空白合并，便于比较。
fn normalize_html(html: &str) -> String {
    let mut s = html.to_string();
    for (from, to) in [
        ("<br>", "<br />"),
        ("<br/>", "<br />"),
        ("<b>", "<strong>"),
        ("</b>", "</strong>"),
        ("<i>", "<em>"),
        ("</i>", "</em>"),
        ("<s>", "<del>"),
        ("</s>", "</del>"),
    ] {
        s = s.replace(from, to);
    }
    let mut out = String::with_capacity(s.len());
    let mut in_pre = false;
    let mut last_space = false;
    let mut rest = s.as_str();
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("<pre") {
            in_pre = true;
        } else if rest.starts_with("</pre>") {
            in_pre = false;
        }
        if !in_pre && c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
        rest = &rest[c.len_utf8()..];
    }
    out.replace(" <", "<").replace("> ", ">")
}

/// 逐块假装改过（内容不变、但不再写原文而是重新生成），和原文的 HTML 对比，语义不能变。
/// 覆盖压力样例和仓库里所有 Markdown 文件，失败时打印是哪一块。
#[test]
fn editing_any_block_keeps_document_meaning() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_markdown(root, &mut files);
    let mut docs: Vec<(String, String)> = vec![("STRESS".into(), STRESS.into())];
    for path in files {
        if let Ok((text, _)) = fileio::read(&path) {
            docs.push((path.display().to_string(), text));
        }
    }
    let (mut checked, mut changed) = (0usize, 0usize);
    for (name, text) in &docs {
        let doc = RichDoc::from_markdown(text, None);
        let base = html_of(text);
        for idx in 0..doc.blocks.len() {
            let Some((out, original)) = doc.regenerate_block(idx) else {
                continue;
            };
            if out == *text {
                continue;
            }
            checked += 1;
            if html_of(&out) != base {
                changed += 1;
                let kind = format!("{:?}", doc.blocks[idx]);
                let kind = kind.split([' ', '{']).next().unwrap_or("").to_string();
                let snippet: String = original.chars().take(90).collect();
                println!("{name} #{idx} {kind}: {snippet:?}");
            }
        }
    }
    assert!(checked > 0);
    assert_eq!(changed, 0, "{changed} of {checked} re-serialized blocks changed meaning");
}

// ---------- 改过的块重新生成 ----------

fn model(doc: &RichDoc) -> Vec<RichBlock> {
    doc.blocks.iter().map(RichBlock::without_id).collect()
}

/// 忽略原文全部重新生成，再读回来，内容必须和第一次读到的一样。
fn assert_regenerates(name: &str, text: &str) {
    let first = RichDoc::from_markdown(text, None);
    let regenerated = first.regenerate_all();
    let second = RichDoc::from_markdown(&regenerated, None);
    let (a, b) = (model(&first), model(&second));
    if a != b {
        let at = a
            .iter()
            .zip(&b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        panic!(
            "{name}: block {at} changed after regenerating\nbefore: {:?}\nafter:  {:?}\nblocks: {} -> {}",
            a.get(at),
            b.get(at),
            a.len(),
            b.len()
        );
    }
}

#[test]
fn stress_document_regenerates_without_loss() {
    assert_regenerates("stress", STRESS);
}

#[test]
fn repository_markdown_files_regenerate_without_loss() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_markdown(root, &mut files);
    for path in files {
        let Ok((text, _)) = fileio::read(&path) else {
            continue;
        };
        assert_regenerates(&path.display().to_string(), &text);
    }
}

/// 改动某个段落（在末尾加字），返回保存结果和重新读回的文档。
fn edit_paragraph(text: &str, starts_with: &str) -> (String, RichDoc) {
    let mut doc = RichDoc::from_markdown(text, None);
    let idx = paragraph_index(&doc, starts_with);
    let rt = doc.blocks[idx].rich_text_mut().unwrap();
    let end = rt.rendered_len();
    rt.insert_str(end, "改");
    let out = doc.to_markdown();
    let reread = RichDoc::from_markdown(&out, None);
    (out, reread)
}

fn code_texts(block: &RichBlock) -> Vec<String> {
    block
        .rich_text()
        .map(|rt| rt.texts_where(|s| s.code && !s.marker))
        .unwrap_or_default()
}

#[test]
fn edited_paragraph_keeps_escapes() {
    let (out, reread) = edit_paragraph(
        "转义：\\*不是斜体\\*，\\# 号，2 * 3，C:\\Users\\demo\n",
        "转义",
    );
    assert_eq!(out, "转义：\\*不是斜体\\*，\\# 号，2 * 3，C:\\Users\\demo改\n");
    let RichBlock::Paragraph { content, .. } = &reread.blocks[0] else {
        panic!()
    };
    assert!(content.texts_where(|s| s.italic).is_empty(), "no italic after re-reading");
}

#[test]
fn backslash_before_letters_is_kept() {
    let rt = RichText::from_markdown("路径 C:\\Users\\demo 和 a\\b");
    assert_eq!(rt.plain_text(), "路径 C:\\Users\\demo 和 a\\b");
}

#[test]
fn escaped_line_starts_stay_text() {
    for (src, start) in [
        ("\\# 不是标题\n", "# 不是"),
        ("\\- 不是列表\n", "- 不是"),
        ("1\\. 不是列表\n", "1. 不是"),
        ("\\> 不是引用\n", "> 不是"),
    ] {
        let (out, reread) = edit_paragraph(src, start);
        assert!(
            matches!(&reread.blocks[0], RichBlock::Paragraph { .. }),
            "{src:?} -> {out:?}"
        );
    }
}

#[test]
fn edited_constructs_the_parser_does_not_know_stay_as_written() {
    let src = "见 [文字][ref]、<kbd>K</kbd>、<https://x.com/a_b>、脚注[^1]、$x_{i}^*$ 和 \\*星\\*\n";
    let (out, _) = edit_paragraph(src, "见");
    assert_eq!(
        out,
        "见 [文字][ref]、<kbd>K</kbd>、<https://x.com/a_b>、脚注[^1]、$x_{i}^*$ 和 \\*星\\*改\n"
    );
}

#[test]
fn edited_table_keeps_pipes_and_line_breaks() {
    let src = "| A | B |\n| :--- | --- |\n| `a\\|b` | 普通 \\| 竖线 |\n| 第一行<br>第二行 | x |\n";
    let mut doc = RichDoc::from_markdown(src, None);
    let RichBlock::Table { rows, .. } = &mut doc.blocks[0] else {
        panic!()
    };
    let cell = &mut rows[1][1];
    let end = cell.rendered_len();
    cell.insert_str(end, "改");
    let out = doc.to_markdown();
    assert_eq!(
        out,
        "| A | B |\n| :--- | --- |\n| `a\\|b` | 普通 \\| 竖线 |\n| 第一行<br>第二行 | x改 |\n"
    );
    let reread = RichDoc::from_markdown(&out, None);
    let RichBlock::Table {
        rows, alignments, ..
    } = &reread.blocks[0]
    else {
        panic!()
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1].plain_text(), "普通 | 竖线");
    assert_eq!(alignments[0], TableAlign::Left);
    assert_eq!(alignments[1], TableAlign::None);
}

#[test]
fn edited_code_spans_with_backticks_read_back() {
    let (out, reread) = edit_paragraph("代码 ``a ` b`` 和 `` `x` ``\n", "代码");
    assert_eq!(out, "代码 ``a ` b`` 和 `` `x` ``改\n");
    assert_eq!(code_texts(&reread.blocks[0]), ["a ` b", "`x`"]);
}

#[test]
fn edited_hard_breaks_stay_hard() {
    let (out, reread) = edit_paragraph("一\\\n二<br>三  \n四\n五\n", "一");
    // 三种硬换行原样写回；软换行与硬换行在编辑区均按换行显示（不随聚焦切换跳动）
    assert_eq!(out, "一\\\n二<br>三  \n四\n五改\n");
    let RichBlock::Paragraph { content, .. } = &reread.blocks[0] else {
        panic!()
    };
    assert_eq!(content.rendered_text(), "一\n二\n三\n四\n五改");
}

#[test]
fn trailing_hard_break_is_written_as_br() {
    let mut doc = RichDoc::from_markdown("段落\n", None);
    let end = doc.leaf_rendered_text(LeafAddr::Block(0)).len();
    doc.type_in_leaf(LeafAddr::Block(0), end..end, "\r", false, false);
    assert_eq!(doc.to_markdown(), "段落<br>\n");
}

#[test]
fn edited_link_title_and_img_attributes_are_kept() {
    let src = "链接 [文字](https://a.com \"标题\") 图 ![图](a.png \"图题\") <img src=\"b.png\" alt=\"b\" style=\"width:40%\" />\n";
    let (out, _) = edit_paragraph(src, "链接");
    assert_eq!(
        out,
        "链接 [文字](https://a.com \"标题\") 图 ![图](a.png \"图题\") <img src=\"b.png\" alt=\"b\" style=\"width:40%\" />改\n"
    );
}

#[test]
fn changed_img_src_keeps_other_attributes() {
    let mut doc = RichDoc::from_markdown("<img src=\"a.png\" alt=\"x\" style=\"width:40%\">\n", None);
    let rt = doc.blocks[0].rich_text_mut().unwrap();
    rt.update_image(0, "新".into(), "b.png".into());
    assert_eq!(
        doc.to_markdown(),
        "<img src=\"b.png\" alt=\"新\" style=\"width:40%\">\n"
    );
}

#[test]
fn edited_nested_item_under_ordered_list_stays_nested() {
    let src = "1. 有序项\n   - 子项\n2. 第二项\n";
    let mut doc = RichDoc::from_markdown(src, None);
    if let RichBlock::BulletListItem { content, .. } = &mut doc.blocks[1] {
        let end = content.rendered_len();
        content.insert_str(end, "改");
    }
    assert_eq!(doc.to_markdown(), "1. 有序项\n   - 子项改\n2. 第二项\n");
    // 新插入的子项没有原文，按上级的内容列缩进
    let new_item = RichBlock::BulletListItem {
        id: doc.alloc_id(),
        indent: 1,
        content: RichText::plain("新子项"),
    };
    doc.blocks.insert(2, new_item);
    assert_eq!(
        doc.to_markdown(),
        "1. 有序项\n   - 子项改\n   - 新子项\n2. 第二项\n"
    );
}

#[test]
fn list_continuation_and_indented_fence_stay_in_the_list() {
    let src = "- 第一项\n  续行\n- 第二项\n\n2. 步骤\n\n   ```bash\n   echo hi\n   ```\n";
    let mut doc = RichDoc::from_markdown(src, None);
    assert!(matches!(
        &doc.blocks[0],
        RichBlock::BulletListItem { content, .. } if content.plain_text() == "第一项\n续行"
    ));
    let RichBlock::CodeBlock { code, .. } = &doc.blocks[3] else {
        panic!("{:?}", doc.blocks[3])
    };
    assert_eq!(code, "echo hi");
    if let RichBlock::BulletListItem { content, .. } = &mut doc.blocks[0] {
        let end = content.rendered_len();
        content.insert_str(end, "改");
    }
    if let RichBlock::CodeBlock { code, .. } = &mut doc.blocks[3] {
        code.push_str(" there");
    }
    assert_eq!(
        doc.to_markdown(),
        "- 第一项\n  续行改\n- 第二项\n\n2. 步骤\n\n   ```bash\n   echo hi there\n   ```\n"
    );
}

#[test]
fn nesting_levels_follow_content_columns() {
    let doc = RichDoc::from_markdown("- a\n    - b\n        - c\n1. d\n   - e\n", None);
    let levels: Vec<u8> = doc.blocks.iter().filter_map(RichBlock::list_indent).collect();
    assert_eq!(levels, [0, 1, 2, 0, 1]);
}

#[test]
fn setext_and_closing_hashes() {
    let mut doc = RichDoc::from_markdown("标题二\n------\n\n# C#\n\n# 结尾 #\n", None);
    assert!(matches!(
        &doc.blocks[0],
        RichBlock::Heading { level: 2, content, .. } if content.plain_text() == "标题二"
    ));
    assert!(matches!(&doc.blocks[1], RichBlock::Heading { content, .. } if content.plain_text() == "C#"));
    assert!(matches!(&doc.blocks[2], RichBlock::Heading { content, .. } if content.plain_text() == "结尾"));
    if let RichBlock::Heading { content, .. } = &mut doc.blocks[0] {
        let end = content.rendered_len();
        content.insert_str(end, " #");
    }
    assert_eq!(doc.to_markdown(), "## 标题二 \\#\n\n# C#\n\n# 结尾 #\n");
}

#[test]
fn quote_with_nested_blocks_is_kept_when_edited() {
    let src = "> 引用第一段\n>\n> - 引用里的列表\n> ```js\n> let a = 1;\n> ```\n";
    let mut doc = RichDoc::from_markdown(src, None);
    assert_eq!(doc.blocks.len(), 3, "{:?}", doc.blocks);
    for block in doc.blocks.iter_mut().take(3) {
        if let Some(rt) = block.rich_text_mut() {
            rt.insert_str(0, "改");
        } else if let Some(raw) = block.raw_text_mut() {
            raw.push_str(" // 改");
        }
    }
    assert_eq!(
        doc.to_markdown(),
        "> 改引用第一段\n>\n> - 改引用里的列表\n> ```js\n> let a = 1; // 改\n> ```\n"
    );
}
