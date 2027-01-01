//! 轻量级纯 Rust HTML 片段解析器：将 Markdown 中的 `HtmlBlock`（如居中标题、徽章行、下载按钮、
//! `<picture>` 暗色适配图、`<details>` 折叠块、HTML 表格与列表等）无损降低为语义化渲染树，
//! 供编辑器所见即所得视图直接以原生 GPUI 元素渲染（同时保留原 HTML 源码 100% 字节无损往返）。

mod color;
mod dom;
mod images;
mod lower;
mod tag_balance;

use std::collections::HashMap;

pub use color::rgba_to_hex6;
use dom::parse_open_tag;
pub(crate) use dom::{DomElement, DomNode, parse_dom};
pub use images::{ImageSrc, image_srcs, media_srcs};
use lower::{apply_tag_semantic_style, lower_blocks};
pub use tag_balance::{
    is_multiblock_details_close, is_multiblock_details_open, is_pure_details_close,
    parse_multiblock_details_open, push_net_unclosed_html_tags, unclosed_html_tag_for_closing_slash,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HtmlAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HtmlDim {
    Px(f32),
    Percent(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct HtmlImg {
    pub src: String,
    pub alt: String,
    pub width: Option<HtmlDim>,
    pub height: Option<HtmlDim>,
    pub dark_src: Option<String>,
    pub light_src: Option<String>,
}

impl HtmlImg {
    /// 按当前主题选择最终展示的图片地址（支持 `<picture><source media="(prefers-color-scheme: ...)">`）。
    pub fn effective_src(&self, dark: bool) -> &str {
        if dark {
            self.dark_src
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.src)
        } else {
            self.light_src
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.src)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HtmlTextStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub kbd: bool,
    pub mark: bool,
    pub small: bool,
    pub big: bool,
    pub sup: bool,
    pub sub: bool,
    /// 前景文字颜色（RGBA，支持 `<font color="...">` 与 `style="color: ..."`）
    pub color: Option<[u8; 4]>,
    /// 文字背景色（RGBA，支持 `style="background-color: ..."` / `background: ...`）
    pub bg_color: Option<[u8; 4]>,
    /// 显式字号（单位 0.1px，如 `180` = `18.0px`；用 `u16` 保持 `Eq`）
    pub font_size_x10: Option<u16>,
    /// `<abbr title="...">` 悬停解释提示
    pub abbr_title: Option<String>,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HtmlInline {
    Text { text: String, style: HtmlTextStyle },
    Image { img: HtmlImg, link: Option<String> },
    Break,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HtmlTableCell {
    pub header: bool,
    pub align: HtmlAlign,
    pub colspan: usize,
    pub bg_color: Option<[u8; 4]>,
    pub inlines: Vec<HtmlInline>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtmlMediaKind {
    Audio,
    Iframe,
    Embed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HtmlBlock {
    Heading {
        level: u8,
        align: HtmlAlign,
        inlines: Vec<HtmlInline>,
    },
    Paragraph {
        align: HtmlAlign,
        inlines: Vec<HtmlInline>,
    },
    Container {
        align: HtmlAlign,
        bg_color: Option<[u8; 4]>,
        border_color: Option<[u8; 4]>,
        children: Vec<HtmlBlock>,
    },
    Blockquote {
        children: Vec<HtmlBlock>,
    },
    Details {
        open: bool,
        summary: Vec<HtmlInline>,
        children: Vec<HtmlBlock>,
    },
    List {
        ordered: bool,
        items: Vec<Vec<HtmlBlock>>,
    },
    DefinitionList {
        items: Vec<(Vec<HtmlInline>, Vec<HtmlBlock>)>,
    },
    Table {
        caption: Option<Vec<HtmlInline>>,
        rows: Vec<Vec<HtmlTableCell>>,
    },
    Pre {
        code: String,
    },
    Progress {
        value: f32,
        max: f32,
        label: String,
    },
    MediaLink {
        kind: HtmlMediaKind,
        src: String,
        title: String,
    },
    HorizontalRule,
}

/// 将一段 HTML 块源码解析为可供 WYSIWYG 渲染的语义块树。
/// 对任意不完整或容错 HTML 均保证安全不 panic。
pub fn parse_html_block(html: &str) -> Vec<HtmlBlock> {
    let dom = parse_dom(html);
    lower_blocks(&dom, HtmlAlign::Left, &HtmlTextStyle::default())
}

/// 解析单个原始 HTML 开始标签（如 `<font color="red" size="5">` 或 `<span style="color:#2563eb; background:#eff6ff">`）
/// 中的样式属性，供行内 Markdown 解析器与块级 HTML 解析器共用一套完整的颜色/样式引擎。
pub fn parse_inline_open_tag_style(tag: &str, raw_open_tag: &str) -> HtmlTextStyle {
    let mut style = HtmlTextStyle::default();
    if let Some((parsed_tag, attrs, _, _)) = parse_open_tag(raw_open_tag, 0) {
        let t = if parsed_tag.is_empty() { tag } else { parsed_tag.as_str() };
        apply_tag_semantic_style(t, &attrs, &mut style);
    } else {
        apply_tag_semantic_style(tag, &HashMap::new(), &mut style);
    }
    style
}

/// 判断解析结果是否包含用户可见内容（纯注释、空容器、`<script>`/`<style>` 等返回 `false`，回退源码卡片）。
pub fn has_visible_content(blocks: &[HtmlBlock]) -> bool {
    blocks.iter().any(block_is_visible)
}

fn block_is_visible(block: &HtmlBlock) -> bool {
    match block {
        HtmlBlock::Heading { inlines, .. } | HtmlBlock::Paragraph { inlines, .. } => {
            inlines_are_visible(inlines)
        }
        HtmlBlock::Container { children, .. } | HtmlBlock::Blockquote { children } => {
            children.iter().any(block_is_visible)
        }
        HtmlBlock::Details {
            summary, children, ..
        } => inlines_are_visible(summary) || children.iter().any(block_is_visible),
        HtmlBlock::List { items, .. } => items
            .iter()
            .any(|item| item.iter().any(block_is_visible)),
        HtmlBlock::DefinitionList { items } => items
            .iter()
            .any(|(term, desc)| inlines_are_visible(term) || desc.iter().any(block_is_visible)),
        HtmlBlock::Table { caption, rows } => {
            caption.as_deref().is_some_and(inlines_are_visible)
                || rows
                    .iter()
                    .any(|row| row.iter().any(|cell| inlines_are_visible(&cell.inlines)))
        }
        HtmlBlock::Pre { code } => !code.trim().is_empty(),
        HtmlBlock::Progress { .. } | HtmlBlock::MediaLink { .. } | HtmlBlock::HorizontalRule => true,
    }
}

fn inlines_are_visible(inlines: &[HtmlInline]) -> bool {
    inlines.iter().any(|item| match item {
        HtmlInline::Text { text, .. } => text.chars().any(|c| !c.is_whitespace() || c == '\u{00A0}'),
        HtmlInline::Image { img, .. } => !img.src.is_empty() || img.dark_src.is_some() || img.light_src.is_some(),
        HtmlInline::Break => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::color::{parse_css_color, parse_html_color};

    #[test]
    fn absurdly_deep_nesting_does_not_overflow_the_stack() {
        let html = format!("{}x{}", "<div>".repeat(5000), "</div>".repeat(5000));
        // 和 Windows 主线程默认的栈一样大
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let blocks = parse_html_block(&html);
                assert!(has_visible_content(&blocks));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn parses_centered_heading_and_tagline_with_br() {
        let blocks = parse_html_block(r#"<h1 align="center">Quiet</h1>"#);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            HtmlBlock::Heading {
                level,
                align,
                inlines,
            } => {
                assert_eq!(*level, 1);
                assert_eq!(*align, HtmlAlign::Center);
                assert_eq!(
                    inlines,
                    &vec![HtmlInline::Text {
                        text: "Quiet".to_string(),
                        style: HtmlTextStyle::default(),
                    }]
                );
            }
            other => panic!("unexpected block: {other:?}"),
        }

        let tagline = r#"<p align="center">
  <b>又快又安静的笔记，就放在你自己的电脑上。</b><br>
  用 Rust + GPUI 原生绘制的笔记应用。
</p>"#;
        let blocks = parse_html_block(tagline);
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            HtmlBlock::Paragraph { align, inlines } => {
                assert_eq!(*align, HtmlAlign::Center);
                assert_eq!(inlines.len(), 3);
                assert!(matches!(
                    &inlines[0],
                    HtmlInline::Text { text, style } if text == "又快又安静的笔记，就放在你自己的电脑上。" && style.bold
                ));
                assert_eq!(inlines[1], HtmlInline::Break);
                assert!(matches!(
                    &inlines[2],
                    HtmlInline::Text { text, style } if text == "用 Rust + GPUI 原生绘制的笔记应用。" && !style.bold
                ));
            }
            other => panic!("unexpected block: {other:?}"),
        }
    }

    #[test]
    fn parses_badges_download_buttons_and_full_width_image() {
        let html = r#"<p align="center">
  <a href="https://download.quiet.md/mac.dmg"><img src="docs/images/download-macos.svg" height="56" alt="下载 macOS 版"></a>
  &nbsp;
  <a href="https://download.quiet.md/win.exe"><img src="docs/images/download-windows.svg" height="56" alt="下载 Windows 版"></a>
</p>"#;
        let blocks = parse_html_block(html);
        assert_eq!(blocks.len(), 1);
        let HtmlBlock::Paragraph { align, inlines } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(*align, HtmlAlign::Center);
        let imgs: Vec<_> = inlines
            .iter()
            .filter_map(|i| match i {
                HtmlInline::Image { img, link } => Some((img, link)),
                _ => None,
            })
            .collect();
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].0.src, "docs/images/download-macos.svg");
        assert_eq!(imgs[0].0.height, Some(HtmlDim::Px(56.0)));
        assert_eq!(imgs[0].1.as_deref(), Some("https://download.quiet.md/mac.dmg"));
        assert_eq!(imgs[1].0.src, "docs/images/download-windows.svg");

        let hero = r#"<p align="center"><img src="docs/images/readme-home.webp" width="100%" alt="首页截图"></p>"#;
        let hero_blocks = parse_html_block(hero);
        let HtmlBlock::Paragraph { inlines, .. } = &hero_blocks[0] else {
            panic!("expected hero paragraph");
        };
        assert!(matches!(
            &inlines[0],
            HtmlInline::Image { img, .. } if img.width == Some(HtmlDim::Percent(100.0)) && img.src == "docs/images/readme-home.webp"
        ));
    }

    #[test]
    fn parses_picture_with_dark_and_light_sources() {
        let html = r#"<a href="https://www.star-history.com/#a/b">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=a/b&amp;theme=dark" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=a/b" />
  </picture>
</a>"#;
        let blocks = parse_html_block(html);
        assert_eq!(blocks.len(), 1);
        let HtmlBlock::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(inlines.len(), 1);
        let HtmlInline::Image { img, link } = &inlines[0] else {
            panic!("expected image");
        };
        assert_eq!(link.as_deref(), Some("https://www.star-history.com/#a/b"));
        assert_eq!(img.effective_src(false), "https://api.star-history.com/svg?repos=a/b");
        assert_eq!(
            img.effective_src(true),
            "https://api.star-history.com/svg?repos=a/b&theme=dark"
        );
    }

    #[test]
    fn comments_and_scripts_have_no_visible_content_and_malformed_html_never_panics() {
        assert!(!has_visible_content(&parse_html_block("<!-- just a comment -->")));
        assert!(!has_visible_content(&parse_html_block("<script>alert(1)</script>")));
        // 正在输入到一半的残缺 UTF-8/中文 HTML 不得 panic
        let partial = parse_html_block("<p align=\"center\"><b>未闭合中文<img src=\"a.png");
        assert!(has_visible_content(&partial));
    }

    #[test]
    fn classifies_multiblock_details_open_and_close_tags() {
        let open_html = "<details>\n<summary>完整基准测试数据（13 项场景）</summary>";
        assert!(is_multiblock_details_open(open_html));
        assert!(!is_multiblock_details_close(open_html));
        let (default_open, summary, trailing) =
            parse_multiblock_details_open(open_html).expect("details opener");
        assert!(!default_open);
        assert!(trailing.is_empty());
        assert!(matches!(
            summary.as_slice(),
            [HtmlInline::Text { text, .. }] if text == "完整基准测试数据（13 项场景）"
        ));

        let open_default = "<details open>\n<summary>Expanded</summary>";
        assert!(parse_multiblock_details_open(open_default).unwrap().0);

        assert!(is_multiblock_details_close("</details>"));
        assert!(is_pure_details_close("  </details> <!-- end --> "));
        assert!(!is_multiblock_details_open("<details><summary>Self</summary><p>Hi</p></details>"));
        assert!(!is_multiblock_details_close("<details><summary>Self</summary><p>Hi</p></details>"));
    }

    #[test]
    fn parses_font_span_css_colors_and_extended_html_elements() {
        // 1. 颜色解析：命名色、Hex、rgb/rgba、hsl/hsla、裸 hex
        assert_eq!(parse_css_color("red"), Some([255, 0, 0, 255]));
        assert_eq!(parse_css_color("DodgerBlue"), Some([30, 144, 255, 255]));
        assert_eq!(parse_css_color("#f0a"), Some([255, 0, 170, 255]));
        assert_eq!(parse_css_color("#2563eb"), Some([37, 99, 235, 255]));
        assert_eq!(parse_css_color("rgb(16, 185, 129)"), Some([16, 185, 129, 255]));
        assert_eq!(parse_css_color("rgba(255, 0, 0, 0.5)"), Some([255, 0, 0, 128]));
        assert_eq!(parse_css_color("hsl(120, 100%, 50%)"), Some([0, 255, 0, 255]));
        assert_eq!(parse_html_color("ff0000"), Some([255, 0, 0, 255]));

        // 2. `<font color="red" size="5">` 与 `<span style="...">`
        let html = r#"<p><font color="red" size="5">警告</font> <span style="color:#2563eb; background-color:#eff6ff; font-weight:bold; font-style:italic; text-decoration:underline">重点</span></p>"#;
        let blocks = parse_html_block(html);
        let HtmlBlock::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(matches!(
            &inlines[0],
            HtmlInline::Text { text, style }
                if text == "警告" && style.color == Some([255, 0, 0, 255]) && style.font_size_x10 == Some(220)
        ));
        assert!(inlines.iter().any(|it| matches!(
            it,
            HtmlInline::Text { text, style }
                if text == "重点"
                    && style.color == Some([37, 99, 235, 255])
                    && style.bg_color == Some([239, 246, 255, 255])
                    && style.bold
                    && style.italic
                    && style.underline
        )));

        // 3. `<dl>` 定义列表、`<progress>` 进度条、带 `<caption>`/`colspan`/`bgcolor` 的表格、`<ruby>`、`<q>`、`<abbr>`、内联 `<svg>`
        let dl = parse_html_block("<dl><dt>Rust</dt><dd>Systems language</dd></dl>");
        assert!(matches!(&dl[0], HtmlBlock::DefinitionList { items } if items.len() == 1));

        let prog = parse_html_block("<progress value=\"75\" max=\"100\">下载进度</progress>");
        assert!(matches!(
            &prog[0],
            HtmlBlock::Progress { value, max, label } if (*value - 75.0).abs() < 0.01 && (*max - 100.0).abs() < 0.01 && label == "下载进度"
        ));

        let tbl = parse_html_block(
            "<table><caption>标题</caption><tr><th colspan=\"2\" bgcolor=\"#f3f4f6\">合并表头</th></tr></table>",
        );
        assert!(matches!(
            &tbl[0],
            HtmlBlock::Table { caption: Some(_), rows }
                if rows[0][0].colspan == 2 && rows[0][0].bg_color == Some([243, 244, 246, 255])
        ));

        let rich = parse_html_block(
            r#"<p><q>引用</q> <abbr title="HyperText">HTML</abbr> <ruby>汉<rt>hàn</rt></ruby> <input type="checkbox" checked> <svg width="16" height="16"><circle r="8"/></svg></p>"#,
        );
        let HtmlBlock::Paragraph { inlines, .. } = &rich[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { text, .. } if text.contains('“'))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { style, .. } if style.abbr_title.as_deref() == Some("HyperText"))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { text, .. } if text.contains("hàn"))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Text { text, .. } if text.contains('☑'))));
        assert!(inlines.iter().any(|i| matches!(i, HtmlInline::Image { img, .. } if img.src.starts_with("data:image/svg+xml;base64,"))));
    }

    #[test]
    fn autocompletes_nearest_unclosed_html_tag_on_closing_slash() {
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<font color=\"red\">").as_deref(),
            Some("font")
        );
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<font color=\"red\">红色正文").as_deref(),
            Some("font")
        );
        // 嵌套栈：先闭合内层 `b`，再闭合外层 `div`
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<div align=\"center\"><b>Hello").as_deref(),
            Some("b")
        );
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<div align=\"center\"><b>Hello</b>").as_deref(),
            Some("div")
        );
        assert_eq!(
            unclosed_html_tag_for_closing_slash("<div align=\"center\"><b>Hello</b></div>"),
            None
        );
        // 忽略空元素 `<br>` / `<img>`、自闭合 `<svg/>`、注释、行内反引号代码与自动链接
        assert_eq!(
            unclosed_html_tag_for_closing_slash(
                "<p>a<br>b<img src=\"x.png\"><!-- <span> -->`<div>`<https://a.com><svg />"
            )
            .as_deref(),
            Some("p")
        );
        // 跨块栈：前序 `<details><summary>T</summary>` 跨块延续到后续闭合
        let mut stack = Vec::new();
        push_net_unclosed_html_tags("<details>\n<summary>T</summary>", &mut stack);
        assert_eq!(stack, vec!["details".to_string()]);
    }

    #[test]
    fn implicit_table_cell_and_row_autoclose_produces_multiple_rows() {
        let blocks = parse_html_block("<table><tr><td>A<tr><td>B</table>");
        let HtmlBlock::Table { rows, .. } = &blocks[0] else {
            panic!("expected table, got {blocks:?}");
        };
        assert_eq!(rows.len(), 2, "unclosed <tr><td> must auto-close both td and tr on next <tr>");
    }
}
