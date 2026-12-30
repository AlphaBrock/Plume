//! `/` 斜杠快速插入浮层、提示块/表格尺寸共享子菜单与 ```` ``` ```` 代码围栏语言补全浮层。

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, Bounds, Context, FontWeight, Hsla, ImageSource, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, anchored, deferred, div, img, point, px, rgb,
    size, transparent_black,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ElementExt, Icon, Sizable, h_flex, v_flex};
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
    FenceMenuState, InsertEdge, OverlayKind, SLASH_COMMON_INDICES, SLASH_GRID_COLS,
    SLASH_GRID_INDICES, SLASH_SPECS, SlashKind, SlashMenuState, SlashSub,
};

/// 计算侧开二级/三级子菜单的锚点位置、锚点角与入场方向：
/// 默认紧贴父菜单右侧；若右侧空间不足且左侧放得下，则自动翻到父菜单左侧并翻转水平推入方向。
/// 子菜单通过独立的 `anchored().snap_to_window_with_margin(...)` 定位，纵向贴底时只微调自身，绝不硬推父菜单。
pub(super) fn place_side_submenu(
    parent: Bounds<Pixels>,
    anchor_y: Pixels,
    sub_width: Pixels,
    viewport_width: Pixels,
    gap: Pixels,
    margin: Pixels,
) -> (Point<Pixels>, Anchor, motion::PopoverDirection) {
    if parent.right() + gap + sub_width + margin > viewport_width
        && parent.left() - gap - sub_width >= margin
    {
        (
            point(parent.left() - gap, anchor_y),
            Anchor::TopRight,
            motion::PopoverDirection::Left(8.0),
        )
    } else {
        (
            point(parent.right() + gap, anchor_y),
            Anchor::TopLeft,
            motion::PopoverDirection::Right(8.0),
        )
    }
}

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
            SlashKind::VoiceDictation => locale.text("slash_voice_dictation"),
        }
    }

    /// 复用提示块子菜单（NOTE / TIP / IMPORTANT / WARNING / CAUTION + 自定义 Emoji 提示块），供 `/` 菜单与左侧块菜单共用。
    pub(in crate::workspace) fn render_callout_submenu(
        &self,
        pal: Palette,
        adjacent_block: Option<(usize, InsertEdge)>,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let locale = Self::locale(cx);
        let dark = theme::is_dark(cx);

        let mut panel = theme::floating_panel(cx)
            .w(px(216.))
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .when(interactive, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            });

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
                    .when(interactive, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                    })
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
                .when(interactive, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                })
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

        panel
    }

    /// 复用 6×6 可视化表格行列选择器子菜单，支持悬停预览并一键插入或进入自定义弹窗。
    pub(in crate::workspace) fn render_table_size_submenu(
        &self,
        pal: Palette,
        hover: Option<(usize, usize)>,
        adjacent_block: Option<(usize, InsertEdge)>,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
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
                        .when(interactive, |d| {
                            d.on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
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
                            }))
                        }),
                );
            }
            grid = grid.child(row);
        }

        theme::floating_panel(cx)
            .w(px(184.))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(interactive, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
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
                    .when(interactive, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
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
                        }))
                    }),
            )
    }

    /// 渲染 `/` 斜杠快速插入浮层（2×6 基础图标网格 + 完整彩色常用列表 + 键盘滑动光带 + 双向进退场）。
    pub(in crate::workspace) fn render_slash_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active: Option<(Point<Pixels>, SlashMenuState)> =
            self.overlay.slash_menu.as_ref().and_then(|slash| {
                let key = self.doc.leaf_key_for(slash.addr)?;
                let (pos, lh) = {
                    let geoms = self.view_cache.geometries.borrow();
                    let geom = geoms.get(&key)?;
                    let offset = slash.trigger_offset.unwrap_or(0);
                    (geom.position_for_index(offset), geom.line_height().max(px(20.)))
                };
                Some((point(pos.x, pos.y + lh + px(4.)), slash.clone()))
            });

        #[derive(Default)]
        struct SlashMenuGeom {
            main: Option<Bounds<Pixels>>,
            sub: Option<Bounds<Pixels>>,
            table_row_top: Option<Pixels>,
            callout_row_top: Option<Pixels>,
        }

        let geom = window
            .use_keyed_state("slash-menu-geom", cx, |_, _| {
                Rc::new(RefCell::new(SlashMenuGeom::default()))
            })
            .read(cx)
            .clone();
        let last_slot = window.use_keyed_state(
            "slash-menu-last",
            cx,
            |_, _| None::<(Point<Pixels>, SlashMenuState)>,
        );
        let last_sub_slot =
            window.use_keyed_state("slash-menu-sub-last", cx, |_, _| None::<SlashSub>);
        if let Some(cur) = active.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let active_sub = active.as_ref().and_then(|(_, s)| {
            if s.query.trim().is_empty() {
                s.sub
            } else {
                None
            }
        });
        if let Some(sub) = active_sub {
            last_sub_slot.update(cx, |s, _| *s = Some(sub));
        }
        let effective_sub = active_sub.or_else(|| *last_sub_slot.read(cx));
        let sub_tag = match effective_sub {
            Some(SlashSub::TableSize) => 1u64,
            Some(SlashSub::Callout) => 2u64,
            None => 0u64,
        };
        let presence = motion::overlay_presence_with(
            "slash-menu-presence",
            active.is_some(),
            self.overlay.slash_anim_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        let sub_presence = motion::overlay_presence_with(
            "slash-sub-presence",
            active_sub.is_some(),
            self.overlay.submenu_anim_key().wrapping_mul(4).wrapping_add(sub_tag),
            motion::SPRING_MENU,
            window,
            cx,
        );
        if !sub_presence.visible() {
            if last_sub_slot.read(cx).is_some() {
                last_sub_slot.update(cx, |s, _| *s = None);
            }
            geom.borrow_mut().sub = None;
        }
        if !presence.visible() {
            if last_slot.read(cx).is_some() {
                last_slot.update(cx, |s, _| *s = None);
            }
            *geom.borrow_mut() = SlashMenuGeom::default();
            return None;
        }
        let (anchor_pos, slash) = active.or_else(|| last_slot.read(cx).clone())?;
        let interactive = presence.open;
        let locale = Self::locale(cx);
        let is_empty_query = slash.query.trim().is_empty();
        let matches = Self::filter_slash_indices_for(&slash.query, locale);

        let mut list = v_flex()
            .id("slash-menu-list")
            .w(px(272.))
            .max_h(px(400.))
            .p(px(8.))
            .gap(px(2.));

        if is_empty_query {
            // 顶部区块：基础（2 行 × 6 列紧凑图标网格 + 2D 弹簧滑动选框）
            list = list.child(
                div()
                    .px(px(4.))
                    .pb(px(4.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text_dimmed)
                    .child(locale.text("slash_group_basic")),
            );
            let in_grid = slash.selected < SLASH_GRID_INDICES.len();
            let mut grid = v_flex().relative().gap(px(4.)).pb(px(4.));
            if in_grid {
                let gx = (slash.selected % SLASH_GRID_COLS) as f32 * motion::lens_pitch(38.0, 4.0, window);
                let gy = (slash.selected / SLASH_GRID_COLS) as f32 * motion::lens_pitch(34.0, 4.0, window);
                let lens_x = motion::spring_px("slash-grid-lens-x", gx, motion::LENS_SPRING, window, cx);
                let lens_y = motion::spring_px("slash-grid-lens-y", gy, motion::LENS_SPRING, window, cx);
                grid = grid.child(motion::offset(
                    lens_x,
                    lens_y,
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(px(38.))
                        .h(px(34.))
                        .rounded(px(7.))
                        .bg(pal.muted_surface)
                        .border_1()
                        .border_color(pal.border),
                ));
            }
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
                            .when(!is_sel, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                            })
                            .when(interactive, |d| {
                                d.on_hover(cx.listener(|this, hovering: &bool, _, cx| {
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
                            })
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

            let mut common_box = v_flex().relative().w_full().gap(px(2.));
            if slash.selected >= SLASH_GRID_INDICES.len() && !SLASH_COMMON_INDICES.is_empty() {
                let row_ix = (slash.selected - SLASH_GRID_INDICES.len())
                    .min(SLASH_COMMON_INDICES.len() - 1);
                let lens_y = motion::spring_px(
                    "slash-common-lens-y",
                    row_ix as f32 * motion::lens_pitch(34.0, 2.0, window),
                    motion::LENS_SPRING,
                    window,
                    cx,
                );
                common_box = common_box.child(motion::offset(
                    0.0,
                    lens_y,
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(34.))
                        .rounded(px(6.))
                        .bg(pal.muted_surface),
                ));
            }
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
                let geom_row = geom.clone();
                common_box = common_box.child(
                    h_flex()
                        .id(("slash-common", row_ix))
                        .h(px(34.))
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(pal.text)
                        .when(is_sub_open && !is_sel, |d| d.bg(pal.muted_surface))
                        .when(!is_sel, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                        .when_some(sub_kind, |d, sk| {
                            d.on_prepaint(move |bounds, _, _| {
                                let mut g = geom_row.borrow_mut();
                                match sk {
                                    SlashSub::TableSize => g.table_row_top = Some(bounds.top()),
                                    SlashSub::Callout => g.callout_row_top = Some(bounds.top()),
                                }
                            })
                        })
                        .when(interactive, |d| {
                            d.on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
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
                        })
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
            list = list.child(common_box);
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
            let mut search_box = v_flex().relative().w_full().gap(px(2.));
            let sel_ix = slash.selected.min(matches.len() - 1);
            let lens_y = motion::spring_px(
                "slash-search-lens-y",
                sel_ix as f32 * motion::lens_pitch(34.0, 2.0, window),
                motion::LENS_SPRING,
                window,
                cx,
            );
            search_box = search_box.child(motion::offset(
                0.0,
                lens_y,
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(34.))
                    .rounded(px(6.))
                    .bg(pal.muted_surface),
            ));
            for (row_ix, &spec_idx) in matches.iter().enumerate() {
                let spec = &SLASH_SPECS[spec_idx];
                let is_sel = row_ix == sel_ix;
                let kind = spec.kind;
                let icon_color: Hsla = rgb(spec.color).into();
                search_box = search_box.child(
                    h_flex()
                        .id(("slash-item", spec_idx))
                        .h(px(34.))
                        .items_center()
                        .gap(px(10.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .text_color(pal.text)
                        .when(!is_sel, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                        .when(interactive, |d| {
                            d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.execute_slash_kind(kind, window, cx);
                                }))
                        })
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
            list = list.child(search_box);
        }

        let geom_out = geom.clone();
        let main_panel = theme::floating_panel(cx)
            .overflow_hidden()
            .when(interactive, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        let in_sub = geom_out.borrow().sub.is_some_and(|b| b.contains(&ev.position));
                        if !in_sub {
                            this.dismiss_on_outside(OverlayKind::Slash, window, cx);
                        }
                    }))
            })
            .child(list.overflow_y_scrollbar());

        let geom_main = geom.clone();
        let main_el = deferred(
            anchored()
                .position(anchor_pos)
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(10.))
                .child(
                    div()
                        .on_prepaint(move |bounds, _, _| geom_main.borrow_mut().main = Some(bounds))
                        .child(presence.apply(main_panel, motion::PopoverDirection::Down(6.0))),
                ),
        )
        .with_priority(2);

        let viewport = window.viewport_size();
        let sub_el = if sub_presence.visible() {
            effective_sub.map(|sub| {
                let sub_interactive = interactive && sub_presence.open;
                let (panel, sub_w, row_top) = match sub {
                    SlashSub::TableSize => (
                        self.render_table_size_submenu(
                            pal,
                            slash.table_hover,
                            None,
                            sub_interactive,
                            cx,
                        ),
                        px(184.),
                        geom.borrow().table_row_top,
                    ),
                    SlashSub::Callout => (
                        self.render_callout_submenu(pal, None, sub_interactive, cx),
                        px(216.),
                        geom.borrow().callout_row_top,
                    ),
                };
                let parent_bounds = geom
                    .borrow()
                    .main
                    .unwrap_or_else(|| Bounds::new(anchor_pos, size(px(272.), px(360.))));
                let anchor_y = row_top
                    .map(|y| (y - px(8.)).clamp(parent_bounds.top(), parent_bounds.bottom()))
                    .unwrap_or(parent_bounds.top());
                let (sub_pos, sub_corner, sub_dir) =
                    place_side_submenu(parent_bounds, anchor_y, sub_w, viewport.width, px(6.), px(10.));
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

        Some(div().child(main_el).children(sub_el).into_any_element())
    }


    /// 渲染 ```` ``` ```` 围栏语言下拉自动补全浮层（带键盘滑动光带与双向进退场）。
    pub(in crate::workspace) fn render_fence_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active: Option<(Point<Pixels>, FenceMenuState)> =
            self.overlay.fence_menu.as_ref().and_then(|fence| {
                if lang::filter_languages(&fence.query).is_empty() {
                    return None;
                }
                let key = self.doc.leaf_key_for(fence.addr)?;
                let (pos, lh) = {
                    let geoms = self.view_cache.geometries.borrow();
                    let geom = geoms.get(&key)?;
                    let offset = self.cursor_head.index;
                    (geom.position_for_index(offset), geom.line_height().max(px(20.)))
                };
                Some((point(pos.x, pos.y + lh + px(4.)), fence.clone()))
            });

        let last_slot = window.use_keyed_state(
            "fence-menu-last",
            cx,
            |_, _| None::<(Point<Pixels>, FenceMenuState)>,
        );
        if let Some(cur) = active.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let presence = motion::overlay_presence_with(
            "fence-menu-presence",
            active.is_some(),
            0,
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
        let (anchor_pos, fence) = active.or_else(|| last_slot.read(cx).clone())?;
        let matches = lang::filter_languages(&fence.query);
        if matches.is_empty() {
            return None;
        }
        let interactive = presence.open;
        let dark = theme::is_dark(cx);
        let sel_ix = fence.selected.min(matches.len() - 1);
        let lens_y = motion::spring_px(
            "fence-lens-y",
            sel_ix as f32 * motion::lens_pitch(32.0, 2.0, window),
            motion::LENS_SPRING,
            window,
            cx,
        );

        let mut rows_box = v_flex()
            .relative()
            .w_full()
            .gap(px(2.))
            .child(motion::offset(
                0.0,
                lens_y,
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(32.))
                    .rounded(px(6.))
                    .bg(pal.muted_surface),
            ));

        for (row_ix, spec) in matches.into_iter().enumerate() {
            let is_sel = row_ix == sel_ix;
            let token = spec.token.to_string();
            let icon_el = render_lang_icon(spec, 17.0, dark);
            rows_box = rows_box.child(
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
                    .when(!is_sel, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                    .when(interactive, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_fence_language(token.clone(), window, cx);
                            }))
                    })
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

        let list = v_flex()
            .id("fence-lang-list")
            .track_scroll(&self.overlay.fence_scroll)
            .w(px(244.))
            .max_h(px(300.))
            .p(px(6.))
            .child(rows_box);

        let panel = theme::floating_panel(cx)
            .overflow_hidden()
            .when(interactive, |d| {
                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        this.dismiss_on_outside(OverlayKind::Fence, window, cx)
                    }))
            })
            .child(list.overflow_y_scrollbar());

        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(10.))
                    .child(presence.apply(panel, motion::PopoverDirection::Down(6.0))),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

}

