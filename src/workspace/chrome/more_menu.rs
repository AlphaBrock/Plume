//! 顶栏右侧统一 `…` 更多菜单浮层（按视图/文档/系统分门别类，并通过左侧二级子菜单收纳细节选项）。

use gpui_kit::{
    Anchor, AnyElement, App, Context, FontWeight,
    InteractiveElement, IntoElement, Keystroke, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, transparent_black,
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
use crate::workspace::{MarkdownWorkspace, PageWidthAnim};
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::ops::zoom::{
    EDITOR_ZOOM_STEP, proportional_col_max_width, zoom_percent,
};
use crate::workspace::types::{EditorViewMode, PaletteAction, lucide_icon};

/// 根据视口宽度与缩放比计算当前页宽档位在编辑区内实际生效的列宽（受视口宽度夹紧）。
pub(in crate::workspace) fn page_width_effective_col_width(
    page_width: PageWidth,
    zoom: f32,
    view_w: f32,
) -> f32 {
    view_w
        .min(proportional_col_max_width(page_width, zoom))
        .max(0.0)
}

/// 顶栏 `…` 更多菜单左侧可展开的二级子面板。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum MoreSubmenu {
    View,
    PageWidth,
    Present,
    File,
    Export,
}

impl MoreSubmenu {
    fn top_offset(self) -> f32 {
        match self {
            Self::View => 0.0,
            Self::PageWidth => 54.0,
            Self::Present => 132.0,
            Self::File => 180.0,
            Self::Export => 240.0,
        }
    }

    fn anim_id(self) -> usize {
        match self {
            Self::View => 1,
            Self::PageWidth => 2,
            Self::Present => 3,
            Self::File => 4,
            Self::Export => 5,
        }
    }
}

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

