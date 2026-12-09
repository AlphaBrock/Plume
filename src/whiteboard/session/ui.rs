//! 白板会话悬浮界面组件：顶部工具栏、导出菜单、左侧属性面板、底部缩放条与查找条。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Hsla, MouseButton, div, prelude::*, px, rgb, transparent_black,
};

use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{ArrowKind, FillStyle, Font, Head, Kind, StrokeStyle};
use crate::whiteboard::interaction::editor::{Editor, MAX_ZOOM, MIN_ZOOM, Order, Tool};
use crate::whiteboard::platform;

use super::{BACKGROUNDS, BUTTON_ZOOM, DEFAULT_FILL, STROKES, WhiteboardSession};

impl WhiteboardSession {
    // ---- 界面子组件 ----

    pub(super) fn render_top_toolbar(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let tools: &[(Tool, &'static str, &'static str)] = &[
            (Tool::Select, "icons/mouse-pointer-2.svg", locale.text("wb_select")),
            (Tool::Hand, "icons/hand.svg", locale.text("wb_hand")),
            (Tool::Create(Kind::Rectangle), "icons/square.svg", locale.text("wb_rectangle")),
            (Tool::Create(Kind::Diamond), "icons/diamond.svg", locale.text("wb_diamond")),
            (Tool::Create(Kind::Ellipse), "icons/circle.svg", locale.text("wb_ellipse")),
            (Tool::Create(Kind::Arrow), "icons/arrow-right.svg", locale.text("wb_arrow")),
            (Tool::Create(Kind::Line), "icons/minus.svg", locale.text("wb_line")),
            (Tool::Create(Kind::Draw), "icons/pencil.svg", locale.text("wb_draw")),
            (Tool::Create(Kind::Text), "icons/type.svg", locale.text("wb_text")),
            (Tool::Create(Kind::Sticky), "icons/sticky-note.svg", locale.text("wb_sticky")),
            (Tool::Create(Kind::Frame), "icons/frame.svg", locale.text("wb_frame")),
            (Tool::Bucket, "icons/paint-bucket.svg", locale.text("wb_bucket")),
            (Tool::Lasso, "icons/lasso.svg", locale.text("wb_lasso")),
            (Tool::Eraser, "icons/eraser.svg", locale.text("wb_eraser")),
            (Tool::Laser, "icons/mouse-pointer-click.svg", locale.text("wb_laser")),
        ];

        let mut tool_bar = theme::floating_panel(cx)
            .px(px(6.))
            .py(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for (ix, (tool, icon_path, tip)) in tools.iter().copied().enumerate() {
            let active = self.editor.tool == tool;
            tool_bar = tool_bar.child(
                div()
                    .id(("wb-tool", ix))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(32.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(if active { pal.accent.opacity(0.16) } else { transparent_black() })
                    .text_color(if active { pal.accent } else { pal.text })
                    .hover(move |s| {
                        s.bg(if active {
                            pal.accent.opacity(0.22)
                        } else {
                            pal.hover_bg
                        })
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(window, cx, |ed| ed.set_tool(tool));
                    }))
                    .child(Icon::default().path(icon_path).size(px(16.))),
            );
        }
        // 插入图片按钮
        let img_tip = locale.text("wb_image");
        tool_bar = tool_bar.child(
            div()
                .id("wb-tool-image")
                .flex()
                .items_center()
                .justify_center()
                .size(px(32.))
                .rounded(px(8.))
                .cursor_pointer()
                .text_color(pal.text)
                .hover(move |s| s.bg(pal.hover_bg))
                .tooltip(move |w, cx| Tooltip::new(img_tip).build(w, cx))
                .on_click(cx.listener(|this, _, window, cx| this.pick_insert_image(window, cx)))
                .child(Icon::default().path("icons/image.svg").size(px(16.))),
        );

        let left_bar = theme::floating_panel(cx)
            .px(px(6.))
            .py(px(4.))
            .flex()
            .items_center()
            .gap(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("wb-done-btn")
                    .primary()
                    .small()
                    .label(locale.text("wb_done"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finish_session(false, window, cx);
                    })),
            )
            .child(
                div()
                    .id("wb-undo")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_color(if self.editor.can_undo() {
                        pal.text
                    } else {
                        pal.text_dimmed.opacity(0.45)
                    })
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip({
                        let tip = locale.text("wb_undo");
                        move |w, cx| Tooltip::new(tip).build(w, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.act(window, cx, Editor::undo);
                    }))
                    .child(Icon::default().path("icons/undo-2.svg").size(px(15.))),
            )
            .child(
                div()
                    .id("wb-redo")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_color(if self.editor.can_redo() {
                        pal.text
                    } else {
                        pal.text_dimmed.opacity(0.45)
                    })
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip({
                        let tip = locale.text("wb_redo");
                        move |w, cx| Tooltip::new(tip).build(w, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.act(window, cx, Editor::redo);
                    }))
                    .child(Icon::default().path("icons/redo-2.svg").size(px(15.))),
            )
            .child(
                div()
                    .id("wb-more-menu-btn")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if self.export_menu_open {
                        pal.active_bg
                    } else {
                        transparent_black()
                    })
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.export_menu_open = !this.export_menu_open;
                        cx.notify();
                    }))
                    .child(Icon::default().path("icons/ellipsis.svg").size(px(15.))),
            );

        let right_bar = theme::floating_panel(cx)
            .px(px(6.))
            .py(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("wb-find-toggle")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if self.find.open { pal.active_bg } else { transparent_black() })
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.find.open = !this.find.open;
                        if this.find.open {
                            let input = this.find_input.clone();
                            input.update(cx, |s, cx| s.focus(window, cx));
                        } else {
                            window.focus(&this.focus, cx);
                        }
                        cx.notify();
                    }))
                    .child(Icon::default().path("icons/search.svg").size(px(15.))),
            )
            .child(
                div()
                    .id("wb-close-btn")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(30.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_color(pal.text_muted)
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finish_session(false, window, cx);
                    }))
                    .child(Icon::default().path("icons/x.svg").size(px(16.))),
            );

        h_flex()
            .absolute()
            .top(px(12.))
            .left(px(12.))
            .right(px(12.))
            .items_center()
            .justify_between()
            .child(left_bar)
            .child(tool_bar)
            .child(right_bar)
            .into_any_element()
    }

    pub(super) fn render_export_menu(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let item = |id: &'static str, icon: &'static str, label: &'static str| {
            h_flex()
                .id(id)
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(pal.text)
                .hover(move |s| s.bg(pal.hover_bg))
                .child(Icon::default().path(icon).size(px(14.)).text_color(pal.text_muted))
                .child(label)
        };
        theme::floating_panel(cx)
            .absolute()
            .top(px(54.))
            .left(px(12.))
            .w(px(210.))
            .p(px(5.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                item("wb-m-copy", "icons/clipboard-copy.svg", locale.text("wb_copy_image"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.export_menu_open = false;
                        this.copy_board_image(cx);
                    })),
            )
            .child(
                item("wb-m-png", "icons/image-down.svg", locale.text("wb_export_png"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.export_menu_open = false;
                        this.export_board_file("png", window, cx);
                    })),
            )
            .child(
                item("wb-m-svg", "icons/download.svg", locale.text("wb_export_svg"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.export_menu_open = false;
                        this.export_board_file("excalidraw.svg", window, cx);
                    })),
            )
            .child(
                item("wb-m-file", "icons/save.svg", locale.text("wb_export_file"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.export_menu_open = false;
                        this.export_board_file("excalidraw", window, cx);
                    })),
            )
            .child(
                item("wb-m-import", "icons/folder-open.svg", locale.text("wb_import_file"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.export_menu_open = false;
                        this.import_excalidraw_file(window, cx);
                    })),
            )
            .child(
                item("wb-m-clear", "icons/trash.svg", locale.text("wb_clear"))
                    .text_color(cx.theme().danger)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.export_menu_open = false;
                        this.act(window, cx, Editor::clear);
                    })),
            )
            .into_any_element()
    }

    pub(super) fn render_properties_panel(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let show = !self.editor.selected.is_empty()
            || matches!(self.editor.tool, Tool::Create(_) | Tool::Bucket);
        if !show {
            return None;
        }
        let style = self.editor.shown_style();
        let section_label = |text: &'static str| {
            div()
                .text_size(px(11.))
                .text_color(pal.text_muted)
                .mb(px(4.))
                .child(text)
        };
        let chip = |id: (&'static str, usize), label: &'static str, active: bool| {
            div()
                .id(id)
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .bg(if active { pal.accent.opacity(0.16) } else { pal.hover_bg.opacity(0.6) })
                .text_color(if active { pal.accent } else { pal.text })
                .hover(move |s| s.bg(if active { pal.accent.opacity(0.24) } else { pal.hover_bg }))
                .child(label)
        };

        let mut panel = theme::floating_panel(cx)
            .absolute()
            .top(px(64.))
            .left(px(12.))
            .w(px(224.))
            .max_h(px(560.))
            .overflow_hidden()
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        // 描边色
        let mut stroke_row = h_flex().gap(px(6.)).items_center();
        for (i, c) in STROKES.into_iter().enumerate() {
            let active = style.stroke == c;
            let fill = Hsla::from(rgb(((c.0 as u32) << 16) | ((c.1 as u32) << 8) | c.2 as u32));
            stroke_row = stroke_row.child(
                div()
                    .id(("wb-sc", i))
                    .size(px(22.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(fill)
                    .border_2()
                    .border_color(if active { pal.accent } else { pal.border })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(window, cx, |ed| ed.set_style(|s| s.stroke = c));
                    })),
            );
        }
        panel = panel.child(v_flex().child(section_label(locale.text("wb_stroke"))).child(stroke_row));

        // 背景色
        let mut bg_row = h_flex().gap(px(6.)).items_center();
        for (i, bg) in BACKGROUNDS.into_iter().enumerate() {
            let active = if self.editor.tool == Tool::Bucket {
                self.editor.bucket.0 == bg
            } else {
                style.background == bg
            };
            let swatch_bg = match bg {
                Some(c) => Hsla::from(rgb(((c.0 as u32) << 16) | ((c.1 as u32) << 8) | c.2 as u32)),
                None => transparent_black(),
            };
            bg_row = bg_row.child(
                div()
                    .id(("wb-bg", i))
                    .size(px(22.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(swatch_bg)
                    .border_2()
                    .border_color(if active { pal.accent } else { pal.border })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(bg.is_none(), |d| {
                        d.text_size(px(10.)).text_color(pal.text_dimmed).child("∅")
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(window, cx, |ed| {
                            if ed.tool == Tool::Bucket {
                                ed.bucket.0 = bg;
                            } else {
                                ed.set_style(|s| s.background = bg);
                            }
                        });
                    })),
            );
        }
        panel = panel.child(v_flex().child(section_label(locale.text("wb_background"))).child(bg_row));

        // 填充样式
        let fills = [
            (FillStyle::Hachure, locale.text("wb_hachure")),
            (FillStyle::CrossHatch, locale.text("wb_cross_hatch")),
            (FillStyle::Solid, locale.text("wb_solid")),
        ];
        let mut fill_row = h_flex().gap(px(4.));
        for (i, (f, label)) in fills.into_iter().enumerate() {
            let active = if self.editor.tool == Tool::Bucket {
                self.editor.bucket.1 == f
            } else {
                style.fill == f
            };
            fill_row = fill_row.child(chip(("wb-fill", i), label, active).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.act(window, cx, |ed| {
                        if ed.tool == Tool::Bucket {
                            ed.bucket.1 = f;
                        } else {
                            ed.set_style(|s| {
                                s.fill = f;
                                if s.background.is_none() {
                                    s.background = Some(DEFAULT_FILL);
                                }
                            });
                        }
                    });
                },
            )));
        }
        panel = panel.child(v_flex().child(section_label(locale.text("wb_fill"))).child(fill_row));

        // 线条粗细 & 线型
        let widths = [(1.5f32, "1"), (2.5f32, "2"), (4.0f32, "4")];
        let mut width_row = h_flex().gap(px(4.));
        for (i, (w, label)) in widths.into_iter().enumerate() {
            let active = (style.stroke_width - w).abs() < 0.2;
            width_row = width_row.child(chip(("wb-w", i), label, active).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.stroke_width = w));
                },
            )));
        }
        let styles = [
            (StrokeStyle::Solid, "—"),
            (StrokeStyle::Dashed, "- -"),
            (StrokeStyle::Dotted, "···"),
        ];
        let mut ss_row = h_flex().gap(px(4.));
        for (i, (st, label)) in styles.into_iter().enumerate() {
            let active = style.stroke_style == st;
            ss_row = ss_row.child(chip(("wb-ss", i), label, active).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.stroke_style = st));
                },
            )));
        }
        panel = panel.child(
            h_flex()
                .justify_between()
                .child(v_flex().child(section_label(locale.text("wb_stroke_width"))).child(width_row))
                .child(v_flex().child(section_label(locale.text("wb_stroke_style"))).child(ss_row)),
        );

        // 风格 & 边角
        let roughs = [(0u8, "0"), (1u8, "1"), (2u8, "2")];
        let mut r_row = h_flex().gap(px(4.));
        for (i, (r, label)) in roughs.into_iter().enumerate() {
            r_row = r_row.child(chip(("wb-r", i), label, style.roughness == r).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.roughness = r));
                }),
            ));
        }
        let edges = [(false, "◻"), (true, "▢")];
        let mut e_row = h_flex().gap(px(4.));
        for (i, (rd, label)) in edges.into_iter().enumerate() {
            e_row = e_row.child(chip(("wb-rd", i), label, style.round == rd).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.round = rd));
                }),
            ));
        }
        panel = panel.child(
            h_flex()
                .justify_between()
                .child(v_flex().child(section_label(locale.text("wb_sloppiness"))).child(r_row))
                .child(v_flex().child(section_label(locale.text("wb_edges"))).child(e_row)),
        );

        // 连线类型（选中连线或使用箭头/线条工具时显示）
        let linear_active = matches!(self.editor.tool, Tool::Create(Kind::Arrow | Kind::Line))
            || self.editor.selected_elements().any(|e| e.kind.is_linear());
        if linear_active {
            let kinds = [
                (ArrowKind::Straight, "╱"),
                (ArrowKind::Curve, "∿"),
                (ArrowKind::Elbow, "┐"),
            ];
            let mut a_row = h_flex().gap(px(4.));
            for (i, (ak, label)) in kinds.into_iter().enumerate() {
                a_row = a_row.child(chip(("wb-ak", i), label, style.arrow == ak).on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.act(window, cx, |ed| ed.set_arrow(ak));
                    }),
                ));
            }
            // 快速切换终点箭头
            let has_head = self.editor.heads.1.is_some();
            a_row = a_row.child(chip(("wb-hd", 0), "→", has_head).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.act(window, cx, |ed| {
                        let next = if ed.heads.1.is_some() { None } else { Some(Head::Arrow) };
                        ed.set_head(false, next);
                    });
                },
            )));
            panel = panel.child(v_flex().child(section_label(locale.text("wb_arrow_type"))).child(a_row));
        }

        // 字体与字号
        let fonts = [
            (Font::Hand, locale.text("wb_font_hand")),
            (Font::Normal, locale.text("wb_font_normal")),
        ];
        let mut f_row = h_flex().gap(px(4.));
        for (i, (font, label)) in fonts.into_iter().enumerate() {
            f_row = f_row.child(chip(("wb-fn", i), label, style.font == font).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.font = font));
                }),
            ));
        }
        let sizes = [(16.0f32, "S"), (20.0f32, "M"), (28.0f32, "L"), (36.0f32, "XL")];
        let mut sz_row = h_flex().gap(px(4.));
        for (i, (sz, label)) in sizes.into_iter().enumerate() {
            let active = (style.font_size - sz).abs() < 1.0;
            sz_row = sz_row.child(chip(("wb-sz", i), label, active).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.font_size = sz));
                },
            )));
        }
        panel = panel.child(
            v_flex()
                .gap(px(6.))
                .child(v_flex().child(section_label(locale.text("wb_font_family"))).child(f_row))
                .child(v_flex().child(section_label(locale.text("wb_font_size"))).child(sz_row)),
        );

        // 若选中手写体但本地未装小赖字体：非阻塞轻提示 + 前往设置
        if style.font == Font::Hand && !platform::is_hand_font_installed() {
            panel = panel.child(
                v_flex()
                    .gap(px(4.))
                    .p(px(7.))
                    .rounded(px(7.))
                    .bg(pal.accent.opacity(0.08))
                    .border_1()
                    .border_color(pal.accent.opacity(0.22))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(pal.text_muted)
                            .child(locale.text("wb_hand_font_missing_hint")),
                    )
                    .child(
                        div()
                            .id("wb-go-font-settings")
                            .text_size(px(11.5))
                            .text_color(pal.accent)
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.finish_session(true, window, cx);
                            }))
                            .child(locale.text("wb_go_download_font")),
                    ),
            );
        }

        // 不透明度快捷档位
        let opacities = [(25u8, "25%"), (50, "50%"), (75, "75%"), (100, "100%")];
        let mut op_row = h_flex().gap(px(4.));
        for (i, (op, label)) in opacities.into_iter().enumerate() {
            op_row = op_row.child(chip(("wb-op", i), label, style.opacity == op).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.act(window, cx, |ed| ed.set_style(|s| s.opacity = op));
                }),
            ));
        }
        panel = panel.child(v_flex().child(section_label(locale.text("wb_opacity"))).child(op_row));

        // 选中元素操作（图层 / 复制 / 编组 / 删除）
        if !self.editor.selected.is_empty() {
            let mut act_row = h_flex().gap(px(4.)).items_center();
            let act_btn = |id: &'static str, icon: &'static str, tip: &'static str| {
                div()
                    .id(id)
                    .size(px(28.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .bg(pal.hover_bg.opacity(0.6))
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    .child(Icon::default().path(icon).size(px(14.)))
            };
            act_row = act_row
                .child(act_btn("wb-a-back", "icons/arrow-down-to-line.svg", locale.text("wb_layers")).on_click(
                    cx.listener(|this, _, window, cx| this.act(window, cx, |ed| ed.reorder(Order::Back))),
                ))
                .child(act_btn("wb-a-front", "icons/arrow-up-to-line.svg", locale.text("wb_layers")).on_click(
                    cx.listener(|this, _, window, cx| this.act(window, cx, |ed| ed.reorder(Order::Front))),
                ))
                .child(act_btn("wb-a-dup", "icons/copy-plus.svg", locale.text("wb_duplicate")).on_click(
                    cx.listener(|this, _, window, cx| this.act(window, cx, Editor::duplicate_selected)),
                ))
                .child(act_btn("wb-a-grp", "icons/group.svg", locale.text("wb_group")).on_click(
                    cx.listener(|this, _, window, cx| this.act(window, cx, Editor::group_selected)),
                ))
                .child(act_btn("wb-a-ungrp", "icons/ungroup.svg", locale.text("wb_ungroup")).on_click(
                    cx.listener(|this, _, window, cx| this.act(window, cx, Editor::ungroup_selected)),
                ))
                .child(
                    act_btn("wb-a-del", "icons/trash.svg", locale.text("wb_delete"))
                        .text_color(cx.theme().danger)
                        .on_click(cx.listener(|this, _, window, cx| this.act(window, cx, Editor::delete_selected))),
                );
            panel = panel.child(v_flex().child(section_label(locale.text("wb_actions"))).child(act_row));
        }

        Some(panel.into_any_element())
    }

    pub(super) fn render_bottom_zoom_bar(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let pct = format!("{}%", (self.editor.camera.zoom * 100.).round() as i32);
        theme::floating_panel(cx)
            .absolute()
            .bottom(px(14.))
            .left(px(12.))
            .px(px(6.))
            .py(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("wb-z-out")
                    .size(px(28.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let center = this.center();
                        this.act(window, cx, |ed| {
                            let z = (ed.camera.zoom / BUTTON_ZOOM).clamp(MIN_ZOOM, MAX_ZOOM);
                            ed.zoom_to(z, center);
                        });
                    }))
                    .child(Icon::default().path("icons/minus.svg").size(px(14.))),
            )
            .child(
                div()
                    .id("wb-z-reset")
                    .h(px(28.))
                    .min_w(px(48.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip({
                        let tip = locale.text("wb_reset_zoom");
                        move |w, cx| Tooltip::new(tip).build(w, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        let center = this.center();
                        this.act(window, cx, |ed| ed.zoom_to(1.0, center));
                    }))
                    .child(pct),
            )
            .child(
                div()
                    .id("wb-z-in")
                    .size(px(28.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let center = this.center();
                        this.act(window, cx, |ed| {
                            let z = (ed.camera.zoom * BUTTON_ZOOM).clamp(MIN_ZOOM, MAX_ZOOM);
                            ed.zoom_to(z, center);
                        });
                    }))
                    .child(Icon::default().path("icons/plus.svg").size(px(14.))),
            )
            .child(
                div()
                    .id("wb-z-fit")
                    .size(px(28.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(pal.text)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip({
                        let tip = locale.text("wb_fit");
                        move |w, cx| Tooltip::new(tip).build(w, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        let size = this.size;
                        this.act(window, cx, |ed| ed.fit(size));
                    }))
                    .child(Icon::default().path("icons/scan.svg").size(px(14.))),
            )
            .into_any_element()
    }

    pub(super) fn render_find_bar(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let count_text = if self.find.query.is_empty() {
            String::new()
        } else if self.find.hits.is_empty() {
            locale.text("wb_find_none").to_string()
        } else {
            format!("{}/{}", self.find.current + 1, self.find.hits.len())
        };
        theme::floating_panel(cx)
            .absolute()
            .top(px(58.))
            .right(px(12.))
            .w(px(260.))
            .px(px(8.))
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().flex_1().min_w_0().child(Input::new(&self.find_input).small()))
            .when(!count_text.is_empty(), |d| {
                d.child(div().text_size(px(11.)).text_color(pal.text_muted).child(count_text))
            })
            .child(
                div()
                    .id("wb-find-close")
                    .size(px(24.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(pal.text_muted)
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.find.open = false;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }))
                    .child(Icon::default().path("icons/x.svg").size(px(13.))),
            )
            .into_any_element()
    }
}
