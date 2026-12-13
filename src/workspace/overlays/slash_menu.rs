//! `/` 斜杠快速插入浮层、高亮块/表格尺寸共享子菜单与 ```` ``` ```` 代码围栏语言补全浮层。

use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, Hsla, ImageSource, InteractiveElement, IntoElement,
    MouseButton, ParentElement, StatefulInteractiveElement, Styled, anchored, deferred, div, img,
    point, px, rgb, transparent_black,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::prelude::*;

use crate::markdown::lang;
use crate::markdown::style::AlertKind;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{
    InsertEdge, OverlayKind, SLASH_COMMON_INDICES, SLASH_GRID_COLS, SLASH_GRID_INDICES, SLASH_SPECS,
    SlashKind, SlashSub,
};

impl MarkdownWorkspace {
    pub(in crate::workspace) fn slash_label(locale: Locale, kind: SlashKind) -> &'static str {
        match kind {
            SlashKind::Paragraph => locale.text("blk_paragraph"),
            SlashKind::Heading(1) => locale.text("blk_h1"),
            SlashKind::Heading(2) => locale.text("blk_h2"),
            SlashKind::Heading(3) => locale.text("blk_h3"),
            SlashKind::Heading(4) => locale.text("blk_h4"),
            SlashKind::Heading(5) => locale.text("blk_h5"),
            SlashKind::Heading(_) => locale.text("blk_h6"),
            SlashKind::Bullet => locale.text("blk_bullet"),
            SlashKind::Ordered => locale.text("blk_ordered"),
            SlashKind::Task => locale.text("blk_task"),
            SlashKind::Quote => locale.text("blk_quote"),
            SlashKind::CalloutMenu => locale.text("slash_callout"),
            SlashKind::Alert(kind) => kind.localized_label(locale),
            SlashKind::AlertEmoji => locale.text("slash_callout_emoji"),
            SlashKind::Emoji => locale.text("slash_emoji"),
            SlashKind::CodeBlock => locale.text("fmt_code_block"),
            SlashKind::Mermaid => locale.text("mermaid_tpl_flow"),
            SlashKind::Whiteboard => locale.text("slash_whiteboard"),
            SlashKind::MathBlock => locale.text("fmt_math_block"),
            SlashKind::InlineMath => locale.text("slash_inline_math"),
            SlashKind::Table => locale.text("fmt_table"),
            SlashKind::ImageLocal => locale.text("fmt_image_local"),
            SlashKind::ImageUrl => locale.text("fmt_image_url"),
            SlashKind::VideoLocal => locale.text("fmt_video_local"),
            SlashKind::Divider => locale.text("fmt_divider"),
            SlashKind::Link => locale.text("link_dialog_title"),
            SlashKind::Toc => locale.text("slash_toc"),
            SlashKind::Footnote => locale.text("slash_footnote"),
            SlashKind::HtmlBlock => locale.text("slash_html_block"),
        }
    }

    /// 复用高亮块子菜单（NOTE / TIP / IMPORTANT / WARNING / CAUTION + 自定义 Emoji 高亮块），供 `/` 菜单与左侧块菜单共用。
    pub(in crate::workspace) fn render_callout_submenu(
        &self,
        pal: Palette,
        adjacent_block: Option<(usize, InsertEdge)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let dark = theme::is_dark(cx);

        let mut panel = theme::floating_panel(cx)
            .w(px(216.))
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for (i, ak) in AlertKind::ALL.into_iter().enumerate() {
            let (accent, tint) = ak.colors(dark);
            panel = panel.child(
                h_flex()
                    .id(("callout-sub-item", i))
                    .items_center()
                    .gap(px(9.))
                    .px(px(8.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some((anchor_idx, edge)) = adjacent_block {
                            this.insert_kind_adjacent_to_block(
                                anchor_idx,
                                edge,
                                SlashKind::Alert(ak),
                                None,
                                window,
                                cx,
                            );
                        } else {
                            this.execute_slash_kind(SlashKind::Alert(ak), window, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.))
                            .rounded(px(5.))
                            .bg(tint)
                            .child(
                                Icon::default()
                                    .path(ak.icon_path())
                                    .size(px(13.5))
                                    .text_color(accent),
                            ),
                    )
                    .child(div().truncate().child(ak.localized_label(locale))),
            );
        }

        panel = panel.child(Separator::horizontal().my(px(4.))).child(
            h_flex()
                .id("callout-sub-emoji")
                .items_center()
                .gap(px(9.))
                .px(px(8.))
                .py(px(7.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(pal.text)
                .hover(move |s| s.bg(pal.hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some((anchor_idx, edge)) = adjacent_block {
                        this.insert_kind_adjacent_to_block(
                            anchor_idx,
                            edge,
                            SlashKind::AlertEmoji,
                            None,
                            window,
                            cx,
                        );
                    } else {
                        this.execute_slash_kind(SlashKind::AlertEmoji, window, cx);
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded(px(5.))
                        .bg(Hsla::from(rgb(0xf97316)).opacity(0.14))
                        .text_size(px(13.))
                        .child("✨"),
                )
                .child(div().truncate().child(locale.text("slash_callout_emoji"))),
        );

        motion::animate_menu_dir(
            panel,
            ("callout-sub-anim", self.overlay.submenu_anim_key()),
            motion::PopoverDirection::Right(8.0),
        )
        .into_any_element()
    }

    /// 复用 6×6 可视化表格行列选择器子菜单，支持悬停预览并一键插入或进入自定义弹窗。
    pub(in crate::workspace) fn render_table_size_submenu(
        &self,
        pal: Palette,
        hover: Option<(usize, usize)>,
        adjacent_block: Option<(usize, InsertEdge)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let (sel_cols, sel_rows) = hover.unwrap_or((3, 3));
        let mut grid = v_flex().gap(px(4.));
        for r in 1..=6usize {
            let mut row = h_flex().gap(px(4.));
            for c in 1..=6usize {
                let active = c <= sel_cols && r <= sel_rows;
                let is_header = r == 1;
                row = row.child(
                    div()
                        .id(("tbl-pick-cell", r * 10 + c))
                        .size(px(22.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .border_1()
                        .border_color(if active { pal.accent } else { pal.border })
                        .bg(if active {
                            if is_header {
                                pal.accent.opacity(0.55)
                            } else {
                                pal.accent.opacity(0.22)
                            }
                        } else {
                            pal.muted_surface
                        })
                        .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                            if *hovering {
                                if adjacent_block.is_some() {
                                    if let Some(bm) = &mut this.overlay.block_menu
                                        && bm.table_hover != Some((c, r))
                                    {
                                        bm.table_hover = Some((c, r));
                                        cx.notify();
                                    }
                                } else if let Some(sm) = &mut this.overlay.slash_menu
                                    && sm.table_hover != Some((c, r))
                                {
                                    sm.table_hover = Some((c, r));
                                    cx.notify();
                                }
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let rows = r.max(2);
                            if let Some((anchor_idx, edge)) = adjacent_block {
                                this.insert_kind_adjacent_to_block(
                                    anchor_idx,
                                    edge,
                                    SlashKind::Table,
                                    Some((c, rows)),
                                    window,
                                    cx,
                                );
                            } else {
                                this.execute_slash_kind_sized(
                                    SlashKind::Table,
                                    Some((c, rows)),
                                    window,
                                    cx,
                                );
                            }
                        })),
                );
            }
            grid = grid.child(row);
        }

        let panel = theme::floating_panel(cx)
            .w(px(184.))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_muted)
                            .child(locale.text("table_dialog_title")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.accent)
                            .child(format!("{sel_cols} × {}", sel_rows.max(2))),
                    ),
            )
            .child(grid)
            .child(Separator::horizontal())
            .child(
                Button::new("tbl-pick-custom")
                    .ghost()
                    .small()
                    .w_full()
                    .h(px(28.))
                    .label(locale.text("table_custom_size"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some((anchor_idx, edge)) = adjacent_block {
                            this.insert_kind_adjacent_to_block(
                                anchor_idx,
                                edge,
                                SlashKind::Table,
                                None,
                                window,
                                cx,
                            );
                        } else {
                            this.execute_slash_kind(SlashKind::Table, window, cx);
                        }
                    })),
            );

        motion::animate_menu_dir(
            panel,
            ("tbl-sub-anim", self.overlay.submenu_anim_key()),
            motion::PopoverDirection::Right(8.0),
        )
        .into_any_element()
    }

    /// 渲染 `/` 斜杠快速插入浮层（2×6 基础图标网格 + 完整彩色常用列表 + 表格尺寸网格 & 高亮块统一子菜单）。
    pub(in crate::workspace) fn render_slash_overlay(&self, pal: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let slash = self.overlay.slash_menu.as_ref()?;
        let key = self.doc.leaf_key_for(slash.addr)?;
        let (pos, lh) = {
            let geoms = self.view_cache.geometries.borrow();
            let geom = geoms.get(&key)?;
            let offset = slash.trigger_offset.unwrap_or(0);
            (geom.position_for_index(offset), geom.line_height().max(px(20.)))
        };
        let locale = Self::locale(cx);
        let is_empty_query = slash.query.trim().is_empty();
        let matches = self.filtered_slash_indices(locale);

        let mut list = v_flex()
            .id("slash-menu-list")
            .w(px(272.))
            .max_h(px(400.))
            .p(px(8.))
            .gap(px(2.));

        if is_empty_query {
            // 顶部区块：基础（2 行 × 6 列紧凑图标网格）
            list = list.child(
                div()
                    .px(px(4.))
                    .pb(px(4.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_dimmed)
                    .child(locale.text("slash_group_basic")),
            );
            let mut grid = v_flex().gap(px(4.)).pb(px(4.));
            for (row_i, chunk) in SLASH_GRID_INDICES.chunks(SLASH_GRID_COLS).enumerate() {
                let mut row = h_flex().items_center().gap(px(4.));
                for (col_i, &spec_idx) in chunk.iter().enumerate() {
                    let flat_ix = row_i * SLASH_GRID_COLS + col_i;
                    let spec = &SLASH_SPECS[spec_idx];
                    let is_sel = flat_ix == slash.selected;
                    let kind = spec.kind;
                    let tip = Self::slash_label(locale, kind);
                    let cell_icon: AnyElement = match kind {
                        SlashKind::Paragraph => div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_sel { pal.text } else { pal.text_muted })
                            .child("T")
                            .into_any_element(),
                        SlashKind::Heading(lv) => div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_sel { pal.text } else { pal.text_muted })
                            .child(format!("H{lv}"))
                            .into_any_element(),
                        _ => Icon::default()
                            .path(spec.icon)
                            .size(px(16.))
                            .text_color(if is_sel { pal.text } else { pal.text_muted })
                            .into_any_element(),
                    };
                    row = row.child(
                        div()
                            .id(("slash-grid", flat_ix))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(38.))
                            .h(px(34.))
                            .rounded(px(7.))
                            .cursor_pointer()
                            .when(is_sel, |d| {
                                d.bg(pal.muted_surface).border_1().border_color(pal.border)
                            })
                            .hover(move |s| s.bg(pal.hover_bg))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                            })
                            .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                                if *hovering
                                    && let Some(sm) = &mut this.overlay.slash_menu
                                    && sm.sub.is_some()
                                {
                                    sm.sub = None;
                                    cx.notify();
                                }
                            }))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.execute_slash_kind(kind, window, cx);
                            }))
                            .child(cell_icon),
                    );
                }
                grid = grid.child(row);
            }
            list = list
                .child(grid)
                .child(Separator::horizontal().my(px(4.)))
                .child(
                    div()
                        .px(px(4.))
                        .pt(px(2.))
                        .pb(px(4.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_dimmed)
                        .child(locale.text("slash_group_common")),
                );

            for (row_ix, &spec_idx) in SLASH_COMMON_INDICES.iter().enumerate() {
                let flat_ix = SLASH_GRID_INDICES.len() + row_ix;
                let spec = &SLASH_SPECS[spec_idx];
                let is_sel = flat_ix == slash.selected;
                let kind = spec.kind;
                let icon_color: Hsla = rgb(spec.color).into();
                let sub_kind = match kind {
                    SlashKind::Table => Some(SlashSub::TableSize),
                    SlashKind::CalloutMenu => Some(SlashSub::Callout),
                    _ => None,
                };
                let is_sub_open = sub_kind.is_some() && slash.sub == sub_kind;
                list = list.child(
                    h_flex()
                        .id(("slash-common", row_ix))
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(7.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(pal.text)
                        .when(is_sel || is_sub_open, |d| d.bg(pal.muted_surface))
                        .hover(move |s| s.bg(pal.hover_bg))
                        .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                            if *hovering
                                && let Some(sm) = &mut this.overlay.slash_menu
                                && sm.sub != sub_kind
                            {
                                sm.sub = sub_kind;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if kind == SlashKind::CalloutMenu {
                                if let Some(sm) = &mut this.overlay.slash_menu {
                                    sm.sub = Some(SlashSub::Callout);
                                    cx.notify();
                                }
                            } else {
                                this.execute_slash_kind(kind, window, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(10.))
                                .min_w_0()
                                .child(
                                    Icon::default()
                                        .path(spec.icon)
                                        .size(px(16.))
                                        .flex_shrink_0()
                                        .text_color(icon_color),
                                )
                                .child(div().truncate().child(Self::slash_label(locale, kind))),
                        )
                        .when(sub_kind.is_some(), |d| {
                            d.child(
                                Icon::default()
                                    .path("icons/chevron-right.svg")
                                    .size(px(13.5))
                                    .flex_shrink_0()
                                    .text_color(pal.text_dimmed),
                            )
                        }),
                );
            }
        } else if matches.is_empty() {
            list = list.child(
                div()
                    .px(px(10.))
                    .py(px(16.))
                    .text_xs()
                    .text_center()
                    .text_color(pal.text_dimmed)
                    .child(locale.text("slash_empty")),
            );
        } else {
            for (row_ix, &spec_idx) in matches.iter().enumerate() {
                let spec = &SLASH_SPECS[spec_idx];
                let is_sel = row_ix == slash.selected;
                let kind = spec.kind;
                let icon_color: Hsla = rgb(spec.color).into();
                list = list.child(
                    h_flex()
                        .id(("slash-item", spec_idx))
                        .items_center()
                        .gap(px(10.))
                        .px(px(8.))
                        .py(px(7.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(pal.text)
                        .when(is_sel, |d| d.bg(pal.muted_surface))
                        .hover(move |s| s.bg(pal.hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.execute_slash_kind(kind, window, cx);
                        }))
                        .child(
                            Icon::default()
                                .path(spec.icon)
                                .size(px(15.))
                                .flex_shrink_0()
                                .text_color(icon_color),
                        )
                        .child(Self::slash_label(locale, kind)),
                );
            }
        }

        let main_panel = theme::floating_panel(cx)
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(list.overflow_y_scrollbar());

        let sub_panel = match slash.sub {
            Some(SlashSub::TableSize) if is_empty_query => {
                Some(self.render_table_size_submenu(pal, slash.table_hover, None, cx))
            }
            Some(SlashSub::Callout) if is_empty_query => {
                Some(self.render_callout_submenu(pal, None, cx))
            }
            _ => None,
        };

        let wrapper = h_flex()
            .items_start()
            .gap(px(6.))
            .child(main_panel)
            .when_some(sub_panel, |d, sub| d.child(sub));

        Some(
            deferred(
                anchored()
                    .position(point(pos.x, pos.y + lh + px(4.)))
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(10.))
                    .child(motion::animate_menu_dir(
                        wrapper.on_mouse_down_out(cx.listener(|this, _, window, cx| {
                            this.dismiss_on_outside(OverlayKind::Slash, window, cx)
                        })),
                        ("slash-pop-anim", self.overlay.slash_anim_epoch),
                        motion::PopoverDirection::Down(6.0),
                    )),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }


    /// 渲染 ```` ``` ```` 围栏语言下拉自动补全浮层（展示全部匹配语言及其原版彩色语言图标，支持键盘上下滚动选择）。
    pub(in crate::workspace) fn render_fence_overlay(&self, pal: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let fence = self.overlay.fence_menu.as_ref()?;
        let key = self.doc.leaf_key_for(fence.addr)?;
        let (pos, lh) = {
            let geoms = self.view_cache.geometries.borrow();
            let geom = geoms.get(&key)?;
            let offset = self.cursor_head.index;
            (geom.position_for_index(offset), geom.line_height().max(px(20.)))
        };
        let matches = lang::filter_languages(&fence.query);
        if matches.is_empty() {
            return None;
        }

        let mut list = v_flex()
            .id("fence-lang-list")
            .track_scroll(&self.overlay.fence_scroll)
            .w(px(244.))
            .max_h(px(300.))
            .p(px(6.))
            .gap(px(2.));

        for (row_ix, spec) in matches.into_iter().enumerate() {
            let is_sel = row_ix == fence.selected;
            let token = spec.token.to_string();
            let icon_el = render_lang_icon(spec, 17.0);
            list = list.child(
                h_flex()
                    .id(("fence-lang", row_ix))
                    .h(px(32.))
                    .items_center()
                    .gap(px(10.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(pal.text)
                    .when(is_sel, |d| d.bg(pal.muted_surface))
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_fence_language(token.clone(), window, cx);
                    }))
                    .child(icon_el)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(if is_sel {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(spec.label),
                    )
                    .when(!spec.aliases.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(pal.text_dimmed)
                                .child(spec.aliases[0]),
                        )
                    }),
            );
        }

        let panel = theme::floating_panel(cx)
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(list.overflow_y_scrollbar());

        Some(
            deferred(
                anchored()
                    .position(point(pos.x, pos.y + lh + px(4.)))
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(10.))
                    .child(motion::animate_menu_dir(
                        panel.on_mouse_down_out(cx.listener(|this, _, window, cx| {
                            this.dismiss_on_outside(OverlayKind::Fence, window, cx)
                        })),
                        "fence-menu-anim",
                        motion::PopoverDirection::Down(6.0),
                    )),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

}

/// 渲染指定语言的原版彩色 SVG 光栅图标；若光栅化失败则回退到品牌色文字徽章。
pub(in crate::workspace) fn render_lang_icon(spec: &'static lang::LangSpec, size_px: f32) -> AnyElement {
    if let Some(render_img) = lang::icon_render_image(spec) {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(size_px))
            .child(img(ImageSource::Render(render_img)).size(px(size_px)))
            .into_any_element()
    } else {
        let badge_color: Hsla = rgb(spec.color).into();
        Tag::custom(badge_color.opacity(0.14), badge_color, transparent_black())
            .xsmall()
            .rounded(px(4.))
            .justify_center()
            .size(px(size_px))
            .p_0()
            .text_size(px((size_px * 0.55).max(9.0)))
            .font_weight(FontWeight::BOLD)
            .child(spec.badge)
            .into_any_element()
    }
}
