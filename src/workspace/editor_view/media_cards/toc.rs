//! `[TOC]` 目录块：条目多时只画视口附近的一段。

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::lucide_icon;

impl MarkdownWorkspace {
    /// `window`：需要画出条目的纵向区间（相对卡片顶部，像素）；条目很多时只画这段，其余换成等高占位。
    pub(in crate::workspace::editor_view) fn render_toc_card(
        &self,
        block_id: u64,
        window: Option<(f32, f32)>,
        line_height: f32,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let outline = self.doc_outline();
        let del_tip = locale.text("ctx_delete_block");
        let danger = cx.theme().danger;

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .pb(px(6.))
            .mb(px(4.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_muted)
                    .child(
                        lucide_icon("icons/table-of-contents.svg")
                            .size(px(13.5))
                            .text_color(pal.accent),
                    )
                    .child(locale.text("slash_toc")),
            )
            .child(
                div()
                    .id(("toc-del", block_id))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(pal.text_muted)
                    .hover(move |s| s.bg(danger.opacity(0.10)).text_color(danger))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(del_tip).build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.delete_toc_block_by_id(block_id, window, cx);
                    }))
                    .child(lucide_icon("icons/trash.svg").size(px(12.5))),
            );

        let mut list = v_flex().w_full().gap(px(TOC_ROW_GAP));
        if outline.is_empty() {
            list = list.child(
                div()
                    .py(px(2.))
                    .text_size(px(13.))
                    .text_color(pal.text_dimmed)
                    .child(locale.text("outline_empty_title")),
            );
        } else {
            let min_level = outline.iter().map(|i| i.level).min().unwrap_or(1);
            let untitled = locale.text("untitled_heading");
            // 标题很多时（大文档的 [TOC]）每帧都排版全部条目会拖慢整篇：条目改为单行定高，
            // 只画 window 内的条目，上下用占位补足，卡片总高与全部画出时一致
            let count = outline.len();
            let row_h = line_height.round() + 6.0;
            let pitch = row_h + TOC_ROW_GAP;
            let virtual_rows = window.filter(|_| count > TOC_VIRTUAL_MIN_ITEMS);
            let (start, end) = match virtual_rows {
                Some(range) => toc_row_window(count, pitch, range),
                None => (0, count),
            };
            if start > 0 {
                list = list.child(div().w_full().flex_none().h(px(toc_spacer_height(start, pitch))));
            }
            for item in &outline[start..end] {
                let target = item.block_index;
                let is_empty = item.title.is_empty();
                let label = if is_empty {
                    untitled.to_string()
                } else {
                    item.title.clone()
                };
                list = list.child(
                    div()
                        .id((
                            "toc-item",
                            block_id.wrapping_mul(100_003).wrapping_add(target as u64),
                        ))
                        .w_full()
                        .pl(px(6. + f32::from(item.level.saturating_sub(min_level)) * 16.))
                        .pr(px(8.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .text_color(if is_empty { pal.text_dimmed } else { pal.accent })
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.hover_bg))
                        .when(virtual_rows.is_some(), |d| {
                            d.flex_none().h(px(row_h)).line_height(px(line_height.round())).truncate()
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.jump_to_outline_block(target, window, cx);
                        }))
                        .child(label),
                );
            }
            if end < count {
                list = list.child(div().w_full().flex_none().h(px(toc_spacer_height(count - end, pitch))));
            }
        }

        v_flex()
            .id(("toc-card", block_id))
            .w_full()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(10.))
            .bg(pal.code_bg)
            .border_1()
            .border_color(pal.code_border)
            .child(header)
            .child(list)
            .into_any_element()
    }
}

/// 目录条目超过这个数才按视口虚拟化（条目改为单行定高）；常见文档保持原样可换行
const TOC_VIRTUAL_MIN_ITEMS: usize = 200;
/// 目录条目之间的间距
pub(super) const TOC_ROW_GAP: f32 = 2.0;

/// 目录虚拟化时要画的条目下标区间 `[start, end)`：`range` 为相对卡片顶部的纵向像素区间，`pitch` 为条目高 + 间距
pub(super) fn toc_row_window(count: usize, pitch: f32, (from, to): (f32, f32)) -> (usize, usize) {
    let start = ((from.max(0.0) / pitch).floor() as usize).min(count);
    let end = ((to.max(0.0) / pitch).ceil() as usize + 1).clamp(start, count);
    (start, end)
}

/// 顶替 `rows` 个条目的占位高度：占位与相邻条目之间还隔着一个间距，所以少算一个
pub(super) fn toc_spacer_height(rows: usize, pitch: f32) -> f32 {
    rows as f32 * pitch - TOC_ROW_GAP
}
