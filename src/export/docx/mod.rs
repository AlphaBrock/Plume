//! 将 Markdown 导出为原生 Microsoft Word `.docx`（ECMA-376 OOXML）文档：
//! - 零外部依赖（不依赖 Pandoc / LibreOffice / 本机 Office），复用本插件现有 AST、代码高亮、
//!   `mermaid-svg`、`mathra` 与 `resvg` / `miniz_oxide` 引擎；
//! - 公式：`mathra` 出的 MathML → 原生 Word OMML，mathra 排不了的回退内置纯 Rust LaTeX → MathML，
//!   产出原生可双击编辑公式；
//! - Mermaid / 白板与复杂 SVG 按原始尺寸光栅化为高清 PNG 嵌入（避免 Word 实时重绘矢量图卡顿）；
//!   轻量外部 `.svg` 图标继续按 `[MS-ODRAWXML]` 双轨嵌入（高清 PNG + `asvg:svgBlip`）。

mod builder;
mod math_omml;
pub(crate) mod media;
mod ooxml_parts;
mod xml;
pub(crate) mod zip_writer;


use super::scope::ExportScope;
use self::builder::DocxBuilder;
use self::ooxml_parts::{
    app_props_xml, content_types_xml, core_props_xml, document_rels_xml, document_xml,
    extra_rels_xml, footer_xml, footnotes_xml, numbering_xml, root_rels_xml, settings_xml,
    styles_xml, theme_xml,
};
use self::zip_writer::ZipWriter;

fn parse_options(md: &str) -> markdown::ParseOptions {
    let mut options = markdown::ParseOptions::gfm();
    options.gfm_strikethrough_single_tilde = false;
    options.constructs.math_text = true;
    options.constructs.math_flow = true;
    options.constructs.frontmatter = crate::markdown::blocks::has_frontmatter(md);
    crate::markdown::blocks::limit_quote_depth(&mut options, md);
    options
}

