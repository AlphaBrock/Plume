//! 演示模式的分页规则（见 `docs/design/SLIDES_MODE_DESIGN.md`）。
//!
//! 分页不直接看 `RichDoc`，而是看一串中性的块类型 [`SlideUnit`]：编辑区的 `RichDoc` 和以后导出用的
//! markdown-rs AST 各自映射成这串类型，屏幕上播放和导出的分页就能保持一致。
//!
//! 自动规则（默认）：
//! - `---` 一定分页，分割线本身不上屏；
//! - H1、H2 各开新页，但前面只有标题、还没有正文时不分（连续的标题留在同一页）；
//! - 第一个标题之前的内容自然成为第一页（封面）；
//! - 多块 `<details>` 组整组留在同一页，组内的标题和分割线不分页；
//! - 一页里没有任何上屏的块就丢掉。

use std::ops::Range;

use crate::markdown::html_ast;
use crate::markdown::richtext::{RichBlock, RichDoc};

/// 分页看的块类型
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlideUnit {
    /// 标题（级别 1–6）
    Heading(u8),
    /// 分割线 `---`
    Rule,
    /// 不上屏的块：Frontmatter、链接定义、脚注定义、空段落、只有注释的 HTML 块
    Skip,
    /// 其余内容
    Content,
}

/// 在哪里分页；Frontmatter 里写 `slides: hr` / `slides: headings` 可以改
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SplitRule {
    /// 分割线和 H1/H2 都分页
    #[default]
    Auto,
    /// 只认分割线
    Rules,
    /// 只按标题（分割线照常画出来）
    Headings,
}

impl SplitRule {
    fn rules_split(self) -> bool {
        !matches!(self, Self::Headings)
    }

    fn headings_split(self) -> bool {
        !matches!(self, Self::Rules)
    }

    /// 从 Frontmatter 的 YAML 里读 `slides:`；没写或认不出时用自动规则
    pub(crate) fn from_frontmatter(yaml: &str) -> Self {
        for line in yaml.lines() {
            let Some(value) = line.trim().strip_prefix("slides:") else {
                continue;
            };
            let value = value.split('#').next().unwrap_or("").trim().trim_matches(['"', '\'']);
            return match value.to_ascii_lowercase().as_str() {
                "hr" | "rule" | "rules" => Self::Rules,
                "headings" | "heading" => Self::Headings,
                _ => Self::Auto,
            };
        }
        Self::Auto
    }
}

/// 这一块在放映时是否画出来
pub(crate) fn unit_shows(unit: SlideUnit, rule: SplitRule) -> bool {
    match unit {
        SlideUnit::Skip => false,
        SlideUnit::Rule => !rule.rules_split(),
        SlideUnit::Heading(_) | SlideUnit::Content => true,
    }
}

/// 按规则分页，返回每页覆盖的块下标区间（区间内可能有不上屏的块）。
/// `atomic` 是不能拆开的块区间（多块 `<details>` 组，`开块..闭块 + 1`）。
pub(crate) fn split_slides(units: &[SlideUnit], atomic: &[Range<usize>], rule: SplitRule) -> Vec<Range<usize>> {
    let n = units.len();
    // 组内（开块之后到闭块）不分页
    let mut inside = vec![false; n];
    for r in atomic {
        for flag in inside.iter_mut().take(r.end.min(n)).skip(r.start + 1) {
            *flag = true;
        }
    }

    let mut slides = Vec::new();
    let mut start = 0;
    // 本页已有正文（不算 H1/H2）
    let mut has_body = false;
    // 本页已有上屏的块
    let mut has_visible = false;
    for (i, &unit) in units.iter().enumerate() {
        match unit {
            SlideUnit::Rule if rule.rules_split() && !inside[i] => {
                if has_visible {
                    slides.push(start..i);
                }
                start = i + 1;
                has_body = false;
                has_visible = false;
            }
            SlideUnit::Heading(level) if level <= 2 => {
                if rule.headings_split() && !inside[i] && has_body {
                    slides.push(start..i);
                    start = i;
                    has_body = false;
                }
                has_visible = true;
            }
            SlideUnit::Skip => {}
            SlideUnit::Heading(_) | SlideUnit::Content | SlideUnit::Rule => {
                has_body = true;
                has_visible = true;
            }
        }
    }
    if has_visible {
        slides.push(start..n);
    }
    slides
}

/// 第 `block` 块所在的页；它落在两页之间（比如分割线上）时取后一页
pub(crate) fn slide_at(slides: &[Range<usize>], block: usize) -> usize {
    slides
        .iter()
        .position(|r| block < r.end)
        .unwrap_or(slides.len().saturating_sub(1))
}

/// `RichDoc` 各块的分页类型
pub(crate) fn doc_units(doc: &RichDoc) -> Vec<SlideUnit> {
    doc.blocks.iter().map(block_unit).collect()
}

fn block_unit(block: &RichBlock) -> SlideUnit {
    match block {
        RichBlock::Frontmatter { .. } | RichBlock::Definition { .. } | RichBlock::FootnoteDef { .. } => {
            SlideUnit::Skip
        }
        RichBlock::Paragraph { content, .. } if content.is_empty() => SlideUnit::Skip,
        RichBlock::Heading { level, .. } => SlideUnit::Heading(*level),
        RichBlock::ThematicBreak { .. } => SlideUnit::Rule,
        // 只有注释的 HTML 块（如 `<!-- note: ... -->`）不上屏；`<details>` 的开合标签和视频照常
        RichBlock::HtmlBlock { html, .. }
            if block.video_src().is_none()
                && !html_ast::is_multiblock_details_open(html)
                && !html_ast::is_multiblock_details_close(html)
                && !html_ast::has_visible_content(&html_ast::parse_html_block(html)) =>
        {
            SlideUnit::Skip
        }
        _ => SlideUnit::Content,
    }
}

