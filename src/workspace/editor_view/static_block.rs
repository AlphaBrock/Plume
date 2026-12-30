//! 只读地画一个块：样子和正文里一样，没有光标、手柄和编辑控件。改动审阅的旧内容、轮播图的各页都用它。

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;

use gpui_kit::base::text::editor_host::{BlockNode, FlowPosition, RenderContext};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, HighlightStyle, IntoElement, ParentElement, SharedString, Styled, StyledText, Window, combine_highlights, div,
    px,
};

use crate::markdown::blocks::Ctn;
use crate::markdown::highlight::highlight_styles;
use crate::markdown::richtext::RichBlock;
use crate::markdown::style::{AlertKind, BodyWeight, body_line_height};
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;

use super::block_controls::CODE_RADIUS;
use super::with_body_weight;

/// 排只读内容要用的字号、行高等
pub(super) struct StaticMetrics<'a> {
    pub(super) font_size: f32,
    pub(super) line_height: f32,
    pub(super) body_weight: &'a BodyWeight,
    /// 列表标记列的宽度，也是每层缩进的宽度
    pub(super) marker_col: f32,
    pub(super) zoom: f32,
    pub(super) base_dir: Option<&'a Path>,
}

/// 只读的提示块：和正文里的卡片一个样，只是图标和类型不能点
fn static_callout(kind: AlertKind, emoji: Option<String>, content: AnyElement, dark: bool) -> AnyElement {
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

/// 块的缩进：自己的列表层级，加上所在的列表项
pub(super) fn static_indent(block: &RichBlock, nest: &[Ctn], marker_col: f32) -> f32 {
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

/// 代码的原文，带语法高亮；`marks` 叠加在高亮上面
pub(super) fn raw_code(
    lang: &str,
    text: String,
    marks: Vec<(Range<usize>, HighlightStyle)>,
    font_size: f32,
    pal: Palette,
    dark: bool,
) -> AnyElement {
    let styles: Vec<_> = combine_highlights(highlight_styles(lang, &text, dark), marks).collect();
    div()
        .w_full()
        .px(px(16.))
        .py(px(10.))
        .rounded(px(CODE_RADIUS))
        .border_1()
        .border_color(pal.code_border)
        .bg(pal.code_bg)
        .font(theme::mono_font())
        .text_size(px((font_size * 0.875).round()))
        .child(StyledText::new(SharedString::from(text)).with_highlights(styles))
        .into_any_element()
}

impl MarkdownWorkspace {
    /// 编辑器里（不是放映）现在用的字号、行高等
    pub(super) fn static_metrics<'a>(&self, body_weight: &'a BodyWeight, base_dir: Option<&'a Path>) -> StaticMetrics<'a> {
        let (zoom, base_font) = (self.zoom.factor(), self.base_font_size());
        StaticMetrics {
            font_size: base_font * zoom,
            line_height: body_line_height(base_font, self.body_line_height()) * zoom,
            body_weight,
            marker_col: (base_font * 1.6).round() * zoom,
            zoom,
            base_dir,
        }
    }

    /// 放大查看时的整张表格
    pub(in crate::workspace) fn render_enlarged_table(
        &self,
        block: &RichBlock,
        node: &BlockNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (body_weight, base_dir) = (self.doc_font_weight(), self.asset_base_dir());
        let metrics = self.static_metrics(&body_weight, base_dir.as_deref());
        let rcx = self.document_render_context(metrics.font_size, true, cx);
        self.render_static_node(
            "enlarged-table", block, node, &[], None, &metrics, &rcx, theme::palette(cx), Self::locale(cx), window, cx,
        )
    }

    /// 文字类的块（段落、标题、列表项、引用、提示块、表格）。`number` 是有序列表项的编号，不给就用它自己记的
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_static_node(
        &self,
        element_id: &'static str,
        block: &RichBlock,
        node: &BlockNode,
        nest: &[Ctn],
        number: Option<u32>,
        metrics: &StaticMetrics<'_>,
        rcx: &RenderContext,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = block.id();
        let el = with_body_weight(metrics.body_weight, window, |window| {
            Some(node.render_with_id((element_id, id), FlowPosition::at(&[node], 0, true), rcx, window, cx))
        })
        .unwrap_or_else(|| div().into_any_element());
        // 不在现在的文档里，块下标用一个查不到的
        let numbering: HashMap<usize, u32> = number.map(|n| (usize::MAX, n)).into_iter().collect();
        let el = self.wrap_block_list_and_quote(
            usize::MAX, block, id, el, nest, &numbering, metrics.font_size, metrics.line_height, metrics.marker_col, pal,
            locale, cx,
        );
        match block {
            RichBlock::Alert { kind, emoji, .. } => static_callout(*kind, emoji.clone(), el, theme::is_dark(cx)),
            _ => el,
        }
    }
}
