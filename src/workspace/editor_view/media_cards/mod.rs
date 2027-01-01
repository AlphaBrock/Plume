//! 媒体与富块卡片渲染：Mermaid 图表卡片、行内视频卡片、`[TOC]` 目录块与公式块。
//! 这里是各种卡片共用的骨架、标题栏按钮和源码框行数估算，每种卡片在各自的子模块里。

pub(in crate::workspace) mod carousel;
pub(in crate::workspace) mod diagram;
mod toc;
mod video;

use gpui_kit::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::ui::theme::Palette;

/// 供 Mermaid、轮播图、白板与视频/音频卡片共用的统一卡片骨架（12px 圆角、底色、边框、36px 标题栏、悬停边框与单击拦截）。
#[allow(clippy::too_many_arguments)]
pub(super) fn diagram_card_shell(
    id: (&'static str, u64),
    pal: Palette,
    accent_border: bool,
    brand_icon: AnyElement,
    title: impl Into<gpui_kit::SharedString>,
    rendering_hint: Option<gpui_kit::SharedString>,
    actions_row: AnyElement,
    extra_top: Option<AnyElement>,
    body: AnyElement,
) -> AnyElement {
    let title: gpui_kit::SharedString = title.into();
    v_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .rounded(px(crate::workspace::editor_view::block_controls::CODE_RADIUS))
        .bg(pal.code_bg)
        .border_1()
        .border_color(if accent_border {
            pal.accent.opacity(0.70)
        } else {
            pal.code_border
        })
        .when(!accent_border, |d| {
            d.hover(move |s| s.border_color(pal.text_dimmed.opacity(0.35)))
        })
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .h(px(36.))
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .bg(pal.code_header_bg)
                .border_b_1()
                .border_color(pal.subtle_border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(7.))
                        .child(brand_icon)
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_muted)
                                .child(title),
                        )
                        .when_some(rendering_hint, |d, hint| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child("·"),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child(hint),
                            )
                        }),
                )
                .child(div().flex_shrink_0().child(actions_row)),
        )
        .children(extra_top)
        .child(body)
        .into_any_element()
}

/// 卡片标题栏右侧纯图标操作按钮（26×26 圆角按钮 + tooltip）。
pub(super) fn diagram_icon_btn(
    id: (&'static str, u64),
    icon: &'static str,
    enabled: bool,
    tip: &'static str,
    pal: Palette,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(px(6.))
        .text_color(if enabled {
            pal.text_muted
        } else {
            pal.text_dimmed.opacity(0.45)
        })
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                })
        })
        .child(Icon::default().path(icon).size(px(14.)))
}

/// 图片右上角的「放大查看」按钮：鼠标移到 `group` 上才出现，位置由调用方给
pub(in crate::workspace) fn hover_zoom_btn(
    id: impl Into<gpui_kit::ElementId>,
    group: gpui_kit::SharedString,
    tip: &'static str,
    pal: Palette,
    cx: &gpui_kit::App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    zoom_btn(id, tip, pal, cx).opacity(0.0).group_hover(group, |s| s.opacity(1.0))
}

/// 「放大查看」按钮本身，什么时候露出来由调用方定
pub(in crate::workspace) fn zoom_btn(
    id: impl Into<gpui_kit::ElementId>,
    tip: &'static str,
    pal: Palette,
    cx: &gpui_kit::App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .absolute()
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(px(6.))
        .bg(pal.card_surface.opacity(0.92))
        .border_1()
        .border_color(pal.border)
        .text_color(pal.text_muted)
        .shadow(crate::ui::theme::card_shadow(cx))
        .cursor_pointer()
        .hover(move |s| s.bg(pal.card_surface).text_color(pal.text))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
        .child(Icon::default().path("icons/maximize-2.svg").size(px(13.)))
}

