//! 左侧块级操作菜单（2×6 类型转换网格、复制/移动/删除与在下方添加子菜单）。

use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, anchored, deferred,
    div, px, rgb,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, Icon, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::separator::Separator;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::markdown::style::AlertKind;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{
    BlockMenuState, BlockMenuSub, InsertEdge, OverlayKind, SLASH_COMMON_INDICES, SLASH_GRID_COLS,
    SLASH_GRID_INDICES, SLASH_SPECS, SlashKind,
};

impl MarkdownWorkspace {
    /// 渲染左侧块级操作菜单（顶部 2×6 块类型快切网格 + 移动/缩进 + 剪切/复制/副本/删除 + 双向进退场）。
    pub(in crate::workspace) fn render_block_menu_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        #[derive(Clone)]
        struct BlockMenuSnap {
            bm: BlockMenuState,
            is_list: bool,
            convertible: bool,
            current_kind: Option<SlashKind>,
        }

        let active_snap = self.overlay.block_menu.as_ref().and_then(|bm| {
            let block = self.doc.blocks.get(bm.block_idx)?;
            if block.id() != bm.block_id {
                return None;
            }
            let is_list = matches!(
                block,
                RichBlock::BulletListItem { .. }
                    | RichBlock::OrderedListItem { .. }
                    | RichBlock::TaskListItem { .. }
            );
            let convertible = matches!(
                block,
                RichBlock::Paragraph { .. }
                    | RichBlock::Heading { .. }
                    | RichBlock::BulletListItem { .. }
                    | RichBlock::OrderedListItem { .. }
                    | RichBlock::TaskListItem { .. }
                    | RichBlock::Blockquote { .. }
                    | RichBlock::Alert { .. }
                    | RichBlock::CodeBlock { .. }
            );
            let current_kind = match block {
                RichBlock::Paragraph { .. } => Some(SlashKind::Paragraph),
                RichBlock::Heading { level, .. } => Some(SlashKind::Heading(*level)),
                RichBlock::OrderedListItem { .. } => Some(SlashKind::Ordered),
                RichBlock::BulletListItem { .. } => Some(SlashKind::Bullet),
                RichBlock::TaskListItem { .. } => Some(SlashKind::Task),
                RichBlock::CodeBlock { .. } => Some(SlashKind::CodeBlock),
                RichBlock::Blockquote { .. } => Some(SlashKind::Quote),
                RichBlock::Alert { .. } => Some(SlashKind::CalloutMenu),
                _ => None,
            };
            Some(BlockMenuSnap {
                bm: bm.clone(),
                is_list,
                convertible,
                current_kind,
            })
        });

