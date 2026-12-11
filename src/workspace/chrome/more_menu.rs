//! 顶栏右侧统一 `…` 更多菜单浮层（源码模式/阅读设置/字体调节/导出与常用文档命令）。

use gpui_kit::{
    Anchor, AnyElement, App, Context, InteractiveElement, IntoElement, Keystroke, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;

use crate::markdown::style as plugins_md;
use crate::storage::{self, PageWidth};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::types::{EditorViewMode, PaletteAction, lucide_icon};

/// Popover 会把触发按钮标成打开态，Button 打开态画选中底色；顶栏图标按钮不要这层底色，故忽略打开态。
struct PlainTrigger(Button);

impl Selectable for PlainTrigger {
    fn selected(self, _: bool) -> Self {
        self
    }

    fn is_selected(&self) -> bool {
        false
    }
}

impl IntoElement for PlainTrigger {
    type Element = <Button as IntoElement>::Element;

    fn into_element(self) -> Self::Element {
        self.0.into_element()
    }
}

/// 页宽档位的界面文案（标准 / 较宽 / 全宽）
pub(in crate::workspace) fn page_width_label(locale: Locale, width: PageWidth) -> &'static str {
    match width {
        PageWidth::Standard => locale.text("page_width_standard"),
        PageWidth::Wide => locale.text("page_width_wide"),
        PageWidth::Full => locale.text("page_width_full"),
    }
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn render_more_popover(
        &self,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 统一 `…` 菜单浮层（与左侧块菜单统一：floating_panel 12px 圆角 + 34px 行高 + 进场动效）
        let weak_more = cx.entity().downgrade();
        let w_open = weak_more.clone();
        let more_popover = Popover::new("doc-more-popover")
            .anchor(Anchor::TopRight)
            .appearance(false)
            .p_0()
            .on_open_change(move |open, _, cx| {
                let open = *open;
                let _ = w_open.update(cx, |ws, cx| {
                    ws.more_menu_open = open;
                    if !open {
                        ws.more_page_width_open = false;
                    }
                    // 专注模式下菜单开着时顶栏保持显示
                    if ws.immersive.is_some() {
                        cx.notify();
                    }
                });
            })
            .trigger(PlainTrigger(
                Button::new("btn-more")
                    .ghost()
                    .w(px(32.))
                    .h(px(30.))
                    .p_0()
                    .tooltip(locale.text("tip_more"))
                    .child(Icon::default().path("icons/ellipsis.svg").size(px(17.5)).flex_shrink_0().text_color(pal.text)),
            ))
            .content(move |state, _, cx| {
                let (in_home, is_source, font_size, page_width, width_open, focus, typewriter, format_bar, focus_mode) =
                    weak_more
                        .read_with(cx, |ws, _| {
                            (
                                ws.show_home,
                                ws.mode == EditorViewMode::SourceCode,
                                ws.base_font_size(),
                                ws.prefs.page_width,
                                ws.more_page_width_open,
                                ws.prefs.focus_mode,
                                ws.prefs.typewriter_mode,
                                ws.prefs.format_bar_open,
                                ws.immersive_kind() == Some(ImmersiveKind::Focus),
                            )
                        })
                        .unwrap_or((
                            false,
                            false,
                            15.5,
                            PageWidth::Standard,
                            false,
                            false,
                            false,
                            false,
                            false,
                        ));
                let width_open = width_open && !in_home;

                let pop_ent = cx.entity();
                let menu_row = |id: &'static str,
                                icon_path: &'static str,
                                label: &'static str,
                                right_el: Option<AnyElement>,
                                disabled: bool| {
                    h_flex()
                        .id(id)
                        .w_full()
                        .h(px(34.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .text_size(px(13.))
                        .text_color(if disabled { pal.text_dimmed } else { pal.text })
                        .when(!disabled, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(pal.hover_bg))
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(10.))
                                .min_w_0()
                                .child(
                                    Icon::default()
                                        .path(icon_path)
                                        .size(px(16.))
                                        .flex_shrink_0()
                                        .text_color(if disabled {
                                            pal.text_dimmed
                                        } else {
                                            pal.text_muted
                                        }),
                                )
                                .child(div().truncate().child(label)),
                        )
                        .when_some(right_el, |d, r| d.child(r))
                        .on_hover({
                            let w = weak_more.clone();
                            move |hovering, _, cx| {
                                if *hovering {
                                    let _ = w.update(cx, |ws, cx| ws.set_more_page_width_open(false, cx));
                                }
                            }
                        })
                };

                let shortcut_hint = |spec: &'static str| {
                    Kbd::new(Keystroke::parse(spec).unwrap_or_default())
                        .appearance(false)
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(pal.text_dimmed)
                        .into_any_element()
                };

                // 行高、图标和内边距与 / 菜单、右键菜单一致（menu.rs）
                let mut body = v_flex()
                    .w(px(268.))
                    .p(px(8.))
                    .gap(px(2.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

                if !in_home {
                    let w_src = weak_more.clone();
                    let w_width_hover = weak_more.clone();
                    let w_width_click = weak_more.clone();
                    let w_tw = weak_more.clone();
                    let w_focus = weak_more.clone();
                    let w_fmt = weak_more.clone();
                    let w_dec = weak_more.clone();
                    let w_inc = weak_more.clone();
                    let w_rst = weak_more.clone();

                    body = body
                        .child(menu_row(
                            "more-source",
                            "icons/code-xml.svg",
                            locale.text("source_mode"),
                            Some(
                                Switch::new("sw-source-mode")
                                    .small()
                                    .checked(is_source)
                                    .on_change(move |checked, window, cx| {
                                        let next = if *checked {
                                            EditorViewMode::SourceCode
                                        } else {
                                            EditorViewMode::Wysiwyg
                                        };
                                        let _ = w_src.update(cx, |ws, cx| {
                                            ws.set_mode(next, window, cx);
                                        });
                                    })
                                    .into_any_element(),
                            ),
                            false,
                        ))
                        .child(
                            // 「页宽设置 >」：悬停或点击在左侧展开三档页宽卡片
                            h_flex()
                                .id("more-page-width")
                                .w_full()
                                .h(px(34.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .text_size(px(13.))
                                .text_color(pal.text)
                                .cursor_pointer()
                                .when(width_open, |d| d.bg(pal.hover_bg))
                                .hover(move |s| s.bg(pal.hover_bg))
                                .on_hover(move |hovering, _, cx| {
                                    if *hovering {
                                        let _ = w_width_hover
                                            .update(cx, |ws, cx| ws.set_more_page_width_open(true, cx));
                                    }
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = w_width_click
                                        .update(cx, |ws, cx| ws.set_more_page_width_open(true, cx));
                                })
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(10.))
                                        .min_w_0()
                                        .child(
                                            Icon::default()
                                                .path("icons/move-horizontal.svg")
                                                .size(px(16.))
                                                .flex_shrink_0()
                                                .text_color(pal.text_muted),
                                        )
                                        .child(div().truncate().child(locale.text("page_width"))),
                                )
                                .child(
                                    Icon::default()
                                        .path("icons/chevron-right.svg")
                                        .size(px(14.))
                                        .flex_shrink_0()
                                        .text_color(pal.text_dimmed),
                                ),
                        )
                        .child(menu_row(
                            "more-tw",
                            "icons/type.svg",
                            locale.text("reader_typewriter_mode"),
                            Some(
                                Switch::new("sw-typewriter-mode")
                                    .small()
                                    .checked(typewriter)
                                    .on_change(move |checked, _, cx| {
                                        let checked = *checked;
                                        let _ = w_tw.update(cx, |ws, cx| {
                                            ws.prefs.typewriter_mode = checked;
                                            storage::save_prefs(&ws.prefs);
                                            ws.ensure_caret_visible();
                                            cx.notify();
                                        });
                                    })
                                    .into_any_element(),
                            ),
                            false,
                        ))
                        .child(menu_row(
                            "more-focus",
                            "icons/eye.svg",
                            locale.text("reader_focus_mode"),
                            Some(
                                Switch::new("sw-focus-mode")
                                    .small()
                                    .checked(focus)
                                    .on_change(move |checked, _, cx| {
                                        let checked = *checked;
                                        let _ = w_focus.update(cx, |ws, cx| {
                                            ws.prefs.focus_mode = checked;
                                            storage::save_prefs(&ws.prefs);
                                            cx.notify();
                                        });
                                    })
                                    .into_any_element(),
                            ),
                            false,
                        ))
                        .child(menu_row(
                            "more-fmtbar",
                            "icons/panel-top.svg",
                            locale.text("menu_format_bar"),
                            Some(
                                Switch::new("sw-format-bar")
                                    .small()
                                    .checked(format_bar)
                                    .disabled(is_source)
                                    .on_change(move |checked, _, cx| {
                                        let checked = *checked;
                                        let _ = w_fmt.update(cx, |ws, cx| {
                                            ws.set_format_bar_open(checked, cx);
                                        });
                                    })
                                    .into_any_element(),
                            ),
                            is_source,
                        ))
                        .child(menu_row(
                            "more-fontsize",
                            "icons/a-large-small.svg",
                            locale.text("reader_font_size"),
                            Some(
                                h_flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .child(
                                        Button::new("btn-font-dec")
                                            .ghost()
                                            .xsmall()
                                            .compact()
                                            .icon(lucide_icon("icons/minus.svg"))
                                            .on_click(move |_, _, cx| {
                                                let _ = w_dec.update(cx, |ws, cx| {
                                                    ws.prefs.font_size =
                                                        (ws.base_font_size() - 0.5).clamp(11.0, 28.0);
                                                    storage::save_prefs(&ws.prefs);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new("btn-font-reset")
                                            .ghost()
                                            .xsmall()
                                            .compact()
                                            .px(px(4.))
                                            .text_size(px(11.5))
                                            .text_color(pal.text_muted)
                                            .label(format!("{font_size:.1}"))
                                            .on_click(move |_, _, cx| {
                                                let _ = w_rst.update(cx, |ws, cx| {
                                                    ws.prefs.font_size =
                                                        plugins_md::BODY_FONT_SIZE;
                                                    storage::save_prefs(&ws.prefs);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new("btn-font-inc")
                                            .ghost()
                                            .xsmall()
                                            .compact()
                                            .icon(lucide_icon("icons/plus.svg"))
                                            .on_click(move |_, _, cx| {
                                                let _ = w_inc.update(cx, |ws, cx| {
                                                    ws.prefs.font_size =
                                                        (ws.base_font_size() + 0.5).clamp(11.0, 28.0);
                                                    storage::save_prefs(&ws.prefs);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .into_any_element(),
                            ),
                            false,
                        ))
                        .child(Separator::horizontal().my(px(4.)));
                }

                let close_and_run = |action: PaletteAction| {
                    let w = weak_more.clone();
                    let pop = pop_ent.clone();
                    move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                        pop.update(cx, |s, cx| s.dismiss(window, cx));
                        let act = action.clone();
                        let _ = w.update(cx, |this, cx| {
                            this.run_palette_action(act, window, cx);
                        });
                    }
                };

                let w_find = weak_more.clone();
                let pop_find = pop_ent.clone();
                let w_cmd = weak_more.clone();
                let pop_cmd = pop_ent.clone();
                let w_copymd = weak_more.clone();
                let pop_copymd = pop_ent.clone();
                let w_shortcuts = weak_more.clone();
                let pop_shortcuts = pop_ent.clone();
                let w_settings = weak_more.clone();
                let pop_settings = pop_ent.clone();

                let _ = state;
                body = body
                    .when(!in_home, |d| {
                        d.child(
                            menu_row(
                                "more-focus-mode",
                                if focus_mode { "icons/minimize-2.svg" } else { "icons/maximize-2.svg" },
                                if focus_mode { locale.text("focus_mode_exit") } else { locale.text("focus_mode") },
                                Some(shortcut_hint("f11")),
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::ToggleFocusMode)),
                        )
                        .child(
                            menu_row(
                                "more-present",
                                "icons/presentation.svg",
                                locale.text("present_start"),
                                Some(shortcut_hint("f5")),
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::StartPresentation(false))),
                        )
                    })
                    .when(!in_home, |d| {
                        d.child(
                            menu_row(
                                "more-find",
                                "icons/search.svg",
                                locale.text("menu_find_replace"),
                                Some(shortcut_hint("ctrl-f")),
                                false,
                            )
                            .on_click(move |_, window, cx| {
                                pop_find.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_find.update(cx, |this, cx| {
                                    this.open_find_panel(false, window, cx);
                                });
                            }),
                        )
                    })
                    .child(
                        menu_row(
                            "more-cmd",
                            "icons/command.svg",
                            locale.text("menu_command_palette"),
                            Some(shortcut_hint("ctrl-p")),
                            false,
                        )
                        .on_click(move |_, window, cx| {
                            pop_cmd.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = w_cmd.update(cx, |this, cx| {
                                this.open_command_palette(window, cx);
                            });
                        }),
                    )
                    .child(Separator::horizontal().my(px(4.)))
                    .child(
                        menu_row(
                            "more-open",
                            "icons/folder-open.svg",
                            locale.text("btn_open"),
                            Some(shortcut_hint("ctrl-o")),
                            false,
                        )
                        .on_click(close_and_run(PaletteAction::OpenDialog)),
                    )
                    .when(!in_home, |d| {
                        d.child(
                            menu_row(
                                "more-save",
                                "icons/save.svg",
                                locale.text("btn_save"),
                                Some(shortcut_hint("ctrl-s")),
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::Save)),
                        )
                        .child(
                            menu_row(
                                "more-save-as",
                                "icons/save.svg",
                                locale.text("cmd_save_as"),
                                Some(shortcut_hint("ctrl-shift-s")),
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::SaveAs)),
                        )
                        .child(
                            menu_row(
                                "more-export",
                                "icons/download.svg",
                                locale.text("export_html"),
                                None,
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::ExportHtml)),
                        )
                        .child(
                            menu_row(
                                "more-export-pdf",
                                "icons/file-down.svg",
                                locale.text("export_pdf"),
                                None,
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::ExportPdf)),
                        )
                        .child(
                            menu_row(
                                "more-export-docx",
                                "icons/file-text.svg",
                                locale.text("export_docx"),
                                None,
                                false,
                            )
                            .on_click(close_and_run(PaletteAction::ExportDocx)),
                        )
                        .child(
                            menu_row(
                                "more-copy-md",
                                "icons/copy.svg",
                                locale.text("ctx_copy_md"),
                                None,
                                false,
                            )
                            .on_click(move |_, window, cx| {
                                pop_copymd.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_copymd.update(cx, |this, cx| {
                                    let md = this.current_markdown(cx);
                                    Self::copy_with_notice(md, window, cx);
                                });
                            }),
                        )
                    })
                    .child(Separator::horizontal().my(px(4.)))
                    .child(
                        menu_row(
                            "more-shortcuts",
                            "icons/keyboard.svg",
                            locale.text("menu_shortcuts"),
                            Some(shortcut_hint("ctrl-shift-/")),
                            false,
                        )
                        .on_click(move |_, window, cx| {
                            pop_shortcuts.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = w_shortcuts.update(cx, |this, cx| {
                                let next = !this.shortcuts_open;
                                this.set_shortcuts_open(next, window, cx);
                            });
                        }),
                    )
                    .child(
                        menu_row(
                            "more-settings",
                            "icons/settings.svg",
                            locale.text("settings_title"),
                            Some(shortcut_hint("ctrl-,")),
                            false,
                        )
                        .on_click(move |_, window, cx| {
                            pop_settings.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = w_settings.update(cx, |this, cx| {
                                this.open_settings_page(None, window, cx);
                            });
                        }),
                    );

                // 页宽子面板与主菜单并排放在同一内容框内：点在子面板上不算点到浮层外，不会关掉菜单
                let width_panel = width_open.then(|| {
                    let card = |id: &'static str, w: PageWidth, line_w: f32| {
                        let selected = page_width == w;
                        let line_color = if selected { pal.text } else { pal.text_dimmed };
                        let w_pick = weak_more.clone();
                        v_flex()
                            .id(id)
                            .w(px(72.))
                            .h(px(76.))
                            .rounded(px(10.))
                            .items_center()
                            .justify_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(if selected { pal.text } else { pal.text_muted })
                            .map(|d| {
                                if selected {
                                    d.border(px(1.5)).border_color(pal.text_dimmed).bg(pal.card_surface)
                                } else {
                                    d.border_1()
                                        .border_color(pal.border)
                                        .hover(move |s| s.bg(pal.hover_bg))
                                }
                            })
                            .on_click(move |_, _, cx| {
                                let _ = w_pick.update(cx, |ws, cx| ws.set_page_width(w, cx));
                            })
                            .child(
                                v_flex()
                                    .w(px(50.))
                                    .h(px(30.))
                                    .rounded(px(4.))
                                    .bg(pal.muted_surface)
                                    .items_center()
                                    .justify_center()
                                    .gap(px(3.))
                                    .children((0..4).map(move |_| {
                                        div().w(px(line_w)).h(px(1.5)).rounded(px(1.)).bg(line_color)
                                    })),
                            )
                            .child(page_width_label(locale, w))
                    };
                    motion::animate_popover(
                        theme::floating_panel(cx).child(
                            v_flex()
                                .p(px(12.))
                                .gap(px(10.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(pal.text_dimmed)
                                        .child(locale.text("page_width_hint")),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(card("pw-standard", PageWidth::Standard, 22.))
                                        .child(card("pw-wide", PageWidth::Wide, 32.))
                                        .child(card("pw-full", PageWidth::Full, 42.)),
                                ),
                        ),
                        "doc-more-width-anim",
                        4.0,
                    )
                });

                h_flex()
                    .items_start()
                    .gap(px(6.))
                    .children(width_panel)
                    .child(motion::animate_popover(
                        theme::floating_panel(cx)
                            .overflow_hidden()
                            .child(body),
                        "doc-more-anim",
                        4.0,
                    ))
            });

        more_popover.into_any_element()
    }

    pub(in crate::workspace) fn set_more_page_width_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.more_page_width_open != open {
            self.more_page_width_open = open;
            cx.notify();
        }
    }

    /// 切换正文页宽（标准 / 较宽 / 全宽）并保存设置。
    pub(in crate::workspace) fn set_page_width(&mut self, width: PageWidth, cx: &mut Context<Self>) {
        if self.prefs.page_width != width {
            self.prefs.page_width = width;
            storage::save_prefs(&self.prefs);
            cx.notify();
        }
    }
}
