//! AI 改动审阅时，一个块连同它改前的内容怎么排：旧内容在上（淡红底），现在的内容在下（淡绿底），
//! 旧内容按原来的块样式只读地画出来，标题还是标题、列表还是列表。

use std::path::Path;

use gpui_kit::base::text::editor_host::{FlowPosition, RenderContext};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, HighlightStyle, IntoElement, ParentElement, SharedString, Styled, StyledText, Window, combine_highlights, div,
    px,
};

use crate::markdown::blocks::Ctn;
use crate::markdown::highlight::highlight_styles;
use crate::markdown::richtext::RichBlock;
use crate::markdown::style::{AlertKind, BodyWeight};
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_review_bar::Ghost;
use crate::workspace::chrome::diff_mark::{DiffKind, Edge, row_backdrop};

use super::block_controls::CODE_RADIUS;
use super::with_body_weight;

/// 代码、图表、HTML 这类块的旧内容按原文显示，最多显示这么多行（白板的原文可以有几千行）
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

pub(super) struct GhostMetrics<'a> {
    pub(super) font_size: f32,
    pub(super) line_height: f32,
    pub(super) body_weight: &'a BodyWeight,
    /// 列表标记列的宽度，也是每层缩进的宽度
    pub(super) marker_col: f32,
    pub(super) zoom: f32,
    pub(super) base_dir: Option<&'a Path>,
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

/// 旧的提示块：和正文里的卡片一个样，只是图标和类型不能点
fn ghost_callout(kind: AlertKind, emoji: Option<String>, content: AnyElement, dark: bool) -> AnyElement {
    let (accent, tint) = kind.colors(dark);
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap(px(10.))
        .px(px(14.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(tint)
        .border_1()
        .border_color(accent.opacity(0.30))
        .child(div().flex_none().size(px(28.)).flex().items_center().justify_center().child(match emoji {
            Some(em) => div().text_size(px(19.)).line_height(px(24.)).child(em).into_any_element(),
            None => Icon::default().path(kind.icon_path()).size(px(16.5)).text_color(accent).into_any_element(),
        }))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(div().px(px(4.)).text_size(px(12.)).line_height(px(20.)).text_color(accent).child(kind.label()))
                .child(content),
        )
        .into_any_element()
}

/// 旧内容的缩进：自己的列表层级，加上所在的列表项
fn ghost_indent(block: &RichBlock, nest: &[Ctn], marker_col: f32) -> f32 {
    let own = block.list_indent().map_or(0., |i| f32::from(i) * marker_col);
    let outer = nest
        .iter()
        .filter_map(|c| match c {
            Ctn::Item(level) => Some((f32::from(*level) + 1.) * marker_col),
            Ctn::Quote => None,
        })
        .fold(0., f32::max);
    own + outer
}

impl MarkdownWorkspace {
    /// `handle` 是块手柄（定位相对整个块行），跟着现在的内容走，不跟旧内容
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_review_rows(
        &self,
        rows: ReviewRows<'_>,
        body: AnyElement,
        handle: Option<AnyElement>,
        metrics: &GhostMetrics<'_>,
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
        metrics: &GhostMetrics<'_>,
        rcx: &RenderContext,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let block = &*g.old.block;
        let id = block.id();
        let node = if shows_raw(block) { None } else { block.to_gpui_block_with_images(Some(metrics.base_dir), metrics.zoom) };
        let content = match node {
            Some(node) => {
                let el = with_body_weight(metrics.body_weight, window, |window| {
                    Some(node.render_with_id(("ghost-blk", id), FlowPosition::at(&[&node], 0, true), rcx, window, cx))
                })
                .unwrap_or_else(|| div().into_any_element());
                // 旧块的编号就是它自己记的编号，不查现在文档的编号表
                let numbering = std::collections::HashMap::new();
                self.wrap_block_list_and_quote(
                    usize::MAX, block, id, el, &g.old.nest, &numbering, metrics.font_size, metrics.line_height,
                    metrics.marker_col, pal, locale, cx,
                )
            }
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
                let syntax = highlight_styles(lang, &text, dark);
                let styles: Vec<_> = combine_highlights(syntax, marked).collect();
                div()
                    .w_full()
                    .px(px(16.))
                    .py(px(10.))
                    .rounded(px(CODE_RADIUS))
                    .border_1()
                    .border_color(pal.code_border)
                    .bg(pal.code_bg)
                    .font(theme::mono_font())
                    .text_size(px((metrics.font_size * 0.875).round()))
                    .child(StyledText::new(SharedString::from(text)).with_highlights(styles))
                    .into_any_element()
            }
        };
        let content = match block {
            RichBlock::Alert { kind, emoji, .. } => ghost_callout(*kind, emoji.clone(), content, theme::is_dark(cx)),
            _ => content,
        };
        // 旧内容和正文放在同一个缩进容器里，先退回正文左边，再按旧块自己的缩进排
        let indent = ghost_indent(block, &g.old.nest, metrics.marker_col);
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