/// 将 Markdown 编译并打包为标准 `.docx` 字节流（可在后台线程纯 CPU 执行）。
pub fn render_docx(
    title: &str,
    md: &str,
    scope: &ExportScope,
) -> Result<Vec<u8>, String> {
    // 轮播图在 Word 里没法翻页：各页按顺序排开
    let expanded = crate::markdown::carousel::expand_for_export(md, &parse_options(md));
    let md = expanded.as_ref();
    let tree = markdown::to_mdast(md, &parse_options(md))
        .map_err(|e| format!("Markdown parse error: {e}"))?;
    let mut builder = DocxBuilder::new(*scope);
    builder.build(&tree);

    let doc_xml = document_xml(&builder.body_xml);
    let doc_rels = document_rels_xml(&builder.rels);
    let content_types = content_types_xml(&builder.media.extensions);
    let core = core_props_xml(title);
    let numbering = numbering_xml(&builder.ordered_lists);
    let footnotes = footnotes_xml(&builder.footnotes);

    let mut zip = ZipWriter::new();
    zip.add_deflated("[Content_Types].xml", content_types.as_bytes());
    zip.add_deflated("_rels/.rels", root_rels_xml().as_bytes());
    zip.add_deflated("docProps/core.xml", core.as_bytes());
    zip.add_deflated("docProps/app.xml", app_props_xml().as_bytes());
    zip.add_deflated("word/document.xml", doc_xml.as_bytes());
    zip.add_deflated("word/_rels/document.xml.rels", doc_rels.as_bytes());
    zip.add_deflated("word/styles.xml", styles_xml().as_bytes());
    zip.add_deflated("word/numbering.xml", numbering.as_bytes());
    zip.add_deflated("word/settings.xml", settings_xml().as_bytes());
    zip.add_deflated("word/theme/theme1.xml", theme_xml().as_bytes());
    zip.add_deflated("word/footer1.xml", footer_xml().as_bytes());
    zip.add_deflated("word/footnotes.xml", footnotes.as_bytes());
    if !builder.footnote_rels.is_empty() {
        let fn_rels = extra_rels_xml(&builder.footnote_rels);
        zip.add_deflated("word/_rels/footnotes.xml.rels", fn_rels.as_bytes());
    }

    for asset in builder.media.assets {
        if asset.deflate {
            zip.add_deflated(&asset.zip_path, &asset.bytes);
        } else {
            zip.add_stored(&asset.zip_path, &asset.bytes);
        }
    }
    Ok(zip.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// 解压测试生成的 `.docx` ZIP 归档并校验全部 Local Header、Central Directory 与 CRC-32。
    fn unzip_and_verify(zip_bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
        assert!(zip_bytes.len() > 22, "zip too small");
        let eocd_at = zip_bytes
            .windows(4)
            .rposition(|w| w == 0x0605_4b50u32.to_le_bytes())
            .expect("missing EOCD signature");
        let count = u16::from_le_bytes([zip_bytes[eocd_at + 10], zip_bytes[eocd_at + 11]]) as usize;
        let cd_offset = u32::from_le_bytes([
            zip_bytes[eocd_at + 16],
            zip_bytes[eocd_at + 17],
            zip_bytes[eocd_at + 18],
            zip_bytes[eocd_at + 19],
        ]) as usize;

        let mut entries = BTreeMap::new();
        let mut cursor = cd_offset;
        for _ in 0..count {
            assert_eq!(&zip_bytes[cursor..cursor + 4], &0x0201_4b50u32.to_le_bytes());
            let method = u16::from_le_bytes([zip_bytes[cursor + 10], zip_bytes[cursor + 11]]);
            let crc = u32::from_le_bytes([
                zip_bytes[cursor + 16],
                zip_bytes[cursor + 17],
                zip_bytes[cursor + 18],
                zip_bytes[cursor + 19],
            ]);
            let comp_len = u32::from_le_bytes([
                zip_bytes[cursor + 20],
                zip_bytes[cursor + 21],
                zip_bytes[cursor + 22],
                zip_bytes[cursor + 23],
            ]) as usize;
            let uncomp_len = u32::from_le_bytes([
                zip_bytes[cursor + 24],
                zip_bytes[cursor + 25],
                zip_bytes[cursor + 26],
                zip_bytes[cursor + 27],
            ]) as usize;
            let name_len = u16::from_le_bytes([zip_bytes[cursor + 28], zip_bytes[cursor + 29]]) as usize;
            let extra_len = u16::from_le_bytes([zip_bytes[cursor + 30], zip_bytes[cursor + 31]]) as usize;
            let comment_len = u16::from_le_bytes([zip_bytes[cursor + 32], zip_bytes[cursor + 33]]) as usize;
            let local_off = u32::from_le_bytes([
                zip_bytes[cursor + 42],
                zip_bytes[cursor + 43],
                zip_bytes[cursor + 44],
                zip_bytes[cursor + 45],
            ]) as usize;
            let name = String::from_utf8(zip_bytes[cursor + 46..cursor + 46 + name_len].to_vec()).unwrap();
            cursor += 46 + name_len + extra_len + comment_len;

            assert_eq!(&zip_bytes[local_off..local_off + 4], &0x0403_4b50u32.to_le_bytes());
            let l_name_len = u16::from_le_bytes([zip_bytes[local_off + 26], zip_bytes[local_off + 27]]) as usize;
            let l_extra_len = u16::from_le_bytes([zip_bytes[local_off + 28], zip_bytes[local_off + 29]]) as usize;
            let data_start = local_off + 30 + l_name_len + l_extra_len;
            let payload = &zip_bytes[data_start..data_start + comp_len];
            let raw = match method {
                0 => payload.to_vec(),
                8 => miniz_oxide::inflate::decompress_to_vec(payload).expect("valid raw deflate"),
                other => panic!("unexpected zip method {other}"),
            };
            assert_eq!(raw.len(), uncomp_len, "uncompressed size mismatch for {name}");
            assert_eq!(zip_writer::crc32(&raw), crc, "crc32 mismatch for {name}");
            entries.insert(name, raw);
        }
        entries
    }

    #[test]
    fn mathra_mathml_compiles_to_native_word_structures() {
        use crate::media::mermaid_engine::math_mathml_for_export;
        let omml = |tex: &str, display: bool| {
            let mml = math_mathml_for_export(tex, display).expect("mathra renders");
            math_omml::compile_formula_to_omml(tex, Some(&mml), display).expect("compiles to OMML")
        };
        let sum = omml(r"\sum_{i=1}^{n} i = \frac{n(n+1)}{2}", true);
        assert!(sum.contains("<m:nary>") && sum.contains("<m:f><m:num>"), "{sum}");
        let integral = omml(r"\int_{-\infty}^{+\infty} e^{-x^2}\,dx = \sqrt{\pi}", true);
        assert!(integral.contains("<m:nary>") && integral.contains("<m:rad>"), "{integral}");
        let matrix = omml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true);
        assert!(matrix.contains("<m:d>") && matrix.contains("<m:m>"), "{matrix}");
        let cases = omml(r"f(x)=\begin{cases} 1 & x>0 \\ 0 & \text{otherwise}\end{cases}", true);
        assert!(cases.contains("<m:begChr m:val=\"{\"/><m:endChr m:val=\"\"/>"), "{cases}");
        // f(x) 里的普通括号不当成伸缩定界符
        assert!(!cases.starts_with("<m:oMathPara><m:oMathParaPr><m:jc m:val=\"center\"/></m:oMathParaPr><m:oMath><m:d>"), "{cases}");
        let fenced = omml(r"\left( \frac{a}{b} \right)^2", false);
        assert!(fenced.contains("<m:d>") && fenced.contains("<m:sSup>"), "{fenced}");
        let text = omml(r"\text{中文} + \mathbb{R}", false);
        assert!(text.contains("中文") && text.contains('ℝ'), "{text}");
    }

    #[test]
    fn mathml_and_pure_rust_tex_compile_to_valid_word_omml() {
        // 1. 纯 Rust 离线回退：分式、上下标、求和、积分、根号、矩阵、希腊字母
        let omml = math_omml::compile_formula_to_omml(
            r"\sum_{i=1}^{n} \frac{i^2}{\sqrt[3]{x}} + \int_{-\infty}^{+\infty} e^{-x^2}\,dx = \sqrt{\pi}",
            None,
            true,
        )
        .expect("pure-Rust fallback produces OMML");
        assert!(omml.contains("<m:oMathPara>"));
        assert!(omml.contains("<m:nary>"));
        assert!(omml.contains("<m:f><m:num>"));
        assert!(omml.contains("<m:rad>"));
        assert!(omml.contains("π"));
        assert!(omml.contains("∞"));

        // 2. MathJax 风格 MathML（含十六进制实体与不可见乘号）→ 原生 Word OMML
        let mj_mml = r#"<math xmlns="http://www.w3.org/1998/Math/MathML" display="block"><mrow><mi>E</mi><mo>=</mo><mi>m</mi><mo>&#x2062;</mo><msup><mi>c</mi><mn>2</mn></msup><mo>+</mo><mfrac linethickness="0"><mi>n</mi><mi>k</mi></mfrac></mrow></math>"#;
        let from_mj = math_omml::compile_formula_to_omml("E=mc^2", Some(mj_mml), false)
            .expect("MathJax MathML compiles to OMML");
        assert!(from_mj.contains("<m:oMath>"));
        assert!(from_mj.contains("<m:sSup>"));
        assert!(from_mj.contains("<m:type m:val=\"noBar\"/>"));
        assert!(!from_mj.contains('\u{2062}'), "invisible times must be stripped");

        // 3. 矩阵与 cases 分段函数
        let cases_omml = math_omml::compile_formula_to_omml(
            r"f(x) = \begin{cases} 1 & x \ge 0 \\ 0 & x < 0 \end{cases}",
            None,
            true,
        )
        .unwrap();
        assert!(cases_omml.contains("<m:d>"));
        assert!(cases_omml.contains("<m:m>"));
        assert!(cases_omml.contains("<m:mr>"));
    }

    #[test]
    fn full_markdown_sample_exports_to_valid_ooxml_docx() {
        let zh_sample = crate::ui::i18n::Locale::Chinese.text("home_sample_md");
        let bytes = render_docx("示例文档", zh_sample, &ExportScope::new(None))
            .expect("render_docx succeeds");
        if let Ok(dump) = std::env::var("PLUME_DUMP_TEST_DOCX") {
            let _ = std::fs::write(dump, &bytes);
        }
        let files = unzip_and_verify(&bytes);

        for required in [
            "[Content_Types].xml",
            "_rels/.rels",
            "docProps/core.xml",
            "docProps/app.xml",
            "word/document.xml",
            "word/_rels/document.xml.rels",
            "word/styles.xml",
            "word/numbering.xml",
            "word/settings.xml",
            "word/theme/theme1.xml",
            "word/footer1.xml",
            "word/footnotes.xml",
        ] {
            assert!(files.contains_key(required), "missing required part {required}");
        }

        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let styles = String::from_utf8(files["word/styles.xml"].clone()).unwrap();
        let settings = String::from_utf8(files["word/settings.xml"].clone()).unwrap();
        let footnotes = String::from_utf8(files["word/footnotes.xml"].clone()).unwrap();
        let rels = String::from_utf8(files["word/_rels/document.xml.rels"].clone()).unwrap();

        // 原生标题 + 原生 TOC 内容控件 + 零弹窗打开（不写 updateFields） + CJK 字体声明
        assert!(doc.contains("<w:pStyle w:val=\"Title\"/>"));
        assert!(doc.contains("<w:pStyle w:val=\"Heading2\"/>"));
        assert!(doc.contains("Table of Contents"));
        assert!(doc.contains("TOC \\o \"1-3\" \\h \\z \\u"));
        assert!(!settings.contains("updateFields"), "must not trigger Word field-update warning popup");
        assert!(styles.contains("w:eastAsia=\"Microsoft YaHei\""));
        // 语法高亮代码块着色 + 提示块 + 表格（tblGrid / tblHeader / cantSplit）
        assert!(doc.contains("<w:color w:val=\""));
        assert!(doc.contains("w:fill=\"F5F5F7\""), "alert and code fill");
        assert!(doc.contains("<w:color w:val=\"1A7F37\"/>"), "TIP title color");
        assert!(doc.contains("🚀 TIP"), "custom emoji callout title");
        assert!(doc.contains("<w:tblGrid>"));
        assert!(doc.contains("<w:tblHeader/>"));
        assert!(doc.contains("<w:cantSplit/>"));
        // 原生可编辑 OMML 公式
        assert!(doc.contains("<m:oMath>"));
        assert!(doc.contains("<m:oMathPara>"));
        // Mermaid 图表以高清 PNG 嵌入，不附带易导致 Word 滚动卡顿的 asvg:svgBlip
        assert!(!doc.contains("asvg:svgBlip"), "Mermaid diagrams should embed as HD PNG without svgBlip");
        assert!(rels.contains("media/image1.png"));
        assert!(!rels.contains(".svg"));
        // 原生脚注 + 超链接 + 任务列表复选框 + 高亮 + kbd
        assert!(doc.contains("<w:footnoteReference w:id=\"1\"/>"));
        assert!(footnotes.contains("<w:footnote w:id=\"1\">"));
        assert!(rels.contains("https://commonmark.org"));
        assert!(doc.contains("☑ "));
        assert!(doc.contains("☐ "));
        assert!(doc.contains(xml::MARK));

        // 英文示例文档同样能无错导出
        let en_sample = crate::ui::i18n::Locale::English.text("home_sample_md");
        let en_bytes = render_docx("Guide", en_sample, &ExportScope::new(None))
            .expect("english sample render_docx succeeds");
        let en_files = unzip_and_verify(&en_bytes);
        assert!(en_files.contains_key("word/document.xml"));
    }

    #[test]
    fn footnotes_with_links_local_images_and_control_chars_stay_valid() {
        let dir = std::env::temp_dir().join(format!(
            "md-docx-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let png = crate::media::image_cache::encode_rgba_to_png(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255], 2, 2).unwrap();
        std::fs::write(dir.join("pixel.png"), &png).unwrap();
        std::fs::write(
            dir.join("icon.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><rect width="32" height="32" fill="#2563eb"/></svg>"##,
        )
        .unwrap();

        let md = "正文含非法控制字符\x07和脚注[^ref]。\n\n![PNG](pixel.png)\n\n![SVG](icon.svg)\n\n[^ref]: 参考 [官网](https://example.com/spec)\n";
        let bytes = render_docx("测试", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        assert!(!doc.contains('\x07'), "illegal XML 1.0 control char must be stripped");
        assert!(files.contains_key("word/_rels/footnotes.xml.rels"), "footnote hyperlinks need their own rels");
        let fn_rels = String::from_utf8(files["word/_rels/footnotes.xml.rels"].clone()).unwrap();
        assert!(fn_rels.contains("https://example.com/spec"));
        assert!(doc.contains("asvg:svgBlip"), "local SVG uses dual-track svgBlip + PNG");
        assert!(files.keys().any(|k| k.ends_with(".png")));
        assert!(files.keys().any(|k| k.ends_with(".svg")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn in_document_anchor_links_jump_to_heading_bookmarks() {
        let md = "# 安装 指南\n\n## Quick Start\n\n## Quick Start\n\n[去安装](#安装-指南) [编码的](#%E5%AE%89%E8%A3%85-%E6%8C%87%E5%8D%97) [第二个](#quick-start-1) [不存在](#nowhere)\n";
        let bytes = render_docx("测试", md, &ExportScope::new(None)).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        assert_eq!(doc.matches("w:anchor=\"_Toc_1\"").count(), 2, "slug and percent-encoded slug both hit heading 1");
        assert!(doc.contains("w:anchor=\"_Toc_3\""), "duplicate heading slug -1 maps to the second one");
        assert!(!doc.contains("w:anchor=\"nowhere\""), "unknown anchor falls back to plain text");
        assert!(doc.contains("不存在"));
    }

    #[test]
    fn only_code_that_fits_a_page_is_kept_together() {
        let kept = |line: &str, lines: usize| {
            let md = format!("```\n{}```\n", format!("{line}\n").repeat(lines));
            let bytes = render_docx("测试", &md, &ExportScope::new(None)).unwrap();
            String::from_utf8(unzip_and_verify(&bytes)["word/document.xml"].clone()).unwrap().contains("<w:cantSplit/>")
        };
        assert!(kept("let a = 1;", 30));
        assert!(!kept("let a = 1;", 31));
        assert!(!kept(&"很长的一行 ".repeat(40), 15), "wrapped lines count too");
    }

    #[test]
    fn images_in_table_cells_shrink_to_column_width() {
        let dir = std::env::temp_dir().join(format!("md-docx-tblimg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 1600×400 的宽图，原尺寸远超任何一列
        let wide = crate::media::image_cache::encode_rgba_to_png(&vec![200u8; 1600 * 400 * 4], 1600, 400).unwrap();
        std::fs::write(dir.join("wide.png"), &wide).unwrap();
        let md = "| 名称 | 截图 | 说明 |\n| --- | --- | --- |\n| 一 | ![a](wide.png) | 很长很长的一段说明文字用来抢列宽 |\n| 二 | <img src=\"wide.png\" width=\"320\" /> | x |\n\n<img src=\"wide.png\" width=\"320\" />\n";
        let bytes = render_docx("测试", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let nums = |key: &str| -> Vec<i64> {
            doc.match_indices(key)
                .map(|(i, _)| {
                    let rest = &doc[i + key.len()..];
                    rest[..rest.find('"').unwrap()].parse().unwrap()
                })
                .collect()
        };
        let cols = nums("<w:gridCol w:w=\"");
        let extents = nums("<wp:extent cx=\"");
        assert_eq!(cols.len(), 3);
        assert_eq!(extents.len(), 3, "two cell images + one body image");
        // 截图列的内容宽度（减去左右各 120 dxa 内边距），1 dxa = 635 EMU
        let cell_max = (cols[1] - 240) * 635;
        assert!(extents[0] <= cell_max, "cell image {} overflows column {}", extents[0], cell_max);
        assert!(extents[1] <= cell_max, "width=320 in a narrow cell still fits the cell");
        assert!(cols[1] > 1500, "image-only column must not get the minimum width: {cols:?}");
        // 正文里 width=320 的图片按 320px 导出
        assert_eq!(extents[2], 320 * 9525);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn images_in_lists_quotes_and_alerts_fit_their_indent() {
        let dir = std::env::temp_dir().join(format!("md-docx-indentimg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wide = crate::media::image_cache::encode_rgba_to_png(&vec![90u8; 1600 * 300 * 4], 1600, 300).unwrap();
        std::fs::write(dir.join("wide.png"), &wide).unwrap();
        let md = "![body](wide.png)\n\n- 第一层 ![l0](wide.png)\n  - 第二层 ![l1](wide.png)\n- [ ] 任务 ![task](wide.png)\n\n> 引用 ![q](wide.png)\n\n> [!NOTE]\n> 提示 ![n](wide.png)\n";
        let bytes = render_docx("测试", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let extents: Vec<i64> = doc
            .match_indices("<wp:extent cx=\"")
            .map(|(i, _)| {
                let rest = &doc[i + 15..];
                rest[..rest.find('"').unwrap()].parse().unwrap()
            })
            .collect();
        assert_eq!(extents.len(), 6, "{extents:?}");
        let content = i64::from(xml::CONTENT_W_DXA);
        let room = |inset_dxa: i64| (content - inset_dxa) * 635;
        let [body, l0, l1, task, quote, note] = extents[..] else { unreachable!() };
        assert_eq!(body, xml::MAX_IMAGE_W_EMU.min(600 * 9525), "body image keeps the full width");
        assert!(l0 <= room(420), "level-0 list image {l0} > {}", room(420));
        assert!(l1 <= room(780), "level-1 list image {l1} > {}", room(780));
        assert!(l1 < l0, "deeper list level leaves less room");
        assert!(task <= room(420), "task item image {task}");
        assert!(quote <= room(i64::from(xml::QUOTE_INDENT_DXA)), "quote image {quote}");
        assert!(note <= room(540), "alert image {note}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quotes_keep_their_bar_and_grey_text_around_lists_and_code() {
        let export = |md: &str| {
            let bytes = render_docx("测试", md, &ExportScope::new(None)).unwrap();
            String::from_utf8(unzip_and_verify(&bytes)["word/document.xml"].clone()).unwrap()
        };
        let bar = "<w:tblBorders><w:left ";
        let grey = |text: &str| format!("<w:color w:val=\"{}\"/></w:rPr><w:t>{text}</w:t>", xml::MUTED);

        let plain = export("> 只有段落\n>\n> 第二段\n");
        assert!(plain.contains("<w:pStyle w:val=\"Quote\"/>") && !plain.contains(bar), "text-only quotes stay paragraphs");

        for md in [
            "> 引言\n>\n> - 一级\n>   - 二级\n>\n> ```\n> code\n> ```\n\n后面\n",
            "<blockquote><p>引言</p><ul><li>一级<ul><li>二级</li></ul></li></ul></blockquote>\n\n后面\n",
        ] {
            let doc = export(md);
            let quote = &doc[doc.find(bar).expect("one box around the whole quote")..doc.rfind("</w:tbl>").unwrap()];
            for text in ["引言", "一级", "二级"] {
                assert!(quote.contains(&grey(text)), "{text}: {quote}");
            }
            assert!(doc.contains("后面") && !doc.contains(&grey("后面")), "text after the quote is not grey");
        }
        let code = export("> - 一\n>\n> ```\n> code\n> ```\n");
        assert!(code.contains("w:fill=\"F5F5F7\"") && !code.contains("w:fill=\"FFFFFF\""), "only code in callouts is white");
        // 套得再深也只用有限层表格
        let deep = export(&format!("{}文字\n", "> ".repeat(40)));
        assert_eq!(deep.matches(bar).count(), 8);
    }

    #[test]
    fn list_item_continuation_blocks_follow_the_list_indent() {
        let dir = std::env::temp_dir().join(format!("md-docx-listcont-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wide = crate::media::image_cache::encode_rgba_to_png(&vec![90u8; 1600 * 300 * 4], 1600, 300).unwrap();
        std::fs::write(dir.join("wide.png"), &wide).unwrap();
        let md = "- 第一项\n\n  第二段文字\n\n  ![shot](wide.png)\n\n  ```rust\n  fn main() {}\n  ```\n\n  - 子项\n\n    子项第二段\n\n顶层段落\n";
        let bytes = render_docx("测试", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let content = xml::CONTENT_W_DXA;
        let para_with = |text: &str| -> &str {
            let at = doc.find(text).unwrap_or_else(|| panic!("missing {text}"));
            let start = doc[..at].rfind("<w:p>").unwrap();
            &doc[start..at]
        };
        assert!(para_with("第二段文字").contains("<w:ind w:left=\"420\"/>"), "level-0 continuation paragraph is indented");
        assert!(para_with("子项第二段").contains("<w:ind w:left=\"780\"/>"), "level-1 continuation paragraph is indented deeper");
        assert!(!para_with("顶层段落").contains("<w:ind"), "top-level paragraph keeps no indent");
        // 图片段落跟着缩进，宽度不超过缩进后的版心
        let img_at = doc.find("<wp:extent cx=\"").unwrap();
        let img_p = &doc[doc[..img_at].rfind("<w:p>").unwrap()..img_at];
        assert!(img_p.contains("<w:ind w:left=\"420\"/>"), "image paragraph is indented");
        let cx: i64 = doc[img_at + 15..][..doc[img_at + 15..].find('"').unwrap()].parse().unwrap();
        assert!(cx <= i64::from(content - 420) * 635, "image {cx} fits the indented width");
        // 代码块（表格实现）整体右移并缩窄
        assert!(doc.contains(&format!("<w:tblW w:w=\"{}\" w:type=\"dxa\"/><w:tblInd w:w=\"420\" w:type=\"dxa\"/>", content - 420)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn html_blocks_export_headings_links_and_multi_images_to_docx() {
        let dir = std::env::temp_dir().join(format!("md-docx-htmlblk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg_a = r##"<svg xmlns="http://www.w3.org/2000/svg" width="232" height="64"><rect width="232" height="64" fill="#111"/></svg>"##;
        let svg_b = r##"<svg xmlns="http://www.w3.org/2000/svg" width="232" height="64"><rect width="232" height="64" fill="#06c"/></svg>"##;
        std::fs::write(dir.join("btn-a.svg"), svg_a).unwrap();
        std::fs::write(dir.join("btn-b.svg"), svg_b).unwrap();
        let md = r##"<h1 align="center">Quiet</h1>

<p align="center">
  <b>Fast, quiet notes.</b><br>
  Built with Rust + GPUI.
</p>

<p align="center">
  <a href="https://example.com">Website</a> · <a href="#features">Features</a>
</p>

<p align="center">
  <a href="https://example.com/mac"><img src="btn-a.svg" height="56" alt="macOS"></a>
  &nbsp;
  <a href="https://example.com/win"><img src="btn-b.svg" height="56" alt="Windows"></a>
</p>

## Features
"##;
        let bytes = render_docx("Quiet", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let rels = String::from_utf8(files["word/_rels/document.xml.rels"].clone()).unwrap();
        assert!(doc.contains("\"Title\"") && doc.contains("Quiet"), "HTML h1 heading exported");
        assert!(doc.contains("Fast, quiet notes."), "HTML bold tagline exported");
        assert!(doc.contains("Built with Rust + GPUI."), "HTML second line after <br> exported");
        assert!(doc.contains("<w:br/>"), "HTML <br> exported");
        assert!(doc.contains("Website") && rels.contains("https://example.com"), "HTML external link exported");
        assert!(doc.contains("<w:hyperlink w:anchor=\"_Toc_2\""), "HTML #anchor link jumps to heading bookmark");
        let drawing_count = doc.matches("<w:drawing>").count();
        assert_eq!(drawing_count, 2, "both side-by-side HTML images exported, got {drawing_count}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn docx_inline_span_footnote_namespaces_svg_guid_and_nested_list_overrides() {
        let dir = std::env::temp_dir().join(format!("md-docx-reg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#2563eb"/></svg>"##;
        std::fs::write(dir.join("badge.svg"), svg).unwrap();

        let md = "颜色 <span style=\"color:#ff0000\">红字</span> 脚注[^1] 与代码脚注[^2]\n\n1. 外层\n\n   5. 内层从5起\n\n![badge](badge.svg)\n\n[^1]: 带图脚注 ![b](badge.svg)\n\n[^2]:\n    ```rust\n    fn ok() {}\n    ```\n";
        let bytes = render_docx("Reg", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let numbering = String::from_utf8(files["word/numbering.xml"].clone()).unwrap();
        let footnotes = String::from_utf8(files["word/footnotes.xml"].clone()).unwrap();

        // <span> 不得被误判成 <s> 删除线，应输出正确前景色
        let red_at = doc.find("红字").expect("red text present");
        let run_start = doc[..red_at].rfind("<w:r>").unwrap();
        let red_run = &doc[run_start..red_at];
        assert!(red_run.contains("w:val=\"FF0000\""), "span color missing: {red_run}");
        assert!(!red_run.contains("<w:strike/>"), "span misclassified as strike: {red_run}");

        // SVG 扩展必须使用官方 asvg:svgBlip GUID
        assert!(doc.contains("{96DAC541-7B7A-43D3-8B79-37D633B846F1}"));
        assert!(!doc.contains("{28A0092B-C50C-407E-A947-70E740481C1C}"));

        // footnotes.xml 必须声明完整 DrawingML / SVG 命名空间，且代码脚注非空含 footnoteRef 与语法高亮代码内容
        assert!(footnotes.contains("xmlns:wp="));
        assert!(footnotes.contains("xmlns:a="));
        assert!(footnotes.contains("xmlns:pic="));
        assert!(footnotes.contains("xmlns:asvg="));
        assert!(footnotes.contains(">fn<") && footnotes.contains(">ok<"), "code block missing in footnote: {footnotes}");
        assert!(footnotes.matches("<w:footnoteRef/>").count() >= 2);

        // 嵌套有序列表起始编号覆写必须写在对应 ilvl="1"
        assert!(
            numbering.contains("<w:lvlOverride w:ilvl=\"1\"><w:startOverride w:val=\"5\"/>"),
            "nested ordered list override missing: {numbering}"
        );

        // 截断的 MathML 输入不得在 math_omml 解析中 panic
        let _ = math_omml::mathml_to_omml_inner("<math><mi");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn strikethrough_requires_double_tilde_in_docx() {
        let md = "同城（~1 ms）放大 20~60 倍，真正 ~~删除~~。\n";
        let bytes = render_docx("Strike", md, &ExportScope::new(None)).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        assert!(doc.contains("同城（~1 ms）放大 20~60 倍"), "single tilde text altered: {doc}");
        assert_eq!(doc.matches("<w:strike/>").count(), 1, "only double tilde should strike: {doc}");
    }

    #[test]
    fn docx_export_blocks_out_of_root_and_non_image_files() {
        let base = std::env::temp_dir().join(format!(
            "plume-docx-sec-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let doc_dir = base.join("doc");
        let outside_dir = base.join("outside");
        std::fs::create_dir_all(&doc_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let png = crate::media::image_cache::encode_rgba_to_png(&[255, 0, 0, 255], 1, 1).unwrap();
        std::fs::write(outside_dir.join("secret.png"), &png).unwrap();
        std::fs::write(doc_dir.join("notes.txt"), "PRIVATE_SECRET_DATA").unwrap();

        let md = "![outside](../outside/secret.png)\n\n![txt](notes.txt)\n";
        let bytes = render_docx("Sec", md, &ExportScope::new(Some(&doc_dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        assert!(
            !files.keys().any(|k| k.starts_with("word/media/")),
            "out-of-root image and non-image file must not be embedded into word/media/: {:?}",
            files.keys().collect::<Vec<_>>()
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn parts(md: &str) -> (String, String) {
        let files = unzip_and_verify(&render_docx("t", md, &ExportScope::new(None)).unwrap());
        let text = |name: &str| files.get(name).map(|b| String::from_utf8(b.clone()).unwrap()).unwrap_or_default();
        let (doc, notes) = (text("word/document.xml"), text("word/footnotes.xml"));
        // 每一处引用都要在本部分的关系表里有着落，不然 Word 显示空框或报损坏
        for (part, rels) in [(&doc, text("word/_rels/document.xml.rels")), (&notes, text("word/_rels/footnotes.xml.rels"))] {
            for attr in ["r:embed=\"", "r:id=\""] {
                for (at, _) in part.match_indices(attr) {
                    let id = part[at + attr.len()..].split('"').next().unwrap();
                    assert!(rels.contains(&format!("Id=\"{id}\"")), "{id} missing in {rels}");
                }
            }
        }
        assert!(!doc.contains("</w:tbl>\n</w:tc>") && !doc.contains("</w:tbl></w:tc>"), "a cell must end with a paragraph");
        assert!(!doc.contains("</w:tbl>\n<w:tbl>"), "tables next to each other would merge");
        (doc, notes)
    }

    #[test]
    fn html_tables_stay_apart_and_honour_colspan() {
        let table = "<table><tr><th>A</th><th>B</th></tr><tr><td colspan=\"2\">合并</td></tr></table>\n";
        let (doc, _) = parts(&format!("> [!NOTE]\n> x\n>\n> {table}\n{table}\n{table}\n```js\na\n```\n"));
        assert_eq!(doc.matches("<w:gridSpan w:val=\"2\"/>").count(), 3, "{doc}");
        assert_eq!(doc.matches("<w:tbl>").count(), 5, "{doc}");
    }

    #[test]
    fn footnotes_may_mention_each_other_and_hold_diagrams() {
        let md = "a[^1] b[^2] c[^3]\n\n[^1]: 一，见[^2]\n[^2]: 二，见[^1]，见[^2]\n[^3]: 图\n\n    ```mermaid\n    flowchart LR\n    A-->B\n    ```\n";
        let (doc, notes) = parts(md);
        assert_eq!(doc.matches("<w:footnoteReference ").count(), 3);
        assert!(!notes.contains("<w:footnoteReference "), "{notes}");
        assert_eq!(notes.matches("二，见").count(), 2, "{notes}");
        assert!(notes.contains("<w:drawing>") && notes.contains("prst=\"rect\""), "{notes}");
        assert!(!notes.contains("asvg:svgBlip"), "Mermaid in footnotes must also avoid svgBlip: {notes}");
    }

    #[test]
    fn inline_html_keeps_links_code_and_the_style_around_it() {
        let (doc, _) = parts("**甲 <b>乙</b> 丙** <a href=\"https://e.com\">链接</a> <code>代码</code> <b>没关\n\nhttps://e.com/?a==b==\n");
        let run = |text: &str| {
            let at = doc.find(&format!("{text}</w:t>")).unwrap_or_else(|| panic!("{text}: {doc}"));
            doc[doc[..at].rfind("<w:r>").unwrap()..at].to_string()
        };
        assert!(run("丙").contains("<w:b/>"), "{doc}");
        assert!(run("代码").contains("InlineCode"), "{doc}");
        assert!(run("链接").contains(xml::ACCENT) && doc.matches("<w:hyperlink r:id").count() == 2, "{doc}");
        assert!(!run("没关").contains("<w:b/>"), "{doc}");
        assert!(doc.contains("https://e.com/?a==b==</w:t>"), "{doc}");
    }

    #[test]
    fn every_list_item_gets_its_number() {
        let (doc, _) = parts("1. 一\n2.\n3. ```js\n   a\n   ```\n4. ## 四\n5. 五\n");
        assert_eq!(doc.matches("<w:numPr>").count(), 5, "{doc}");
    }

    #[test]
    fn heading_links_survive_headings_in_footnotes_and_empty_ones() {
        let (doc, _) = parts("# 一\n\n<h2></h2>\n\nx[^1]\n\n## 二\n\n[去三](#三)\n\n[^1]: 注\n\n    ### 注题\n\n## 三\n\n[TOC]\n");
        let at = doc.find("去三").unwrap();
        let link = &doc[doc[..at].rfind("w:anchor=\"").unwrap() + 10..];
        let name = &link[..link.find('"').unwrap()];
        let bookmark = doc.find(&format!("w:name=\"{name}\"")).unwrap();
        assert!(doc[bookmark..].find("三</w:t>").unwrap() < 200, "{doc}");
    }

    #[test]
    fn sideways_photos_are_turned_upright() {
        // 2×1 的 JPEG，EXIF 记着要转 90°
        let image = image::RgbImage::from_pixel(2, 1, image::Rgb([200, 10, 10]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&image).unwrap();
        let exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        jpeg.splice(2..2, exif.iter().copied());
        let dir = std::env::temp_dir().join(format!("plume-docx-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.jpg"), jpeg).unwrap();
        let bytes = render_docx("t", "![p](p.jpg)\n", &ExportScope::new(Some(&dir))).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let photo = image::load_from_memory(&unzip_and_verify(&bytes)["word/media/image1.jpeg"]).unwrap();
        assert_eq!((photo.width(), photo.height()), (1, 2));
    }

    #[test]
    fn a_carousel_is_exported_page_by_page() {
        let md = "````carousel\n一页\n<!-- slide -->\n![图注](nope.png)\n<!-- slide -->\n- 三页\n````\n\n尾\n";
        let files = unzip_and_verify(&render_docx("t", md, &ExportScope::new(None)).unwrap());
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let at = |s: &str| doc.find(s).unwrap_or_else(|| panic!("少了 {s}"));
        assert!(at("一页") < at("图注") && at("图注") < at("三页") && at("三页") < at("尾"));
        assert!(!doc.contains("slide") && !doc.contains("carousel"));
    }

    #[test]
    fn mermaid_diagrams_export_as_hd_png_without_svg_blip() {
        let md = "```mermaid\nflowchart LR\n  A[\"Step 1: Fetch SIEM Tasks (200ms)\"] --> B[\"Step 2: Parse JSON & Normalize\"]\n  B --> C[\"Step 3: Enrich OCSF Fields\"]\n  C --> D[\"Step 4: Send HTTPS mTLS Gateway\"]\n  D --> E[\"Step 5: Record Latency & Update State\"]\n  D -.-> F[\"Step 6: Retry Queue Buffer\"]\n```\n";
        let bytes = render_docx("Mermaid HD", md, &ExportScope::new(None)).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        let types = String::from_utf8(files["[Content_Types].xml"].clone()).unwrap();
        assert!(!doc.contains("asvg:svgBlip"), "Mermaid must not emit asvg:svgBlip");
        assert!(doc.contains("prst=\"rect\""), "Mermaid diagram must keep square corners");
        assert!(!files.keys().any(|k| k.ends_with(".svg")), "no .svg asset should be packaged for Mermaid");
        assert!(!types.contains("Extension=\"svg\""));

        let png = files.get("word/media/image1.png").expect("Mermaid PNG present");
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(png))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        // 宽流程图应基于 SVG 原始尺寸放大（远高于旧版 A4 600px × 2 = 1200px），且受单边 8192px 上限保护
        assert!(w > 1800 && w <= 8192, "expected HD natural-scale PNG width, got {w}x{h}");
        assert!(h > 200 && h <= 8192, "unexpected height {w}x{h}");

        let cx_at = doc.find("<wp:extent cx=\"").unwrap() + 15;
        let cx: i64 = doc[cx_at..][..doc[cx_at..].find('"').unwrap()].parse().unwrap();
        assert!(cx <= xml::MAX_IMAGE_W_EMU, "display width {cx} must fit A4 content area");
    }

    #[test]
    fn complex_local_svg_drops_svg_blip_while_simple_icon_keeps_it() {
        let dir = std::env::temp_dir().join(format!(
            "plume-docx-svg-policy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 轻量图标保留双轨，并支持放大显示尺寸高清光栅化
        std::fs::write(
            dir.join("simple.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#06c"/></svg>"##,
        )
        .unwrap();
        // 复杂流程图 SVG（含 marker + 宽画布 + 多 text）必须去掉 asvg:svgBlip，只嵌高清 PNG
        let complex_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="2400" height="500"><defs><marker id="a" viewBox="0 0 10 10" refX="5" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z"/></marker></defs>{}</svg>"##,
            (0..12)
                .map(|i| format!(r##"<rect x="{}" y="50" width="160" height="80" fill="#eef"/><text x="{}" y="95">Node {i}</text>"##, i * 190 + 10, i * 190 + 30))
                .collect::<String>()
        );
        std::fs::write(dir.join("complex.svg"), complex_svg).unwrap();

        let md = "![simple](simple.svg)\n\n<img src=\"simple.svg\" width=\"360\" />\n\n![complex](complex.svg)\n";
        let bytes = render_docx("SVG Policy", md, &ExportScope::new(Some(&dir))).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();

        // 前两处 simple.svg 保留双轨，第三处 complex.svg 不得附带 asvg:svgBlip
        assert_eq!(doc.matches("asvg:svgBlip").count(), 2, "only the 2 simple SVGs should emit svgBlip");
        assert_eq!(doc.matches("prst=\"rect\"").count(), 3, "all SVGs keep square corners");

        // 32px simple.svg 被 width="360" 拉大时，PNG 兜底图应达到 3×360 = 1080px（而非模糊 96px）
        let mut png_dims: Vec<(u32, u32)> = files
            .iter()
            .filter(|(k, _)| k.starts_with("word/media/") && k.ends_with(".png"))
            .map(|(_, v)| {
                image::ImageReader::new(std::io::Cursor::new(v))
                    .with_guessed_format()
                    .unwrap()
                    .into_dimensions()
                    .unwrap()
            })
            .collect();
        png_dims.sort_unstable();
        assert_eq!(png_dims[0], (96, 96), "32x32 icon at 3x: {png_dims:?}");
        assert_eq!(png_dims[1], (1080, 1080), "upscaled 360px icon at 3x: {png_dims:?}");
        assert!(png_dims[2].0 >= 4800 && png_dims[2].0 <= 8192, "2400x500 complex SVG rendered HD: {png_dims:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn docx_export_renders_cjk_friendly_bold_with_quotes() {
        let md = "中文**“100% 原生组件示例”**正文。\n";
        let bytes = render_docx("CJK Bold", md, &ExportScope::new(None)).unwrap();
        let files = unzip_and_verify(&bytes);
        let doc = String::from_utf8(files["word/document.xml"].clone()).unwrap();
        assert!(!doc.contains("**"), "raw asterisks must not remain in DOCX: {doc}");
        assert!(doc.contains("<w:b/>"), "bold run must be emitted: {doc}");
        assert!(doc.contains("“100% 原生组件示例”"), "{doc}");
    }
}
