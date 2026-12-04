//! 主页软件设置内容视图（常规与外观、编辑器、存储与系统、关于与版本更新检查）。

use std::sync::{Arc, OnceLock};

use gpui_kit::{BoxShadow, Div, RenderImage};

use super::super::*;
use crate::platform::updater::{
    GITHUB_RELEASES_API_URL, ReleaseCheckOutcome, ReleaseUpdateInfo, parse_github_release,
};

const PROJECT_HOMEPAGE_URL: &str = "https://github.com/AlphaBrock/Plume";
const PROJECT_HOMEPAGE_LABEL: &str = "github.com/AlphaBrock/Plume";

fn app_logo_image() -> Option<Arc<RenderImage>> {
    static LOGO: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    LOGO.get_or_init(|| {
        image_cache::rasterize_svg_bytes(include_bytes!("../../../icon.svg"), 72.0, 2.0)
            .ok()
            .map(|(img, _, _)| img.render_image)
    })
    .clone()
}

fn settings_group(
    title: &'static str,
    rows: Vec<AnyElement>,
    pal: Palette,
    card_shadow: &[BoxShadow],
) -> AnyElement {
    let mut card = v_flex()
        .w_full()
        .rounded(px(12.))
        .bg(pal.card_surface)
        .border_1()
        .border_color(pal.border)
        .shadow(card_shadow.to_vec())
        .overflow_hidden();

    for (ix, row) in rows.into_iter().enumerate() {
        if ix > 0 {
            card = card.child(Separator::horizontal());
        }
        card = card.child(row);
    }

    v_flex()
        .w_full()
        .gap(px(8.))
        .child(
            div()
                .px(px(4.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_muted)
                .child(title),
        )
        .child(card)
        .into_any_element()
}

fn standalone_card(
    row: AnyElement,
    pal: Palette,
    card_shadow: &[BoxShadow],
) -> AnyElement {
    v_flex()
        .w_full()
        .rounded(px(14.))
        .bg(pal.card_surface)
        .border_1()
        .border_color(pal.border)
        .shadow(card_shadow.to_vec())
        .overflow_hidden()
        .child(row)
        .into_any_element()
}

fn settings_row(
    title: String,
    desc: Option<String>,
    control: AnyElement,
    pal: Palette,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(18.))
        .px(px(20.))
        .py(px(15.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text)
                        .child(title),
                )
                .when_some(desc, |d, text| {
                    d.child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(pal.text_muted)
                            .child(text),
                    )
                }),
        )
        .child(div().flex_shrink_0().child(control))
        .into_any_element()
}

fn settings_dropdown_trigger(
    id: &'static str,
    current_label: &'static str,
    open: bool,
    pal: Palette,
) -> gpui_kit::Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(34.))
        .min_w(px(152.))
        .px(px(12.))
        .gap(px(10.))
        .items_center()
        .justify_between()
        .rounded(px(7.))
        .bg(pal.paper_bg)
        .border_1()
        .border_color(if open { pal.accent } else { pal.border })
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(pal.text)
        .hover(move |s| s.border_color(pal.accent.opacity(0.75)))
        .child(div().flex_1().min_w_0().truncate().child(current_label))
        .child(
            Icon::default()
                .path("icons/chevron-down.svg")
                .size(px(14.))
                .flex_shrink_0()
                .text_color(pal.text_muted),
        )
}

fn parse_github_release_update(
    status: u16,
    body: &[u8],
    current_version: &str,
) -> UpdateCheckState {
    match parse_github_release(status, body, current_version) {
        ReleaseCheckOutcome::UpToDate => UpdateCheckState::UpToDate,
        ReleaseCheckOutcome::Available(info) => UpdateCheckState::Available(info),
        ReleaseCheckOutcome::Failed(err) => UpdateCheckState::Failed(err),
    }
}