/// 文档 Frontmatter 里指定的分页规则
pub(crate) fn doc_rule(doc: &RichDoc) -> SplitRule {
    doc.blocks
        .iter()
        .find_map(|b| match b {
            RichBlock::Frontmatter { yaml, .. } => Some(SplitRule::from_frontmatter(yaml)),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::SlideUnit::{Content as C, Heading as H, Rule as R, Skip as S};
    use super::*;

    fn auto(units: &[SlideUnit]) -> Vec<Range<usize>> {
        split_slides(units, &[], SplitRule::Auto)
    }

    #[test]
    fn rules_split_and_are_not_part_of_any_slide() {
        assert_eq!(auto(&[C, R, C, C, R, C]), vec![0..1, 2..4, 5..6]);
    }

    #[test]
    fn h1_and_h2_open_new_slides_but_h3_does_not() {
        assert_eq!(auto(&[H(1), C, H(2), C, H(3), C, H(2), C]), vec![0..2, 2..6, 6..8]);
    }

    #[test]
    fn consecutive_headings_stay_on_one_slide() {
        assert_eq!(auto(&[H(1), H(2), C, H(2), C]), vec![0..3, 3..5]);
    }

    #[test]
    fn content_before_the_first_heading_is_the_cover() {
        assert_eq!(auto(&[C, C, H(2), C]), vec![0..2, 2..4]);
    }

    #[test]
    fn heading_right_after_a_rule_does_not_leave_an_empty_slide() {
        assert_eq!(auto(&[H(2), C, R, H(2), C]), vec![0..2, 3..5]);
    }

    #[test]
    fn slides_with_nothing_visible_are_dropped() {
        assert_eq!(auto(&[S, R, R, S, C, R, S]), vec![3..5]);
        assert!(auto(&[S, S]).is_empty());
        assert!(auto(&[]).is_empty());
    }

    #[test]
    fn frontmatter_and_blank_blocks_do_not_count_as_body() {
        // Frontmatter + H1 + H2 仍是连续标题，留在同一页
        assert_eq!(auto(&[S, H(1), S, H(2), C]), vec![0..5]);
    }

    #[test]
    fn no_headings_and_no_rules_is_one_slide() {
        assert_eq!(auto(&[C, C, C]), vec![0..3]);
    }

    #[test]
    fn details_groups_are_never_split() {
        // 开块 1，闭块 4：组内的 H2 和分割线都不分页
        let units = [C, C, H(2), R, C, H(2), C];
        assert_eq!(split_slides(&units, std::slice::from_ref(&(1..5)), SplitRule::Auto), vec![0..5, 5..7]);
    }

    #[test]
    fn rules_only_and_headings_only() {
        let units = [H(1), C, R, H(2), C, H(2), C];
        assert_eq!(split_slides(&units, &[], SplitRule::Rules), vec![0..2, 3..7]);
        assert_eq!(split_slides(&units, &[], SplitRule::Headings), vec![0..3, 3..5, 5..7]);
        assert!(!unit_shows(R, SplitRule::Auto));
        assert!(unit_shows(R, SplitRule::Headings));
    }

    #[test]
    fn frontmatter_rule_parsing() {
        assert_eq!(SplitRule::from_frontmatter("title: x\nslides: hr\n"), SplitRule::Rules);
        assert_eq!(SplitRule::from_frontmatter("slides: \"headings\" # note"), SplitRule::Headings);
        assert_eq!(SplitRule::from_frontmatter("slides: whatever"), SplitRule::Auto);
        assert_eq!(SplitRule::from_frontmatter("title: x"), SplitRule::Auto);
    }

    #[test]
    fn slide_at_maps_blocks_between_slides_to_the_next_one() {
        let slides = vec![0..1, 2..4, 5..6];
        assert_eq!(slide_at(&slides, 0), 0);
        assert_eq!(slide_at(&slides, 1), 1);
        assert_eq!(slide_at(&slides, 3), 1);
        assert_eq!(slide_at(&slides, 4), 2);
        assert_eq!(slide_at(&slides, 99), 2);
    }

    #[test]
    fn real_documents_split_as_expected() {
        let doc = RichDoc::from_markdown(
            "---\nslides: auto\n---\n\n# 季度汇报\n\n副标题\n\n## 一、进展\n\n- a\n- b\n\n### 细节\n\n正文\n\n---\n\n## 二、计划\n\n<!-- note: 这里讲慢一点 -->\n\n正文\n",
            None,
        );
        let units = doc_units(&doc);
        let slides = split_slides(&units, &[], doc_rule(&doc));
        let shown: Vec<Vec<String>> = slides
            .iter()
            .map(|r| {
                r.clone()
                    .filter(|&i| unit_shows(units[i], SplitRule::Auto))
                    .map(|i| doc.blocks[i].rich_text().map_or_else(String::new, |t| t.src().to_string()))
                    .collect()
            })
            .collect();
        assert_eq!(
            shown,
            vec![
                vec!["季度汇报".to_string(), "副标题".to_string()],
                vec!["一、进展".to_string(), "a".to_string(), "b".to_string(), "细节".to_string(), "正文".to_string()],
                vec!["二、计划".to_string(), "正文".to_string()],
            ]
        );
    }
}
