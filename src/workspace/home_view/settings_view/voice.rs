//! 设置页「语音输入」：离线识别语种、麦克风选择、文档上下文热词偏置，以及 `%LOCALAPPDATA%\Plume\models\asr\` 模型管理。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, BoxShadow, Context, IntoElement, ParentElement, Styled, TestSupportExt,
    div, px,
};

use crate::asr::models::{self, AsrLanguage, AsrModelId};
use crate::storage;
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::home_view::settings_view::{
    settings_dropdown_trigger, settings_group, settings_row,
};
use crate::workspace::substates::asr::AsrDownloadTarget;
use crate::workspace::types::{action_button, lucide_icon};

fn format_bytes(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

fn model_title(id: AsrModelId, locale: Locale) -> &'static str {
    match id {
        AsrModelId::SileroVad => locale.text("settings_asr_model_vad"),
        AsrModelId::Zh => locale.text("settings_asr_model_zh"),
        AsrModelId::EnRuUk => locale.text("settings_asr_model_en"),
    }
}

impl MarkdownWorkspace {
    pub(super) fn render_settings_voice(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(windows)]
        if self.asr.mic_devices.is_none() && !self.asr.mic_refreshing {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| this.refresh_mic_devices(cx));
            });
        }

        // ---- 分组 1：识别偏好 ----
        let lang_key = menu_key("settings-dd-asr-lang", 0);
        let cur_lang = self.prefs.asr_language;
        let lang_control = self
            .menu_trigger(
                lang_key,
                settings_dropdown_trigger(
                    "set-asr-lang-dropdown",
                    cur_lang.short_label(),
                    self.app_menu_key() == Some(lang_key),
                    pal,
                )
                .test_support()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let cur = this.prefs.asr_language;
                    let entries = AsrLanguage::ALL
                        .into_iter()
                        .map(|choice| {
                            MenuEntry::item(choice.short_label(), move |this, window, cx| {
                                this.set_asr_language(choice, false, window, cx);
                            })
                            .checked(cur == choice)
                        })
                        .collect();
                    this.toggle_trigger_menu(lang_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        #[cfg(windows)]
        let mic_control = {
            let mic_key = menu_key("settings-dd-asr-mic", 0);
            let cur_id = self.prefs.asr_device_id.clone();
            let cur_label = match (&cur_id, &self.asr.mic_devices) {
                (None, _) => locale.text("settings_asr_mic_default").to_string(),
                (Some(id), Some(list)) => list
                    .iter()
                    .find(|d| &d.id == id)
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| locale.text("settings_asr_mic_default").to_string()),
                (Some(_), None) => locale.text("settings_asr_mic_default").to_string(),
            };
            let trigger = self.menu_trigger(
                mic_key,
                h_flex()
                    .id("set-asr-mic-dropdown")
                    .h(px(34.))
                    .min_w(px(152.))
                    .max_w(px(240.))
                    .px(px(12.))
                    .gap(px(10.))
                    .items_center()
                    .justify_between()
                    .rounded(px(7.))
                    .bg(pal.paper_bg)
                    .border_1()
                    .border_color(if self.app_menu_key() == Some(mic_key) {
                        pal.accent
                    } else {
                        pal.border
                    })
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(pal.text)
                    .hover(move |s| s.border_color(pal.accent.opacity(0.75)))
                    .child(div().flex_1().min_w_0().truncate().child(cur_label))
                    .child(
                        gpui_kit::component::Icon::default()
                            .path("icons/chevron-down.svg")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(pal.text_muted),
                    )
                    .test_support()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let loc = Self::locale(cx);
                        let cur = this.prefs.asr_device_id.clone();
                        let mut entries = vec![
                            MenuEntry::item(
                                loc.text("settings_asr_mic_default"),
                                |this, _, cx| {
                                    this.prefs.asr_device_id = None;
                                    storage::save_prefs(&this.prefs);
                                    cx.notify();
                                },
                            )
                            .checked(cur.is_none()),
                        ];
                        if let Some(devices) = &this.asr.mic_devices {
                            for dev in devices {
                                let dev_id = dev.id.clone();
                                let checked = cur.as_deref() == Some(dev.id.as_str());
                                entries.push(
                                    MenuEntry::item(dev.name.clone(), move |this, _, cx| {
                                        this.prefs.asr_device_id = Some(dev_id.clone());
                                        storage::save_prefs(&this.prefs);
                                        cx.notify();
                                    })
                                    .checked(checked),
                                );
                            }
                        }
                        this.toggle_trigger_menu(mic_key, Anchor::TopRight, entries, cx);
                    })),
            );
            h_flex()
                .items_center()
                .gap(px(6.))
                .child(trigger)
                .child(
                    Button::new("set-asr-mic-refresh")
                        .ghost()
                        .compact()
                        .size(px(30.))
                        .icon(lucide_icon("icons/refresh-cw.svg"))
                        .tooltip(locale.text("settings_asr_mic_refresh"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.asr.mic_devices = None;
                            this.refresh_mic_devices(cx);
                        })),
                )
                .into_any_element()
        };

        #[cfg(not(windows))]
        let mic_control = div()
            .text_size(px(12.5))
            .text_color(pal.text_muted)
            .child(locale.text("settings_asr_mic_default"))
            .into_any_element();

        let mut pref_rows = vec![
            settings_row(
                locale.text("settings_asr_language").to_string(),
                Some(locale.text("settings_asr_language_desc").to_string()),
                lang_control,
                pal,
            ),
            settings_row(
                locale.text("settings_asr_mic").to_string(),
                Some(locale.text("settings_asr_mic_desc").to_string()),
                mic_control,
                pal,
            ),
            settings_row(
                locale.text("settings_asr_context_bias").to_string(),
                Some(locale.text("settings_asr_context_bias_desc").to_string()),
                Switch::new("set-asr-context-bias")
                    .small()
                    .checked(self.prefs.asr_context_biasing)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.prefs.asr_context_biasing = *checked;
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }))
                    .into_any_element(),
                pal,
            ),
            settings_row(
                locale.text("settings_meeting_save_audio").to_string(),
                Some(locale.text("settings_meeting_save_audio_desc").to_string()),
                Switch::new("set-meeting-save-audio")
                    .small()
                    .checked(self.prefs.meeting_save_audio)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.prefs.meeting_save_audio = *checked;
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }))
                    .into_any_element(),
                pal,
            ),
        ];

        #[cfg(windows)]
        pref_rows.push(settings_row(
            locale.text("settings_asr_privacy").to_string(),
            Some(locale.text("settings_asr_privacy_desc").to_string()),
            action_button("set-asr-open-privacy")
                .outline()
                .label(locale.text("asr_open_mic_privacy"))
                .on_click(cx.listener(|_, _, _, _| {
                    crate::platform::audio::open_microphone_privacy_settings();
                }))
                .into_any_element(),
            pal,
        ));

        let pref_group = settings_group(
            locale.text("settings_asr_group_prefs"),
            pref_rows,
            pal,
            card_shadow,
        );

        // ---- 分组 2：离线语音模型 ----
        let dl_state = self.asr.download.as_ref();
        let any_downloading = dl_state.is_some();

        let model_rows: Vec<AnyElement> = AsrModelId::ALL
            .into_iter()
            .enumerate()
            .map(|(ix, id)| {
                let st = models::model_status(id);
                let this_downloading = dl_state.is_some_and(|d| {
                    d.target == AsrDownloadTarget::Single(id)
                        || matches!(
                            d.target,
                            AsrDownloadTarget::Language(l)
                                if l.model_id() == id || id == AsrModelId::SileroVad
                        )
                });
                let desc = if st.installed {
                    locale.format("settings_asr_model_installed", "size", &format_bytes(st.bytes))
                } else {
                    locale.format("settings_asr_model_missing", "size", &format!("{:.1} MiB", id.approx_download_mib()))
                };

                let controls = if st.installed {
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            action_button(("set-asr-import", ix))
                                .outline()
                                .label(locale.text("settings_asr_import"))
                                .disabled(any_downloading)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.import_local_asr_model(id, window, cx);
                                })),
                        )
                        .child(
                            action_button(("set-asr-remove", ix))
                                .ghost()
                                .label(locale.text("settings_wb_hand_font_remove"))
                                .disabled(any_downloading)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.remove_asr_model(id, window, cx);
                                })),
                        )
                        .into_any_element()
                } else {
                    let dl_label = if this_downloading {
                        locale.format("settings_wb_hand_font_downloading", "pct", &dl_state.map_or(0, |d| d.pct).to_string())
                    } else {
                        locale.text("settings_wb_hand_font_download").to_string()
                    };
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child({
                            #[cfg(windows)]
                            {
                                action_button(("set-asr-download", ix))
                                    .primary()
                                    .label(dl_label)
                                    .loading(this_downloading)
                                    .disabled(any_downloading)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.start_download_asr_models(
                                            AsrDownloadTarget::Single(id),
                                            None,
                                            window,
                                            cx,
                                        );
                                    }))
                                    .into_any_element()
                            }
                            #[cfg(not(windows))]
                            {
                                let _ = dl_label;
                                div().into_any_element()
                            }
                        })
                        .when(this_downloading, |row| {
                            row.child(
                                action_button(("set-asr-dl-cancel", ix))
                                    .outline()
                                    .label(locale.text("cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_asr_download(cx);
                                    })),
                            )
                        })
                        .when(!this_downloading, |row| {
                            row.child(
                                action_button(("set-asr-import", ix))
                                    .outline()
                                    .label(locale.text("settings_asr_import"))
                                    .disabled(any_downloading)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.import_local_asr_model(id, window, cx);
                                    })),
                            )
                        })
                        .into_any_element()
                };

                settings_row(model_title(id, locale).to_string(), Some(desc), controls, pal)
            })
            .collect();

        let dir_footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .px(px(4.))
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(locale.text("settings_asr_models_hint")),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .when(self.asr.return_to_editor, |row| {
                        row.child(
                            action_button("set-asr-return-editor")
                                .primary()
                                .label(locale.text("settings_asr_return_editor"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.asr.return_to_editor = false;
                                    this.close_settings_page(cx);
                                    this.show_editor_area(window, cx);
                                    if models::is_language_ready(this.prefs.asr_language) {
                                        this.start_dictation(window, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        action_button("set-asr-open-dir")
                            .outline()
                            .label(locale.text("settings_wb_hand_font_open_dir"))
                            .on_click(cx.listener(|_, _, _, _| {
                                if let Some(dir) = models::models_dir() {
                                    let _ = std::fs::create_dir_all(&dir);
                                    #[cfg(windows)]
                                    crate::platform::open_folder_in_explorer(&dir);
                                }
                            })),
                    ),
            );

        let models_group = v_flex()
            .w_full()
            .gap(px(8.))
            .child(settings_group(
                locale.text("settings_asr_group_models"),
                model_rows,
                pal,
                card_shadow,
            ))
            .when_some(self.asr.download_error.clone(), |d, err| {
                d.child(
                    div()
                        .px(px(4.))
                        .text_size(px(12.))
                        .text_color(pal.accent)
                        .child(locale.format("settings_asr_error_banner", "reason", &err)),
                )
            })
            .child(dir_footer)
            .into_any_element();

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(pref_group)
            .child(models_group)
            .into_any_element()
    }
}
