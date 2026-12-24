//! 设置页「通用」分组：语言、主题、界面缩放、动画与字体。

use gpui_kit::BoxShadow;

use gpui_kit::{
    Anchor, AnyElement, Context, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    Window, px,
};
use gpui_kit::component::v_flex;

use crate::{platform, storage};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::MarkdownWorkspace;

use super::{settings_dropdown_trigger, settings_group, settings_row};

impl MarkdownWorkspace {
    pub(super) fn render_settings_general(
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
            _ if cx.global::<crate::Shell>().system_language => locale.text("settings_language_system"),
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
                    let loc = Self::locale(cx);
                    let cur = (!cx.global::<crate::Shell>().system_language).then_some(loc);
                    let lang_opt = |label: &'static str, language: Option<&'static str>, locale: Option<Locale>| {
                        MenuEntry::item(label, move |this, window, cx| {
                            storage::save_language(&mut this.prefs, language);
                            crate::apply_language(language, Some(window), cx);
                        })
                        .checked(cur == locale)
                    };
                    let entries = vec![
                        lang_opt(loc.text("settings_language_system"), None, None),
                        lang_opt("中文", Some("zh_CN"), Some(Locale::Chinese)),
                        lang_opt("English", Some("en_US"), Some(Locale::English)),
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

        let motion_label = match self.prefs.motion {
            storage::MotionPreference::System => locale.text("settings_motion_system"),
            storage::MotionPreference::Reduce => locale.text("settings_motion_reduce"),
            storage::MotionPreference::Full => locale.text("settings_motion_full"),
        };
        let motion_key = menu_key("settings-dd-motion", 0);
        let motion_control = self
            .menu_trigger(
                motion_key,
                settings_dropdown_trigger(
                    "set-motion-dropdown",
                    motion_label,
                    self.app_menu_key() == Some(motion_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.motion;
                    let motion_opt = |label: &'static str, pref: storage::MotionPreference| {
                        MenuEntry::item(label, move |this, _, cx| {
                            this.prefs.motion = pref;
                            storage::save_prefs(&this.prefs);
                            crate::apply_motion_preference(pref, cx);
                        })
                        .checked(cur == pref)
                    };
                    let entries = vec![
                        motion_opt(loc.text("settings_motion_system"), storage::MotionPreference::System),
                        motion_opt(loc.text("settings_motion_reduce"), storage::MotionPreference::Reduce),
                        motion_opt(loc.text("settings_motion_full"), storage::MotionPreference::Full),
                    ];
                    this.toggle_trigger_menu(motion_key, Anchor::TopRight, entries, cx);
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
                        None,
                        theme_control,
                        pal,
                    ),
                    settings_row(
                        locale.text("menu_language").to_string(),
                        None,
                        lang_control,
                        pal,
                    ),
                    settings_row(
                        locale.text("settings_ui_scale").to_string(),
                        Some(scale_desc),
                        scale_control,
                        pal,
                    ),
                    settings_row(
                        locale.text("settings_motion").to_string(),
                        Some(locale.text("settings_motion_desc").to_string()),
                        motion_control,
                        pal,
                    ),
                ],
                pal,
                card_shadow,
            ))
            .into_any_element()
    }
}
