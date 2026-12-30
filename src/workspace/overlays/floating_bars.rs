//! 表格浮动工具条（含行列网格调整器）、表格内图片属性浮动条与文本选区快捷格式化浮动条。

use gpui_kit::{
    Anchor, AnyElement, Context, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, StatefulInteractiveElement, Styled, anchored, deferred, div, point, px, rgb, rgba,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, Icon, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::separator::Separator;

use crate::ui::text_field;
use crate::markdown::richtext::{InlineFormat, LeafAddr, RichBlock};
use crate::markdown::TableAlign;
use crate::ui::{motion, theme};
use crate::workspace::chrome::menu::{
    floating_toolbar, menu_key, tool_cell, tool_divider, tool_icon, tool_icon_btn,
};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, lucide_icon};

impl MarkdownWorkspace {
    /// 渲染浮动在当前表格左上角上方的工具条（绝不插入文档流，点击表格时页面零抖动）。
    /// 只在选中了单元格（点行列把手或跨格拖选）时出现，作用在选区上；平时在格子里打字不挡住表格上方的内容。
    pub(in crate::workspace) fn render_table_floating_bar(
        &self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // 看图查看器、命令面板、全局搜索都是普通图层，延迟浮层会画在它们上面，打开时一律收起；
        // 对话框打开时工具条点不了，也收起
        if self.mode != EditorViewMode::Wysiwyg
            || self.centered_overlay_open()
            || window.has_active_dialog(cx)
            || self.editor_menu_open()
            || self.overlay.slash_menu.is_some()
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
            || self.table_motion_active()
        {
            return None;
        }
        let cur_idx = self.current_block_index();
        let pal = theme::palette(cx);
        let target_cols = self.table_target_cols(cur_idx)?;
        let (block_id, alignments, cur_cols, cur_total_rows) =
            match self.doc.blocks.get(cur_idx)? {
                RichBlock::Table {
                    id,
                    alignments,
                    headers,
                    rows,
                } => (
                    *id,
                    alignments.clone(),
                    headers.len().max(1),
                    rows.len() + 1,
                ),
                _ => return None,
            };

        let first_cell_addr = LeafAddr::TableCell {
            block: cur_idx,
            row: None,
            col: 0,
        };
        let first_key = self.doc.leaf_key_for(first_cell_addr)?;
        // 表格整个滚出编辑区时不画（离屏块的几何是旧的，会钉在顶部盖住格式栏）；
        // 表头滚上去了就贴在编辑区顶部，不越过格式栏
        let min_y = self.visible_block_min_y(cur_idx)?;
        let table_top_left = self.table_top_left(block_id);
        let anchor_pos = {
            let geoms = self.view_cache.geometries.borrow();
            let geom = geoms.get(&first_key)?;
            let b = geom.bounds();
            // 停在列把手和插入点上面，不挡住它们
            let top = table_top_left.map_or(b.top() - px(14.), |(_, t)| px(t - 36.));
            // 定位到表格左上角外沿上方，单元格左内边距约 10px、上内边距约 8px
            // 横向对齐表格外框左边（列表、引用里的表格会缩进）；还没画出把手时按正文左边缘，再不行退回单元格位置
            let left = match (table_top_left, self.content_left.get()) {
                (Some((l, _)), _) => px(l + 2.),
                (None, l) if l > 0. => px(l + 3.),
                _ => b.left() - px(10.),
            };
            point(left.max(px(16.)), top.max(min_y))
        };

        let locale = Self::locale(cx);
        let active_align = target_cols
            .first()
            .map(|&c| alignments.get(c).copied().unwrap_or(TableAlign::None))
            .filter(|&first| {
                target_cols
                    .iter()
                    .all(|&c| alignments.get(c).copied().unwrap_or(TableAlign::None) == first)
            })
            .unwrap_or(TableAlign::None);
        let is_resize_open = self.table_resize_block_id == Some(block_id);

        let weak_open = cx.entity().downgrade();
        let weak_grid = cx.entity().downgrade();
        let cols_in_open = self.table_cols_input.clone();
        let rows_in_open = self.table_rows_input.clone();
        let cols_in_view = self.table_cols_input.clone();
        let rows_in_view = self.table_rows_input.clone();

        let resize_popover = Popover::new(("tbl-resize-pop", block_id))
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .p_0()
            .open(is_resize_open)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let ci = cols_in_open.clone();
                let ri = rows_in_open.clone();
                let _ = weak_open.update(cx, |this, cx| {
                    if open {
                        this.table_resize_block_id = Some(block_id);
                        this.table_resize_hover = None;
                        this.with_sync_suppressed(|_| {
                            ci.update(cx, |s, cx| s.set_value(cur_cols.to_string(), window, cx));
                            ri.update(cx, |s, cx| {
                                s.set_value(cur_total_rows.to_string(), window, cx)
                            });
                        });
                    } else if this.table_resize_block_id == Some(block_id) {
                        this.table_resize_block_id = None;
                        this.table_resize_hover = None;
                    }
                    cx.notify();
                });
            })
            .trigger(
                Button::new(("tbl-resize-btn", block_id))
                    .ghost()
                    .w(px(32.))
                    .h(px(30.))
                    .p_0()
                    .rounded(px(7.))
                    .selected(is_resize_open)
                    .tooltip(locale.text("tip_table_resize"))
                    .child(tool_icon("icons/grid-2x2.svg")),
            )
            .content(move |_, _, cx| {
                let hover = weak_grid
                    .read_with(cx, |ws, _| ws.table_resize_hover)
                    .ok()
                    .flatten();
                let (hi_cols, hi_rows) = hover.unwrap_or((cur_cols, cur_total_rows));
                let dark = theme::is_dark(cx);
                let hdr_on: Hsla = rgb(if dark { 0xd4d4d8 } else { 0x4b5563 }).into();
                let hdr_off: Hsla = rgb(if dark { 0x3f3f46 } else { 0xd4d4d8 }).into();
                let body_on: Hsla = rgb(if dark { 0x71717a } else { 0x9ca3af }).into();
                let body_off: Hsla = if dark {
                    rgba(0xffffff08).into()
                } else {
                    rgb(0xf8fafc).into()
                };
                let cell_bd: Hsla = if dark {
                    rgba(0xffffff1a).into()
                } else {
                    rgb(0xd4d4d8).into()
                };

                let mut grid = v_flex().gap(px(3.)).items_center();
                for r in 1..=10usize {
                    let mut row_el = h_flex().gap(px(3.));
                    for c in 1..=6usize {
                        let selected = c <= hi_cols && r <= hi_rows;
                        let fill = match (r == 1, selected) {
                            (true, true) => hdr_on,
                            (true, false) => hdr_off,
                            (false, true) => body_on,
                            (false, false) => body_off,
                        };
                        let w_hov = weak_grid.clone();
                        let w_clk = weak_grid.clone();
                        let ci_h = cols_in_view.clone();
                        let ri_h = rows_in_view.clone();
                        row_el = row_el.child(
                            div()
                                .id(("tbl-grid-cell", block_id * 100 + (r * 8 + c) as u64))
                                .size(px(18.))
                                .rounded(px(2.5))
                                .bg(fill)
                                .border_1()
                                .border_color(cell_bd)
                                .cursor_pointer()
                                .on_hover(move |hovering, window, cx| {
                                    if *hovering {
                                        let rows_clamped = r.max(2);
                                        let _ = w_hov.update(cx, |this, cx| {
                                            if this.table_resize_hover != Some((c, rows_clamped)) {
                                                this.table_resize_hover = Some((c, rows_clamped));
                                                this.with_sync_suppressed(|_| {
                                                    ci_h.update(cx, |s, cx| {
                                                        s.set_value(c.to_string(), window, cx);
                                                    });
                                                    ri_h.update(cx, |s, cx| {
                                                        s.set_value(
                                                            rows_clamped.to_string(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                });
                                                cx.notify();
                                            }
                                        });
                                    }
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    let _ = w_clk.update(cx, |this, cx| {
                                        this.resize_table_block(
                                            cur_idx,
                                            c,
                                            r.max(2),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    grid = grid.child(row_el);
                }

                let w_apply = weak_grid.clone();
                let card = theme::floating_panel(cx)
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(grid)
                    .child(Separator::horizontal())
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap(px(6.))
                            .child(div().w(px(48.)).child(text_field::popover_field(&cols_in_view, text_field::input(&cols_in_view).xsmall())))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("×"),
                            )
                            .child(div().w(px(48.)).child(text_field::popover_field(&rows_in_view, text_field::input(&rows_in_view).xsmall())))
                            .child(
                                Button::new(("tbl-resize-ok", block_id))
                                    .primary()
                                    .xsmall()
                                    .compact()
                                    .icon(lucide_icon("icons/check.svg"))
                                    .tooltip(locale.text("table_resize_apply"))
                                    .on_click(move |_, window, cx| {
                                        let _ = w_apply.update(cx, |this, cx| {
                                            this.apply_table_resize_from_inputs(window, cx);
                                        });
                                    }),
                            ),
                    );
                motion::animate_menu_dir(
                    card,
                    ("tbl-resize-anim", block_id),
                    motion::PopoverDirection::Down(6.0),
                )
            });

        // 按钮和格式栏、/ 菜单同一套（menu::tool_cell）
        let align_btn = |id: &'static str, icon: &'static str, align: TableAlign, tip: &'static str, cx: &mut Context<Self>| {
            let cols = target_cols.clone();
            tool_icon_btn((id, block_id), pal, active_align == align, icon, tip)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.doc.table_set_cols_align(cur_idx, &cols, align);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }))
        };
        let (delete_label, clear_only) = self.table_delete_label(cx);
        let delete_btn = tool_cell(("tbl-del-sel", block_id), pal, false)
            .child(tool_icon(if clear_only { "icons/eraser.svg" } else { "icons/trash.svg" }))
            .child(delete_label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.delete_table_selection(cx);
                window.focus(&this.focus_handle, cx);
            }));
        let insert_key = menu_key("tbl-insert", block_id);
        let insert_btn = tool_cell(("tbl-insert", block_id), pal, self.app_menu_key() == Some(insert_key))
            .child(tool_icon("icons/plus.svg"))
            .child(locale.text("table_insert"))
            .child(Icon::default().path("icons/chevron-down.svg").size(px(12.)).text_color(pal.text_dimmed))
            .on_click(cx.listener(move |this, _, _, cx| {
                let entries = this.table_insert_menu(cx);
                this.toggle_trigger_menu(insert_key, Anchor::TopLeft, entries, cx);
            }));
        let copy_btn = tool_icon_btn(
            ("tbl-copy-md", block_id),
            pal,
            false,
            "icons/copy.svg",
            locale.text("copy_markdown"),
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.copy_table_selection(window, cx);
        }));

        let bar = floating_toolbar(cx, false)
            .child(resize_popover)
            .child(tool_divider(pal))
            .child(align_btn("tbl-align-l", "icons/text-align-start.svg", TableAlign::Left, locale.text("table_align_left"), cx))
            .child(align_btn(
                "tbl-align-c",
                "icons/text-align-center.svg",
                TableAlign::Center,
                locale.text("table_align_center"),
                cx,
            ))
            .child(align_btn("tbl-align-r", "icons/text-align-end.svg", TableAlign::Right, locale.text("table_align_right"), cx))
            .child(tool_divider(pal))
            .child(self.menu_trigger(insert_key, insert_btn))
            .child(delete_btn)
            .child(tool_divider(pal))
            .child(copy_btn);

        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(10.))
                    .child(motion::animate_popover_dir(
                        bar,
                        ("tbl-float-bar-anim", block_id),
                        motion::PopoverDirection::Up(6.0),
                    )),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// 块级浮动条（锚在块上方、Anchor::BottomLeft）允许的最小 y：编辑区顶部往下留出一条浮动条的高度。
    /// 第 `idx` 块已整个滚出编辑区时返回 None，调用方就不画浮动条。
    pub(in crate::workspace) fn visible_block_min_y(&self, idx: usize) -> Option<Pixels> {
        const BAR_H: f32 = 44.;
        let viewport = self.scroll_handle.bounds();
        if viewport.size.height < px(1.) {
            return Some(px(48.));
        }
        let tops = self.view_cache.block_tops.borrow();
        if let Some(&top) = tops.get(idx) {
            let origin = f32::from(viewport.top()) + f32::from(self.scroll_handle.offset().y);
            let block_top = origin + top;
            let block_bottom = tops.get(idx + 1).map_or(f32::INFINITY, |&next| origin + next);
            if block_bottom < f32::from(viewport.top()) + BAR_H || block_top > f32::from(viewport.bottom()) {
                return None;
            }
        }
        Some(viewport.top() + px(BAR_H))
    }

    /// 渲染悬停在选区上方的浮动格式微工具条（支持进场临界阻尼滑入与退场干脆淡出）。
    pub(in crate::workspace) fn render_selection_floating_bar(
        &self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_anchor: Option<(Anchor, gpui_kit::Point<Pixels>, motion::PopoverDirection)> =
            if self.mode != EditorViewMode::Wysiwyg
                || self.dragging
                || self.centered_overlay_open()
                || window.has_active_dialog(cx)
                || self.editor_menu_open()
                || self.overlay.slash_menu.is_some()
                // 查找时选中的是当前命中，不是要改格式；窗口窄时还会盖住查找框
                || self.find.open
                || self.selected_image.is_some()
                || self.image_viewer.is_some()
                || self.whiteboard_editor.is_some()
            {
                None
            } else {
                // 跨块选区：浮动条放在选区开头那一块；表格内跨单元格划选时表格工具条已在上方，避免叠在一起
                let target = if let Some((start, end)) = self.cross_selection() {
                    let in_same_table = matches!(
                        (start.leaf, end.leaf),
                        (
                            LeafAddr::TableCell { block: b1, .. },
                            LeafAddr::TableCell { block: b2, .. }
                        ) if b1 == b2
                    );
                    if in_same_table {
                        None
                    } else {
                        self.doc.leaf_key_for(start.leaf).map(|k| (k, start.offset, false))
                    }
                } else {
                    let sel = self.selected_byte_range();
                    if sel.is_empty() {
                        None
                    } else {
                        self.cursor_leaf.and_then(|addr| {
                            // 代码块/Frontmatter 不弹富文本格式条
                            self.doc.leaf_rich_text(addr)?;
                            let is_table_header = matches!(addr, LeafAddr::TableCell { row: None, .. });
                            Some((self.doc.leaf_key_for(addr)?, sel.start, is_table_header))
                        })
                    }
                };
                target.and_then(|(key, index, below_header_cell)| {
                    let (pos, line_h) = {
                        let geoms = self.view_cache.geometries.borrow();
                        let geom = geoms.get(&key)?;
                        (geom.position_for_index(index), geom.line_height().max(px(20.)))
                    };
                    // 选区滚出编辑区就不画；贴顶时不越过格式栏
                    let viewport = self.scroll_handle.bounds();
                    let min_y = if viewport.size.height > px(1.) {
                        if pos.y < viewport.top() || pos.y > viewport.bottom() {
                            return None;
                        }
                        viewport.top() + px(44.)
                    } else {
                        px(48.)
                    };
                    Some(if below_header_cell {
                        (
                            Anchor::TopLeft,
                            point(pos.x, pos.y + line_h + px(8.)),
                            motion::PopoverDirection::Down(6.0),
                        )
                    } else {
                        (
                            Anchor::BottomLeft,
                            point(pos.x, (pos.y - px(8.)).max(min_y)),
                            motion::PopoverDirection::Up(6.0),
                        )
                    })
                })
            };

        let presence = motion::overlay_presence(
            "sel-float-bar-presence",
            active_anchor.is_some(),
            window,
            cx,
        );
        let last_slot = window.use_keyed_state(
            "sel-float-bar-last",
            cx,
            |_, _| None::<(Anchor, gpui_kit::Point<Pixels>, motion::PopoverDirection)>,
        );
        if let Some(cur) = active_anchor {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        if !presence.visible() {
            if last_slot.read(cx).is_some() {
                last_slot.update(cx, |s, _| *s = None);
            }
            return None;
        }
        let (anchor_corner, anchor_pos, pop_dir) =
            active_anchor.or_else(|| *last_slot.read(cx))?;
        let locale = Self::locale(cx);

        let pal = theme::palette(cx);
        let icon_btn = |id: &'static str, icon: &'static str, tip: &'static str| {
            tool_icon_btn(id, pal, false, icon, tip)
        };
        let fmt_btn = |id: &'static str, icon: &'static str, tip: &'static str, fmt: InlineFormat, cx: &mut Context<Self>| {
            icon_btn(id, icon, tip).on_click(cx.listener(move |this, _, window, cx| {
                this.apply_inline_format(fmt, window, cx);
            }))
        };
        let bar = if presence.open {
            floating_toolbar(cx, false)
                .child(fmt_btn("sel-bold", "icons/bold.svg", locale.text("tip_bold"), InlineFormat::Bold, cx))
                .child(fmt_btn("sel-italic", "icons/italic.svg", locale.text("tip_italic"), InlineFormat::Italic, cx))
                .child(fmt_btn(
                    "sel-strike",
                    "icons/strikethrough.svg",
                    locale.text("tip_strike"),
                    InlineFormat::Strikethrough,
                    cx,
                ))
                .child(fmt_btn("sel-code", "icons/code.svg", locale.text("tip_code"), InlineFormat::Code, cx))
                .child(tool_divider(pal))
                .child(
                    icon_btn("sel-link", "icons/link.svg", locale.text("tip_link"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_link_dialog(window, cx))),
                )
                .child(
                    icon_btn("sel-copy-md", "icons/copy.svg", locale.text("copy_markdown")).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.copy_selection(true, window, cx);
                            window.push_notification(Notification::success(Self::locale(cx).text("copied_notice")), cx);
                        },
                    )),
                )
        } else {
            // 退场淡出期间仅保留视觉外观、不拦截鼠标点击，确保点击正文立刻响应
            theme::floating_panel(cx)
                .p(px(4.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .gap(px(2.))
                .child(icon_btn("sel-bold-exit", "icons/bold.svg", ""))
                .child(icon_btn("sel-italic-exit", "icons/italic.svg", ""))
                .child(icon_btn("sel-strike-exit", "icons/strikethrough.svg", ""))
                .child(icon_btn("sel-code-exit", "icons/code.svg", ""))
                .child(tool_divider(pal))
                .child(icon_btn("sel-link-exit", "icons/link.svg", ""))
                .child(icon_btn("sel-copy-md-exit", "icons/copy.svg", ""))
        };

        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .anchor(anchor_corner)
                    .snap_to_window_with_margin(px(10.))
                    .child(presence.apply(bar, pop_dir)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// 表格单元格里选中图片时，属性工具条浮在那张图片正下方（不插入文档流）。
    /// 图片底边超出编辑区时贴着编辑区底部显示，保证一眼就能看到；图片整个滚出编辑区或打开看图查看器时不画。
    pub(in crate::workspace) fn render_table_image_floating_bar(
        &self,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        const BAR_W: f32 = 660.;
        const BAR_H: f32 = 40.;
        const GAP: f32 = 6.;
        if self.mode != EditorViewMode::Wysiwyg
            || self.centered_overlay_open()
            || window.has_active_dialog(cx)
            || self.editor_menu_open()
            || self.overlay.slash_menu.is_some()
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
        {
            return None;
        }
        let (img_addr, img_piece_idx) = self.selected_image?;
        if !matches!(img_addr, LeafAddr::TableCell { .. }) {
            return None;
        }
        let block_id = self.doc.blocks.get(img_addr.block_index())?.id();
        let range = self.doc.leaf_rich_text(img_addr)?.image_display_range(img_piece_idx)?;
        let key = self.doc.leaf_key_for(img_addr)?;
        let (img_left, img_top, img_bottom) = {
            let geoms = self.view_cache.geometries.borrow();
            let geom = geoms.get(&key)?;
            // 图片原子的插入点落在“底边减一行高”处，底边即再加一行高
            let pos = geom.position_for_caret(Caret::new(range.start));
            let bottom = pos.y + geom.line_height();
            (pos.x, geom.bounds().top().min(pos.y), bottom)
        };

        let viewport = self.scroll_handle.bounds();
        let (x, y, bar_w) = if viewport.size.height > px(1.) {
            if img_bottom < viewport.top() || img_top > viewport.bottom() {
                return None;
            }
            let bar_w = px(BAR_W).min(viewport.size.width - px(2. * GAP)).max(px(240.));
            let max_y = viewport.bottom() - px(BAR_H + GAP);
            let min_y = viewport.top() + px(44.);
            let y = (img_bottom + px(GAP)).min(max_y).max(min_y);
            let max_x = (viewport.right() - bar_w - px(GAP)).max(viewport.left());
            let x = img_left.min(max_x).max(viewport.left() + px(GAP));
            (x, y, bar_w)
        } else {
            (img_left, img_bottom + px(GAP), px(BAR_W))
        };

        let pal = theme::palette(cx);
        let locale = Self::locale(cx);
        let bar = self
            .image_props_toolbar(img_addr, img_piece_idx, block_id, pal, locale, cx)
            .w(bar_w);

        Some(
            deferred(
                anchored()
                    .position(point(x, y))
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(10.))
                    .child(motion::animate_popover_dir(
                        bar,
                        ("tbl-img-bar-anim", block_id),
                        motion::PopoverDirection::Down(6.0),
                    )),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
