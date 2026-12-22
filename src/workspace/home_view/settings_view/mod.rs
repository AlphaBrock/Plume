//! 主页软件设置内容视图（常规与外观、编辑器、存储与系统、关于与版本更新检查）。

use std::sync::{Arc, OnceLock};

use gpui_kit::{BoxShadow, Div, RenderImage};

use std::path::PathBuf;

use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::input::Input;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;

use crate::markdown::style as plugins_md;
use crate::media::image_cache;
use crate::{platform, storage};
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::chrome::more_menu::page_width_label;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{SettingsPage, action_button, lucide_icon};

mod about;
mod agent;
mod image;

fn section_icon_path(title: &str) -> &'static str {
    let lower = title.to_ascii_lowercase();
    if title.contains("新增") || lower.contains("added") || lower.contains("feature") {
        "icons/sparkles.svg"
    } else if title.contains("修复") || lower.contains("fix") || lower.contains("bug") {
        "icons/check.svg"
    } else if title.contains("优化")
        || title.contains("性能")
        || lower.contains("perf")
        || lower.contains("improv")
    {
        "icons/sliders-horizontal.svg"
    } else {
        "icons/file-text.svg"
    }
}

fn app_logo_image() -> Option<Arc<RenderImage>> {
    static LOGO: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    LOGO.get_or_init(|| {
        image_cache::rasterize_svg_bytes(include_bytes!("../../../../icon.svg"), 72.0, 2.0)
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
    settings_group_with_intro(title, None, rows, pal, card_shadow)
}

fn settings_group_with_intro(
    title: &'static str,
    intro: Option<&'static str>,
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

    let mut group = v_flex()
        .w_full()
        .gap(px(8.))
        .child(
            div()
                .px(px(4.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_muted)
                .child(title),
        );
    if let Some(text) = intro {
        group = group.child(
            div()
                .px(px(4.))
                .mt(px(-4.))
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(pal.text_dimmed)
                .child(text),
        );
    }
    group.child(card).into_any_element()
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

impl MarkdownWorkspace {
    pub(super) fn render_settings_content(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.home.settings_page == SettingsPage::About && self.home.release_notes_open {
            return self.render_settings_release_notes(pal, locale, card_shadow, cx);
        }

        let heading = match self.home.settings_page {
            SettingsPage::General => locale.text("settings_nav_general"),
            SettingsPage::Editor => locale.text("settings_nav_editor"),
            SettingsPage::Image => locale.text("settings_nav_image"),
            SettingsPage::Agent => locale.text("settings_nav_agent"),
            SettingsPage::Shortcuts => locale.text("menu_shortcuts"),
            SettingsPage::Storage => locale.text("settings_nav_storage"),
            SettingsPage::About => locale.text("settings_nav_about"),
        };

        let body: AnyElement = match self.home.settings_page {
            SettingsPage::General => {
                self.render_settings_general(pal, locale, card_shadow, window, cx)
            }
            SettingsPage::Editor => self.render_settings_editor(pal, locale, card_shadow, cx),
            SettingsPage::Image => self.render_settings_image(pal, locale, card_shadow, cx),
            SettingsPage::Agent => self.render_settings_agent(pal, locale, card_shadow, cx),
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

    fn render_settings_editor(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let font_size = self.base_font_size();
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
                                this.prefs.font_size = (this.base_font_size() - 0.5).clamp(11.0, 28.0);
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
                                this.prefs.font_size = (this.base_font_size() + 0.5).clamp(11.0, 28.0);
                                storage::save_prefs(&this.prefs);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element();

        let page_width_key = menu_key("settings-dd-page-width", 0);
        let page_width_control = self
            .menu_trigger(
                page_width_key,
                settings_dropdown_trigger(
                    "set-page-width-dropdown",
                    page_width_label(locale, self.prefs.page_width),
                    self.app_menu_key() == Some(page_width_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.page_width;
                    let entries = storage::PageWidth::ALL
                        .into_iter()
                        .map(|w| {
                            MenuEntry::item(page_width_label(loc, w), move |this, _, cx| {
                                this.set_page_width(w, cx);
                            })
                            .checked(cur == w)
                        })
                        .collect();
                    this.toggle_trigger_menu(page_width_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        // ---- 显示：字号、页宽、格式工具栏、块源码 ----
        let display_group = settings_group(
            locale.text("settings_group_display"),
            vec![
                settings_row(
                    locale.text("reader_font_size").to_string(),
                    Some(locale.text("settings_font_size_desc").to_string()),
                    font_control,
                    pal,
                ),
                settings_row(
                    locale.text("page_width").to_string(),
                    Some(locale.text("settings_page_width_desc").to_string()),
                    page_width_control,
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
                settings_row(
                    locale.text("settings_show_block_source").to_string(),
                    Some(locale.text("settings_show_block_source_desc").to_string()),
                    Switch::new("set-show-block-source")
                        .small()
                        .checked(self.prefs.show_block_markdown_source)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.show_block_markdown_source = *checked;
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

        // ---- 编辑：成对符号、Emoji 补全、复制行为 ----
        let editing_group = settings_group(
            locale.text("settings_group_editing"),
            vec![
                settings_row(
                    locale.text("settings_pair_brackets").to_string(),
                    Some(locale.text("settings_pair_brackets_desc").to_string()),
                    Switch::new("set-pair-brackets")
                        .small()
                        .checked(self.prefs.auto_pair_brackets)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.auto_pair_brackets = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_pair_markdown").to_string(),
                    Some(locale.text("settings_pair_markdown_desc").to_string()),
                    Switch::new("set-pair-markdown")
                        .small()
                        .checked(self.prefs.auto_pair_markdown)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.auto_pair_markdown = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_emoji_autocomplete").to_string(),
                    Some(locale.text("settings_emoji_autocomplete_desc").to_string()),
                    Switch::new("set-emoji-ac")
                        .small()
                        .checked(self.prefs.emoji_autocomplete)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.emoji_autocomplete = *checked;
                            if !*checked {
                                this.overlay.emoji_autocomplete = None;
                            }
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_copy_markdown").to_string(),
                    Some(locale.text("settings_copy_markdown_desc").to_string()),
                    Switch::new("set-copy-md")
                        .small()
                        .checked(self.prefs.copy_markdown_by_default)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.copy_markdown_by_default = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_paste_convert_html").to_string(),
                    Some(locale.text("settings_paste_convert_html_desc").to_string()),
                    Switch::new("set-paste-html")
                        .small()
                        .checked(self.prefs.paste_convert_html)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.paste_convert_html = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_copy_line_no_sel").to_string(),
                    Some(locale.text("settings_copy_line_no_sel_desc").to_string()),
                    Switch::new("set-copy-line")
                        .small()
                        .checked(self.prefs.copy_cut_line_without_selection)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.copy_cut_line_without_selection = *checked;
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

        // ---- 源码格式：新文件换行符、默认缩进（2 / 4 空格 + 对齐缩进 + 实时预览） ----
        let eol_cur = self.prefs.default_line_ending;
        let eol_pill = |id: &'static str, label: &'static str, active: bool, target: storage::DefaultLineEnding, cx: &mut Context<Self>| {
            div()
                .id(id)
                .h(px(28.))
                .px(px(11.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.5))
                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_color(if active { pal.text } else { pal.text_muted })
                .when(active, |d| {
                    d.bg(pal.card_surface)
                        .border_1()
                        .border_color(pal.border)
                })
                .when(!active, |d| d.hover(move |s| s.text_color(pal.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.prefs.default_line_ending != target {
                        this.prefs.default_line_ending = target;
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }
                }))
                .child(label)
        };
        let eol_control = h_flex()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(pal.muted_surface)
            .child(eol_pill(
                "set-eol-lf",
                "LF (Unix)",
                eol_cur == storage::DefaultLineEnding::Lf,
                storage::DefaultLineEnding::Lf,
                cx,
            ))
            .child(eol_pill(
                "set-eol-crlf",
                "CRLF (Windows)",
                eol_cur == storage::DefaultLineEnding::Crlf,
                storage::DefaultLineEnding::Crlf,
                cx,
            ))
            .into_any_element();

        let indent_val = if self.prefs.default_indent == 4 { 4 } else { 2 };
        let indent_label = if indent_val == 4 { "4" } else { "2" };
        let indent_key = menu_key("settings-dd-indent", 0);
        let indent_dropdown = self
            .menu_trigger(
                indent_key,
                settings_dropdown_trigger(
                    "set-indent-dropdown",
                    indent_label,
                    self.app_menu_key() == Some(indent_key),
                    pal,
                )
                .min_w(px(96.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let cur = if this.prefs.default_indent == 4 { 4 } else { 2 };
                    let entries = vec![
                        MenuEntry::item("2", |this, _, cx| {
                            this.prefs.default_indent = 2;
                            this.doc.set_indent_prefs(2, this.prefs.align_indent);
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })
                        .checked(cur == 2),
                        MenuEntry::item("4", |this, _, cx| {
                            this.prefs.default_indent = 4;
                            this.doc.set_indent_prefs(4, this.prefs.align_indent);
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })
                        .checked(cur == 4),
                    ];
                    this.toggle_trigger_menu(indent_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let sub_pad = " ".repeat(indent_val as usize);
        let line2_pad = " ".repeat(
            indent_val as usize + if self.prefs.align_indent { 3 } else { indent_val as usize },
        );
        let indent_preview = format!(
            "> Quote\n- List item\n{sub_pad}1. sub-bullet\n{line2_pad}line2"
        );
        let indent_preview_row = div()
            .px(px(20.))
            .py(px(12.))
            .child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(8.))
                    .bg(pal.muted_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .font(theme::mono_font())
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(pal.text_muted)
                    .child(indent_preview),
            )
            .into_any_element();

        let source_group = settings_group(
            locale.text("settings_group_source_format"),
            vec![
                settings_row(
                    locale.text("settings_default_eol").to_string(),
                    None,
                    eol_control,
                    pal,
                ),
                settings_row(
                    locale.text("settings_default_indent").to_string(),
                    Some(locale.text("settings_default_indent_desc").to_string()),
                    indent_dropdown,
                    pal,
                ),
                settings_row(
                    locale.text("settings_align_indent").to_string(),
                    Some(locale.text("settings_align_indent_desc").to_string()),
                    Switch::new("set-align-indent")
                        .small()
                        .checked(self.prefs.align_indent)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.align_indent = *checked;
                            this.doc
                                .set_indent_prefs(this.prefs.default_indent, this.prefs.align_indent);
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                indent_preview_row,
            ],
            pal,
            card_shadow,
        );

        let any_writing_mode = self.prefs.focus_mode || self.prefs.typewriter_mode;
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
                settings_row(
                    locale.text("settings_typewriter_center").to_string(),
                    Some(locale.text("settings_typewriter_center_desc").to_string()),
                    Switch::new("set-typewriter-center")
                        .small()
                        .checked(self.prefs.typewriter_keep_center)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.typewriter_keep_center = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_disable_writing_modes").to_string(),
                    None,
                    action_button("set-disable-writing-modes")
                        .outline()
                        .disabled(!any_writing_mode)
                        .label(locale.text("settings_disable_writing_modes_btn"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.prefs.focus_mode = false;
                            this.prefs.typewriter_mode = false;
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

        let wb_installed = crate::whiteboard::platform::is_hand_font_installed();
        let wb_size_text = crate::whiteboard::platform::hand_font_file_size()
            .map(|b| format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)))
            .unwrap_or_else(|| "—".to_string());
        let wb_font_desc = if let Some(err) = &self.home.wb_font_error {
            let reason = err.display(locale);
            if self.home.wb_font_download_failed {
                locale.format("settings_wb_hand_font_download_failed", "reason", &reason)
            } else {
                reason
            }
        } else if wb_installed {
            locale.format("settings_wb_hand_font_installed", "size", &wb_size_text)
        } else {
            locale.text("settings_wb_hand_font_missing").to_string()
        };
        let wb_downloading = self.home.wb_font_downloading;
        let wb_download_failed = self.home.wb_font_download_failed;
        let wb_dl_label = if wb_downloading {
            locale.format("settings_wb_hand_font_downloading", "pct", &self.home.wb_font_download_pct)
        } else {
            locale.text("settings_wb_hand_font_download").to_string()
        };
        // 从白板跳过来的：装好字体后主按钮就是「返回白板」，没装也能随时回去
        let wb_return = self.whiteboard_return.is_some().then(|| {
            let btn = action_button("set-wb-font-return")
                .icon(Icon::default().path("icons/arrow-left.svg"))
                .label(locale.text("settings_wb_return"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.return_to_whiteboard(window, cx);
                }));
            if wb_installed { btn.primary() } else { btn.outline() }
        });
        let wb_font_controls: AnyElement = if wb_installed {
            h_flex()
                .items_center()
                .gap(px(8.))
                .children(wb_return)
                .child(
                    action_button("set-wb-font-open-dir")
                        .outline()
                        .label(locale.text("settings_wb_hand_font_open_dir"))
                        .on_click(cx.listener(|_, _, _, _| {
                            if let Some(dir) = crate::whiteboard::platform::hand_font_dir() {
                                let _ = std::fs::create_dir_all(&dir);
                                #[cfg(windows)]
                                platform::open_folder_in_explorer(&dir);
                            }
                        })),
                )
                .child(
                    action_button("set-wb-font-remove")
                        .outline()
                        .label(locale.text("settings_wb_hand_font_remove"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            match crate::whiteboard::platform::remove_hand_font() {
                                Ok(()) => {
                                    crate::media::whiteboard_engine::clear_memory_caches();
                                    this.last_whiteboard_preview.borrow_mut().clear();
                                    this.home.wb_font_error = None;
                                    this.home.wb_font_download_failed = false;
                                    window.push_notification(
                                        Notification::success(
                                            Self::locale(cx).text("settings_wb_hand_font_removed_notice"),
                                        ),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    this.home.wb_font_error = Some(err);
                                    this.home.wb_font_download_failed = false;
                                }
                            }
                            cx.notify();
                        })),
                )
                .into_any_element()
        } else {
            let dl_btn = action_button("set-wb-font-download")
                .disabled(wb_downloading)
                .label(wb_dl_label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.start_download_whiteboard_hand_font(window, cx);
                }));
            let dl_btn = if wb_download_failed {
                dl_btn.outline()
            } else {
                dl_btn.primary()
            };
            let import_btn = action_button("set-wb-font-import")
                .disabled(wb_downloading)
                .label(locale.text("settings_wb_hand_font_import"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.import_local_whiteboard_hand_font(window, cx);
                }));
            let import_btn = if wb_download_failed {
                import_btn.primary()
            } else {
                import_btn.outline()
            };
            h_flex()
                .items_center()
                .gap(px(8.))
                .child(dl_btn)
                .when(wb_downloading, |row| {
                    row.child(
                        action_button("set-wb-font-cancel")
                            .outline()
                            .label(locale.text("cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(flag) = &this.home.wb_font_cancel {
                                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                cx.notify();
                            })),
                    )
                })
                .when(!wb_downloading, |row| row.child(import_btn))
                .children(wb_return)
                .into_any_element()
        };
        let wb_storage_desc = if self.is_picgo_upload_enabled() {
            locale.text("settings_wb_storage_desc_picgo")
        } else {
            locale.text("settings_wb_storage_desc_inline")
        };
        let whiteboard_group = v_flex()
            .w_full()
            .gap(px(6.))
            .child(settings_group(
                locale.text("settings_wb_section"),
                vec![settings_row(
                    locale.text("settings_wb_hand_font").to_string(),
                    Some(wb_font_desc),
                    wb_font_controls,
                    pal,
                )],
                pal,
                card_shadow,
            ))
            .child(
                div()
                    .px(px(4.))
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(wb_storage_desc),
            )
            .into_any_element();

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(display_group)
            .child(editing_group)
            .child(source_group)
            .child(writing_group)
            .child(whiteboard_group)
            .into_any_element()
    }

    fn start_download_whiteboard_hand_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home.wb_font_downloading {
            return;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.home.wb_font_downloading = true;
        self.home.wb_font_download_pct = 0;
        self.home.wb_font_cancel = Some(cancel.clone());
        self.home.wb_font_error = None;
        self.home.wb_font_download_failed = false;
        cx.notify();

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<u8>();
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(pct) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    if this.home.wb_font_download_pct != pct {
                        this.home.wb_font_download_pct = pct;
                        cx.notify();
                    }
                });
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let mut last_pct = 0u8;
                    crate::whiteboard::platform::download_hand_font_with_progress(
                        cancel,
                        move |done, total| {
                            let pct = total
                                .filter(|&t| t > 0)
                                .map_or(0, |t| ((done.saturating_mul(100)) / t).min(99) as u8);
                            if pct != last_pct {
                                last_pct = pct;
                                let _ = tx.unbounded_send(pct);
                            }
                        },
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.home.wb_font_downloading = false;
                this.home.wb_font_cancel = None;
                match res {
                    Ok(_) => {
                        this.home.wb_font_download_pct = 100;
                        this.home.wb_font_error = None;
                        this.home.wb_font_download_failed = false;
                        crate::media::whiteboard_engine::clear_memory_caches();
                        this.last_whiteboard_preview.borrow_mut().clear();
                        window.push_notification(
                            Notification::success(this.wb_font_installed_notice(cx)),
                            cx,
                        );
                    }
                    Err(crate::whiteboard::WbError::FontDownloadCancelled) => {
                        this.home.wb_font_error = None;
                        this.home.wb_font_download_failed = false;
                    }
                    Err(err) => {
                        this.home.wb_font_error = Some(err);
                        this.home.wb_font_download_failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 字体装好的提示：从白板过来的顺带告诉用户可以点按钮回去
    fn wb_font_installed_notice(&self, cx: &Context<Self>) -> String {
        let locale = Self::locale(cx);
        if self.whiteboard_return.is_some() {
            locale.text("settings_wb_hand_font_installed_return_notice").to_string()
        } else {
            locale.text("settings_wb_hand_font_installed_notice").to_string()
        }
    }

    fn import_local_whiteboard_hand_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Self::locale(cx).text("settings_wb_hand_font_import");
        let dialog = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let res = cx
                .background_spawn(async move {
                    crate::whiteboard::platform::install_hand_font_from_path(&path)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(_) => {
                        this.home.wb_font_error = None;
                        this.home.wb_font_download_failed = false;
                        crate::media::whiteboard_engine::clear_memory_caches();
                        this.last_whiteboard_preview.borrow_mut().clear();
                        window.push_notification(
                            Notification::success(this.wb_font_installed_notice(cx)),
                            cx,
                        );
                    }
                    Err(err) => {
                        this.home.wb_font_error = Some(err);
                        this.home.wb_font_download_failed = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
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

        let search_box = h_flex()
            .w_full()
            .h(px(40.))
            .items_center()
            .gap(px(8.))
            .rounded(px(10.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.border)
            .px(px(12.))
            .shadow(card_shadow.to_vec())
            .child(
                Icon::default()
                    .path("icons/search.svg")
                    .size(px(15.))
                    .flex_shrink_0()
                    .text_color(pal.text_dimmed),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.shortcuts_filter_input)
                        .appearance(false)
                        .bordered(false)
                        .cleanable(true),
                ),
            );

        let mut list = v_flex().w_full().gap(px(20.)).child(search_box);
        let mut shown_sections = 0usize;

        for section in shortcut_sections(locale) {
            let section_matched = !query.is_empty() && section.title.to_lowercase().contains(&query);
            let matched: Vec<_> = section
                .rows
                .into_iter()
                .filter(|row| section_matched || row.matches(&query))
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

            let intro = section.intro.filter(|_| query.is_empty());
            list = list.child(settings_group_with_intro(
                section.title,
                intro,
                rows,
                pal,
                card_shadow,
            ));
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
}