/// 渲染指定语言的原版彩色 SVG 光栅图标（按明暗主题自动切换反白徽标）；若光栅化失败则回退到品牌色文字徽章。
pub(in crate::workspace) fn render_lang_icon(
    spec: &'static lang::LangSpec,
    size_px: f32,
    dark: bool,
) -> AnyElement {
    if let Some(render_img) = lang::icon_render_image_for_theme(spec, dark) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_side_submenu_opens_right_when_space_allows() {
        let parent = Bounds::new(point(px(120.), px(520.)), size(px(236.), px(280.)));
        let (pos, anchor, dir) =
            place_side_submenu(parent, px(520.), px(252.), px(1200.), px(6.), px(10.));
        assert_eq!(pos, point(px(362.), px(520.)));
        assert_eq!(anchor, Anchor::TopLeft);
        assert_eq!(dir, motion::PopoverDirection::Right(8.0));
    }

    #[test]
    fn place_side_submenu_flips_left_near_right_edge() {
        let parent = Bounds::new(point(px(900.), px(520.)), size(px(236.), px(280.)));
        let (pos, anchor, dir) =
            place_side_submenu(parent, px(520.), px(252.), px(1200.), px(6.), px(10.));
        assert_eq!(pos, point(px(894.), px(520.)));
        assert_eq!(anchor, Anchor::TopRight);
        assert_eq!(dir, motion::PopoverDirection::Left(8.0));
    }

    #[test]
    fn place_side_submenu_stays_right_when_left_also_too_narrow() {
        let parent = Bounds::new(point(px(100.), px(400.)), size(px(236.), px(280.)));
        let (pos, anchor, dir) =
            place_side_submenu(parent, px(400.), px(252.), px(420.), px(6.), px(10.));
        assert_eq!(pos, point(px(342.), px(400.)));
        assert_eq!(anchor, Anchor::TopLeft);
        assert_eq!(dir, motion::PopoverDirection::Right(8.0));
    }
}