        let last_slot =
            window.use_keyed_state("block-menu-last", cx, |_, _| None::<BlockMenuSnap>);
        if let Some(cur) = active_snap.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let presence = motion::overlay_presence_with(
            "block-menu-presence",
            active_snap.is_some(),
            self.overlay.block_menu_anim_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        if !presence.visible() {
            if last_slot.read(cx).is_some() {
                last_slot.update(cx, |s, _| *s = None);
            }
            return None;
        }
        let snap = active_snap.or_else(|| last_slot.read(cx).clone())?;
        let interactive = presence.open;
        let bm = &snap.bm;
        let idx = bm.block_idx;
        let menu_block_id = bm.block_id;
        let locale = Self::locale(cx);
        let danger_color = cx.theme().danger;
        let is_list = snap.is_list;
        let convertible = snap.convertible;

        let is_current_kind = |kind: SlashKind| -> bool { snap.current_kind == Some(kind) };

        let mut main_menu = theme::floating_panel(cx)
            .w(px(236.))
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .when(interactive, |d| {
                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            });

        if convertible {
            // 顶部 2×6 块类型快速转换图标网格
            let turn_specs: [(SlashKind, &'static str); 12] = [
                (SlashKind::Paragraph, "icons/type.svg"),
                (SlashKind::Heading(1), "icons/heading-1.svg"),
                (SlashKind::Heading(2), "icons/heading-2.svg"),
                (SlashKind::Heading(3), "icons/heading-3.svg"),
                (SlashKind::Heading(4), "icons/heading-4.svg"),
                (SlashKind::Heading(5), "icons/heading-5.svg"),
                (SlashKind::Ordered, "icons/list-ordered.svg"),
                (SlashKind::Bullet, "icons/list.svg"),
                (SlashKind::Task, "icons/square-check.svg"),
                (SlashKind::CodeBlock, "icons/braces.svg"),
                (SlashKind::Quote, "icons/quote.svg"),
                (SlashKind::CalloutMenu, "icons/sparkles.svg"),
            ];
            let mut grid = v_flex().gap(px(4.)).px(px(2.)).py(px(3.));
            for (r_i, chunk) in turn_specs.chunks(6).enumerate() {
                let mut row = h_flex().items_center().justify_between().gap(px(2.));
                for (c_i, &(kind, icon_path)) in chunk.iter().enumerate() {
                    let active = is_current_kind(kind);
                    let tip = Self::slash_label(locale, kind);
                    let fg = if active { pal.accent } else { pal.text_muted };
                    let glyph: AnyElement = match kind {
                        SlashKind::Paragraph => div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child("T")
                            .into_any_element(),
                        SlashKind::Heading(lv) => div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(format!("H{lv}"))
                            .into_any_element(),
                        _ => Icon::default()
                            .path(icon_path)
                            .size(px(15.5))
                            .text_color(fg)
                            .into_any_element(),
                    };
                    row = row.child(
                        div()
                            .id(("bm-turn", r_i * 6 + c_i))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(34.))
                            .h(px(30.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(active, |d| d.bg(pal.accent.opacity(0.14)))
                            .hover(move |s| s.bg(pal.hover_bg))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.overlay.block_menu = None;
                                match kind {
                                    SlashKind::Paragraph => this.doc.set_heading_level(idx, 0),
                                    SlashKind::Heading(lv) => this.doc.set_heading_level(idx, lv),
                                    SlashKind::Ordered => this.doc.toggle_ordered_list(idx),
                                    SlashKind::Bullet => this.doc.toggle_bullet_list(idx),
                                    SlashKind::Task => this.doc.toggle_task_list(idx),
                                    SlashKind::Quote => this.doc.toggle_blockquote(idx),
                                    SlashKind::CodeBlock => {
                                        this.doc.convert_to_code_block(idx, "");
                                    }
                                    SlashKind::CalloutMenu => {
                                        this.doc.convert_to_alert(idx, AlertKind::Tip, None);
                                    }
                                    _ => {}
                                }
                                this.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(glyph),
                    );
                }
                grid = grid.child(row);
            }
            main_menu = main_menu
                .child(grid)
                .child(Separator::horizontal().my(px(3.)));
        }

        let action_row = |id: &'static str,
                          icon_path: &'static str,
                          label: &'static str,
                          destructive: bool,
                          cx: &mut Context<Self>| {
            let icon_c = if destructive {
                danger_color
            } else {
                pal.text_muted
            };
            let text_c = if destructive { danger_color } else { pal.text };
            let hov_bg = if destructive {
                danger_color.opacity(0.10)
            } else {
                pal.hover_bg
            };
            h_flex()
                .id(id)
                .w_full()
                .h(px(32.))
                .px(px(9.))
                .rounded(px(6.))
                .items_center()
                .gap(px(9.))
                .cursor_pointer()
                .text_size(px(13.))
                .text_color(text_c)
                .hover(move |s| s.bg(hov_bg))
                .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                    if *hovering
                        && let Some(m) = &mut this.overlay.block_menu
                        && m.sub.is_some()
                    {
                        m.sub = None;
                        cx.notify();
                    }
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Icon::default()
                        .path(icon_path)
                        .size(px(15.))
                        .flex_shrink_0()
                        .text_color(icon_c),
                )
                .child(div().truncate().child(label))
        };

        main_menu = main_menu
            .child(
                action_row(
                    "bm-up",
                    "icons/arrow-up.svg",
                    locale.text("ctx_move_up"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    if let Some(n) = this.doc.move_block_up(idx) {
                        this.place_caret(LeafAddr::Block(n), Caret::new(0), false);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }
                })),
            )
            .child(
                action_row(
                    "bm-down",
                    "icons/arrow-down.svg",
                    locale.text("ctx_move_down"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    if let Some(n) = this.doc.move_block_down(idx) {
                        this.place_caret(LeafAddr::Block(n), Caret::new(0), false);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }
                })),
            );
        if is_list {
            main_menu = main_menu
                .child(
                    action_row(
                        "bm-indent",
                        "icons/list-indent-increase.svg",
                        locale.text("ctx_indent_more"),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.overlay.block_menu = None;
                        let old_x = this.block_visual_indent(idx);
                        let bid = this.doc.blocks.get(idx).map(RichBlock::id);
                        this.doc.indent_list_item(idx, 1);
                        if let Some(id) = bid {
                            let new_x = this.block_visual_indent(idx);
                            this.animate_block_horizontal(id, old_x - new_x, cx);
                        }
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    })),
                )
                .child(
                    action_row(
                        "bm-outdent",
                        "icons/list-indent-decrease.svg",
                        locale.text("ctx_indent_less"),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.overlay.block_menu = None;
                        let old_x = this.block_visual_indent(idx);
                        let bid = this.doc.blocks.get(idx).map(RichBlock::id);
                        this.doc.indent_list_item(idx, -1);
                        if let Some(id) = bid {
                            let new_x = this.block_visual_indent(idx);
                            this.animate_block_horizontal(id, old_x - new_x, cx);
                        }
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    })),
                );
        }
        main_menu = main_menu
            .child(Separator::horizontal().my(px(3.)))
            .child(
                action_row(
                    "bm-cut",
                    "icons/scissors.svg",
                    locale.text("ctx_cut"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    let del_h = this.measured_block_height(idx);
                    if let Some(b) = this.doc.blocks.get(idx) {
                        cx.write_to_clipboard(ClipboardItem::new_string(b.to_markdown()));
                    }
                    let next = this.doc.delete_block(idx);
                    this.trigger_flow_collapse(idx, del_h, cx);
                    this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                    this.clamp_cursor_after_doc_change();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                })),
            )
            .child(
                action_row(
                    "bm-copy",
                    "icons/copy.svg",
                    locale.text("ctx_copy"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    if let Some(b) = this.doc.blocks.get(idx) {
                        Self::copy_with_notice(b.to_markdown(), window, cx);
                    }
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                })),
            )
            .child(
                action_row(
                    "bm-dup",
                    "icons/copy-plus.svg",
                    locale.text("ctx_duplicate_block"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    let dup_h = this.measured_block_height(idx);
                    if let Some(n) = this.doc.duplicate_block(idx) {
                        this.trigger_flow_expand(n, dup_h, cx);
                        this.place_caret(LeafAddr::Block(n), Caret::new(0), false);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }
                })),
            )
            .child(
                action_row(
                    "bm-del",
                    "icons/trash.svg",
                    locale.text("ctx_delete_block"),
                    true,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    let del_h = this.measured_block_height(idx);
                    let next = this.doc.delete_block(idx);
                    this.trigger_flow_collapse(idx, del_h, cx);
                    this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                    this.clamp_cursor_after_doc_change();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                })),
            )
            .child(Separator::horizontal().my(px(3.)))
            .child(
                h_flex()
                    .id("bm-add-above")
                    .w_full()
                    .h(px(32.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(pal.text)
                    .when(bm.sub.is_some_and(|s| s.edge() == InsertEdge::Above), |d| {
                        d.bg(pal.muted_surface)
                    })
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                        if *hovering
                            && let Some(m) = &mut this.overlay.block_menu
                            && m.sub.is_none_or(|s| s.edge() != InsertEdge::Above)
                        {
                            m.sub = Some(BlockMenuSub::Add(InsertEdge::Above));
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = &mut this.overlay.block_menu {
                            m.sub = Some(BlockMenuSub::Add(InsertEdge::Above));
                            cx.notify();
                        }
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(9.))
                            .child(
                                Icon::default()
                                    .path("icons/square-plus.svg")
                                    .size(px(15.))
                                    .text_color(pal.text_muted),
                            )
                            .child(locale.text("ctx_add_above")),
                    )
                    .child(
                        Icon::default()
                            .path("icons/chevron-right.svg")
                            .size(px(13.5))
                            .text_color(pal.text_dimmed),
                    ),
            )
            .child(
                h_flex()
                    .id("bm-add-below")
                    .w_full()
                    .h(px(32.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(pal.text)
                    .when(bm.sub.is_some_and(|s| s.edge() == InsertEdge::Below), |d| {
                        d.bg(pal.muted_surface)
                    })
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_hover(cx.listener(|this, hovering: &bool, _, cx| {
                        if *hovering
                            && let Some(m) = &mut this.overlay.block_menu
                            && m.sub.is_none_or(|s| s.edge() != InsertEdge::Below)
                        {
                            m.sub = Some(BlockMenuSub::Add(InsertEdge::Below));
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = &mut this.overlay.block_menu {
                            m.sub = Some(BlockMenuSub::Add(InsertEdge::Below));
                            cx.notify();
                        }
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(9.))
                            .child(
                                Icon::default()
                                    .path("icons/square-plus.svg")
                                    .size(px(15.))
                                    .text_color(pal.text_muted),
                            )
                            .child(locale.text("ctx_add_below")),
                    )
                    .child(
                        Icon::default()
                            .path("icons/chevron-right.svg")
                            .size(px(13.5))
                            .text_color(pal.text_dimmed),
                    ),
            );

        // 「在上方添加 > / 在下方添加 >」二级插块面板（与 `/` 菜单共享完整的基础网格 + 彩色常用列表）
        let add_panel = bm.sub.map(|sub| {
            let edge = sub.edge();
            let mut list = v_flex()
                .id("bm-add-list")
                .w(px(252.))
                .max_h(px(390.))
                .p(px(8.))
                .gap(px(2.));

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
            for (r_i, chunk) in SLASH_GRID_INDICES.chunks(SLASH_GRID_COLS).enumerate() {
                let mut row = h_flex().items_center().justify_between().gap(px(2.));
                for (c_i, &spec_idx) in chunk.iter().enumerate() {
                    let spec = &SLASH_SPECS[spec_idx];
                    let kind = spec.kind;
                    let tip = Self::slash_label(locale, kind);
                    let glyph: AnyElement = match kind {
                        SlashKind::Paragraph => div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_muted)
                            .child("T")
                            .into_any_element(),
                        SlashKind::Heading(lv) => div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_muted)
                            .child(format!("H{lv}"))
                            .into_any_element(),
                        _ => Icon::default()
                            .path(spec.icon)
                            .size(px(15.5))
                            .text_color(pal.text_muted)
                            .into_any_element(),
                    };
                    row = row.child(
                        div()
                            .id(("bm-add-grid", r_i * 6 + c_i))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(36.))
                            .h(px(32.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.hover_bg))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_kind_adjacent_to_block(idx, edge, kind, None, window, cx);
                            }))
                            .child(glyph),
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
                let spec = &SLASH_SPECS[spec_idx];
                let kind = spec.kind;
                let icon_color: Hsla = rgb(spec.color).into();
                let next_sub = match kind {
                    SlashKind::Table => BlockMenuSub::AddTable(edge),
                    SlashKind::CalloutMenu => BlockMenuSub::AddCallout(edge),
                    _ => BlockMenuSub::Add(edge),
                };
                let has_third = matches!(kind, SlashKind::Table | SlashKind::CalloutMenu);
                let is_open = has_third && sub == next_sub;
                list = list.child(
                    h_flex()
                        .id(("bm-add-common", row_ix))
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(6.5))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(pal.text)
                        .when(is_open, |d| d.bg(pal.muted_surface))
                        .hover(move |s| s.bg(pal.hover_bg))
                        .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                            if *hovering
                                && let Some(m) = &mut this.overlay.block_menu
                                && m.sub != Some(next_sub)
                            {
                                m.sub = Some(next_sub);
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if kind == SlashKind::CalloutMenu {
                                if let Some(m) = &mut this.overlay.block_menu {
                                    m.sub = Some(BlockMenuSub::AddCallout(edge));
                                    cx.notify();
                                }
                            } else {
                                this.insert_kind_adjacent_to_block(idx, edge, kind, None, window, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(9.))
                                .min_w_0()
                                .child(
                                    Icon::default()
                                        .path(spec.icon)
                                        .size(px(15.5))
                                        .flex_shrink_0()
                                        .text_color(icon_color),
                                )
                                .child(div().truncate().child(Self::slash_label(locale, kind))),
                        )
                        .when(has_third, |d| {
                            d.child(
                                Icon::default()
                                    .path("icons/chevron-right.svg")
                                    .size(px(13.))
                                    .text_color(pal.text_dimmed),
                            )
                        }),
                );
            }

            let panel = theme::floating_panel(cx)
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(list.overflow_y_scrollbar());
            motion::animate_menu_dir(
                panel,
                ("bm-sub-anim", self.overlay.block_menu_anim_epoch),
                motion::PopoverDirection::Right(8.0),
            )
            .into_any_element()
        });

        let third_panel = match bm.sub {
            Some(BlockMenuSub::AddTable(edge)) => {
                Some(self.render_table_size_submenu(pal, bm.table_hover, Some((idx, edge)), cx))
            }
            Some(BlockMenuSub::AddCallout(edge)) => {
                Some(self.render_callout_submenu(pal, Some((idx, edge)), cx))
            }
            _ => None,
        };

        let wrapper = h_flex()
            .items_start()
            .gap(px(6.))
            .child(main_menu)
            .when(interactive, |d| {
                d.when_some(add_panel, |d, p| d.child(p))
                    .when_some(third_panel, |d, p| d.child(p))
                    .on_mouse_down_out(cx.listener(move |this, _, window, cx| {
                        this.dismiss_on_outside(OverlayKind::Block(menu_block_id), window, cx)
                    }))
            });

        Some(
            deferred(
                anchored()
                    .position(bm.anchor)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(10.))
                    .child(presence.apply(wrapper, motion::PopoverDirection::Right(8.0))),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

}
