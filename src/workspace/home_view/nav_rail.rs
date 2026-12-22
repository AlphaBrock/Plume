//! 主页左侧 MicaAlt 毛玻璃导航栏（全部文档/最近打开、工作区切换与新建文档操作）。

use std::path::PathBuf;

use gpui_kit::{TestSupportExt, 
    AnyElement, Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
    transparent_black,
};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::prelude::*;

use crate::storage::sidebar;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::{menu_key, tool_tip};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{HomeTab, SettingsPage, action_button, lucide_icon};

impl MarkdownWorkspace {
    pub(super) fn render_home_nav_rail(
        &self,
        pal: Palette,
        locale: Locale,
        has_active_doc: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.home.settings_open {
            return self.render_settings_nav_rail(pal, locale, has_active_doc, window, cx);
        }

        // ---- 左侧 MicaAlt 毛玻璃导航栏 ----
        let nav_item = |id: &'static str,
                        icon_path: &'static str,
                        label: &'static str,
                        count: usize,
                        active: bool,
                        target: HomeTab,
                        cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .w_full()
                .h(px(34.))
                .px(px(10.))
                .rounded(px(8.))
                .items_center()
                .justify_between()
                .gap(px(8.))
                .cursor_pointer()
                .text_size(px(13.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { pal.text } else { pal.text_muted })
                .when(!active, |d| {
                    d.hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.home.select_tab(target);
                    this.refresh_home_data(cx);
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(
                            Icon::default()
                                .path(icon_path)
                                .size(px(15.))
                                .flex_shrink_0()
                                .text_color(if active { pal.accent } else { pal.text_muted }),
                        )
                        .child(div().truncate().child(label)),
                )
                .child(
                    Tag::custom(pal.muted_surface, pal.text_dimmed, transparent_black())
                        .xsmall()
                        .rounded_full()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .child(count.to_string()),
                )
        };

        let mut workspace_nav = v_flex()
            .id("home-workspace-nav")
            .flex_1()
            .min_h_0()
            .px(px(10.))
            .gap(px(2.));

        let mut ws_list: Vec<String> = self.prefs.workspaces.clone();
        if let Some(root) = &self.folder_root {
            let root_s = root.to_string_lossy().into_owned();
            if !ws_list.iter().any(|w| w.eq_ignore_ascii_case(&root_s)) {
                ws_list.insert(0, root_s);
            }
        }

        if ws_list.is_empty() {
            workspace_nav = workspace_nav.child(
                h_flex()
                    .id("home-side-add-ws")
                    .w_full()
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(pal.text_dimmed)
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_folder_dialog(window, cx);
                    }))
                    .child(
                        Icon::default()
                            .path("icons/folder-plus.svg")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(pal.text_dimmed),
                    )
                    .child(locale.text("home_add_workspace")),
            );
        } else {
            let danger_color = cx.theme().danger;
            for (ws_ix, ws_str) in ws_list.into_iter().enumerate() {
                let ws_path = PathBuf::from(&ws_str);
                let ws_name = ws_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| ws_str.clone());
                let is_active_ws = self
                    .folder_root
                    .as_ref()
                    .is_some_and(|r| r.to_string_lossy().eq_ignore_ascii_case(&ws_str));
                let is_at_root = is_active_ws
                    && self.home.tab == HomeTab::AllDocs
                    && self
                        .home.browse_dir
                        .as_ref()
                        .is_none_or(|b| sidebar::same_path(b, &ws_path));
                let switch_target = ws_path.clone();
                let ctx_ws_path = ws_path.clone();
                let ctx_ws_key = ws_str.clone();
                let remove_key = ws_str.clone();
                let remove_tip = locale.text("home_remove_workspace");

                workspace_nav = workspace_nav.child(
                    h_flex()
                        .id(("home-side-ws", ws_ix))
                        .w_full()
                        .h(px(32.))
                        .pl(px(10.))
                        .pr(px(4.))
                        .rounded(px(7.))
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .font_weight(if is_at_root {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_at_root { pal.text } else { pal.text_muted })
                        .when(is_at_root, |d| d.bg(pal.active_bg))
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.switch_workspace(switch_target.clone(), cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let entries = this.home_workspace_menu(
                                    ctx_ws_path.clone(),
                                    ctx_ws_key.clone(),
                                    cx,
                                );
                                this.open_context_menu(
                                    menu_key("home-ws", ws_ix as u64),
                                    ev.position,
                                    entries,
                                    cx,
                                );
                            }),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    Icon::default()
                                        .path("icons/folder.svg")
                                        .size(px(14.))
                                        .flex_shrink_0()
                                        .text_color(if is_active_ws {
                                            pal.accent
                                        } else {
                                            pal.text_muted
                                        }),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(ws_name)),
                        )
                        .child(
                            tool_tip(
                                div()
                                    .id(("home-ws-rm", ws_ix))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(22.))
                                    .h(px(22.))
                                    .rounded(px(5.))
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .text_color(pal.text_dimmed)
                                    .hover(move |s| {
                                        s.bg(danger_color.opacity(0.12)).text_color(danger_color)
                                    })
                                    .child(lucide_icon("icons/x.svg").size(px(12.5))),
                                remove_tip,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.remove_workspace(&remove_key, window, cx);
                            })),
                        ),
                );

                if is_active_ws {
                    for (ix, folder) in self.home.snapshot.root_folders.iter().enumerate() {
                        let target = folder.path.clone();
                        let ctx_sub = folder.path.clone();
                        let is_cur = self.home.tab == HomeTab::AllDocs
                            && self
                                .home
                                .browse_dir
                                .as_deref()
                                .is_some_and(|b| sidebar::path_within(b, &folder.path));
                        workspace_nav = workspace_nav.child(
                            h_flex()
                                .id(("home-side-sub", ix))
                                .w_full()
                                .h(px(30.))
                                .pl(px(24.))
                                .pr(px(10.))
                                .rounded(px(7.))
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(if is_cur { pal.text } else { pal.text_muted })
                                .when(is_cur, |d| d.bg(pal.active_bg))
                                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.home.select_tab(HomeTab::AllDocs);
                                    this.home.browse_dir = Some(target.clone());
                                    this.refresh_home_data(cx);
                                    cx.notify();
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let entries = this.tree_entry_menu(ctx_sub.clone(), true, cx);
                                        this.open_context_menu(
                                            menu_key("home-sub", ix as u64),
                                            ev.position,
                                            entries,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(7.))
                                        .min_w_0()
                                        .child(
                                            Icon::default()
                                                .path("icons/folder.svg")
                                                .size(px(13.))
                                                .flex_shrink_0()
                                                .text_color(pal.text_dimmed),
                                        )
                                        .child(div().truncate().child(folder.name.clone())),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(pal.text_dimmed)
                                        .child(folder.doc_count.to_string()),
                                ),
                        );
                    }
                }
            }
        }

        let current_doc_title = self.document_title(locale);
        let left_rail = v_flex()
            .id("home-nav-rail")
            .flex_none()
            .w(px(232.))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.sidebar_bg)
            .border_1()
            .border_color(pal.panel_border)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_color(pal.accent)
            })
            .child(
                v_flex()
                    .p(px(12.))
                    .gap(px(8.))
                    .child(
                        action_button("home-new-doc")
                            .primary()
                            .w_full()
                            .icon(lucide_icon("icons/file-plus.svg"))
                            .label(locale.text("home_new_doc"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_file_immediate(window, cx);
                            })),
                    )
                    .child(
                        action_button("home-open-doc")
                            .outline()
                            .w_full()
                            .icon(lucide_icon("icons/folder-open.svg"))
                            .label(locale.text("home_open_doc"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_file_dialog(window, cx);
                            })),
                    ),
            )
            .child({
                let active_tab_ix = match self.home.tab {
                    HomeTab::AllDocs => 0usize,
                    HomeTab::Recent => 1usize,
                };
                // 主页「全部文档 / 最近打开」Traveling Lens 滑动选区胶囊
                let lens_y = motion::spring_px(
                    "home-tab-lens-y",
                    active_tab_ix as f32 * motion::lens_pitch(34.0, 2.0, window),
                    motion::LENS_SPRING,
                    window,
                    cx,
                );
                div().px(px(10.)).pb(px(10.)).child(
                    v_flex()
                        .relative()
                        .w_full()
                        .gap(px(2.))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(lens_y))
                                .h(px(34.))
                                .rounded(px(8.))
                                .bg(pal.active_bg)
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(2.))
                                        .top(px(9.))
                                        .w(px(3.))
                                        .h(px(16.))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        )
                        .child(nav_item(
                            "home-tab-all",
                            "icons/file-text.svg",
                            locale.text("home_tab_all"),
                            self.home.snapshot.docs.len(),
                            self.home.tab == HomeTab::AllDocs,
                            HomeTab::AllDocs,
                            cx,
                        ))
                        .child(nav_item(
                            "home-tab-recent",
                            "icons/clock.svg",
                            locale.text("home_tab_recent"),
                            self.home.snapshot.recent_docs.len(),
                            self.home.tab == HomeTab::Recent,
                            HomeTab::Recent,
                            cx,
                        )),
                )
            })
            .child(Separator::horizontal().mx(px(12.)))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(6.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_dimmed)
                            .child(locale.text("home_workspace_heading")),
                    )
                    .child(
                        Button::new("home-open-folder")
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(lucide_icon("icons/folder-open.svg"))
                            .tooltip(locale.text("open_folder"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_folder_dialog(window, cx);
                            })),
                    ),
            )
            .child(workspace_nav.overflow_y_scrollbar())
            .when(has_active_doc, |d| {
                d.child(self.render_resume_doc_card(pal, locale, current_doc_title, cx))
            })
            .child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(pal.subtle_border)
                    .child(
                        h_flex()
                            .id("home-open-settings")
                            .w_full()
                            .h(px(34.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(pal.text_muted)
                            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings_page(None, window, cx);
                            }))
                            .child(
                                Icon::default()
                                    .path("icons/settings.svg")
                                    .size(px(15.))
                                    .flex_shrink_0()
                                    .text_color(pal.text_muted),
                            )
                            .child(div().truncate().child(locale.text("settings_title"))),
                    ),
            );

        left_rail.into_any_element()
    }

    fn render_resume_doc_card(
        &self,
        pal: Palette,
        locale: Locale,
        current_doc_title: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .p(px(10.))
            .border_t_1()
            .border_color(pal.subtle_border)
            .child(
                h_flex()
                    .id("home-back-editor")
                    .w_full()
                    .items_center()
                    .gap(px(9.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(9.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(pal.accent))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_home_page(false, window, cx);
                    }))
                    .child(
                        Icon::default()
                            .path("icons/pen-line.svg")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(pal.accent),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(pal.text_dimmed)
                                    .child(locale.text("home_resume_doc")),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(current_doc_title),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_settings_nav_rail(
        &self,
        pal: Palette,
        locale: Locale,
        has_active_doc: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nav_row = |id: &'static str,
                       icon_path: &'static str,
                       label: &'static str,
                       page: SettingsPage,
                       cx: &mut Context<Self>| {
            let active = self.home.settings_page == page;
            h_flex()
                .id(id)
                .w_full()
                .h(px(34.))
                .px(px(10.))
                .rounded(px(8.))
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .text_size(px(13.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { pal.text } else { pal.text_muted })
                .when(!active, |d| {
                    d.hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.home.switch_settings_page(page) {
                        this.home.reset_settings_scroll();
                        cx.notify();
                    }
                }))
                .child(
                    Icon::default()
                        .path(icon_path)
                        .size(px(15.))
                        .flex_shrink_0()
                        .text_color(if active { pal.accent } else { pal.text_muted }),
                )
                .child(div().truncate().child(label))
                .test_support()
        };

        let active_page_ix = match self.home.settings_page {
            SettingsPage::General => 0usize,
            SettingsPage::Editor => 1usize,
            SettingsPage::Image => 2usize,
            SettingsPage::Agent => 3usize,
            SettingsPage::Shortcuts => 4usize,
            SettingsPage::Storage => 5usize,
            SettingsPage::About => 6usize,
        };
        // 设置分类左侧导航 Traveling Lens 滑动选区胶囊
        let settings_lens_y = motion::spring_px(
            "settings-nav-lens-y",
            active_page_ix as f32 * motion::lens_pitch(34.0, 2.0, window),
            motion::LENS_SPRING,
            window,
            cx,
        );

        let current_doc_title = self.document_title(locale);
        v_flex()
            .id("home-settings-rail")
            .flex_none()
            .w(px(232.))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.sidebar_bg)
            .border_1()
            .border_color(pal.panel_border)
            .child(
                div().px(px(10.)).pt(px(12.)).pb(px(6.)).child(
                    h_flex()
                        .id("settings-back-home")
                        .w_full()
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_settings_page(cx);
                        }))
                        .child(
                            Icon::default()
                                .path("icons/arrow-left.svg")
                                .size(px(14.5))
                                .flex_shrink_0()
                                .text_color(pal.text_muted),
                        )
                        .child(locale.text("settings_back")),
                ),
            )
            .child(Separator::horizontal().mx(px(12.)))
            .child(
                div()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_dimmed)
                    .child(locale.text("settings_title")),
            )
            .child(
                div().flex_1().min_h_0().px(px(10.)).child(
                    v_flex()
                        .relative()
                        .w_full()
                        .gap(px(2.))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(settings_lens_y))
                                .h(px(34.))
                                .rounded(px(8.))
                                .bg(pal.active_bg)
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(2.))
                                        .top(px(9.))
                                        .w(px(3.))
                                        .h(px(16.))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        )
                        .child(nav_row(
                            "settings-nav-general",
                            "icons/sliders-horizontal.svg",
                            locale.text("settings_nav_general"),
                            SettingsPage::General,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-editor",
                            "icons/pen-line.svg",
                            locale.text("settings_nav_editor"),
                            SettingsPage::Editor,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-image",
                            "icons/image.svg",
                            locale.text("settings_nav_image"),
                            SettingsPage::Image,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-agent",
                            "icons/sparkles.svg",
                            locale.text("settings_nav_agent"),
                            SettingsPage::Agent,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-shortcuts",
                            "icons/keyboard.svg",
                            locale.text("menu_shortcuts"),
                            SettingsPage::Shortcuts,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-storage",
                            "icons/hard-drive.svg",
                            locale.text("settings_nav_storage"),
                            SettingsPage::Storage,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-about",
                            "icons/info.svg",
                            locale.text("settings_nav_about"),
                            SettingsPage::About,
                            cx,
                        )),
                ),
            )
            .when(has_active_doc, |d| {
                d.child(self.render_resume_doc_card(pal, locale, current_doc_title, cx))
            })
            .into_any_element()
    }
}
