use super::*;

fn conv(html: &str) -> Option<String> {
    html_to_markdown(html, None, &mut |src| Some(src.to_string()))
}

fn conv_base(html: &str, base: &str) -> Option<String> {
    html_to_markdown(html, Some(base), &mut |src| Some(src.to_string()))
}

#[test]
fn plain_text_without_structure_falls_back() {
    assert_eq!(conv("<span>hello world</span>"), None);
    assert_eq!(conv("<p>one</p><p>two</p>"), None);
    assert_eq!(conv(""), None);
}

#[test]
fn headings_and_paragraphs() {
    let md = conv("<h1>Title</h1>\n<p>Some <b>bold</b> text.</p><h3><strong>Sub</strong></h3>").unwrap();
    assert_eq!(md, "# Title\n\nSome **bold** text.\n\n### Sub");
}

#[test]
fn emphasis_moves_whitespace_outside_markers() {
    let md = conv("<p>a<b> bold </b>b <i>it</i> <s>gone</s></p>").unwrap();
    assert_eq!(md, "a **bold** b *it* ~~gone~~");
}

#[test]
fn nested_bold_is_not_doubled() {
    assert_eq!(conv("<b><strong>x</strong></b>").unwrap(), "**x**");
}

#[test]
fn css_bold_and_google_docs_wrapper() {
    // Google Docs 外层 <b style="font-weight:normal"> 不是粗体
    let html = r#"<meta charset="utf-8"><b style="font-weight:normal;" id="docs-internal-guid-1"><p dir="ltr"><span style="font-weight:700;white-space:pre-wrap;">Bold</span><span style="font-weight:400;white-space:pre-wrap;"> and </span><span style="font-style:italic;white-space:pre-wrap;">italic</span></p></b>"#;
    assert_eq!(conv(html).unwrap(), "**Bold** and *italic*");
}

#[test]
fn links_relative_resolution_and_autolinks() {
    let md = conv_base(
        r##"<p><a href="/wiki/Rust">Rust</a> <a href="https://x.dev">https://x.dev</a> <a href="#top">top</a></p>"##,
        "https://en.wikipedia.org/wiki/Main_Page",
    )
    .unwrap();
    assert_eq!(md, "[Rust](https://en.wikipedia.org/wiki/Rust) <https://x.dev> top");
}

#[test]
fn resolve_url_variants() {
    let base = Some("https://a.com/dir/page.html?q=1");
    assert_eq!(resolve_url(base, "img.png"), "https://a.com/dir/img.png");
    assert_eq!(resolve_url(base, "//cdn.com/x.png"), "https://cdn.com/x.png");
    assert_eq!(resolve_url(base, "/root.png"), "https://a.com/root.png");
    assert_eq!(resolve_url(base, "?p=2"), "https://a.com/dir/page.html?p=2");
    assert_eq!(resolve_url(base, "mailto:a@b.c"), "mailto:a@b.c");
    assert_eq!(resolve_url(None, "img.png"), "img.png");
}

