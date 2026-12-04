//! 主页软件设置内容视图（常规与外观、编辑器、存储与系统、关于与版本更新检查）。

use std::cmp::Ordering;
use std::sync::{Arc, OnceLock};

use gpui_kit::{BoxShadow, Div, RenderImage};

use super::super::*;

const PROJECT_HOMEPAGE_URL: &str = "https://github.com/AlphaBrock/Plume";
const PROJECT_HOMEPAGE_LABEL: &str = "github.com/AlphaBrock/Plume";
const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/AlphaBrock/Plume/releases/latest";
const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/AlphaBrock/Plume/releases";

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

fn segment_btn(id: &'static str, label: &'static str, active: bool, pal: Palette) -> Button {
    Button::new(id)
        .ghost()
        .compact()
        .h(px(30.))
        .px(px(12.))
        .rounded(px(6.))
        .text_size(px(12.5))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .bg(if active {
            pal.card_surface
        } else {
            transparent_black()
        })
        .text_color(if active { pal.accent } else { pal.text_muted })
        .when(active, |b| b.border_1().border_color(pal.border))
        .label(label)
}

/// 比较三段语义化版本号（允许带 `v` / `V` 前缀及 `-beta` 等后缀，主版本段按数值比较）。
fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_semver(a)?.cmp(&parse_semver(b)?))
}

#[derive(serde::Deserialize)]
struct GitHubReleasePayload {
    tag_name: Option<String>,
    html_url: Option<String>,
}