/// 估算软换行等宽代码编辑器在给定可用宽度下占用的可视行数（模拟标点/空格断行并计入宽字符宽度）。
fn estimate_wrapped_editor_rows(
    text: &str,
    avail_width_px: f32,
    ascii_char_w: f32,
    min_rows: usize,
    max_rows: usize,
) -> usize {
    let avail = avail_width_px.max(ascii_char_w * 8.0);
    let wide_w = ascii_char_w * 1.8;
    let char_w = |ch: char| -> f32 {
        if ch == '\t' {
            ascii_char_w * 4.0
        } else if ch.is_ascii() {
            ascii_char_w
        } else {
            wide_w
        }
    };
    let is_break_after = |ch: char| -> bool {
        ch.is_whitespace() || matches!(ch, '/' | '\\' | '-' | '_' | '?' | '&' | '=' | '"' | '\'' | '>' | ',' | ';')
    };

    let mut total_rows = 0usize;
    for logical_line in text.split('\n') {
        if logical_line.is_empty() {
            total_rows += 1;
            continue;
        }
        let mut line_rows = 1usize;
        let mut cur_w = 0.0f32;
        let mut seg_w = 0.0f32;
        let flush_segment = |seg_w: &mut f32, cur_w: &mut f32, line_rows: &mut usize| {
            let mut w = *seg_w;
            *seg_w = 0.0;
            if w <= 0.0 {
                return;
            }
            if *cur_w > 0.0 && *cur_w + w > avail {
                *line_rows += 1;
                *cur_w = 0.0;
            }
            while w > avail {
                *line_rows += 1;
                w -= avail;
            }
            *cur_w += w;
        };
        for ch in logical_line.chars() {
            seg_w += char_w(ch);
            if is_break_after(ch) {
                flush_segment(&mut seg_w, &mut cur_w, &mut line_rows);
            }
        }
        flush_segment(&mut seg_w, &mut cur_w, &mut line_rows);
        total_rows += line_rows;
    }
    total_rows.clamp(min_rows, max_rows)
}

#[cfg(test)]
mod toc_window_tests {
    use super::toc::{TOC_ROW_GAP, toc_row_window, toc_spacer_height};

    /// 与 v_flex + gap 的排版一致：子元素高度之和加上 (子元素数 - 1) 个间距
    fn list_height(count: usize, row_h: f32, range: (f32, f32)) -> f32 {
        let pitch = row_h + TOC_ROW_GAP;
        let (start, end) = toc_row_window(count, pitch, range);
        let mut heights = Vec::new();
        if start > 0 {
            heights.push(toc_spacer_height(start, pitch));
        }
        heights.extend(std::iter::repeat_n(row_h, end - start));
        if end < count {
            heights.push(toc_spacer_height(count - end, pitch));
        }
        heights.iter().sum::<f32>() + (heights.len().saturating_sub(1)) as f32 * TOC_ROW_GAP
    }

    #[test]
    fn virtual_toc_keeps_total_height_wherever_the_window_is() {
        let (count, row_h) = (7_500, 34.0);
        let full = count as f32 * row_h + (count - 1) as f32 * TOC_ROW_GAP;
        for range in [(-5_000.0, -1_000.0), (-400.0, 1_600.0), (40_000.0, 42_400.0), (1e9, 1e9 + 2_000.0)] {
            assert!((list_height(count, row_h, range) - full).abs() < 0.5, "range {range:?}");
        }
    }

    #[test]
    fn virtual_toc_draws_only_rows_near_the_window() {
        let pitch = 36.0;
        assert_eq!(toc_row_window(7_500, pitch, (-800.0, 1_600.0)), (0, 46));
        let (start, end) = toc_row_window(7_500, pitch, (36_000.0, 38_400.0));
        assert_eq!(start, 1_000);
        assert!(end - start < 80);
        assert_eq!(toc_row_window(7_500, pitch, (1e9, 1e9 + 10.0)), (7_500, 7_500));
    }

    #[test]
    fn wrapped_editor_rows_accounts_for_soft_wrap_and_cjk() {
        let short = r#"<video src="demo.mp4" controls></video>"#;
        assert_eq!(super::estimate_wrapped_editor_rows(short, 680.0, 8.8, 1, 8), 1);
        assert_eq!(super::estimate_wrapped_editor_rows(short, 680.0, 8.8, 2, 8), 2);

        let long_cjk = r#"<video src="C:/Users/JackChen/Videos/Plume/2026/12/13/守望先锋-2026-03-25-16-37-38-dbc822006c354c02.mp4" controls></video>"#;
        assert!(super::estimate_wrapped_editor_rows(long_cjk, 720.0, 8.8, 2, 8) >= 2);
        assert!(super::estimate_wrapped_editor_rows(long_cjk, 420.0, 8.8, 2, 8) >= 3);

        let multiline = "<video controls>\n  <source src=\"a.mp4\" />\n</video>";
        assert_eq!(super::estimate_wrapped_editor_rows(multiline, 680.0, 8.8, 2, 8), 3);

        let huge = "a\n".repeat(20);
        assert_eq!(super::estimate_wrapped_editor_rows(&huge, 680.0, 8.8, 2, 8), 8);
    }
}