/// 轮换下一个正文页宽档位（标准 → 较宽 → 全宽 → 标准）。
pub(in crate::workspace) fn next_page_width(width: PageWidth) -> PageWidth {
    match width {
        PageWidth::Standard => PageWidth::Wide,
        PageWidth::Wide => PageWidth::Full,
        PageWidth::Full => PageWidth::Standard,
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
        let never_saved = self.doc.file_path.is_none();
        // 只有「文件」子菜单开着才去看文档里的图片
        let no_local_images = self.more_submenu.or(self.last_more_submenu) == Some(MoreSubmenu::File) && !self.has_local_images();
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
                    if open {
                        // 顶栏不在遮罩里：菜单打开时收起命令面板和全局搜索，不叠在一起
                        ws.dismiss_centered_overlays();
                        ws.more_menu_epoch = ws.more_menu_epoch.wrapping_add(1);
                        ws.stray_breaks = if ws.show_home { 0 } else { ws.doc.stray_break_count() };
                    } else {
                        ws.more_submenu = None;
                        ws.last_more_submenu = None;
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
                    .child(
                        Icon::default()
                            .path("icons/ellipsis.svg")
                            .size(px(17.5))
                            .flex_shrink_0()
                            .text_color(pal.text),
                    ),
            ))
            .content(move |state, window, cx| {
                let (
                    in_home,
                    is_source,
                    font_size,
                    zoom_pct,
                    page_width,
                    active_sub,
                    last_sub,
                    open_epoch,
                    focus,
                    typewriter,
                    format_bar,
                    focus_mode,
                    meeting_mode,
                    stray_breaks,
                ) = weak_more
                    .read_with(cx, |ws, _| {
                        (
                            ws.show_home,
                            ws.mode == EditorViewMode::SourceCode,
                            ws.base_font_size(),
                            zoom_percent(ws.zoom.factor()),
                            ws.prefs.page_width,
                            ws.more_submenu,
                            ws.last_more_submenu,
                            ws.more_menu_epoch,
                            ws.prefs.focus_mode,
                            ws.prefs.typewriter_mode,
                            ws.prefs.format_bar_open,
                            ws.immersive_kind() == Some(ImmersiveKind::Focus),
                            ws.in_meeting_mode(),
                            ws.stray_breaks,
                        )
                    })
                    .unwrap_or((
                        false,
                        false,
                        15.5,
                        100,
                        PageWidth::Standard,
                        None,
                        None,
                        0,
                        false,
                        false,
                        false,
                        false,
                        false,
                        0,
                    ));
                let active_sub = if in_home { None } else { active_sub };
                let last_sub = if in_home { None } else { last_sub };
                let pop_ent = cx.entity();
                let _ = state;

                // gpui-kit 的 Kbd 在 appearance(false) 时会直接返回纯文本并忽略自身 StyleRefinement，
                // 必须由外层容器承载字号、颜色与不收缩属性
                let shortcut_hint = |spec: &'static str| {
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(pal.text_dimmed)
                        .child(Kbd::new(Keystroke::parse(spec).unwrap_or_default()).appearance(false))
                        .into_any_element()
                };

                let section_label = |title: &'static str| {
                    div()
                        .h(px(22.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_dimmed)
                        .child(title)
                };

                // 通用行构造器（用于二级菜单行，不触发主菜单收起）
                let plain_row = |id: &'static str,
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
                };

                // 主菜单直接命令行：悬停时收起当前展开的二级面板
                let main_row = |id: &'static str,
                                icon_path: &'static str,
                                label: &'static str,
                                right_el: Option<AnyElement>| {
                    plain_row(id, icon_path, label, right_el, false).on_hover({
                        let w = weak_more.clone();
                        move |hovering, _, cx| {
                            if *hovering {
                                let _ = w.update(cx, |ws, cx| ws.set_more_submenu(None, cx));
                            }
                        }
                    })
                };

                // 主菜单二级子面板触发行：悬停或点击在左侧展开对应二级面板
                let sub_trigger_row = |id: &'static str,
                                       icon_path: &'static str,
                                       label: &'static str,
                                       value_hint: Option<&'static str>,
                                       target: MoreSubmenu| {
                    let is_open = active_sub == Some(target);
                    let w_hover = weak_more.clone();
                    let w_click = weak_more.clone();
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
                        .text_color(pal.text)
                        .cursor_pointer()
                        .when(is_open, |d| d.bg(pal.hover_bg))
                        .hover(move |s| s.bg(pal.hover_bg))
                        .on_hover(move |hovering, _, cx| {
                            if *hovering {
                                let _ =
                                    w_hover.update(cx, |ws, cx| ws.set_more_submenu(Some(target), cx));
                            }
                        })
                        .on_click(move |_, _, cx| {
                            let _ =
                                w_click.update(cx, |ws, cx| ws.set_more_submenu(Some(target), cx));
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
                                        .text_color(pal.text_muted),
                                )
                                .child(div().truncate().child(label)),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(4.))
                                .when_some(value_hint, |d, hint| {
                                    d.child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_dimmed)
                                            .child(hint),
                                    )
                                })
                                .child(
                                    Icon::default()
                                        .path("icons/chevron-right.svg")
                                        .size(px(14.))
                                        .flex_shrink_0()
                                        .text_color(pal.text_dimmed),
                                ),
                        )
                };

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

                // 主菜单体：编辑模式下分「视图」「文档与工具」「帮助与设置」三组，主页模式保持精简平铺
                let mut body = v_flex()
                    .w(px(252.))
                    .p(px(8.))
                    .gap(px(2.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

                if !in_home {
                    let w_find = weak_more.clone();
                    let pop_find = pop_ent.clone();
                    let w_global = weak_more.clone();
                    let pop_global = pop_ent.clone();
                    let w_cmd = weak_more.clone();
                    let pop_cmd = pop_ent.clone();

                    body = body
                        // 组 1：视图（阅读与排版、页宽、专注、演示）
                        .child(section_label(locale.text("more_group_view")))
                        .child(sub_trigger_row(
                            "more-sub-view",
                            "icons/sliders-horizontal.svg",
                            locale.text("more_sub_view"),
                            None,
                            MoreSubmenu::View,
                        ))
                        .child(sub_trigger_row(
                            "more-page-width",
                            "icons/move-horizontal.svg",
                            locale.text("page_width"),
                            Some(page_width_label(locale, page_width)),
                            MoreSubmenu::PageWidth,
                        ))
                        .child(
                            main_row(
                                "more-focus-mode",
                                if focus_mode {
                                    "icons/minimize-2.svg"
                                } else {
                                    "icons/maximize-2.svg"
                                },
                                if focus_mode {
                                    locale.text("focus_mode_exit")
                                } else {
                                    locale.text("focus_mode")
                                },
                                Some(shortcut_hint("f11")),
                            )
                            .on_click(close_and_run(PaletteAction::ToggleFocusMode)),
                        )
                        .child(sub_trigger_row(
                            "more-sub-present",
                            "icons/presentation.svg",
                            locale.text("present_start"),
                            None,
                            MoreSubmenu::Present,
                        ))
                        .child(
                            main_row(
                                "more-meeting-mode",
                                "icons/headphones.svg",
                                if meeting_mode {
                                    locale.text("meeting_mode_exit")
                                } else {
                                    locale.text("meeting_mode")
                                },
                                Some(shortcut_hint("alt-shift-m")),
                            )
                            .on_click(close_and_run(PaletteAction::ToggleMeetingMode)),
                        )
                        .child(Separator::horizontal().my(px(4.)))
                        // 组 2：文档与工具（文件、导出、查找替换、命令面板）
                        .child(section_label(locale.text("more_group_doc")))
                        .child(sub_trigger_row(
                            "more-sub-file",
                            "icons/file-text.svg",
                            locale.text("more_sub_file"),
                            None,
                            MoreSubmenu::File,
                        ))
                        .child(sub_trigger_row(
                            "more-sub-export",
                            "icons/download.svg",
                            locale.text("more_sub_export"),
                            None,
                            MoreSubmenu::Export,
                        ))
                        .child(
                            main_row(
                                "more-find",
                                "icons/search.svg",
                                locale.text("menu_find_replace"),
                                Some(shortcut_hint("ctrl-f")),
                            )
                            .on_click(move |_, window, cx| {
                                pop_find.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_find.update(cx, |this, cx| {
                                    this.open_find_panel(false, window, cx);
                                });
                            }),
                        )
                        // 有的中文输入法把 Ctrl+Shift+F 用作简繁切换，快捷键到不了 Plume，这里给一个点得到的入口
                        .child(
                            main_row(
                                "more-global-search",
                                "icons/folder-search.svg",
                                locale.text("menu_global_search"),
                                Some(shortcut_hint("ctrl-shift-f")),
                            )
                            .on_click(move |_, window, cx| {
                                pop_global.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_global.update(cx, |this, cx| {
                                    if !this.global_search.open {
                                        this.open_global_search(window, cx);
                                    }
                                });
                            }),
                        )
                        .child(
                            main_row(
                                "more-cmd",
                                "icons/command.svg",
                                locale.text("menu_command_palette"),
                                Some(shortcut_hint("ctrl-p")),
                            )
                            .on_click(move |_, window, cx| {
                                pop_cmd.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_cmd.update(cx, |this, cx| {
                                    this.open_command_palette(window, cx);
                                });
                            }),
                        )
                        // 放在这组最后：上面几行的位置固定，二级面板按固定高度对齐
                        .when(stray_breaks > 0, |d| {
                            let (w, pop) = (weak_more.clone(), pop_ent.clone());
                            d.child(
                                main_row("more-stray-breaks", "icons/eraser.svg", locale.text("menu_stray_breaks"), None)
                                    .on_click(move |_, window, cx| {
                                        pop.update(cx, |s, cx| s.dismiss(window, cx));
                                        let _ = w.update(cx, |this, cx| this.remove_stray_breaks(window, cx));
                                    }),
                            )
                        });
                } else {
                    let w_cmd = weak_more.clone();
                    let pop_cmd = pop_ent.clone();
                    let w_folder = weak_more.clone();
                    let pop_folder = pop_ent.clone();
                    body = body
                        .child(
                            main_row(
                                "more-cmd",
                                "icons/command.svg",
                                locale.text("menu_command_palette"),
                                Some(shortcut_hint("ctrl-p")),
                            )
                            .on_click(move |_, window, cx| {
                                pop_cmd.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_cmd.update(cx, |this, cx| {
                                    this.open_command_palette(window, cx);
                                });
                            }),
                        )
                        .child(
                            main_row(
                                "more-open",
                                "icons/folder-open.svg",
                                locale.text("btn_open"),
                                Some(shortcut_hint("ctrl-o")),
                            )
                            .on_click(close_and_run(PaletteAction::OpenDialog)),
                        )
                        .child(
                            main_row(
                                "more-open-folder",
                                "icons/folder.svg",
                                locale.text("open_folder"),
                                Some(shortcut_hint("ctrl-shift-o")),
                            )
                            .on_click(move |_, window, cx| {
                                pop_folder.update(cx, |s, cx| s.dismiss(window, cx));
                                let _ = w_folder.update(cx, |this, cx| {
                                    this.open_folder_dialog(window, cx);
                                });
                            }),
                        );
                }

                let w_shortcuts = weak_more.clone();
                let pop_shortcuts = pop_ent.clone();
                let w_settings = weak_more.clone();
                let pop_settings = pop_ent.clone();

                body = body
                    .child(Separator::horizontal().my(px(4.)))
                    .child(
                        main_row(
                            "more-shortcuts",
                            "icons/keyboard.svg",
                            locale.text("menu_shortcuts"),
                            Some(shortcut_hint("ctrl-shift-/")),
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
                        main_row(
                            "more-settings",
                            "icons/settings.svg",
                            locale.text("settings_title"),
                            Some(shortcut_hint("ctrl-,")),
                        )
                        .on_click(move |_, window, cx| {
                            pop_settings.update(cx, |s, cx| s.dismiss(window, cx));
                            let _ = w_settings.update(cx, |this, cx| {
                                this.open_settings_page(None, window, cx);
                            });
                        }),
                    );

                // 二级子面板与主菜单并排放在同一内容框内：支持果冻向左推出 + 退场干脆收回 +
                // 在不同子菜单行间切换时的平滑纵移变形（SUBMENU_MORPH_SPRING）
                let sub_presence = motion::overlay_presence_with(
                    ("doc-more-sub-presence", open_epoch as usize),
                    active_sub.is_some(),
                    0,
                    motion::SPRING_MENU,
                    window,
                    cx,
                );
                let display_sub = active_sub.or(last_sub);
                let submenu_panel = (sub_presence.visible())
                    .then_some(display_sub)
                    .flatten()
                    .map(|sub| {
                    let anim_top = motion::spring_px(
                        ("doc-more-sub-top", open_epoch as usize),
                        sub.top_offset(),
                        motion::SUBMENU_MORPH_SPRING,
                        window,
                        cx,
                    );
                    let panel_content: AnyElement = match sub {
                        MoreSubmenu::View => {
                            let w_src = weak_more.clone();
                            let w_fmt = weak_more.clone();
                            let w_focus = weak_more.clone();
                            let w_tw = weak_more.clone();
                            let w_dec = weak_more.clone();
                            let w_inc = weak_more.clone();
                            let w_rst = weak_more.clone();
                            let w_zdec = weak_more.clone();
                            let w_zinc = weak_more.clone();
                            let w_zrst = weak_more.clone();

                            let toggle_right = |spec: &'static str, sw: AnyElement| {
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(shortcut_hint(spec))
                                    .child(sw)
                                    .into_any_element()
                            };

                            v_flex()
                                .w(px(286.))
                                .p(px(8.))
                                .gap(px(2.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(plain_row(
                                    "more-source",
                                    "icons/code-xml.svg",
                                    locale.text("source_mode"),
                                    Some(toggle_right(
                                        "ctrl-/",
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
                                    )),
                                    false,
                                ))
                                .child(plain_row(
                                    "more-fmtbar",
                                    "icons/panel-top.svg",
                                    locale.text("menu_format_bar"),
                                    Some(toggle_right(
                                        "ctrl-shift-\\",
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
                                    )),
                                    is_source,
                                ))
                                .child(plain_row(
                                    "more-focus",
                                    "icons/eye.svg",
                                    locale.text("sc_focus_mode"),
                                    Some(toggle_right(
                                        "f8",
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
                                    )),
                                    false,
                                ))
                                .child(plain_row(
                                    "more-tw",
                                    "icons/type.svg",
                                    locale.text("sc_typewriter_mode"),
                                    Some(toggle_right(
                                        "f9",
                                        Switch::new("sw-typewriter-mode")
                                            .small()
                                            .checked(typewriter)
                                            .on_change(move |checked, _, cx| {
                                                let checked = *checked;
                                                let _ = w_tw.update(cx, |ws, cx| {
                                                    ws.prefs.typewriter_mode = checked;
                                                    storage::save_prefs(&ws.prefs);
                                                    ws.ensure_caret_visible(cx);
                                                    cx.notify();
                                                });
                                            })
                                            .into_any_element(),
                                    )),
                                    false,
                                ))
                                .child(Separator::horizontal().my(px(4.)))
                                .child(plain_row(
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
                                                                (ws.base_font_size() - 0.5)
                                                                    .clamp(11.0, 28.0);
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
                                                                (ws.base_font_size() + 0.5)
                                                                    .clamp(11.0, 28.0);
                                                            storage::save_prefs(&ws.prefs);
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            .into_any_element(),
                                    ),
                                    false,
                                ))
                                .child(plain_row(
                                    "more-zoom",
                                    "icons/zoom-in.svg",
                                    locale.text("more_editor_zoom"),
                                    Some(
                                        h_flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .child(
                                                Button::new("btn-more-zoom-dec")
                                                    .ghost()
                                                    .xsmall()
                                                    .compact()
                                                    .icon(lucide_icon("icons/minus.svg"))
                                                    .on_click(move |_, _, cx| {
                                                        let _ = w_zdec.update(cx, |ws, cx| {
                                                            ws.apply_editor_zoom_delta(
                                                                -EDITOR_ZOOM_STEP,
                                                                EDITOR_ZOOM_STEP,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                            .child(
                                                Button::new("btn-more-zoom-reset")
                                                    .ghost()
                                                    .xsmall()
                                                    .compact()
                                                    .px(px(4.))
                                                    .text_size(px(11.5))
                                                    .text_color(pal.text_muted)
                                                    .label(format!("{zoom_pct}%"))
                                                    .on_click(move |_, _, cx| {
                                                        let _ = w_zrst.update(cx, |ws, cx| {
                                                            ws.reset_editor_zoom(cx);
                                                        });
                                                    }),
                                            )
                                            .child(
                                                Button::new("btn-more-zoom-inc")
                                                    .ghost()
                                                    .xsmall()
                                                    .compact()
                                                    .icon(lucide_icon("icons/plus.svg"))
                                                    .on_click(move |_, _, cx| {
                                                        let _ = w_zinc.update(cx, |ws, cx| {
                                                            ws.apply_editor_zoom_delta(
                                                                EDITOR_ZOOM_STEP,
                                                                EDITOR_ZOOM_STEP,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                            .into_any_element(),
                                    ),
                                    false,
                                ))
                                .into_any_element()
                        }
                        MoreSubmenu::PageWidth => {
                            let pw_target_x = match page_width {
                                PageWidth::Standard => 0.0,
                                PageWidth::Wide => 80.0,
                                PageWidth::Full => 160.0,
                            };
                            let pw_lens_x = motion::spring_px(
                                ("more-pw-lens-x", open_epoch as usize),
                                pw_target_x,
                                motion::LENS_SPRING,
                                window,
                                cx,
                            );
                            let card = |id: &'static str, w: PageWidth, line_w: f32| {
                                let selected = page_width == w;
                                let line_color = if selected { pal.text } else { pal.text_dimmed };
                                let w_pick = weak_more.clone();
                                v_flex()
                                    .id(id)
                                    .relative()
                                    .w(px(72.))
                                    .h(px(76.))
                                    .rounded(px(10.))
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.))
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .text_color(if selected { pal.text } else { pal.text_muted })
                                    .border_1()
                                    .border_color(if selected {
                                        transparent_black()
                                    } else {
                                        pal.border
                                    })
                                    .when(!selected, |d| d.hover(move |s| s.bg(pal.hover_bg)))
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
                                                div()
                                                    .w(px(line_w))
                                                    .h(px(1.5))
                                                    .rounded(px(1.))
                                                    .bg(line_color)
                                            })),
                                    )
                                    .child(page_width_label(locale, w))
                            };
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
                                        .relative()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .absolute()
                                                .top_0()
                                                .left(px(pw_lens_x))
                                                .w(px(72.))
                                                .h(px(76.))
                                                .rounded(px(10.))
                                                .border(px(1.5))
                                                .border_color(pal.text_dimmed)
                                                .bg(pal.card_surface),
                                        )
                                        .child(card("pw-standard", PageWidth::Standard, 22.))
                                        .child(card("pw-wide", PageWidth::Wide, 32.))
                                        .child(card("pw-full", PageWidth::Full, 42.)),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .pt(px(8.))
                                        .border_t_1()
                                        .border_color(pal.subtle_border)
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(pal.text_dimmed)
                                                .child(locale.text("menu_shortcuts")),
                                        )
                                        .child(shortcut_hint("alt-shift-w")),
                                )
                                .into_any_element()
                        }
                        MoreSubmenu::Present => v_flex()
                            .w(px(286.))
                            .p(px(8.))
                            .gap(px(2.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                plain_row(
                                    "more-present-start",
                                    "icons/play.svg",
                                    locale.text("cmd_present_from_start"),
                                    Some(shortcut_hint("f5")),
                                    false,
                                )
                                .on_click(close_and_run(PaletteAction::StartPresentation(false))),
                            )
                            .child(
                                plain_row(
                                    "more-present-current",
                                    "icons/presentation.svg",
                                    locale.text("cmd_present_from_current"),
                                    Some(shortcut_hint("shift-f5")),
                                    false,
                                )
                                .on_click(close_and_run(PaletteAction::StartPresentation(true))),
                            )
                            .into_any_element(),
                        MoreSubmenu::File => {
                            let w_folder = weak_more.clone();
                            let pop_folder = pop_ent.clone();
                            let w_copymd = weak_more.clone();
                            let pop_copymd = pop_ent.clone();

                            v_flex()
                                .w(px(256.))
                                .p(px(8.))
                                .gap(px(2.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    plain_row(
                                        "more-new",
                                        "icons/file-plus.svg",
                                        locale.text("home_new_doc"),
                                        Some(shortcut_hint("ctrl-n")),
                                        false,
                                    )
                                    .on_click(close_and_run(PaletteAction::NewFile)),
                                )
                                .child(
                                    plain_row(
                                        "more-open",
                                        "icons/folder-open.svg",
                                        locale.text("btn_open"),
                                        Some(shortcut_hint("ctrl-o")),
                                        false,
                                    )
                                    .on_click(close_and_run(PaletteAction::OpenDialog)),
                                )
                                .child(
                                    plain_row(
                                        "more-open-folder",
                                        "icons/folder.svg",
                                        locale.text("open_folder"),
                                        Some(shortcut_hint("ctrl-shift-o")),
                                        false,
                                    )
                                    .on_click(move |_, window, cx| {
                                        pop_folder.update(cx, |s, cx| s.dismiss(window, cx));
                                        let _ = w_folder.update(cx, |this, cx| {
                                            this.open_folder_dialog(window, cx);
                                        });
                                    }),
                                )
                                .child(Separator::horizontal().my(px(4.)))
                                .child(
                                    plain_row(
                                        "more-save",
                                        "icons/save.svg",
                                        locale.text("btn_save"),
                                        Some(shortcut_hint("ctrl-s")),
                                        false,
                                    )
                                    .on_click(close_and_run(PaletteAction::Save)),
                                )
                                .child(
                                    plain_row(
                                        "more-save-as",
                                        "icons/save.svg",
                                        locale.text("cmd_save_as"),
                                        Some(shortcut_hint("ctrl-shift-s")),
                                        false,
                                    )
                                    .on_click(close_and_run(PaletteAction::SaveAs)),
                                )
                                .child(
                                    plain_row(
                                        "more-history",
                                        "icons/rotate-ccw-clock.svg",
                                        locale.text("history_title"),
                                        None,
                                        never_saved,
                                    )
                                    .on_click(close_and_run(PaletteAction::History)),
                                )
                                .child(Separator::horizontal().my(px(4.)))
                                .child(
                                    plain_row(
                                        "more-upload-images",
                                        "icons/cloud-upload.svg",
                                        locale.text("cmd_upload_local_images"),
                                        None,
                                        no_local_images,
                                    )
                                    .on_click(close_and_run(PaletteAction::UploadLocalImages)),
                                )
                                .child(
                                    plain_row(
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
                                .into_any_element()
                        }
                        MoreSubmenu::Export => v_flex()
                            .w(px(228.))
                            .p(px(8.))
                            .gap(px(2.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                plain_row(
                                    "more-export",
                                    "icons/file-code.svg",
                                    locale.text("export_html"),
                                    None,
                                    false,
                                )
                                .on_click(close_and_run(PaletteAction::ExportHtml)),
                            )
                            .child(
                                plain_row(
                                    "more-export-pdf",
                                    "icons/file-down.svg",
                                    locale.text("export_pdf"),
                                    None,
                                    false,
                                )
                                .on_click(close_and_run(PaletteAction::ExportPdf)),
                            )
                            .child(
                                plain_row(
                                    "more-export-docx",
                                    "icons/file-text.svg",
                                    locale.text("export_docx"),
                                    None,
                                    false,
                                )
                                .on_click(close_and_run(PaletteAction::ExportDocx)),
                            )
                            .into_any_element(),
                    };

                    // 用右侧 6px 内边距做鼠标桥接区，横向移入子面板时不丢失交互；
                    // 绝对定位在左侧固定槽位内，纵向随行滑移（anim_top）与向左果冻推出（sub_dx）
                    // 全部经亚像素 GPU 偏移施加，不改变 Popover 宽高，彻底杜绝主菜单悬停抖动
                    let sub_dx = f32::from(
                        motion::PopoverDirection::Left(10.0)
                            .offset(sub_presence.progress)
                            .x,
                    );
                    let animated_body: AnyElement = if cx.reduce_motion() {
                        div().child(panel_content).into_any_element()
                    } else {
                        motion::fade_in(div().child(panel_content), ("doc-more-sub-body", sub.anim_id()))
                    };
                    let pop_dismiss = pop_ent.clone();
                    let sub_panel_card = motion::offset(
                        sub_dx,
                        anim_top,
                        div()
                            .pr(px(6.))
                            .opacity(sub_presence.opacity())
                            .child(
                                theme::floating_panel(cx)
                                    .relative()
                                    .overflow_hidden()
                                    .child(animated_body)
                                    // 退场淡出期间拦截子菜单项的误触，点击直接收起整个更多菜单
                                    .when(!sub_presence.open, |d| {
                                        d.child(
                                            div()
                                                .absolute()
                                                .inset_0()
                                                .occlude()
                                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                                    pop_dismiss.update(cx, |s, cx| s.dismiss(window, cx));
                                                }),
                                        )
                                    }),
                            ),
                    );
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .child(sub_panel_card)
                });

                // 固定双子槽位：主菜单始终位于索引 1 且不受二级面板显隐或高度变化影响，
                // 避免触发 Popover 重排或主菜单入场动效重复播放
                let submenu_slot = if submenu_panel.is_some() {
                    div()
                        .relative()
                        .flex_none()
                        .w(px(296.))
                        .children(submenu_panel)
                } else {
                    div().flex_none().w_0()
                };

                h_flex()
                    .items_stretch()
                    .child(submenu_slot)
                    .child(
                        div().flex_none().child(motion::animate_menu_dir(
                            theme::floating_panel(cx)
                                .overflow_hidden()
                                .child(body),
                            ("doc-more-anim", open_epoch as usize),
                            motion::PopoverDirection::Down(6.0),
                        )),
                    )
            });

        more_popover.into_any_element()
    }

    pub(in crate::workspace) fn set_more_submenu(
        &mut self,
        sub: Option<MoreSubmenu>,
        cx: &mut Context<Self>,
    ) {
        if self.more_submenu != sub {
            if let Some(s) = sub {
                self.last_more_submenu = Some(s);
            }
            self.more_submenu = sub;
            cx.notify();
        }
    }

    /// 切换正文页宽（标准 / 较宽 / 全宽）并保存设置；在所见即所得编辑区且可视列宽实际变化时
    /// 启动与全站视图切换同源的零重排 GPU 亚像素平滑过渡（无灰条、无跳行抖动、无突兀闪切）。
    pub(in crate::workspace) fn set_page_width(&mut self, width: PageWidth, cx: &mut Context<Self>) {
        let prev = self.prefs.page_width;
        if prev != width {
            self.prefs.page_width = width;
            storage::save_prefs(&self.prefs);
            // 列宽变更后行折点即刻更新，重置光标滑行状态避免光标从旧列宽横穿残留
            self.caret_motion.borrow_mut().reset();

            if !self.show_home
                && self.presentation.is_none()
                && self.mode == EditorViewMode::Wysiwyg
                && !cx.reduce_motion()
            {
                let view_w = self
                    .editor_scroll_bounds
                    .borrow()
                    .map(|b| f32::from(b.size.width))
                    .unwrap_or_else(|| f32::from(self.scroll_handle.bounds().size.width));
                if view_w > 10.0 {
                    let zoom = self.zoom.factor();
                    let old_col_w = page_width_effective_col_width(prev, zoom, view_w);
                    let new_col_w = page_width_effective_col_width(width, zoom, view_w);
                    if (old_col_w - new_col_w).abs() >= 1.5 {
                        // 变宽时左缘向外扩（+14px → 0 向左舒展），变窄时向内收（-14px → 0 向右收敛）
                        let start_dx = if new_col_w > old_col_w { 14.0 } else { -14.0 };
                        match self.page_width_anim.as_mut() {
                            Some(anim) => anim.restart(start_dx),
                            None => self.page_width_anim = Some(PageWidthAnim::new(start_dx)),
                        }
                    } else {
                        self.page_width_anim = None;
                    }
                } else {
                    self.page_width_anim = None;
                }
            } else {
                self.page_width_anim = None;
            }

            cx.notify();
        }
    }

    /// 按「标准 → 较宽 → 全宽 → 标准」循环切换正文页宽。
    pub(in crate::workspace) fn cycle_page_width(&mut self, cx: &mut Context<Self>) {
        let next = next_page_width(self.prefs.page_width);
        self.set_page_width(next, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_width_cycles_standard_wide_full() {
        assert_eq!(next_page_width(PageWidth::Standard), PageWidth::Wide);
        assert_eq!(next_page_width(PageWidth::Wide), PageWidth::Full);
        assert_eq!(next_page_width(PageWidth::Full), PageWidth::Standard);
    }

    #[test]
    fn switching_page_width_midway_keeps_the_offset_but_fades_again() {
        let mut anim = PageWidthAnim::new(14.0);
        // 还在滑：接着原来的位置，不跳到另一边
        anim.slide.jump(8.0);
        anim.fade.jump(0.9);
        anim.restart(-14.0);
        assert_eq!(anim.dx(), 8.0);
        assert!(anim.opacity() < 0.9, "重新折行要用显影盖住");
        // 已经看不出在滑：按新方向重新来
        anim.slide.jump(0.5);
        anim.restart(-14.0);
        assert!(anim.dx() < 0.0, "{}", anim.dx());
    }

    #[test]
    fn page_width_effective_col_width_expands_on_wide_viewport_and_clamps_on_narrow() {
        let std_w = page_width_effective_col_width(PageWidth::Standard, 1.0, 1400.0);
        let wide_w = page_width_effective_col_width(PageWidth::Wide, 1.0, 1400.0);
        let full_w = page_width_effective_col_width(PageWidth::Full, 1.0, 1400.0);
        assert_eq!(std_w, 820.0);
        assert_eq!(wide_w, 1100.0);
        assert_eq!(full_w, 1400.0);

        // 窄窗下标准/较宽/全宽均受视口夹紧，列宽一致（避免无视觉列宽变化时触发空转动画）
        assert_eq!(page_width_effective_col_width(PageWidth::Standard, 1.0, 760.0), 760.0);
        assert_eq!(page_width_effective_col_width(PageWidth::Wide, 1.0, 760.0), 760.0);
        assert_eq!(page_width_effective_col_width(PageWidth::Full, 1.0, 760.0), 760.0);
    }

    #[test]
    fn all_more_menu_shortcut_specs_parse_cleanly() {
        const SPECS: &[&str] = &[
            "ctrl-/",
            "ctrl-shift-\\",
            "f8",
            "f9",
            "f11",
            "f5",
            "shift-f5",
            "alt-shift-w",
            "ctrl-n",
            "ctrl-o",
            "ctrl-shift-o",
            "ctrl-s",
            "ctrl-shift-s",
            "ctrl-f",
            "ctrl-p",
            "ctrl-shift-/",
            "ctrl-,",
        ];
        for spec in SPECS {
            assert!(
                Keystroke::parse(spec).is_ok(),
                "failed to parse Kbd keystroke spec `{spec}`"
            );
        }
    }
}
