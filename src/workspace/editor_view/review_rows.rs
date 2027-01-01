//! AI 改动审阅时，一个块连同它改前的内容怎么排：旧内容在上（淡红底），现在的内容在下（淡绿底），
//! 旧内容按原来的块样式只读地画出来，标题还是标题、列表还是列表。

use gpui_kit::base::text::editor_host::RenderContext;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, HighlightStyle, IntoElement, ParentElement, Styled, Window, div, px,
};

use crate::markdown::richtext::RichBlock;
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_review_bar::Ghost;
use crate::workspace::chrome::diff_mark::{DiffKind, Edge, row_backdrop};

use super::static_block::{StaticMetrics, raw_code, static_indent};

/// 代码、图表、HTML 这类块的旧内容按原文显示，最多显示这么多行；白板不看原文，画出改前那张图
const RAW_LINES: usize = 12;
const RAW_LINE_CHARS: usize = 400;

/// 一个块在审阅时要排的各行
pub(super) struct ReviewRows<'a> {
    pub(super) above: &'a [Ghost],
    pub(super) below: &'a [Ghost],
    /// 现在的内容是不是新加或改过的
    pub(super) marked: bool,
    /// 现在的内容自己带不透明的底（代码卡片、表格…）：底色要盖在它上面才看得见
    pub(super) card: bool,
    /// 铺底色；关掉前后对比时只画细条
    pub(super) tint: bool,
    /// 和上（下）一块的改动挨着：中间隔着多大的外边距
    pub(super) joined_above: Option<f32>,
    pub(super) joined_below: Option<f32>,
    /// 这块正文的缩进
    pub(super) indent: f32,
    /// 跳转定位时底色加深的程度（0–1）
    pub(super) boost: f32,
}

/// 按原文显示旧内容的块：它们平时由各自的卡片画，卡片里都是编辑用的控件
fn shows_raw(block: &RichBlock) -> bool {
    matches!(
        block,
        RichBlock::CodeBlock { .. }
            | RichBlock::MathBlock { .. }
            | RichBlock::HtmlBlock { .. }
            | RichBlock::Definition { .. }
            | RichBlock::Frontmatter { .. }
            | RichBlock::Toc { .. }
    )
}

/// 自己带底色的块
pub(super) fn has_own_surface(block: &RichBlock) -> bool {
    shows_raw(block) || matches!(block, RichBlock::Table { .. } | RichBlock::Alert { .. })
}

/// 截到前几行；截过的末尾加省略号
fn clip_raw(text: &str) -> String {
    let mut lines = text.trim_end().lines();
    let mut out: Vec<String> = Vec::new();
    for line in lines.by_ref().take(RAW_LINES) {
        out.push(match line.char_indices().nth(RAW_LINE_CHARS) {
            Some((end, _)) => format!("{}…", &line[..end]),
            None => line.to_string(),
        });
    }
    if lines.next().is_some() {
        out.push("…".to_string());
    }
    out.join("\n")
}

impl MarkdownWorkspace {
    /// `handle` 是块手柄（定位相对整个块行），跟着现在的内容走，不跟旧内容
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_review_rows(
        &self,
        rows: ReviewRows<'_>,
        body: AnyElement,
        handle: Option<AnyElement>,
        metrics: &StaticMetrics<'_>,
        rcx: &RenderContext,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let outer_top = rows.joined_above.map_or(Edge::END, Edge::joined_over);
        let outer_bottom = rows.joined_below.map_or(Edge::END, Edge::joined_over);
        let (n_above, n_below) = (rows.above.len(), rows.below.len());

        let mut column = v_flex().w_full().min_w_0();
        for (i, g) in rows.above.iter().enumerate() {
            let top = if i == 0 { outer_top } else { Edge::FLUSH };
            let bottom = if i + 1 < n_above || rows.marked { Edge::FLUSH } else { Edge::END };
            column = column.child(self.render_ghost(g, &rows, top, bottom, metrics, rcx, pal, locale, window, cx));
        }
        let top = if n_above > 0 { Edge::FLUSH } else { outer_top };
        let bottom = if n_below > 0 { Edge::FLUSH } else { outer_bottom };
        let backdrop = |over: bool| {
            (rows.marked && rows.card == over)
                .then(|| row_backdrop(DiffKind::Added, pal, rows.indent, top, bottom, rows.tint, rows.boost))
        };
        column = column.child(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .children(backdrop(false))
                .child(body)
                .children(backdrop(true))
                .when_some(handle, |d, h| d.child(div().absolute().top_0().left(px(-(46. + rows.indent))).size_0().child(h))),
        );
        for (i, g) in rows.below.iter().enumerate() {
            let top = if i > 0 || rows.marked { Edge::FLUSH } else { Edge::END };
            let bottom = if i + 1 < n_below { Edge::FLUSH } else { outer_bottom };
            column = column.child(self.render_ghost(g, &rows, top, bottom, metrics, rcx, pal, locale, window, cx));
        }
        column.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ghost(
        &self,
        g: &Ghost,
        rows: &ReviewRows<'_>,
        top: Edge,
        bottom: Edge,
        metrics: &StaticMetrics<'_>,
        rcx: &RenderContext,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let block = &*g.old.block;
        let node = if shows_raw(block) { None } else { block.to_gpui_block_with_images(Some(metrics.base_dir), metrics.zoom) };
        let content = match node {
            // 旧块的编号就是它自己记的编号，不查现在文档的编号表
            Some(node) => self.render_static_node(
                "ghost-blk", block, &node, &g.old.nest, None, metrics, rcx, pal, locale, window, cx,
            ),
            None if block.is_whiteboard() => match block {
                RichBlock::CodeBlock { id, code, .. } => self.render_whiteboard_before(*id, code, pal, locale, window, cx),
                _ => div().into_any_element(),
            },
            None => {
                let text = clip_raw(&g.text);
                let dark = theme::is_dark(cx);
                let word = HighlightStyle { background_color: Some(DiffKind::Removed.word(pal)), ..Default::default() };
                let marked: Vec<_> = g.marked.iter().filter(|r| text.get((*r).clone()).is_some()).map(|r| (r.clone(), word)).collect();
                let lang = match block {
                    RichBlock::CodeBlock { lang, .. } => crate::markdown::richtext::code_lang(lang),
                    RichBlock::HtmlBlock { .. } => "html",
                    RichBlock::Frontmatter { .. } => "yaml",
                    _ => "",
                };
                raw_code(lang, text, marked, metrics.font_size, pal, dark)
            }
        };
        // 旧内容和正文放在同一个缩进容器里，先退回正文左边，再按旧块自己的缩进排
        let indent = static_indent(block, &g.old.nest, metrics.marker_col);
        let card = has_own_surface(block);
        let backdrop = || row_backdrop(DiffKind::Removed, pal, rows.indent, top, bottom, rows.tint, rows.boost);
        div()
            .relative()
            .w_full()
            .min_w_0()
            .pl(px((indent - rows.indent).max(0.)))
            .children((!card).then(&backdrop))
            .child(content)
            .children(card.then(&backdrop))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_raw_content_is_clipped() {
        assert_eq!(clip_raw("a\nb\n"), "a\nb");
        let long = (0..40).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        let clipped = clip_raw(&long);
        assert_eq!(clipped.lines().count(), RAW_LINES + 1);
        assert!(clipped.ends_with("11\n…"));
        assert_eq!(clip_raw(&"字".repeat(1000)).chars().count(), RAW_LINE_CHARS + 1);
    }
}