#[test]
fn link_urls_with_spaces_and_parens_are_encoded() {
    let md = conv(r#"<a href="https://e.com/a b(c)">x</a>"#).unwrap();
    assert_eq!(md, "[x](<https://e.com/a b(c)>)");
}

#[test]
fn unordered_ordered_and_nested_lists() {
    let html = "<ul><li>a</li><li>b<ul><li>b1</li></ul></li></ul><ol start=\"3\"><li>x</li><li>y</li></ol>";
    assert_eq!(conv(html).unwrap(), "- a\n- b\n  - b1\n\n3. x\n4. y");
}

#[test]
fn list_item_with_paragraphs_and_task_checkbox() {
    let html = r#"<ul><li><input type="checkbox" checked disabled> done</li><li><input type="checkbox"> todo</li></ul>"#;
    assert_eq!(conv(html).unwrap(), "- [x] done\n- [ ] todo");
    let html = "<ol><li><p>first</p><p>second</p></li></ol>";
    assert_eq!(conv(html).unwrap(), "1. first\n\n   second");
}

#[test]
fn stray_list_items_become_bullets() {
    assert_eq!(conv("<li>one</li><li>two</li>").unwrap(), "- one\n\n- two");
}

#[test]
fn blockquote_and_hr() {
    let md = conv("<blockquote><p>q1</p><p>q2</p></blockquote><hr><p>after</p>").unwrap();
    assert_eq!(md, "> q1\n>\n> q2\n\n---\n\nafter");
}

#[test]
fn pre_code_with_language_and_backticks() {
    let html = "<pre><code class=\"language-rust\">\nfn main() {\n    let s = \"```\";\n}\n</code></pre>";
    assert_eq!(conv(html).unwrap(), "````rust\nfn main() {\n    let s = \"```\";\n}\n````");
    // GitHub: 语言写在外层 div 的 class 上
    let html = "<div class=\"highlight highlight-source-python\"><pre>print(1)</pre></div>";
    assert_eq!(conv(html).unwrap(), "```python\nprint(1)\n```");
}

#[test]
fn inline_code_and_kbd() {
    let md = conv("<p>Run <code>cargo `test`</code> or press <kbd>Ctrl</kbd></p>").unwrap();
    assert_eq!(md, "Run `` cargo `test` `` or press <kbd>Ctrl</kbd>");
}

#[test]
fn tables_with_header_alignment_and_pipes() {
    let html = r#"<table><thead><tr><th>Name</th><th align="right">Qty</th></tr></thead>
        <tbody><tr><td>a|b</td><td>1</td></tr><tr><td colspan="2">wide</td></tr></tbody></table>"#;
    assert_eq!(
        conv(html).unwrap(),
        "| Name | Qty |\n| --- | ---: |\n| a\\|b | 1 |\n| wide |  |"
    );
}

#[test]
fn excel_rows_without_table_wrapper() {
    let html = "<tr height=20><td class=xl65>A1</td><td>B1</td></tr>\r\n<tr><td>A2</td><td>B2<br style='mso-data-placement:same-cell' />more</td></tr>";
    assert_eq!(
        conv(html).unwrap(),
        "| A1 | B1 |\n| --- | --- |\n| A2 | B2<br>more |"
    );
}

/// W3C clipboard-apis 第 150 号讨论里贴出的 Excel 原文（`<style>` 有删减），`<col>` 在 `<tr>` 前面
const EXCEL_DOC: &str = r##"<html dir="ltr" lang="en">
<head>
<meta http-equiv=Content-Type content="text/html; charset=utf-8">
<meta name=ProgId content=Excel.Sheet>
<meta name=Generator content="Microsoft Excel 15">
<style>
table
	{mso-displayed-decimal-separator:"\.";
	mso-displayed-thousand-separator:"\,";}
.xl16
	{color:black;
	background:#E7E6E6;
	mso-pattern:black none;}
</style>
</head>
<body link="#0563C1" vlink="#954F72">
<table width=192 style='border-collapse:collapse;width:144pt'>
<!--StartFragment-->
 <col width=64 style='width:48pt' span=3>
 <tr height=20 style='height:15.0pt'>
  <td width=64 height=20 class=xl16 style='width:48pt;height:15.0pt'>One</td>
  <td width=64 class=xl17 style='width:48pt'>Two</td>
  <td width=64 class=xl18 style='width:48pt'>Three</td>
 </tr>
 <tr height=20 style='height:15.0pt'>
  <td height=20 align=right style='height:15.0pt'>1</td>
  <td align=right>2</td>
  <td align=right>3</td>
 </tr>
<!--EndFragment-->
</table>
</body>
</html>"##;

#[test]
fn a_whole_excel_clipboard_becomes_a_table() {
    let header = |start: usize, end: usize, from: usize, to: usize| {
        format!(
            "Version:1.0\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\nStartFragment:{from:010}\r\nEndFragment:{to:010}\r\n"
        )
    };
    let doc = EXCEL_DOC.replace("\r\n", "\n").replace('\n', "\r\n");
    let len = header(0, 0, 0, 0).len();
    let from = len + doc.find("<!--StartFragment-->").unwrap() + "<!--StartFragment-->".len();
    let to = len + doc.find("<!--EndFragment-->").unwrap();
    let raw = header(len, len + doc.len(), from, to) + &doc + "\0";
    let html = crate::platform::clipboard_html::parse_cf_html(raw.as_bytes()).unwrap();
    assert!(html.fragment.trim_start().starts_with("<col "));
    assert_eq!(
        conv(&html.fragment).unwrap(),
        "| One | Two | Three |\n| --- | --- | --- |\n| 1 | 2 | 3 |"
    );
    assert_eq!(html_shape(&html.fragment), HtmlShape::Table { rows: 2, cells: 6 });
}

#[test]
fn excel_columns_spaces_blanks_and_merges() {
    // 合并单元格时 Excel 会补一行隐藏的空行来定列宽
    let html = r#"
 <col width=93 style='mso-width-source:userset;mso-width-alt:2986;width:70pt'>
 <col width=64 span=2 style='width:48pt'>
 <tr height=19 style='mso-height-source:userset;height:14.4pt'>
  <td colspan=2 height=19 class=xl66 width=157 style='height:14.4pt;width:118pt;mso-ignore:colspan'>销售&nbsp;<span style='mso-spacerun:yes'>&nbsp;</span>额</td>
  <td class=xl65 width=64 style='width:48pt'></td>
 </tr>
 <tr height=19 style='height:14.4pt'>
  <td rowspan=2 height=38 class=xl65 style='height:28.8pt'>华东</td>
  <td class=xl67 align=right x:num="1200">1,200</td>
  <td class=xl65>&nbsp;</td>
 </tr>
 <tr height=19 style='height:14.4pt'>
  <td height=19 class=xl67 style='height:14.4pt'></td>
  <td class=xl65>a|b</td>
 </tr>
 <![if supportMisalignedColumns]>
 <tr height=0 style='display:none'>
  <td width=93 style='width:70pt'></td>
  <td width=64 style='width:48pt'></td>
  <td width=64 style='width:48pt'></td>
 </tr>
 <![endif]>
"#;
    assert_eq!(html_shape(html), HtmlShape::Table { rows: 3, cells: 7 });
    let table = conv(html).unwrap();
    let lines: Vec<_> = table.lines().collect();
    assert_eq!(lines.len(), 4, "{table}");
    assert_eq!(lines[0], "| 销售 额 |  |  |");
    assert_eq!(lines[2], "| 华东 | 1,200 |  |");
    assert_eq!(lines[3], "|  |  | a\\|b |");
}

#[test]
fn a_lone_cell_is_not_a_table() {
    // 没有格式：返回 None，由调用方用纯文本
    assert_eq!(conv("<col width=64><tr height=20><td height=20 class=xl65>a*b</td></tr>"), None);
    let merged = "<col width=64 span=2><tr><td colspan=2>x</td></tr><![if supportMisalignedColumns]>\
                  <tr height=0 style='display:none'><td></td><td></td></tr><![endif]>";
    assert_eq!(conv(merged), None);
    assert_eq!(html_shape(merged), HtmlShape::Table { rows: 1, cells: 1 });
    let lines = "<tr><td>a<br style='mso-data-placement:same-cell' />b</td></tr>";
    assert_eq!(conv(lines), None);
}

#[test]
fn hidden_rows_with_content_are_kept() {
    let html = "<col width=64><tr><td>a</td><td>b</td></tr><tr height=0 style='display:none'><td>c</td><td>d</td></tr>";
    assert_eq!(conv(html).unwrap(), "| a | b |\n| --- | --- |\n| c | d |");
    assert_eq!(html_shape(html), HtmlShape::Table { rows: 2, cells: 4 });
}

#[test]
fn every_way_a_table_fragment_can_start() {
    let row = "<tr><td>a</td><td>b</td></tr>";
    let want = conv(&format!("<table>{row}</table>")).unwrap();
    for html in [
        row.to_string(),
        format!("\r\n <!-- x --> <COL width=64>{row}"),
        format!("<colgroup><col width=64><col width=64></colgroup><tbody>{row}</tbody>"),
        // `<colgroup>` 可以不写结束标签
        format!("<colgroup><col width=64>{row}"),
        format!("<table><colgroup width=64 span=2>{row}</table>"),
        format!("<style>td {{ color: red }}</style><meta charset=utf-8><table border=0><colgroup><col></colgroup>{row}</table>"),
        "<td>a</td><td>b</td>".to_string(),
    ] {
        assert_eq!(conv(&html).as_deref(), Some(want.as_str()), "{html}");
        assert_eq!(html_shape(&html), HtmlShape::Table { rows: 1, cells: 2 }, "{html}");
    }
}

#[test]
fn shapes_of_other_fragments() {
    for (html, want) in [
        ("<img src='https://e.com/a.png' alt=x>", HtmlShape::Image),
        ("<a href='https://e.com'><img src=a.png></a>", HtmlShape::Image),
        ("<table><tr><td><img src=a.png></td></tr></table>", HtmlShape::Image),
        ("<p>x</p><img src=a.png>", HtmlShape::Other),
        ("<p>before</p><table><tr><td>a</td><td>b</td></tr></table>", HtmlShape::Other),
        ("<p>text</p>", HtmlShape::Other),
        ("<table><tr><td>a</td><td><img src=a.png></td></tr></table>", HtmlShape::Table { rows: 1, cells: 2 }),
        ("<col width=64><tr height=20><td class=xl65>a</td></tr>", HtmlShape::Table { rows: 1, cells: 1 }),
    ] {
        assert_eq!(html_shape(html), want, "{html}");
    }
}

#[test]
fn layout_tables_are_unwrapped() {
    let html = "<table><tr><td><h2>Hi</h2><p>body <b>x</b></p></td></tr></table>";
    assert_eq!(conv(html).unwrap(), "## Hi\n\nbody **x**");
}

#[test]
fn word_list_paragraphs_become_nested_lists() {
    let html = r#"<p class=MsoListParagraphCxSpFirst style='text-indent:-18.0pt;mso-list:l0 level1 lfo1'><![if !supportLists]><span style='mso-list:Ignore'>1.<span style='font:7.0pt "Times New Roman"'>&nbsp;&nbsp;&nbsp; </span></span><![endif]>First<o:p></o:p></p>
<p class=MsoListParagraphCxSpMiddle style='mso-list:l0 level2 lfo1'><![if !supportLists]><span style='font-family:"Courier New"'><span style='mso-list:Ignore'>o<span style='font:7.0pt "Times New Roman"'>&nbsp; </span></span></span><![endif]>Child <b>bold</b><o:p></o:p></p>
<p class=MsoListParagraphCxSpLast style='mso-list:l0 level1 lfo1'><![if !supportLists]><span style='mso-list:Ignore'>2.<span>&nbsp; </span></span><![endif]>Second<o:p></o:p></p>
<p class=MsoNormal>After<o:p></o:p></p>"#;
    assert_eq!(
        conv(html).unwrap(),
        "1. First\n   - Child **bold**\n2. Second\n\nAfter"
    );
}

#[test]
fn word_markup_is_cleaned() {
    let html = r#"<!--[if gte mso 9]><xml><o:OfficeDocumentSettings></o:OfficeDocumentSettings></xml><![endif]-->
<h1 style='mso-margin-top-alt:auto'><span lang=EN-US style='mso-fareast-language:ZH-CN'>Report<o:p></o:p></span></h1>
<p class=MsoNormal><span style='mso-bidi-font-weight:bold'>Plain&nbsp;&nbsp;text</span> <b style='mso-bidi-font-weight:normal'>strong</b><o:p></o:p></p>"#;
    assert_eq!(conv(html).unwrap(), "# Report\n\nPlain text **strong**");
}

#[test]
fn vscode_markup_falls_back_to_plain_text() {
    let html = r#"<div style="color: #cccccc;background-color: #1f1f1f;font-family: Consolas;font-weight: normal;font-size: 14px;line-height: 19px;white-space: pre;"><div><span style="color: #569cd6;font-weight: bold;"># Title</span></div><div><span style="color: #cccccc;">- item</span></div></div>"#;
    assert_eq!(conv(html), None);
}

#[test]
fn markdown_characters_in_text_are_escaped() {
    let md = conv("<p><b>x</b> 2*3 [a] $5 snake_case _lead `tick` &lt;div&gt;</p>").unwrap();
    assert_eq!(md, r"**x** 2\*3 \[a\] \$5 snake_case \_lead \`tick\` \<div>");
    let md = conv("<p># not heading <b>b</b></p><p>1. not list <i>i</i></p>").unwrap();
    assert_eq!(md, "\\# not heading **b**\n\n1\\. not list *i*");
}

#[test]
fn line_breaks_become_hard_breaks() {
    let md = conv("<p>a<br>b<br></p><h2>x<br>y</h2>").unwrap();
    assert_eq!(md, "a\\\nb\n\n## x y");
}

#[test]
fn images_use_resolver_and_can_be_dropped() {
    let html = r#"<p>pic <img src="data:image/png;base64,AAAA" alt="shot"> remote <img src="/a.png"> gone <img src="cid:x"></p>"#;
    let md = html_to_markdown(html, Some("https://site.com/p"), &mut |src| {
        if src.starts_with("data:") {
            Some("C:/Pictures/Plume/x.png".to_string())
        } else if src.starts_with("http") {
            Some(src.to_string())
        } else {
            None
        }
    })
    .unwrap();
    assert_eq!(md, "pic ![shot](C:/Pictures/Plume/x.png) remote ![](https://site.com/a.png) gone");
}

#[test]
fn lazy_images_prefer_data_src() {
    let html = r#"<img src="data:image/gif;base64,R0lGOD" data-src="https://a.com/real.jpg" alt="r">"#;
    assert_eq!(conv(html).unwrap(), "![r](https://a.com/real.jpg)");
}

#[test]
fn linked_image() {
    let html = r#"<a href="https://a.com"><img src="https://a.com/i.png" alt="i"></a>"#;
    assert_eq!(conv(html).unwrap(), "[![i](https://a.com/i.png)](https://a.com)");
}

#[test]
fn hidden_and_script_content_is_dropped() {
    let html = "<p><b>x</b><span style=\"display:none\">secret</span><script>alert(1)</script></p>";
    assert_eq!(conv(html).unwrap(), "**x**");
}

#[test]
fn sup_sub_mark_underline() {
    let md = conv("<p>H<sub>2</sub>O E=mc<sup>2</sup> <mark>hi</mark> <u>u</u></p>").unwrap();
    assert_eq!(md, "H<sub>2</sub>O E=mc<sup>2</sup> ==hi== <u>u</u>");
}

#[test]
fn escape_plain_text_keeps_text_literal() {
    assert_eq!(escape_plain_text("# hi\n- **x**\n  1. y"), "\\# hi\n\\- \\*\\*x\\*\\*\n1\\. y");
}

#[test]
fn ordered_marker_detection() {
    for m in ["1.", "12)", "a.", "iv.", "(1)"] {
        assert!(is_ordered_marker(m), "{m}");
    }
    for m in ["·", "o", "§", "", "-"] {
        assert!(!is_ordered_marker(m), "{m}");
    }
}