impl MarkdownWorkspace {
    pub(super) fn render_settings_content(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let heading = match self.settings_page {
            SettingsPage::General => locale.text("settings_nav_general"),
            SettingsPage::Editor => locale.text("settings_nav_editor"),
            SettingsPage::Shortcuts => locale.text("menu_shortcuts"),
            SettingsPage::Storage => locale.text("settings_nav_storage"),
            SettingsPage::About => locale.text("settings_nav_about"),
        };

        let body: AnyElement = match self.settings_page {
            SettingsPage::General => {
                self.render_settings_general(pal, locale, card_shadow, window, cx)
            }
            SettingsPage::Editor => self.render_settings_editor(pal, locale, card_shadow, cx),
            SettingsPage::Shortcuts => self.render_settings_shortcuts(pal, locale, card_shadow, cx),
            SettingsPage::Storage => self.render_settings_storage(pal, locale, card_shadow, cx),
            SettingsPage::About => self.render_settings_about(pal, locale, card_shadow, cx),
        };

        v_flex()
            .w_full()
            .items_center()
            .px(px(36.))
            .py(px(32.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .gap(px(22.))
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text)
                            .child(heading),
                    )
                    .child(body),
            )
    }

    fn render_settings_general(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme_mode = self.prefs.theme_mode;
        let theme_label = match theme_mode {
            storage::ThemePreference::System => locale.text("theme_system"),
            storage::ThemePreference::Light => locale.text("theme_light"),
            storage::ThemePreference::Dark => locale.text("theme_dark"),
        };
        let theme_key = menu_key("settings-dd-theme", 0);
        let theme_control = self
            .menu_trigger(
                theme_key,
                settings_dropdown_trigger(
                    "set-theme-dropdown",
                    theme_label,
                    self.app_menu_key() == Some(theme_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.theme_mode;
                    let entries = vec![
                        MenuEntry::item(loc.text("theme_system"), |this, window, cx| {
                            this.prefs.theme_mode = storage::ThemePreference::System;
                            storage::save_prefs(&this.prefs);
                            crate::apply_theme_preference(
                                storage::ThemePreference::System,
                                Some(window),
                                cx,
                            );
                        })
                        .checked(cur == storage::ThemePreference::System),
                        MenuEntry::item(loc.text("theme_light"), |this, window, cx| {
                            this.prefs.theme_mode = storage::ThemePreference::Light;
                            storage::save_prefs(&this.prefs);
                            crate::apply_theme_preference(
                                storage::ThemePreference::Light,
                                Some(window),
                                cx,
                            );
                        })
                        .checked(cur == storage::ThemePreference::Light),
                        MenuEntry::item(loc.text("theme_dark"), |this, window, cx| {
                            this.prefs.theme_mode = storage::ThemePreference::Dark;
                            storage::save_prefs(&this.prefs);
                            crate::apply_theme_preference(
                                storage::ThemePreference::Dark,
                                Some(window),
                                cx,
                            );
                        })
                        .checked(cur == storage::ThemePreference::Dark),
                    ];
                    this.toggle_trigger_menu(theme_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let lang_label = match locale {
            Locale::Chinese => "中文",
            Locale::English => "English",
        };
        let lang_key = menu_key("settings-dd-lang", 0);
        let lang_control = self
            .menu_trigger(
                lang_key,
                settings_dropdown_trigger(
                    "set-lang-dropdown",
                    lang_label,
                    self.app_menu_key() == Some(lang_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let cur = Self::locale(cx);
                    let entries = vec![
                        MenuEntry::item("中文", |this, window, cx| {
                            this.prefs.language = Some("zh_CN".into());
                            storage::save_prefs(&this.prefs);
                            crate::apply_locale(Locale::Chinese, Some(window), cx);
                        })
                        .checked(cur == Locale::Chinese),
                        MenuEntry::item("English", |this, window, cx| {
                            this.prefs.language = Some("en_US".into());
                            storage::save_prefs(&this.prefs);
                            crate::apply_locale(Locale::English, Some(window), cx);
                        })
                        .checked(cur == Locale::English),
                    ];
                    this.toggle_trigger_menu(lang_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let ui_scale = self.prefs.ui_scale;
        #[cfg(windows)]
        let os_scale = platform::window_os_scale_factor(window);
        #[cfg(not(windows))]
        let os_scale = window.scale_factor();
        let eff_scale = ui_scale.effective_scale(os_scale);
        let os_pct = (os_scale * 100.0).round() as u32;
        let eff_pct = (eff_scale * 100.0).round() as u32;
        let scale_desc = locale
            .format("settings_ui_scale_desc", "os", &os_pct)
            .replace("{eff}", &eff_pct.to_string());

        let scale_label = match ui_scale {
            storage::UiScalePreference::Auto => locale.text("settings_scale_auto"),
            storage::UiScalePreference::System => locale.text("settings_scale_system"),
            storage::UiScalePreference::Compact90 => "90%",
            storage::UiScalePreference::Compact80 => "80%",
            storage::UiScalePreference::Large110 => "110%",
        };
        let scale_key = menu_key("settings-dd-scale", 0);
        let scale_control = self
            .menu_trigger(
                scale_key,
                settings_dropdown_trigger(
                    "set-scale-dropdown",
                    scale_label,
                    self.app_menu_key() == Some(scale_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.ui_scale;
                    let scale_opt = |label: &'static str, pref: storage::UiScalePreference| {
                        MenuEntry::item(label, move |this, window, cx| {
                            if this.prefs.ui_scale != pref {
                                this.prefs.ui_scale = pref;
                                storage::save_prefs(&this.prefs);
                                crate::apply_ui_scale_preference(pref, Some(window), cx);
                            }
                        })
                        .checked(cur == pref)
                    };
                    let entries = vec![
                        scale_opt(loc.text("settings_scale_auto"), storage::UiScalePreference::Auto),
                        scale_opt(loc.text("settings_scale_system"), storage::UiScalePreference::System),
                        scale_opt("90%", storage::UiScalePreference::Compact90),
                        scale_opt("80%", storage::UiScalePreference::Compact80),
                        scale_opt("110%", storage::UiScalePreference::Large110),
                    ];
                    this.toggle_trigger_menu(scale_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(settings_group(
                locale.text("settings_group_appearance"),
                vec![
                    settings_row(
                        locale.text("menu_theme").to_string(),
                        Some(locale.text("settings_theme_desc").to_string()),
                        theme_control,
                        pal,
                    ),
                    settings_row(
                        locale.text("menu_language").to_string(),
                        Some(locale.text("settings_language_desc").to_string()),
                        lang_control,
                        pal,
                    ),
                    settings_row(
                        locale.text("settings_ui_scale").to_string(),
                        Some(scale_desc),
                        scale_control,
                        pal,
                    ),
                ],
                pal,
                card_shadow,
            ))
            .into_any_element()
    }

    fn render_settings_editor(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let font_size = self.font_size();
        let is_default_font = (font_size - plugins_md::BODY_FONT_SIZE).abs() < 0.05;

        let font_control = h_flex()
            .items_center()
            .gap(px(8.))
            .when(!is_default_font, |d| {
                d.child(
                    action_button("set-font-reset")
                        .ghost()
                        .px(px(12.))
                        .label(locale.text("settings_font_reset"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.prefs.font_size = plugins_md::BODY_FONT_SIZE;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .items_center()
                    .h(px(34.))
                    .gap(px(2.))
                    .px(px(3.))
                    .rounded(px(8.))
                    .bg(pal.muted_surface)
                    .child(
                        Button::new("set-font-dec")
                            .ghost()
                            .compact()
                            .size(px(28.))
                            .icon(lucide_icon("icons/minus.svg"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.prefs.font_size = (this.font_size() - 0.5).clamp(13.0, 20.0);
                                storage::save_prefs(&this.prefs);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(56.))
                            .text_center()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text)
                            .child(format!("{font_size:.1} px")),
                    )
                    .child(
                        Button::new("set-font-inc")
                            .ghost()
                            .compact()
                            .size(px(28.))
                            .icon(lucide_icon("icons/plus.svg"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.prefs.font_size = (this.font_size() + 0.5).clamp(13.0, 20.0);
                                storage::save_prefs(&this.prefs);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element();

        let typography_group = settings_group(
            locale.text("settings_group_typography"),
            vec![
                settings_row(
                    locale.text("reader_font_size").to_string(),
                    Some(locale.text("settings_font_size_desc").to_string()),
                    font_control,
                    pal,
                ),
                settings_row(
                    locale.text("reader_wide_paper").to_string(),
                    Some(locale.text("settings_wide_paper_desc").to_string()),
                    Switch::new("set-wide-paper")
                        .small()
                        .checked(self.prefs.wide_paper)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.wide_paper = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("menu_format_bar").to_string(),
                    Some(locale.text("settings_format_bar_desc").to_string()),
                    Switch::new("set-format-bar")
                        .small()
                        .checked(self.prefs.format_bar_open)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_format_bar_open(*checked, cx);
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        let writing_group = settings_group(
            locale.text("settings_group_writing"),
            vec![
                settings_row(
                    locale.text("reader_focus_mode").to_string(),
                    Some(locale.text("settings_focus_mode_desc").to_string()),
                    Switch::new("set-focus-mode")
                        .small()
                        .checked(self.prefs.focus_mode)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.focus_mode = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("reader_typewriter_mode").to_string(),
                    Some(locale.text("settings_typewriter_desc").to_string()),
                    Switch::new("set-typewriter-mode")
                        .small()
                        .checked(self.prefs.typewriter_mode)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.typewriter_mode = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(typography_group)
            .child(writing_group)
            .into_any_element()
    }

    fn render_settings_shortcuts(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use super::super::chrome::shortcuts_drawer::{render_key_combos, shortcut_sections};

        let query = self
            .shortcuts_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();

        let search_box = div()
            .w_full()
            .rounded(px(10.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.border)
            .px(px(6.))
            .py(px(2.))
            .shadow(card_shadow.to_vec())
            .child(
                Input::new(&self.shortcuts_filter_input)
                    .small()
                    .appearance(false)
                    .bordered(false)
                    .cleanable(true)
                    .prefix(
                        Icon::default()
                            .path("icons/search.svg")
                            .size(px(14.))
                            .text_color(pal.text_dimmed),
                    ),
            );

        let mut list = v_flex().w_full().gap(px(20.)).child(search_box);
        let mut shown_sections = 0usize;

        for section in shortcut_sections(locale) {
            let matched: Vec<_> = section
                .rows
                .into_iter()
                .filter(|row| row.matches(&query))
                .collect();
            if matched.is_empty() {
                continue;
            }
            shown_sections += 1;

            let rows: Vec<AnyElement> = matched
                .into_iter()
                .map(|item| {
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(16.))
                        .px(px(20.))
                        .py(px(12.))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(9.))
                                .when_some(item.icon, |d, icon_path| {
                                    d.child(
                                        Icon::default()
                                            .path(icon_path)
                                            .size(px(15.))
                                            .flex_shrink_0()
                                            .text_color(pal.text_muted),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(13.5))
                                        .text_color(pal.text)
                                        .child(item.label),
                                ),
                        )
                        .child(render_key_combos(item.combos, 280.0, pal))
                        .into_any_element()
                })
                .collect();

            list = list.child(settings_group(section.title, rows, pal, card_shadow));
        }

        if shown_sections == 0 {
            list = list.child(
                div()
                    .w_full()
                    .py(px(36.))
                    .text_center()
                    .text_size(px(13.))
                    .text_color(pal.text_dimmed)
                    .child(locale.text("shortcuts_no_match")),
            );
        }

        list.into_any_element()
    }

    fn render_settings_storage(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sections = v_flex().w_full().gap(px(20.));

        #[cfg(windows)]
        {
            let ctx_menu_on = platform::shell_integration::is_context_menu_registered();
            let file_assoc_on = platform::shell_integration::is_file_association_registered();

            sections = sections.child(settings_group(
                locale.text("settings_group_system"),
                vec![
                    settings_row(
                        locale.text("menu_context_menu").to_string(),
                        Some(locale.text("settings_context_menu_desc").to_string()),
                        Switch::new("set-ctx-menu")
                            .small()
                            .checked(ctx_menu_on)
                            .on_change(move |checked, window, cx| {
                                let loc = Self::locale(cx);
                                let res = if *checked {
                                    platform::shell_integration::current_exe_path().and_then(|exe| {
                                        platform::shell_integration::register_context_menu(&exe, loc)
                                    })
                                } else {
                                    platform::shell_integration::unregister_context_menu()
                                };
                                match res {
                                    Ok(()) => {
                                        let msg = if *checked {
                                            loc.text("context_menu_enabled_notice")
                                        } else {
                                            loc.text("context_menu_disabled_notice")
                                        };
                                        window.push_notification(Notification::success(msg), cx);
                                    }
                                    Err(err) => {
                                        let msg = loc.format("error_notice", "error", &err);
                                        window.push_notification(Notification::error(msg), cx);
                                    }
                                }
                                cx.refresh_windows();
                            })
                            .into_any_element(),
                        pal,
                    ),
                    settings_row(
                        locale.text("menu_file_assoc").to_string(),
                        Some(locale.text("settings_file_assoc_desc").to_string()),
                        Switch::new("set-file-assoc")
                            .small()
                            .checked(file_assoc_on)
                            .on_change(move |checked, window, cx| {
                                let loc = Self::locale(cx);
                                let res = if *checked {
                                    platform::shell_integration::current_exe_path().and_then(|exe| {
                                        platform::shell_integration::register_file_association(
                                            &exe, loc,
                                        )
                                    })
                                } else {
                                    platform::shell_integration::unregister_file_association()
                                };
                                match res {
                                    Ok(()) => {
                                        let msg = if *checked {
                                            loc.text("file_assoc_enabled_notice")
                                        } else {
                                            loc.text("file_assoc_disabled_notice")
                                        };
                                        window.push_notification(Notification::success(msg), cx);
                                    }
                                    Err(err) => {
                                        let msg = loc.format("error_notice", "error", &err);
                                        window.push_notification(Notification::error(msg), cx);
                                    }
                                }
                                cx.refresh_windows();
                            })
                            .into_any_element(),
                        pal,
                    ),
                    settings_row(
                        locale.text("menu_default_apps").to_string(),
                        Some(locale.text("settings_default_apps_desc").to_string()),
                        action_button("set-default-apps")
                            .outline()
                            .icon(lucide_icon("icons/external-link.svg"))
                            .label(locale.text("settings_open_system_settings"))
                            .on_click(move |_, _, cx| {
                                let loc = Self::locale(cx);
                                if let Ok(exe) = platform::shell_integration::current_exe_path() {
                                    let _ = platform::shell_integration::register_file_association(
                                        &exe, loc,
                                    );
                                }
                                platform::shell_integration::open_default_apps_settings();
                            })
                            .into_any_element(),
                        pal,
                    ),
                ],
                pal,
                card_shadow,
            ));
        }

        let open_dir_row = |id: &'static str,
                            title: &'static str,
                            path: Option<PathBuf>,
                            display_suffix: &str| {
            let desc = path.as_ref().map(|p| {
                if display_suffix.is_empty() {
                    p.display().to_string()
                } else {
                    format!("{}{display_suffix}", p.display())
                }
            });
            let open_path = path.clone();
            let btn = action_button(id)
                .outline()
                .disabled(open_path.is_none())
                .icon(lucide_icon("icons/folder-open.svg"))
                .label(locale.text("settings_open_folder"))
                .on_click(move |_, _, _| {
                    if let Some(p) = &open_path {
                        #[cfg(windows)]
                        platform::open_folder_in_explorer(p);
                        #[cfg(not(windows))]
                        let _ = p;
                    }
                })
                .into_any_element();
            settings_row(title.to_string(), desc, btn, pal)
        };

        let images_root = storage::media_library_root(storage::MediaKind::Image);
        let videos_root = storage::media_library_root(storage::MediaKind::Video);
        let app_data = storage::data_dir();

        sections = sections.child(settings_group(
            locale.text("settings_group_storage"),
            vec![
                open_dir_row(
                    "set-open-images",
                    locale.text("settings_media_images"),
                    images_root,
                    "\\YYYY\\MM\\DD",
                ),
                open_dir_row(
                    "set-open-videos",
                    locale.text("settings_media_videos"),
                    videos_root,
                    "\\YYYY\\MM\\DD",
                ),
                open_dir_row(
                    "set-open-appdata",
                    locale.text("settings_app_data"),
                    app_data,
                    "",
                ),
            ],
            pal,
            card_shadow,
        ));

        sections.into_any_element()
    }

    fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.update_check,
            UpdateCheckState::Checking
                | UpdateCheckState::Downloading { .. }
                | UpdateCheckState::Installing { .. }
        ) {
            return;
        }
        self.update_check = UpdateCheckState::Checking;
        cx.notify();

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        cx.spawn_in(window, async move |weak, cx| {
            let result = cx
                .background_spawn(async move {
                    #[cfg(windows)]
                    {
                        match platform::fetch_url_bytes(GITHUB_RELEASES_API_URL, "GET") {
                            Ok((status, _, body)) => {
                                parse_github_release_update(status, &body, &current_version)
                            }
                            Err(err) => UpdateCheckState::Failed(err.to_string()),
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = current_version;
                        UpdateCheckState::UpToDate
                    }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if let UpdateCheckState::Failed(ref err) = result {
                    let msg = Self::locale(cx).format("error_notice", "error", err);
                    window.push_notification(Notification::error(msg), cx);
                }
                this.update_check = result;
                cx.notify();
            });
        })
        .detach();
    }

    /// 方案 A 一键无感热更新：后台下载 + SHA-256 校验 + NTFS 原子换壳 + 全工作区热交接快照 + 命名管道握手切换。
    fn start_hot_update(
        &mut self,
        info: ReleaseUpdateInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.update_check,
            UpdateCheckState::Downloading { .. } | UpdateCheckState::Installing { .. }
        ) {
            return;
        }
        let Some(exe_url) = info.exe_asset_url.clone() else {
            cx.open_url(&info.html_url);
            return;
        };
        let version = info.version.clone();
        let expected_size = info.expected_size;
        let sha256_url = info.sha256_asset_url.clone();
        let exe_name = info.exe_asset_name.clone();

        self.update_check = UpdateCheckState::Downloading {
            version: version.clone(),
            downloaded: 0,
            total: expected_size,
        };
        cx.notify();

        let (prog_tx, mut prog_rx) = futures::channel::mpsc::unbounded::<(u64, Option<u64>)>();
        let version_prog = version.clone();
        cx.spawn_in(window, async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some((downloaded, total)) = prog_rx.next().await {
                let mut latest = (downloaded, total);
                while let Ok(next) = prog_rx.try_recv() {
                    latest = next;
                }
                let ok = weak
                    .update(cx, |this, cx| {
                        if matches!(this.update_check, UpdateCheckState::Downloading { .. }) {
                            this.update_check = UpdateCheckState::Downloading {
                                version: version_prog.clone(),
                                downloaded: latest.0,
                                total: latest.1.or(expected_size),
                            };
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(window, async move |weak, cx| {
            // 1. 后台线程下载新二进制与可选 SHA-256 摘要并执行完整性校验
            let download_res: Result<Vec<u8>, String> = cx
                .background_spawn(async move {
                    #[cfg(windows)]
                    {
                        const MAX_EXE_BYTES: usize = 128 * 1024 * 1024;
                        let mut last_sent = 0u64;
                        let (status, bytes) = platform::download_url_bytes_with_progress(
                            &exe_url,
                            MAX_EXE_BYTES,
                            |done, total| {
                                if done == 0
                                    || done.saturating_sub(last_sent) >= 128 * 1024
                                    || total.is_some_and(|t| done >= t)
                                {
                                    last_sent = done;
                                    let _ = prog_tx.unbounded_send((done, total));
                                }
                            },
                        )
                        .map_err(|e| e.to_string())?;
                        if !(200..300).contains(&status) {
                            return Err(format!("HTTP {status}"));
                        }
                        let expected_sha = if let Some(sha_url) = sha256_url.as_deref() {
                            match platform::fetch_url_bytes(sha_url, "GET") {
                                Ok((st, _, sha_bytes)) if (200..300).contains(&st) => {
                                    let text = String::from_utf8_lossy(&sha_bytes);
                                    platform::updater::parse_sha256_text(
                                        &text,
                                        exe_name.as_deref(),
                                    )
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        platform::updater::verify_downloaded_binary(
                            &bytes,
                            expected_sha.as_deref(),
                        )?;
                        Ok(bytes)
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (exe_url, sha256_url, exe_name, prog_tx);
                        Err("hot update is only supported on Windows".into())
                    }
                })
                .await;

            let exe_bytes = match download_res {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = weak.update_in(cx, |this, window, cx| {
                        let msg = Self::locale(cx).format("error_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                        this.update_check = UpdateCheckState::Failed(err);
                        cx.notify();
                    });
                    return;
                }
            };

            // 2. 切到 Installing 状态并在主线程捕获全工作区无损热交接快照（含所有未保存草稿）
            let snapshot = match weak.update_in(cx, |this, window, cx| {
                this.update_check = UpdateCheckState::Installing {
                    version: version.clone(),
                };
                cx.notify();
                storage::save_prefs(&this.prefs);
                this.capture_hot_handoff_snapshot(version.clone(), window, cx)
            }) {
                Ok(snap) => snap,
                Err(_) => return,
            };

            // 3. 后台线程执行：写入 staging 文件 → 写入快照 → NTFS 原子换壳 → 启动新进程 → 管道等待 READY
            let handoff_res: Result<(), String> = cx
                .background_spawn(async move {
                    let current_exe =
                        std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
                    let staged = platform::updater::staging_path_for(&current_exe);
                    std::fs::write(&staged, &exe_bytes)
                        .map_err(|e| format!("failed to write staged binary: {e}"))?;
                    let snap_path = platform::updater::save_handoff_snapshot(&snapshot)?;
                    let token = platform::updater::generate_handoff_token();

                    let mut guard = match platform::updater::SwapGuard::swap(&current_exe, &staged) {
                        Ok(g) => g,
                        Err(e) => {
                            let _ = std::fs::remove_file(&staged);
                            let _ = std::fs::remove_file(&snap_path);
                            return Err(e);
                        }
                    };

                    // 先启动命名管道监听，再拉起新进程，避免新进程首帧过快错过管道
                    let token_wait = token.clone();
                    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
                    std::thread::spawn(move || {
                        let ok = platform::updater::wait_for_handoff_ready(
                            &token_wait,
                            std::time::Duration::from_secs(12),
                        );
                        let _ = ready_tx.send(ok);
                    });
                    std::thread::sleep(std::time::Duration::from_millis(60));

                    if let Err(err) =
                        platform::updater::spawn_hot_handoff_process(&current_exe, &snap_path, &token)
                    {
                        guard.rollback();
                        let _ = std::fs::remove_file(&snap_path);
                        return Err(err);
                    }

                    let ready = ready_rx
                        .recv_timeout(std::time::Duration::from_secs(14))
                        .unwrap_or(false);
                    if ready {
                        guard.commit();
                        Ok(())
                    } else {
                        guard.rollback();
                        let _ = std::fs::remove_file(&snap_path);
                        Err("updated process did not acknowledge readiness; rolled back safely".into())
                    }
                })
                .await;

            match handoff_res {
                Ok(()) => {
                    let _ = weak.update(cx, |this, cx| {
                        this.hot_handoff_exiting = true;
                        cx.quit();
                    });
                }
                Err(err) => {
                    let _ = weak.update_in(cx, |this, window, cx| {
                        let msg = Self::locale(cx).format("error_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                        this.update_check = UpdateCheckState::Failed(err);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn open_release_notes_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let version = env!("CARGO_PKG_VERSION");
        let title = locale.format("settings_release_notes_dialog_title", "version", &version);
        let body = locale.text("settings_release_notes_body").to_string();
        let close_label = locale.text("settings_release_notes_close");

        window.open_dialog(cx, move |dialog, _, cx| {
            let pal = theme::palette(cx);
            let lines: Vec<String> = body.lines().map(str::to_string).collect();
            let mut list = v_flex().w_full().gap(px(8.)).py(px(4.));
            for line in lines {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(heading) = trimmed.strip_prefix("### ") {
                    list = list.child(
                        div()
                            .pt(px(6.))
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text)
                            .child(heading.to_string()),
                    );
                } else {
                    list = list.child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(pal.text_muted)
                            .child(trimmed.to_string()),
                    );
                }
            }

            dialog
                .centered()
                .w(px(520.))
                .title(title.clone())
                .child(
                    div()
                        .id("release-notes-scroll")
                        .max_h(px(380.))
                        .overflow_y_scroll()
                        .pr(px(6.))
                        .child(list),
                )
                .footer(
                    DialogFooter::new()
                        .font(theme::ui_font())
                        .w_full()
                        .justify_end()
                        .child(
                            action_button("dlg-release-notes-close")
                                .primary()
                                .label(close_label)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });
    }

    fn render_settings_about(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let version = env!("CARGO_PKG_VERSION");
        let logo_el = if let Some(render_img) = app_logo_image() {
            div()
                .size(px(72.))
                .rounded(px(16.))
                .overflow_hidden()
                .shadow(card_shadow.to_vec())
                .child(img(ImageSource::Render(render_img)).size(px(72.)))
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(72.))
                .rounded(px(16.))
                .bg(pal.accent)
                .shadow(card_shadow.to_vec())
                .child(
                    lucide_icon("icons/feather.svg")
                        .size(px(36.))
                        .text_color(gpui_kit::white()),
                )
                .into_any_element()
        };

        // 无背景卡片的极简居中 Hero（直接呈现在画布上）
        let hero = v_flex()
            .w_full()
            .items_center()
            .pt(px(8.))
            .pb(px(14.))
            .gap(px(8.))
            .child(logo_el)
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(21.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(pal.text)
                    .child("Plume"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(pal.text_muted)
                    .child(locale.format("settings_about_version", "version", &version)),
            )
            .child(
                div()
                    .text_center()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(pal.text_muted)
                    .child(locale.text("settings_about_tagline")),
            );

        // 卡片 1：版本更新检查与方案 A 一键热更新（已对接 GitHub Releases API）
        let mut progress_ratio: Option<f32> = None;
        let (update_title, update_control) = match &self.update_check {
            UpdateCheckState::Idle => (
                locale.format("settings_update_idle", "version", &version),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.check_for_updates(window, cx);
                    }))
                    .into_any_element(),
            ),
            UpdateCheckState::Checking => (
                locale.text("settings_update_checking").to_string(),
                action_button("set-check-update")
                    .outline()
                    .disabled(true)
                    .label(locale.text("settings_check_update"))
                    .into_any_element(),
            ),
            UpdateCheckState::UpToDate => (
                locale.text("settings_update_up_to_date").to_string(),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.check_for_updates(window, cx);
                    }))
                    .into_any_element(),
            ),
            UpdateCheckState::Available(info) => {
                let info_for_hot = info.clone();
                let html_url = info.html_url.clone();
                let supports_hot = info.exe_asset_url.is_some();
                (
                    locale.format("settings_update_available", "version", &info.version),
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(if supports_hot {
                            action_button("set-hot-update")
                                .primary()
                                .label(locale.text("settings_hot_update"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_hot_update(info_for_hot.clone(), window, cx);
                                }))
                        } else {
                            let dl_url = html_url.clone();
                            action_button("set-download-update")
                                .primary()
                                .label(locale.text("settings_download_update"))
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&dl_url);
                                })
                        })
                        .when(supports_hot, |row| {
                            let page_url = html_url.clone();
                            row.child(
                                action_button("set-release-page")
                                    .outline()
                                    .label(locale.text("settings_release_page"))
                                    .on_click(move |_, _, cx| {
                                        cx.open_url(&page_url);
                                    }),
                            )
                        })
                        .child(
                            action_button("set-check-update")
                                .outline()
                                .label(locale.text("settings_check_update"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.check_for_updates(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdateCheckState::Downloading {
                version: next_ver,
                downloaded,
                total,
            } => {
                let title = if let Some(t) = total.filter(|&n| n > 0) {
                    let ratio = (*downloaded as f32 / t as f32).clamp(0.0, 1.0);
                    progress_ratio = Some(ratio);
                    let pct = (ratio * 100.0).round() as u32;
                    locale
                        .format("settings_update_downloading", "version", next_ver)
                        .replace("{pct}", &pct.to_string())
                } else {
                    let mb = format!("{:.1}", *downloaded as f64 / (1024.0 * 1024.0));
                    locale
                        .format("settings_update_downloading_bytes", "version", next_ver)
                        .replace("{mb}", &mb)
                };
                (
                    title,
                    action_button("set-hot-update-busy")
                        .outline()
                        .disabled(true)
                        .label(locale.text("settings_hot_update"))
                        .into_any_element(),
                )
            }
            UpdateCheckState::Installing { version: next_ver } => {
                progress_ratio = Some(1.0);
                (
                    locale.format("settings_update_installing", "version", next_ver),
                    action_button("set-hot-update-install")
                        .outline()
                        .disabled(true)
                        .label(locale.text("settings_hot_update"))
                        .into_any_element(),
                )
            }
            UpdateCheckState::Failed(_) => (
                locale.text("settings_update_failed").to_string(),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.check_for_updates(window, cx);
                    }))
                    .into_any_element(),
            ),
        };

        let update_inner = v_flex()
            .w_full()
            .child(settings_row(update_title, None, update_control, pal))
            .when_some(progress_ratio, |d, ratio| {
                d.child(
                    div()
                        .w_full()
                        .px(px(20.))
                        .pb(px(14.))
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(pal.subtle_border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(ratio))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        ),
                )
            })
            .into_any_element();

        let update_card = standalone_card(update_inner, pal, card_shadow);

        // 卡片 2：当前版本说明（v0.3.1，单行简洁展示）
        let release_notes_card = standalone_card(
            settings_row(
                locale.text("settings_release_notes_title").to_string(),
                None,
                action_button("set-release-notes")
                    .outline()
                    .label(locale.text("settings_view_release_notes"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_release_notes_dialog(window, cx);
                    }))
                    .into_any_element(),
                pal,
            ),
            pal,
            card_shadow,
        );

        // 卡片 3：项目主页
        let homepage_card = standalone_card(
            settings_row(
                locale.text("settings_homepage_title").to_string(),
                Some(PROJECT_HOMEPAGE_LABEL.to_string()),
                action_button("set-open-homepage")
                    .outline()
                    .label(locale.text("settings_open_homepage"))
                    .on_click(|_, _, cx| {
                        cx.open_url(PROJECT_HOMEPAGE_URL);
                    })
                    .into_any_element(),
                pal,
            ),
            pal,
            card_shadow,
        );

        v_flex()
            .w_full()
            .gap(px(14.))
            .child(hero)
            .child(update_card)
            .child(release_notes_card)
            .child(homepage_card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;
    use crate::platform::updater::compare_semver;

    #[test]
    fn semver_comparison_handles_v_prefix_and_numeric_order() {
        assert_eq!(compare_semver("v0.3.2", "0.3.1"), Some(Ordering::Greater));
        assert_eq!(compare_semver("0.3.1", "v0.3.1"), Some(Ordering::Equal));
        assert_eq!(compare_semver("0.10.0", "0.3.1"), Some(Ordering::Greater));
        assert_eq!(compare_semver("0.3.0", "0.3.1"), Some(Ordering::Less));
        assert_eq!(compare_semver("1.0.0-rc.1", "0.9.9"), Some(Ordering::Greater));
    }

    #[test]
    fn github_release_parser_detects_newer_or_up_to_date_and_handles_404() {
        assert_eq!(
            parse_github_release_update(404, b"{}", "0.3.1"),
            UpdateCheckState::UpToDate
        );
        let newer = br#"{"tag_name":"v0.4.0","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0"}"#;
        assert_eq!(
            parse_github_release_update(200, newer, "0.3.1"),
            UpdateCheckState::Available(ReleaseUpdateInfo {
                version: "0.4.0".into(),
                html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0".into(),
                exe_asset_url: None,
                exe_asset_name: None,
                sha256_asset_url: None,
                expected_size: None,
            })
        );
        let same = br#"{"tag_name":"v0.3.1","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.3.1"}"#;
        assert_eq!(
            parse_github_release_update(200, same, "0.3.1"),
            UpdateCheckState::UpToDate
        );
    }
}
