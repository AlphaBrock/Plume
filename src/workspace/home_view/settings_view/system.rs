//! 设置页「系统」分组：右键菜单、文件关联等系统集成，以及各数据目录的入口。

use gpui_kit::BoxShadow;

use std::path::PathBuf;

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use gpui_kit::component::{Disableable, Sizable, WindowExt, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;

use crate::{platform, storage};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{action_button, lucide_icon};

use super::{settings_group, settings_row};

impl MarkdownWorkspace {
    pub(super) fn render_settings_storage(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sections = v_flex().w_full().gap(px(20.)).child(settings_group(
            locale.text("sync_title"),
            vec![settings_row(
                locale.text("settings_sync").to_string(),
                Some(locale.text("settings_sync_desc").to_string()),
                action_button("set-open-sync")
                    .outline()
                    .icon(lucide_icon("icons/folder-sync.svg"))
                    .label(locale.text("settings_sync_open"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_sync(None, window, cx)))
                    .into_any_element(),
                pal,
            )],
            pal,
            card_shadow,
        ));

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
}
