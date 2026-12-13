//! 左侧块级操作菜单（2×6 类型转换网格、复制/移动/删除与在下方添加子菜单）。

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, Bounds, ClipboardItem, Context, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, StatefulInteractiveElement,
    Styled, Window, anchored, deferred, div, px, rgb, size,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, ElementExt, Icon, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::separator::Separator;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::markdown::style::AlertKind;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::overlays::slash_menu::place_side_submenu;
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
            let convertible = block.video_src().is_none()
                && !block.is_card_block()
                && matches!(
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

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ThirdSub {
            Table(InsertEdge),
            Callout(InsertEdge),
        }

        #[derive(Default)]
        struct BlockMenuGeom {
            main: Option<Bounds<Pixels>>,
            sub: Option<Bounds<Pixels>>,
            third: Option<Bounds<Pixels>>,
            table_row_top: Option<Pixels>,
            callout_row_top: Option<Pixels>,
        }

        let geom = window
            .use_keyed_state("block-menu-geom", cx, |_, _| {
                Rc::new(RefCell::new(BlockMenuGeom::default()))
            })
            .read(cx)
            .clone();
        let last_slot =
            window.use_keyed_state("block-menu-last", cx, |_, _| None::<BlockMenuSnap>);
        let last_sub_slot =
            window.use_keyed_state("block-menu-sub-last", cx, |_, _| None::<BlockMenuSub>);
        let last_third_slot =
            window.use_keyed_state("block-menu-third-last", cx, |_, _| None::<ThirdSub>);
        if let Some(cur) = active_snap.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let active_sub = active_snap.as_ref().and_then(|s| s.bm.sub);
        if let Some(sub) = active_sub {
            last_sub_slot.update(cx, |s, _| *s = Some(sub));
        }
        let active_third = active_sub.and_then(|s| match s {
            BlockMenuSub::AddTable(edge) => Some(ThirdSub::Table(edge)),
            BlockMenuSub::AddCallout(edge) => Some(ThirdSub::Callout(edge)),
            BlockMenuSub::Add(_) => None,
        });
        if let Some(third) = active_third {
            last_third_slot.update(cx, |s, _| *s = Some(third));
        }
        let effective_sub = active_sub.or_else(|| *last_sub_slot.read(cx));
        let effective_third = active_third.or_else(|| *last_third_slot.read(cx));
        let third_tag = match effective_third {
            Some(ThirdSub::Table(_)) => 1u64,
            Some(ThirdSub::Callout(_)) => 2u64,
            None => 0u64,
        };

        let presence = motion::overlay_presence_with(
            "block-menu-presence",
            active_snap.is_some(),
            self.overlay.block_menu_anim_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        let sub_presence = motion::overlay_presence_with(
            "block-menu-sub-presence",
            active_sub.is_some(),
            self.overlay.block_menu_anim_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        let third_presence = motion::overlay_presence_with(
            "block-menu-third-presence",
            active_third.is_some(),
            self.overlay
                .submenu_anim_key()
                .wrapping_mul(4)
                .wrapping_add(third_tag),
            motion::SPRING_MENU,
            window,
            cx,
        );
        if !third_presence.visible() {
            if last_third_slot.read(cx).is_some() {
                last_third_slot.update(cx, |s, _| *s = None);
            }
            geom.borrow_mut().third = None;
        }
        if !sub_presence.visible() {
            if last_sub_slot.read(cx).is_some() {
                last_sub_slot.update(cx, |s, _| *s = None);
            }
            let mut g = geom.borrow_mut();
            g.sub = None;
            g.table_row_top = None;
            g.callout_row_top = None;
        }
        if !presence.visible() {
            if last_slot.read(cx).is_some() {
                last_slot.update(cx, |s, _| *s = None);
            }
            *geom.borrow_mut() = BlockMenuGeom::default();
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

        let geom_out = geom.clone();
        let mut main_menu = theme::floating_panel(cx)
            .w(px(236.))
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .when(interactive, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        let g = geom_out.borrow();
                        let in_sub = g.sub.is_some_and(|b| b.contains(&ev.position));
                        let in_third = g.third.is_some_and(|b| b.contains(&ev.position));
                        if !in_sub && !in_third {
                            this.dismiss_on_outside(OverlayKind::Block(menu_block_id), window, cx);
                        }
                    }))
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
                    if this.playing_video_id == Some(menu_block_id) {
                        this.stop_inline_video();
                    }
                    if this.editing_video_id == Some(menu_block_id) {
                        this.editing_video_id = None;
                    }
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
                    "bm-locate-source",
                    "icons/code-xml.svg",
                    locale.text("ctx_locate_in_source"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.overlay.block_menu = None;
                    let rel_y = this
                        .wysiwyg_block_rel_y_for_menu(idx)
                        .unwrap_or(0.30);
                    this.locate_in_source(LeafAddr::Block(idx), 0, rel_y, window, cx);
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
                    if this.playing_video_id == Some(menu_block_id) {
                        this.stop_inline_video();
                    }
                    if this.editing_video_id == Some(menu_block_id) {
                        this.editing_video_id = None;
                    }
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

        let geom_main = geom.clone();
        let main_el = deferred(
            anchored()
                .position(bm.anchor)
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(10.))
                .child(
                    div()
                        .on_prepaint(move |bounds, _, _| geom_main.borrow_mut().main = Some(bounds))
                        .child(presence.apply(main_menu, motion::PopoverDirection::Right(8.0))),
                ),
        )
        .with_priority(2);

        let viewport = window.viewport_size();
        // 「在上方添加 > / 在下方添加 >」二级插块面板：独立 anchored() 定位，贴底时只调整自身绝不推动一级菜单
        let sub_el = if sub_presence.visible() {
            effective_sub.map(|sub| {
                let sub_interactive = interactive && sub_presence.open;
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
                                .when(sub_interactive, |d| {
                                    d.on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.insert_kind_adjacent_to_block(
                                            idx, edge, kind, None, window, cx,
                                        );
                                    }))
                                })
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
                    let geom_row = geom.clone();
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
                            .when(has_third, |d| {
                                d.on_prepaint(move |bounds, _, _| {
                                    let mut g = geom_row.borrow_mut();
                                    match kind {
                                        SlashKind::Table => g.table_row_top = Some(bounds.top()),
                                        SlashKind::CalloutMenu => {
                                            g.callout_row_top = Some(bounds.top())
                                        }
                                        _ => {}
                                    }
                                })
                            })
                            .when(sub_interactive, |d| {
                                d.on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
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
                                        this.insert_kind_adjacent_to_block(
                                            idx, edge, kind, None, window, cx,
                                        );
                                    }
                                }))
                            })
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
                    .when(sub_interactive, |d| {
                        d.occlude()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    })
                    .child(list.overflow_y_scrollbar());
                let main_bounds = geom
                    .borrow()
                    .main
                    .unwrap_or_else(|| Bounds::new(bm.anchor, size(px(236.), px(280.))));
                let (sub_pos, sub_corner, sub_dir) = place_side_submenu(
                    main_bounds,
                    main_bounds.top(),
                    px(252.),
                    viewport.width,
                    px(6.),
                    px(10.),
                );
                let geom_sub = geom.clone();
                deferred(
                    anchored()
                        .position(sub_pos)
                        .anchor(sub_corner)
                        .snap_to_window_with_margin(px(10.))
                        .child(
                            div()
                                .on_prepaint(move |bounds, _, _| {
                                    geom_sub.borrow_mut().sub = Some(bounds);
                                })
                                .child(sub_presence.apply(panel, sub_dir)),
                        ),
                )
                .with_priority(3)
            })
        } else {
            None
        };

        let third_el = if third_presence.visible() {
            effective_third.map(|third| {
                let third_interactive = interactive && sub_presence.open && third_presence.open;
                let (panel, third_w, row_top) = match third {
                    ThirdSub::Table(edge) => (
                        self.render_table_size_submenu(
                            pal,
                            bm.table_hover,
                            Some((idx, edge)),
                            third_interactive,
                            cx,
                        ),
                        px(184.),
                        geom.borrow().table_row_top,
                    ),
                    ThirdSub::Callout(edge) => (
                        self.render_callout_submenu(pal, Some((idx, edge)), third_interactive, cx),
                        px(216.),
                        geom.borrow().callout_row_top,
                    ),
                };
                let parent_bounds = geom.borrow().sub.unwrap_or_else(|| {
                    let mb = geom
                        .borrow()
                        .main
                        .unwrap_or_else(|| Bounds::new(bm.anchor, size(px(236.), px(280.))));
                    let (p, _, _) = place_side_submenu(
                        mb,
                        mb.top(),
                        px(252.),
                        viewport.width,
                        px(6.),
                        px(10.),
                    );
                    Bounds::new(p, size(px(252.), px(360.)))
                });
                let anchor_y = row_top
                    .map(|y| (y - px(8.)).clamp(parent_bounds.top(), parent_bounds.bottom()))
                    .unwrap_or(parent_bounds.top());
                let (third_pos, third_corner, third_dir) = place_side_submenu(
                    parent_bounds,
                    anchor_y,
                    third_w,
                    viewport.width,
                    px(6.),
                    px(10.),
                );
                let geom_third = geom.clone();
                deferred(
                    anchored()
                        .position(third_pos)
                        .anchor(third_corner)
                        .snap_to_window_with_margin(px(10.))
                        .child(
                            div()
                                .on_prepaint(move |bounds, _, _| {
                                    geom_third.borrow_mut().third = Some(bounds);
                                })
                                .child(third_presence.apply(panel, third_dir)),
                        ),
                )
                .with_priority(4)
            })
        } else {
            None
        };

        Some(
            div()
                .child(main_el)
                .children(sub_el)
                .children(third_el)
                .into_any_element(),
        )
    }

}
