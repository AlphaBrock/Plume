//! 块级外框装饰：列表悬挂标记、任务复选框、引用竖线容器，以及左侧悬停块级操作手柄。

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Context, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled,
    div, px, rgb,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::*;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{SlashMenuState, lucide_icon};

impl MarkdownWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_block_list_and_quote(
        &self,
        idx: usize,
        block: &RichBlock,
        block_id: u64,
        mut rendered: AnyElement,
        nest: &[Ctn],
        numbering: &HashMap<usize, u32>,
        font_size: f32,
        line_height: f32,
        marker_col: f32,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
            // 列表标记：圆点/编号/复选框靠右贴着正文，所有列表的正文左边对齐；
            // 编号位数多时往左伸出去（悬挂编号）
            let text_mark = |s: String| {
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(font_size))
                    .line_height(px(line_height))
                    .text_color(pal.text_muted)
                    .child(s)
                    .into_any_element()
            };
            let list_mark = match block {
                RichBlock::BulletListItem { indent, .. } => {
                    let bullet = ["•", "◦", "▪"][usize::from(*indent) % 3];
                    Some(text_mark(bullet.to_string()))
                }
                RichBlock::OrderedListItem { number, indent, .. } => {
                    // 多级编号三层循环：1. / a. / i.
                    let n = numbering.get(&idx).copied().unwrap_or(*number);
                    Some(text_mark(crate::markdown::richtext::ordered_marker(n, *indent)))
                }
                RichBlock::TaskListItem { checked, .. } => {
                    let color = if *checked { pal.accent } else { pal.text_muted };
                    let box_size = (font_size * 0.94).round();
                    let pop_ep = self
                        .task_check_anim
                        .filter(|(id, _, started)| {
                            *id == block_id && started.elapsed() < Duration::from_millis(280)
                        })
                        .map(|(_, ep, _)| ep);
                    let check = div()
                        .flex()
                        .flex_none()
                        .size(px(box_size))
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .border(px(1.5))
                        .border_color(color)
                        .when(*checked, |d| {
                            let icon = lucide_icon("icons/check.svg")
                                .size(px(box_size * 0.75))
                                .text_color(gpui_kit::white());
                            let mark_el: AnyElement = if let Some(ep) = pop_ep {
                                let base = box_size * 0.75;
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon)
                                    .with_animation(
                                        ("task-check-pop", ep as usize),
                                        motion::spring_animation(motion::SPRING_MICRO_POP),
                                        move |el, d| {
                                            // 从轻微下沉 + 低不透明度灵动弹出到终位（带微弹手感）
                                            let dy = (1.0 - d) * 2.5;
                                            el.mt(px(dy))
                                                .size(px((base * (0.65 + 0.35 * d)).clamp(4.0, base * 1.15)))
                                                .opacity(d.clamp(0.0, 1.0))
                                        },
                                    )
                                    .into_any_element()
                            } else {
                                icon.into_any_element()
                            };
                            d.bg(pal.accent).child(mark_el)
                        });
                    let check_el: AnyElement = if let Some(ep) = pop_ep {
                        check
                            .with_animation(
                                ("task-box-pop", ep as usize),
                                motion::spring_animation(motion::SPRING_MICRO_POP),
                                |el, d| el.opacity((0.72 + 0.28 * d).clamp(0.0, 1.0)),
                            )
                            .into_any_element()
                    } else {
                        check.into_any_element()
                    };
                    Some(check_el)
                }
                _ => None,
            };
            if let Some(mark) = list_mark {
                let done = matches!(block, RichBlock::TaskListItem { checked: true, .. });
                rendered = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .child(
                        h_flex()
                            .flex_none()
                            .w(px(marker_col))
                            .h(px(line_height))
                            .items_center()
                            .justify_end()
                            .pr(px((font_size * 0.45).round()))
                            .when(matches!(block, RichBlock::TaskListItem { .. }), |d| d.cursor_pointer())
                            .child(mark),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(done, |d| d.text_color(pal.text_muted))
                            .child(rendered),
                    )
                    .into_any_element();
            }

            if let RichBlock::FootnoteDef { label, .. } = block {
                let badge_label = label.clone();
                let edit_label = label.clone();
                let edit_tip = locale.text("footnote_edit_tip");
                // 全文脚注引用位置按 (标签页, 文档版本) 缓存：每个可见定义块各扫一遍全文会让大文档每帧 O(定义数 × 全文)
                let refs_index = self.doc_footnote_refs();
                let refs = refs_index
                    .get(&label.to_ascii_lowercase())
                    .map_or(&[][..], Vec::as_slice);
                let ref_count = refs.len();
                let first_ref = refs.first().copied();
                let back_tip = locale.text("footnote_jump_ref");

                let badge_btn = h_flex()
                    .id(("fn-def-badge", block_id))
                    .flex_shrink_0()
                    .h(px(22.))
                    .px(px(7.))
                    .mt(px(((line_height - 22.0) * 0.5).max(1.0)))
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .bg(pal.accent.opacity(0.13))
                    .border_1()
                    .border_color(pal.accent.opacity(0.35))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.accent)
                    .cursor_pointer()
                    .hover(move |s| {
                        s.bg(pal.accent.opacity(0.22))
                            .border_color(pal.accent.opacity(0.65))
                    })
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(edit_tip).build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_footnote_dialog(Some(block_id), edit_label.clone(), window, cx);
                    }))
                    .child(format!("[^{badge_label}]"));

                let back_btn = first_ref.map(|ref_addr| {
                    h_flex()
                        .id(("fn-def-back", block_id))
                        .flex_shrink_0()
                        .h(px(24.))
                        .px(px(6.))
                        .gap(px(3.))
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(pal.text_muted)
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.accent))
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(back_tip).build(window, cx)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.place_caret(ref_addr, Caret::new(0), false);
                            window.focus(&this.focus_handle, cx);
                            this.smooth_scroll_to_leaf(ref_addr, window, cx);
                            cx.notify();
                        }))
                        .child(Icon::default().path("icons/undo-2.svg").size(px(12.5)))
                        .when(ref_count > 1, |d| d.child(ref_count.to_string()))
                });

                rendered = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_stretch()
                    .gap(px(10.))
                    .pl(px(8.))
                    .pr(px(12.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(pal.muted_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(3.))
                            .rounded_full()
                            .bg(pal.accent.opacity(0.72)),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(10.))
                            .child(badge_btn)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px((font_size - 0.8).max(12.5)))
                                    .child(rendered),
                            )
                            .when_some(back_btn, |d, btn| d.child(btn)),
                    )
                    .into_any_element();
            }

            for c in nest.iter().rev() {
                if *c == Ctn::Quote {
                    rendered = div()
                        .w_full()
                        .min_w_0()
                        .pl(px(14.))
                        .border_l(px(3.))
                        .border_color(pal.quote_bar)
                        .text_color(pal.text_muted)
                        .child(rendered)
                        .into_any_element();
                }
            }

        rendered
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_block_gutter_handle(
        &self,
        idx: usize,
        block: &RichBlock,
        block_id: u64,
        is_empty_para: bool,
        is_cursor_in_this: bool,
        numbering: &HashMap<usize, u32>,
        font_size: f32,
        marker_col: f32,
        indent_px: f32,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> (gpui_kit::SharedString, Option<AnyElement>) {
            // 左侧悬停块级微手柄：空行显示 `+` 胶囊，内容块显示「块类型彩色图标 + 六点拖拽手柄」胶囊
            let marker_overhang = match block {
                RichBlock::OrderedListItem { number, .. } => {
                    let n = numbering.get(&idx).copied().unwrap_or(*number);
                    let chars = n.to_string().len() as f32;
                    (font_size * (0.56 * chars + 0.73) - marker_col - indent_px).max(0.0)
                }
                _ => 0.0,
            };
            let is_block_menu_open = self
                .overlay.block_menu
                .as_ref()
                .is_some_and(|m| m.block_id == block_id);
            let always_show_handle = is_cursor_in_this || is_block_menu_open;
            let row_group: gpui_kit::SharedString = format!("blk-row-{block_id}").into();
            let fade_focused_handle = is_cursor_in_this
                && !self.last_reduce_motion
                && self.focus_block_changed_at.elapsed() < Duration::from_millis(180);
            let gutter_handle = {
                if is_empty_para {
                    let plus_wrap = div()
                        .absolute()
                        .left(px(12.))
                        .top(px(1.))
                        .when(!always_show_handle, |d| {
                            d.invisible().group_hover(row_group.clone(), |s| s.visible())
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .id(("blk-plus", block_id))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(26.))
                                .h(px(24.))
                                .rounded(px(6.))
                                .bg(pal.paper_bg)
                                .border_1()
                                .border_color(pal.border)
                                .cursor_pointer()
                                .hover(move |s| s.bg(pal.hover_bg).border_color(pal.accent))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let addr = LeafAddr::Block(idx);
                                    this.place_caret(addr, Caret::new(0), false);
                                    this.overlay.block_menu = None;
                                    this.overlay.emoji_picker = None;
                                    this.overlay.bump_slash_anim();
                                    this.overlay.slash_menu = Some(SlashMenuState {
                                        addr,
                                        trigger_offset: None,
                                        query: String::new(),
                                        selected: 0,
                                        sub: None,
                                        table_hover: None,
                                    });
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }))
                                .child(
                                    Icon::default()
                                        .path("icons/plus.svg")
                                        .size(px(13.5))
                                        .text_color(pal.text_muted),
                                ),
                        );
                    Some(if fade_focused_handle {
                        plus_wrap
                            .with_animation(
                                ("blk-plus-fade", self.focus_block_anim_epoch as usize),
                                Animation::new(Duration::from_millis(110)),
                                |el, d| el.opacity(d.clamp(0.0, 1.0)),
                            )
                            .into_any_element()
                    } else {
                        plus_wrap.into_any_element()
                    })
                } else {
                    let (type_el, _color_hex): (AnyElement, u32) = if let Some(video_src) = block.video_src() {
                        // 视频 / 音频媒体卡片（可能是 HtmlBlock 或单行 `<video>` 段落）
                        let meta = crate::media::video_player::peek_video_meta(
                            &video_src,
                            self.asset_base_dir().as_deref(),
                        );
                        let is_audio = crate::media::video_player::is_audio_only(&video_src, meta.as_deref());
                        (
                            Icon::default()
                                .path(if is_audio { "icons/volume-2.svg" } else { "icons/video.svg" })
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x0ea5e9)))
                                .into_any_element(),
                            0x0ea5e9,
                        )
                    } else {
                        match block {
                            // 白板图片段落显示成白板卡片，手柄也和内联白板一致
                        RichBlock::Paragraph { content, .. }
                            if content.sole_image().is_some_and(|(_, url)| {
                                super::whiteboard_card::is_whiteboard_image(url, self.asset_base_dir().as_deref())
                            }) =>
                        (
                            Icon::default()
                                .path("icons/shapes.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x006cca)))
                                .into_any_element(),
                            0x006cca,
                        ),
                        RichBlock::Paragraph { .. } => (
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Hsla::from(rgb(0x3b82f6)))
                                .child("T")
                                .into_any_element(),
                            0x3b82f6,
                        ),
                        RichBlock::Heading { level, .. } => (
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(Hsla::from(rgb(0x3b82f6)))
                                .child(format!("H{level}"))
                                .into_any_element(),
                            0x3b82f6,
                        ),
                        RichBlock::BulletListItem { .. } => (
                            Icon::default()
                                .path("icons/list.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x6366f1)))
                                .into_any_element(),
                            0x6366f1,
                        ),
                        RichBlock::OrderedListItem { .. } => (
                            Icon::default()
                                .path("icons/list-ordered.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x6366f1)))
                                .into_any_element(),
                            0x6366f1,
                        ),
                        RichBlock::TaskListItem { .. } => (
                            Icon::default()
                                .path("icons/square-check.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x6366f1)))
                                .into_any_element(),
                            0x6366f1,
                        ),
                        RichBlock::CodeBlock { .. } if block.is_mermaid() => (
                            Icon::default()
                                .path("icons/git-branch.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0xa855f7)))
                                .into_any_element(),
                            0xa855f7,
                        ),
                        RichBlock::CodeBlock { .. } if block.is_whiteboard() => (
                            Icon::default()
                                .path("icons/shapes.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x006cca)))
                                .into_any_element(),
                            0x006cca,
                        ),
                        RichBlock::CodeBlock { .. } => (
                            Icon::default()
                                .path("icons/braces.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x22c55e)))
                                .into_any_element(),
                            0x22c55e,
                        ),
                        RichBlock::Blockquote { .. } => (
                            Icon::default()
                                .path("icons/quote.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x3b82f6)))
                                .into_any_element(),
                            0x3b82f6,
                        ),
                        RichBlock::Alert { .. } => (
                            Icon::default()
                                .path("icons/sparkles.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0xf97316)))
                                .into_any_element(),
                            0xf97316,
                        ),
                        RichBlock::Table { .. } => (
                            Icon::default()
                                .path("icons/table.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0x10b981)))
                                .into_any_element(),
                            0x10b981,
                        ),
                        RichBlock::MathBlock { .. } => (
                            Icon::default()
                                .path("icons/sigma.svg")
                                .size(px(12.5))
                                .text_color(Hsla::from(rgb(0xec4899)))
                                .into_any_element(),
                            0xec4899,
                        ),
                        RichBlock::ThematicBreak { .. } => (
                            Icon::default()
                                .path("icons/separator-horizontal.svg")
                                .size(px(12.5))
                                .text_color(pal.text_muted)
                                .into_any_element(),
                            0x64748b,
                        ),
                        RichBlock::Toc { .. } => (
                            Icon::default()
                                .path("icons/table-of-contents.svg")
                                .size(px(12.5))
                                .text_color(pal.accent)
                                .into_any_element(),
                            0x006cca,
                        ),
                        RichBlock::FootnoteDef { .. } => (
                            Icon::default()
                                .path("icons/bookmark-plus.svg")
                                .size(px(12.5))
                                .text_color(pal.accent)
                                .into_any_element(),
                            0x006cca,
                        ),
                        _ => (
                            Icon::default()
                                .path("icons/file-text.svg")
                                .size(px(12.5))
                                .text_color(pal.text_muted)
                                .into_any_element(),
                            0x64748b,
                        ),
                        }
                    };

                    // 表格显示行把手时，块手柄往左让一让，不和行把手、插入点挤在一起
                    let table_shift = if matches!(block, RichBlock::Table { .. })
                        && self.active_table().is_some_and(|(i, _)| i == idx)
                    {
                        16.0
                    } else {
                        0.0
                    };
                    Some(
                        div()
                            .absolute()
                            .left(px((2.0 - marker_overhang).max(-10.0) - table_shift))
                            .top(px(1.))
                            .when(!always_show_handle, |d| {
                                d.invisible().group_hover(row_group.clone(), |s| s.visible())
                            })
                            .child(
                                h_flex()
                                    .id(("blk-handle", block_id))
                                    .h(px(24.))
                                    .px(px(5.))
                                    .gap(px(3.))
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .bg(if is_block_menu_open {
                                        pal.active_bg
                                    } else {
                                        pal.paper_bg
                                    })
                                    .border_1()
                                    .border_color(if is_block_menu_open {
                                        pal.accent
                                    } else {
                                        pal.border
                                    })
                                    // 抓手光标：点一下出块菜单，按住拖动调整位置
                                    .cursor(gpui_kit::CursorStyle::OpenHand)
                                    .hover(move |s| s.bg(pal.hover_bg).border_color(pal.accent))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        // 按下先记着：松开时没挪动就是点击（出块菜单），挪动了就是拖动换位置。
                                        // 菜单不在按下时弹，否则它正好弹在指针下方，往下拖会被菜单挡住
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.begin_block_drag(block_id, ev.position);
                                            cx.notify();
                                        }),
                                    )
                                    .child(type_el)
                                    .child(
                                        Icon::default()
                                            .path("icons/grip-vertical.svg")
                                            .size(px(12.))
                                            .text_color(pal.text_dimmed),
                                    ),
                            )
                            .into_any_element(),
                    )
                }
            };

        (row_group, gutter_handle)
    }
}