fn parse_github_release_update(
    status: u16,
    body: &[u8],
    current_version: &str,
) -> UpdateCheckState {
    // 仓库尚未发布任何 Release 时 GitHub API 返回 404，按已是最新版本处理
    if status == 404 {
        return UpdateCheckState::UpToDate;
    }
    if !(200..300).contains(&status) {
        return UpdateCheckState::Failed(format!("HTTP {status}"));
    }
    let Ok(payload) = serde_json::from_slice::<GitHubReleasePayload>(body) else {
        return UpdateCheckState::Failed("invalid release metadata".into());
    };
    let Some(raw_tag) = payload.tag_name.filter(|t| !t.trim().is_empty()) else {
        return UpdateCheckState::UpToDate;
    };
    let latest_clean = raw_tag.trim().trim_start_matches(['v', 'V']).to_string();
    match compare_semver(&latest_clean, current_version) {
        Some(Ordering::Greater) => UpdateCheckState::Available {
            version: latest_clean,
            url: payload
                .html_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| GITHUB_RELEASES_PAGE_URL.to_string()),
        },
        _ => UpdateCheckState::UpToDate,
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
            SettingsPage::Storage => locale.text("settings_nav_storage"),
            SettingsPage::About => locale.text("settings_nav_about"),
        };

        let body: AnyElement = match self.settings_page {
            SettingsPage::General => {
                self.render_settings_general(pal, locale, card_shadow, window, cx)
            }
            SettingsPage::Editor => self.render_settings_editor(pal, locale, card_shadow, cx),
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
        let theme_control = h_flex()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(pal.muted_surface)
            .child(
                segment_btn(
                    "set-theme-sys",
                    locale.text("theme_system"),
                    theme_mode == storage::ThemePreference::System,
                    pal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.prefs.theme_mode = storage::ThemePreference::System;
                    storage::save_prefs(&this.prefs);
                    crate::apply_theme_preference(storage::ThemePreference::System, cx);
                    cx.notify();
                })),
            )
            .child(
                segment_btn(
                    "set-theme-light",
                    locale.text("theme_light"),
                    theme_mode == storage::ThemePreference::Light,
                    pal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.prefs.theme_mode = storage::ThemePreference::Light;
                    storage::save_prefs(&this.prefs);
                    crate::apply_theme_preference(storage::ThemePreference::Light, cx);
                    cx.notify();
                })),
            )
            .child(
                segment_btn(
                    "set-theme-dark",
                    locale.text("theme_dark"),
                    theme_mode == storage::ThemePreference::Dark,
                    pal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.prefs.theme_mode = storage::ThemePreference::Dark;
                    storage::save_prefs(&this.prefs);
                    crate::apply_theme_preference(storage::ThemePreference::Dark, cx);
                    cx.notify();
                })),
            )
            .into_any_element();

        let lang_control = h_flex()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(pal.muted_surface)
            .child(
                segment_btn("set-lang-zh", "中文", locale == Locale::Chinese, pal).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.prefs.language = Some("zh_CN".into());
                        storage::save_prefs(&this.prefs);
                        crate::apply_locale(Locale::Chinese, cx);
                        cx.notify();
                    }),
                ),
            )
            .child(
                segment_btn("set-lang-en", "English", locale == Locale::English, pal).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.prefs.language = Some("en_US".into());
                        storage::save_prefs(&this.prefs);
                        crate::apply_locale(Locale::English, cx);
                        cx.notify();
                    }),
                ),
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

        let scale_btn = |id: &'static str,
                         label: &'static str,
                         pref: storage::UiScalePreference,
                         cx: &mut Context<Self>| {
            segment_btn(id, label, ui_scale == pref, pal).on_click(cx.listener(
                move |this, _, _, cx| {
                    if this.prefs.ui_scale != pref {
                        this.prefs.ui_scale = pref;
                        storage::save_prefs(&this.prefs);
                        crate::apply_ui_scale_preference(pref, cx);
                        cx.notify();
                    }
                },
            ))
        };

        let scale_control = h_flex()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(pal.muted_surface)
            .child(scale_btn(
                "set-scale-auto",
                locale.text("settings_scale_auto"),
                storage::UiScalePreference::Auto,
                cx,
            ))
            .child(scale_btn(
                "set-scale-sys",
                locale.text("settings_scale_system"),
                storage::UiScalePreference::System,
                cx,
            ))
            .child(scale_btn(
                "set-scale-90",
                "90%",
                storage::UiScalePreference::Compact90,
                cx,
            ))
            .child(scale_btn(
                "set-scale-80",
                "80%",
                storage::UiScalePreference::Compact80,
                cx,
            ))
            .child(scale_btn(
                "set-scale-110",
                "110%",
                storage::UiScalePreference::Large110,
                cx,
            ))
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

        let shortcuts_group = settings_group(
            locale.text("settings_group_shortcuts"),
            vec![settings_row(
                locale.text("menu_shortcuts").to_string(),
                Some(locale.text("settings_shortcuts_desc").to_string()),
                action_button("set-open-shortcuts")
                    .outline()
                    .icon(lucide_icon("icons/keyboard.svg"))
                    .label(locale.text("settings_open_shortcuts"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_shortcuts_open(true, window, cx);
                    }))
                    .into_any_element(),
                pal,
            )],
            pal,
            card_shadow,
        );

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(typography_group)
            .child(writing_group)
            .child(shortcuts_group)
            .into_any_element()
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

    fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update_check, UpdateCheckState::Checking) {
            return;
        }
        self.update_check = UpdateCheckState::Checking;
        cx.notify();

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        cx.spawn(async move |weak, cx| {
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
            let _ = weak.update(cx, |this, cx| {
                this.update_check = result;
                cx.notify();
            });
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

        // 卡片 1：版本更新检查（已对接 GitHub Releases API，支持后续发布自动检测）
        let (update_title, update_desc, update_control) = match &self.update_check {
            UpdateCheckState::Idle => (
                locale.format("settings_update_idle", "version", &version),
                Some(locale.text("settings_update_idle_desc").to_string()),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.check_for_updates(cx);
                    }))
                    .into_any_element(),
            ),
            UpdateCheckState::Checking => (
                locale.text("settings_update_checking").to_string(),
                None,
                action_button("set-check-update")
                    .outline()
                    .disabled(true)
                    .label(locale.text("settings_check_update"))
                    .into_any_element(),
            ),
            UpdateCheckState::UpToDate => (
                locale.text("settings_update_up_to_date").to_string(),
                Some(locale.format("settings_update_up_to_date_desc", "version", &version)),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.check_for_updates(cx);
                    }))
                    .into_any_element(),
            ),
            UpdateCheckState::Available { version: next_ver, url } => {
                let dl_url = url.clone();
                (
                    locale.format("settings_update_available", "version", next_ver),
                    Some(locale.text("settings_update_available_desc").to_string()),
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            action_button("set-download-update")
                                .primary()
                                .label(locale.text("settings_download_update"))
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&dl_url);
                                }),
                        )
                        .child(
                            action_button("set-check-update")
                                .outline()
                                .label(locale.text("settings_check_update"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.check_for_updates(cx);
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdateCheckState::Failed(err) => (
                locale.text("settings_update_failed").to_string(),
                Some(err.clone()),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.check_for_updates(cx);
                    }))
                    .into_any_element(),
            ),
        };

        let update_card = standalone_card(
            settings_row(update_title, update_desc, update_control, pal),
            pal,
            card_shadow,
        );

        // 卡片 2：当前版本说明（v0.3.1）
        let release_notes_card = standalone_card(
            settings_row(
                locale.text("settings_release_notes_title").to_string(),
                Some(locale.format("settings_release_notes_desc", "version", &version)),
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
            UpdateCheckState::Available {
                version: "0.4.0".into(),
                url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0".into(),
            }
        );
        let same = br#"{"tag_name":"v0.3.1","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.3.1"}"#;
        assert_eq!(
            parse_github_release_update(200, same, "0.3.1"),
            UpdateCheckState::UpToDate
        );
    }
}
