//! 主页软件设置内容视图（常规与外观、编辑器、存储与系统、关于与版本更新检查）。

use std::sync::{Arc, OnceLock};

use gpui_kit::{BoxShadow, Div, HighlightStyle, RenderImage, StyledText};

use super::super::*;
use crate::platform::updater::{
    ReleaseCheckOutcome, ReleaseUpdateInfo, check_github_release_update,
};
#[cfg(test)]
use crate::platform::updater::parse_github_release;

const PROJECT_HOMEPAGE_URL: &str = "https://github.com/AlphaBrock/Plume";
const PROJECT_RELEASES_URL: &str = "https://github.com/AlphaBrock/Plume/releases";
const PROJECT_HOMEPAGE_LABEL: &str = "github.com/AlphaBrock/Plume";
const EMBEDDED_CHANGELOG_EN: &str = include_str!("../../../CHANGELOG.md");
const EMBEDDED_CHANGELOG_ZH: &str = include_str!("../../../CHANGELOG.zh-CN.md");

fn parsed_changelog(locale: crate::ui::i18n::Locale) -> &'static [ChangelogRelease] {
    static EN: OnceLock<Vec<ChangelogRelease>> = OnceLock::new();
    static ZH: OnceLock<Vec<ChangelogRelease>> = OnceLock::new();
    match locale {
        crate::ui::i18n::Locale::Chinese => {
            ZH.get_or_init(|| parse_changelog_releases(EMBEDDED_CHANGELOG_ZH))
        }
        crate::ui::i18n::Locale::English => {
            EN.get_or_init(|| parse_changelog_releases(EMBEDDED_CHANGELOG_EN))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChangelogSection {
    title: String,
    items: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChangelogRelease {
    version: String,
    date: Option<String>,
    sections: Vec<ChangelogSection>,
}

/// 解析仓库根目录 `CHANGELOG.md`（Keep a Changelog 格式：`## [0.3.1] - 2026-12-04` + `### 分组` + `- 条目`），
/// 供关于页版本说明弹窗直接按多版本时间线展示，后续迭代只需追加 `CHANGELOG.md` 即可自动呈现。
fn parse_changelog_releases(md: &str) -> Vec<ChangelogRelease> {
    let mut releases: Vec<ChangelogRelease> = Vec::new();
    for raw_line in md.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            let rest = rest.trim();
            let (ver_part, date_part) = match rest.split_once(" - ") {
                Some((v, d)) => (v.trim(), Some(d.trim().to_string()).filter(|s| !s.is_empty())),
                None => (rest, None),
            };
            let version = ver_part
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_start_matches(['v', 'V'])
                .trim()
                .to_string();
            if !version.is_empty() {
                releases.push(ChangelogRelease {
                    version,
                    date: date_part,
                    sections: Vec::new(),
                });
            }
            continue;
        }
        let Some(current) = releases.last_mut() else {
            continue;
        };
        if let Some(sec_title) = line.strip_prefix("### ") {
            let title = sec_title.trim().to_string();
            if !title.is_empty() {
                current.sections.push(ChangelogSection {
                    title,
                    items: Vec::new(),
                });
            }
            continue;
        }
        if let Some(item) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("• "))
        {
            let text = item.trim().to_string();
            if !text.is_empty() {
                if current.sections.is_empty() {
                    current.sections.push(ChangelogSection {
                        title: String::new(),
                        items: Vec::new(),
                    });
                }
                if let Some(sec) = current.sections.last_mut() {
                    sec.items.push(text);
                }
            }
        }
    }
    releases
}

/// 将条目中的 `**重点前缀**：正文` 拆分为 `(标题前缀, 其余正文)`，保留行内 `` `code` `` 供精细渲染。
fn split_changelog_bullet(text: &str) -> (Option<String>, String) {
    if let Some(rest) = text.strip_prefix("**") {
        if let Some(end) = rest.find("**") {
            let lead = rest[..end].trim().to_string();
            let tail = rest[end + 2..]
                .trim_start_matches(['：', ':', ' '])
                .to_string();
            if !lead.is_empty() {
                return (Some(lead), tail);
            }
        }
    }
    (None, text.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineSpanKind {
    Code,
    Bold,
}

/// 解析更新日志条目中的行内 `` `code` `` 与 `**bold**` 片段，返回纯文本与字节高亮区间（严格按 UTF-8 字符边界切片）。
fn parse_changelog_inline(input: &str) -> (String, Vec<(Range<usize>, InlineSpanKind)>) {
    let mut out = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                if end > 0 {
                    let start = out.len();
                    out.push_str(&after[..end]);
                    let stop = out.len();
                    spans.push((start..stop, InlineSpanKind::Code));
                    rest = &after[end + 1..];
                    continue;
                }
            }
        } else if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                if end > 0 {
                    let start = out.len();
                    out.push_str(&after[..end]);
                    let stop = out.len();
                    spans.push((start..stop, InlineSpanKind::Bold));
                    rest = &after[end + 2..];
                    continue;
                }
            }
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            out.push(ch);
            rest = chars.as_str();
        } else {
            break;
        }
    }
    (out, spans)
}

fn render_changelog_styled_text(
    raw: &str,
    pal: Palette,
    dark: bool,
    base_bold: bool,
) -> AnyElement {
    let (plain, spans) = parse_changelog_inline(raw);
    if spans.is_empty() {
        return div().child(plain).into_any_element();
    }
    let code_bg: Hsla = if dark {
        rgba(0xffffff16).into()
    } else {
        rgb(0xf0f1f4).into()
    };
    let highlights: Vec<(Range<usize>, HighlightStyle)> = spans
        .into_iter()
        .map(|(range, kind)| match kind {
            InlineSpanKind::Code => (
                range,
                HighlightStyle {
                    background_color: Some(code_bg),
                    color: Some(pal.text),
                    font_weight: if base_bold {
                        Some(FontWeight::MEDIUM)
                    } else {
                        None
                    },
                    ..Default::default()
                },
            ),
            InlineSpanKind::Bold => (
                range,
                HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    color: Some(pal.text),
                    ..Default::default()
                },
            ),
        })
        .collect();
    StyledText::new(plain)
        .with_highlights(highlights)
        .into_any_element()
}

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

fn update_state_from_outcome(outcome: ReleaseCheckOutcome) -> UpdateCheckState {
    match outcome {
        ReleaseCheckOutcome::UpToDate => UpdateCheckState::UpToDate,
        ReleaseCheckOutcome::Available(info) => UpdateCheckState::Available(info),
        ReleaseCheckOutcome::Failed(err) => UpdateCheckState::Failed(err),
    }
}

#[cfg(test)]
fn parse_github_release_update(
    status: u16,
    body: &[u8],
    current_version: &str,
) -> UpdateCheckState {
    update_state_from_outcome(parse_github_release(status, body, current_version))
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
        if self.settings_page == SettingsPage::About && self.about_release_notes_open {
            return self.render_settings_release_notes(pal, locale, card_shadow, cx);
        }

        let heading = match self.settings_page {
            SettingsPage::General => locale.text("settings_nav_general"),
            SettingsPage::Editor => locale.text("settings_nav_editor"),
            SettingsPage::Image => locale.text("settings_nav_image"),
            SettingsPage::Shortcuts => locale.text("menu_shortcuts"),
            SettingsPage::Storage => locale.text("settings_nav_storage"),
            SettingsPage::About => locale.text("settings_nav_about"),
        };

        let body: AnyElement = match self.settings_page {
            SettingsPage::General => {
                self.render_settings_general(pal, locale, card_shadow, window, cx)
            }
            SettingsPage::Editor => self.render_settings_editor(pal, locale, card_shadow, cx),
            SettingsPage::Image => self.render_settings_image(pal, locale, card_shadow, cx),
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

        // ---- 默认缩进（2 / 4 空格 + 对齐缩进 + 实时预览） ----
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

        let indent_group = settings_group(
            locale.text("settings_group_indent"),
            vec![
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

        // ---- 使用成对的符号 & 自动补全 ----
        let pairing_group = settings_group(
            locale.text("settings_group_pairing"),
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
                                this.emoji_autocomplete = None;
                            }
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

        // ---- 即时渲染、默认复制行为与默认换行符 ----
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

        let behavior_group = settings_group(
            locale.text("settings_group_editing_behavior"),
            vec![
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
                settings_row(
                    locale.text("settings_default_eol").to_string(),
                    Some(locale.text("settings_default_eol_desc").to_string()),
                    eol_control,
                    pal,
                ),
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

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(typography_group)
            .child(indent_group)
            .child(pairing_group)
            .child(behavior_group)
            .child(writing_group)
            .into_any_element()
    }

    fn render_settings_image(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use storage::{ImageInsertAction, ImageUploaderKind};

        let action_label = |act: ImageInsertAction, loc: Locale| match act {
            ImageInsertAction::NoAction => loc.text("settings_img_act_none"),
            ImageInsertAction::CopyToCurrentFolder => loc.text("settings_img_act_current"),
            ImageInsertAction::CopyToAssets => loc.text("settings_img_act_assets"),
            ImageInsertAction::CopyToFilenameAssets => loc.text("settings_img_act_filename_assets"),
            ImageInsertAction::Upload => loc.text("settings_img_act_upload"),
            ImageInsertAction::CopyToCustomPath => loc.text("settings_img_act_custom"),
        };

        // ---- 1. 插入图片时… ----
        let cur_action = self.prefs.image_insert_action;
        let act_key = menu_key("settings-dd-img-action", 0);
        let action_control = self
            .menu_trigger(
                act_key,
                settings_dropdown_trigger(
                    "set-img-action-dropdown",
                    action_label(cur_action, locale),
                    self.app_menu_key() == Some(act_key),
                    pal,
                )
                .min_w(px(228.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.image_insert_action;
                    let item = |act: ImageInsertAction| {
                        MenuEntry::item(action_label(act, loc), move |this, _, cx| {
                            if this.prefs.image_insert_action != act {
                                this.prefs.image_insert_action = act;
                                storage::save_prefs(&this.prefs);
                                cx.notify();
                            }
                        })
                        .checked(cur == act)
                    };
                    let entries = vec![
                        item(ImageInsertAction::NoAction),
                        item(ImageInsertAction::CopyToCurrentFolder),
                        item(ImageInsertAction::CopyToAssets),
                        item(ImageInsertAction::CopyToFilenameAssets),
                        item(ImageInsertAction::Upload),
                        item(ImageInsertAction::CopyToCustomPath),
                    ];
                    this.toggle_trigger_menu(act_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let mut insert_rows = vec![settings_row(
            locale.text("settings_img_insert_action").to_string(),
            Some(locale.text("settings_img_insert_action_desc").to_string()),
            action_control,
            pal,
        )];

        if cur_action == ImageInsertAction::CopyToCustomPath {
            let custom_ctrl = h_flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(240.)).child(Input::new(&self.image_custom_path_input).small()))
                .child(
                    Button::new("set-img-custom-browse")
                        .outline()
                        .small()
                        .compact()
                        .icon(lucide_icon("icons/folder-open.svg"))
                        .tooltip(locale.text("settings_browse_folder"))
                        .on_click(cx.listener(|_this, _, window, cx| {
                            let prompt = Self::locale(cx).text("settings_browse_folder");
                            let dialog = cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: Some(prompt.into()),
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                let Ok(Ok(Some(paths))) = dialog.await else {
                                    return;
                                };
                                let Some(dir) = paths.into_iter().next() else {
                                    return;
                                };
                                let s = dir.to_string_lossy().into_owned();
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.prefs.image_custom_path = s.clone();
                                    storage::save_prefs(&this.prefs);
                                    this.with_sync_suppressed(|this| {
                                        this.image_custom_path_input
                                            .update(cx, |st, cx| st.set_value(s, window, cx));
                                    });
                                    cx.notify();
                                });
                            })
                            .detach();
                        })),
                )
                .into_any_element();

            insert_rows.push(settings_row(
                locale.text("settings_img_custom_path").to_string(),
                Some(locale.text("settings_img_custom_path_desc").to_string()),
                custom_ctrl,
                pal,
            ));
        }

        let insert_group = settings_group(
            locale.text("settings_img_group_insert"),
            insert_rows,
            pal,
            card_shadow,
        );

        // ---- 2. 图片语法偏好 ----
        let syntax_group = settings_group(
            locale.text("settings_img_group_syntax"),
            vec![
                settings_row(
                    locale.text("settings_img_prefer_relative").to_string(),
                    Some(locale.text("settings_img_prefer_relative_desc").to_string()),
                    Switch::new("set-img-relative")
                        .small()
                        .checked(self.prefs.image_prefer_relative)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.image_prefer_relative = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_img_dot_slash").to_string(),
                    Some(locale.text("settings_img_dot_slash_desc").to_string()),
                    Switch::new("set-img-dot-slash")
                        .small()
                        .disabled(!self.prefs.image_prefer_relative)
                        .checked(self.prefs.image_prepend_dot_slash)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.image_prepend_dot_slash = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_img_escape_url").to_string(),
                    Some(locale.text("settings_img_escape_url_desc").to_string()),
                    Switch::new("set-img-escape-url")
                        .small()
                        .checked(self.prefs.image_escape_url)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.image_escape_url = *checked;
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

        // ---- 3. 上传服务设定（PicGo app） ----
        let uploader_key = menu_key("settings-dd-img-uploader", 0);
        let uploader_control = self
            .menu_trigger(
                uploader_key,
                settings_dropdown_trigger(
                    "set-img-uploader-dropdown",
                    "PicGo (app)",
                    self.app_menu_key() == Some(uploader_key),
                    pal,
                )
                .min_w(px(180.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let entries = vec![
                        MenuEntry::item("PicGo (app)", |this, _, cx| {
                            this.prefs.image_uploader = ImageUploaderKind::PicGoApp;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })
                        .checked(this.prefs.image_uploader == ImageUploaderKind::PicGoApp),
                    ];
                    this.toggle_trigger_menu(uploader_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let picgo_path_ctrl = h_flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(270.)).child(Input::new(&self.picgo_path_input).small()))
            .child(
                Button::new("set-picgo-browse")
                    .outline()
                    .small()
                    .compact()
                    .icon(lucide_icon("icons/folder-open.svg"))
                    .tooltip(locale.text("settings_picgo_browse"))
                    .on_click(cx.listener(|_this, _, window, cx| {
                        let prompt = Self::locale(cx).text("settings_picgo_browse");
                        let dialog = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(prompt.into()),
                        });
                        cx.spawn_in(window, async move |this, cx| {
                            let Ok(Ok(Some(paths))) = dialog.await else {
                                return;
                            };
                            let Some(file) = paths.into_iter().next() else {
                                return;
                            };
                            let s = file.to_string_lossy().into_owned();
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.prefs.picgo_path = s.clone();
                                this.picgo_verify_state = PicGoVerifyState::Idle;
                                storage::save_prefs(&this.prefs);
                                this.with_sync_suppressed(|this| {
                                    this.picgo_path_input
                                        .update(cx, |st, cx| st.set_value(s, window, cx));
                                });
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            )
            .into_any_element();

        let testing = matches!(self.picgo_verify_state, PicGoVerifyState::Testing);
        let verify_actions = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(20.))
            .py(px(14.))
            .child(
                action_button("set-picgo-verify")
                    .primary()
                    .disabled(testing)
                    .when(testing, |b| {
                        b.child(
                            gpui_kit::component::spinner::Spinner::new()
                                .icon(lucide_icon("icons/loader-circle.svg"))
                                .with_size(gpui_kit::component::Size::Size(px(14.)))
                                .ease(gpui_kit::linear),
                        )
                    })
                    .label(if testing {
                        locale.text("settings_picgo_verifying")
                    } else {
                        locale.text("settings_picgo_verify")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        if matches!(this.picgo_verify_state, PicGoVerifyState::Testing) {
                            return;
                        }
                        let path = this.picgo_path_input.read(cx).value().trim().to_string();
                        if this.prefs.picgo_path != path {
                            this.prefs.picgo_path = path.clone();
                            storage::save_prefs(&this.prefs);
                        }
                        this.picgo_verify_state = PicGoVerifyState::Testing;
                        this.picgo_verify_epoch = this.picgo_verify_epoch.wrapping_add(1);
                        let req_epoch = this.picgo_verify_epoch;
                        cx.notify();
                        cx.spawn_in(window, async move |weak, cx| {
                            let outcome = cx
                                .background_spawn(async move {
                                    crate::media::picgo::verify_upload(&path)
                                })
                                .await;
                            let is_success = outcome.is_ok();
                            let mut settled_epoch = 0u64;
                            let _ = weak.update_in(cx, |this, _, cx| {
                                if this.picgo_verify_epoch != req_epoch {
                                    return;
                                }
                                this.picgo_verify_state = match outcome {
                                    Ok(url) => PicGoVerifyState::Success(url),
                                    Err(err) => PicGoVerifyState::Failed(err),
                                };
                                this.picgo_verify_epoch = this.picgo_verify_epoch.wrapping_add(1);
                                settled_epoch = this.picgo_verify_epoch;
                                cx.notify();
                            });
                            // 验证成功提示 8 秒后自动收起，也支持点击右侧 × 或离开当前页立即关闭
                            if is_success && settled_epoch != 0 {
                                cx.background_executor()
                                    .timer(Duration::from_secs(8))
                                    .await;
                                let _ = weak.update(cx, |this, cx| {
                                    if this.picgo_verify_epoch == settled_epoch
                                        && matches!(
                                            this.picgo_verify_state,
                                            PicGoVerifyState::Success(_)
                                        )
                                    {
                                        this.picgo_verify_state = PicGoVerifyState::Idle;
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .detach();
                    })),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        action_button("set-picgo-download")
                            .outline()
                            .icon(lucide_icon("icons/download.svg"))
                            .label(locale.text("settings_picgo_download"))
                            .on_click(|_, _, cx| {
                                cx.open_url(crate::media::picgo::PICGO_DOWNLOAD_URL);
                            }),
                    )
                    .child(
                        h_flex()
                            .id("set-picgo-docs")
                            .h(px(34.))
                            .px(px(8.))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(pal.accent)
                            .hover(move |s| s.bg(pal.hover_bg))
                            .on_click(|_, _, cx| {
                                cx.open_url(crate::media::picgo::PICGO_DOCS_URL);
                            })
                            .child(locale.text("settings_picgo_docs"))
                            .child(
                                Icon::default()
                                    .path("icons/external-link.svg")
                                    .size(px(12.5))
                                    .text_color(pal.accent),
                            ),
                    ),
            )
            .into_any_element();

        let mut upload_rows = vec![
            settings_row(
                locale.text("settings_img_uploader").to_string(),
                Some(locale.text("settings_img_uploader_desc").to_string()),
                uploader_control,
                pal,
            ),
            settings_row(
                locale.text("settings_picgo_path").to_string(),
                Some(locale.text("settings_picgo_path_desc").to_string()),
                picgo_path_ctrl,
                pal,
            ),
            verify_actions,
        ];

        let dark = theme::is_dark(cx);
        match &self.picgo_verify_state {
            PicGoVerifyState::Success(url) => {
                let (fg, bg) = AlertKind::Tip.colors(dark);
                let url_s = url.clone();
                upload_rows.push(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(8.))
                        .px(px(20.))
                        .py(px(12.))
                        .bg(bg)
                        .child(
                            Icon::default()
                                .path("icons/check.svg")
                                .size(px(14.))
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(fg),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(locale.text("settings_picgo_verify_ok")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .text_color(pal.text_muted)
                                        .child(url_s),
                                ),
                        )
                        .child(
                            Button::new("set-picgo-verify-ok-dismiss")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/x.svg"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_picgo_verify_result();
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            PicGoVerifyState::Failed(err) => {
                let (fg, bg) = AlertKind::Caution.colors(dark);
                let err_s = err.clone();
                upload_rows.push(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(8.))
                        .px(px(20.))
                        .py(px(12.))
                        .bg(bg)
                        .child(
                            Icon::default()
                                .path("icons/octagon-alert.svg")
                                .size(px(14.))
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(fg),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(locale.text("settings_picgo_verify_fail")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .text_color(pal.text_muted)
                                        .child(err_s),
                                ),
                        )
                        .child(
                            Button::new("set-picgo-verify-fail-dismiss")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/x.svg"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_picgo_verify_result();
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            PicGoVerifyState::Idle | PicGoVerifyState::Testing => {}
        }

        let upload_group = settings_group(
            locale.text("settings_img_group_upload"),
            upload_rows,
            pal,
            card_shadow,
        );

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(insert_group)
            .child(syntax_group)
            .child(upload_group)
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
                        update_state_from_outcome(check_github_release_update(
                            &current_version,
                            |url, headers| {
                                platform::fetch_url_bytes_with_headers(url, "GET", headers)
                                    .map(|(status, _, body)| (status, body))
                                    .map_err(|err| err.to_string())
                            },
                        ))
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
                            // 存在校验资产时采用 fail-closed：拉取或解析失败即中止安装，绝不跳过校验直接执行未知二进制
                            let (st, _, sha_bytes) = platform::fetch_url_bytes_with_headers(
                                sha_url,
                                "GET",
                                &[("Accept", "*/*")],
                            )
                            .map_err(|e| format!("failed to fetch SHA-256 checksum: {e}"))?;
                            if !(200..300).contains(&st) {
                                return Err(format!("failed to fetch SHA-256 checksum: HTTP {st}"));
                            }
                            let text = String::from_utf8_lossy(&sha_bytes);
                            let parsed = platform::updater::parse_sha256_text(
                                &text,
                                exe_name.as_deref(),
                            )
                            .ok_or_else(|| "SHA-256 checksum file does not contain matching entry".to_string())?;
                            Some(parsed)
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

                    let mut child = match platform::updater::spawn_hot_handoff_process(
                        &current_exe,
                        &snap_path,
                        &token,
                    ) {
                        Ok(c) => c,
                        Err(err) => {
                            guard.rollback();
                            let _ = std::fs::remove_file(&snap_path);
                            return Err(err);
                        }
                    };

                    let ready = ready_rx
                        .recv_timeout(std::time::Duration::from_secs(14))
                        .unwrap_or(false);
                    if ready {
                        guard.commit();
                        Ok(())
                    } else {
                        // 超时回滚前先结束卡住的新进程，避免可执行文件句柄占用阻止替换
                        let _ = child.kill();
                        let _ = child.wait();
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

    /// 与 Plume 设置中心视觉体系完全统一的版本更新说明详情页（直接解析内嵌 CHANGELOG.md / CHANGELOG.zh-CN.md）。
    fn render_settings_release_notes(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> Div {
        let dark = theme::is_dark(cx);
        let current_ver = env!("CARGO_PKG_VERSION");
        let releases = parsed_changelog(locale);
        let sel = self
            .release_notes_selected
            .filter(|&ix| ix < releases.len());
        let current_badge = locale.text("settings_release_notes_current");

        // 顶部返回按钮与页面标题行（与设置各页 22px 标题节奏一致）
        let back_btn = h_flex()
            .id("rn-back-about")
            .h(px(28.))
            .px(px(8.))
            .ml(px(-8.))
            .gap(px(5.))
            .items_center()
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(pal.text_muted)
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .on_click(cx.listener(|this, _, _, cx| {
                this.about_release_notes_open = false;
                this.settings_anim_epoch = this.settings_anim_epoch.wrapping_add(1);
                this.settings_scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }))
            .child(
                Icon::default()
                    .path("icons/arrow-left.svg")
                    .size(px(13.5))
                    .flex_shrink_0(),
            )
            .child(locale.text("settings_release_notes_back_about"));

        let subtitle = locale.format("settings_release_notes_subtitle", "version", &current_ver);

        let header = v_flex()
            .w_full()
            .gap(px(8.))
            .child(h_flex().child(back_btn))
            .child(
                h_flex()
                    .w_full()
                    .items_end()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(locale.text("settings_release_notes_dialog_title")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        action_button("rn-open-github-releases")
                            .outline()
                            .icon(lucide_icon("icons/external-link.svg"))
                            .label(locale.text("settings_release_notes_github"))
                            .on_click(|_, _, cx| {
                                cx.open_url(PROJECT_RELEASES_URL);
                            }),
                    ),
            );

        // 版本筛选胶囊条（沿用 Plume 克制的中性卡片浮起态，无刺眼彩色边框）
        let mut version_strip = h_flex().w_full().flex_wrap().items_center().gap(px(6.));
        for (ix, rel) in releases.iter().enumerate() {
            let active = sel == Some(ix);
            let is_current = rel.version == current_ver;
            let shadow = card_shadow.to_vec();
            version_strip = version_strip.child(
                h_flex()
                    .id(("rn-ver-pill", ix))
                    .h(px(32.))
                    .px(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active { pal.text } else { pal.text_muted })
                    .when(active, |d| {
                        d.bg(pal.card_surface)
                            .border_color(pal.border)
                            .shadow(shadow)
                    })
                    .when(!active, |d| {
                        d.border_color(transparent_black())
                            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.release_notes_selected != Some(ix) {
                            this.release_notes_selected = Some(ix);
                            cx.notify();
                        }
                    }))
                    .when(is_current, |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .size(px(6.))
                                .rounded_full()
                                .bg(pal.accent),
                        )
                    })
                    .child(format!("v{}", rel.version)),
            );
        }

        if releases.len() > 1 {
            let is_all = sel.is_none();
            let shadow = card_shadow.to_vec();
            version_strip = version_strip.child(
                h_flex()
                    .id("rn-ver-pill-all")
                    .h(px(32.))
                    .px(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .font_weight(if is_all {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_all { pal.text } else { pal.text_muted })
                    .when(is_all, |d| {
                        d.bg(pal.card_surface)
                            .border_color(pal.border)
                            .shadow(shadow)
                    })
                    .when(!is_all, |d| {
                        d.border_color(transparent_black())
                            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.release_notes_selected.is_some() {
                            this.release_notes_selected = None;
                            cx.notify();
                        }
                    }))
                    .child(locale.text("settings_release_notes_all"))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_dimmed)
                            .child(releases.len().to_string()),
                    ),
            );
        }

        // 版本详情列表（严格对齐设置页 settings_group / settings_row 卡片体系）
        let visible_releases: Vec<&ChangelogRelease> = match sel {
            Some(ix) => releases.get(ix).into_iter().collect(),
            None => releases.iter().collect(),
        };

        let mut content_col = v_flex().w_full().gap(px(26.));
        for (r_ix, rel) in visible_releases.into_iter().enumerate() {
            let is_current = rel.version == current_ver;
            let total_items: usize = rel.sections.iter().map(|s| s.items.len()).sum();
            let count_text =
                locale.format("settings_release_notes_items_count", "count", &total_items);
            let meta_right = match &rel.date {
                Some(date) => format!("{date}  ·  {count_text}"),
                None => count_text,
            };

            let mut rel_col = v_flex().w_full().gap(px(16.)).when(r_ix > 0, |d| {
                d.pt(px(22.)).border_t_1().border_color(pal.subtle_border)
            });

            // 版本标题头（简洁单行，左版本号 + 轻徽标，右发布日期与更新条目数）
            rel_col = rel_col.child(
                h_flex()
                    .w_full()
                    .px(px(4.))
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(16.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(format!("Plume v{}", rel.version)),
                            )
                            .when(is_current, |d| {
                                d.child(
                                    Tag::custom(
                                        pal.accent.opacity(0.11),
                                        pal.accent,
                                        transparent_black(),
                                    )
                                    .xsmall()
                                    .rounded_full()
                                    .px(px(7.))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(current_badge),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(pal.text_dimmed)
                            .child(meta_right),
                    ),
            );

            for sec in &rel.sections {
                let mut card = v_flex()
                    .w_full()
                    .rounded(px(12.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .shadow(card_shadow.to_vec())
                    .overflow_hidden();

                for (item_ix, item) in sec.items.iter().enumerate() {
                    if item_ix > 0 {
                        card = card.child(Separator::horizontal());
                    }
                    let (lead, body_text) = split_changelog_bullet(item);
                    let row_el: AnyElement = match lead {
                        Some(prefix) if !body_text.is_empty() => v_flex()
                            .w_full()
                            .px(px(20.))
                            .py(px(14.))
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(render_changelog_styled_text(
                                        &prefix, pal, dark, true,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(19.5))
                                    .text_color(pal.text_muted)
                                    .child(render_changelog_styled_text(
                                        &body_text, pal, dark, false,
                                    )),
                            )
                            .into_any_element(),
                        Some(prefix) => div()
                            .w_full()
                            .px(px(20.))
                            .py(px(13.))
                            .text_size(px(13.5))
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text)
                            .child(render_changelog_styled_text(&prefix, pal, dark, true))
                            .into_any_element(),
                        None => h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(10.))
                            .px(px(20.))
                            .py(px(13.))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .mt(px(8.))
                                    .size(px(4.5))
                                    .rounded_full()
                                    .bg(pal.text_dimmed.opacity(0.65)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .line_height(px(20.5))
                                    .text_color(pal.text_muted)
                                    .child(render_changelog_styled_text(
                                        &body_text, pal, dark, false,
                                    )),
                            )
                            .into_any_element(),
                    };
                    card = card.child(row_el);
                }

                let mut group = v_flex().w_full().gap(px(8.));
                if !sec.title.is_empty() {
                    group = group.child(
                        h_flex()
                            .w_full()
                            .px(px(4.))
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Icon::default()
                                            .path(section_icon_path(&sec.title))
                                            .size(px(13.))
                                            .flex_shrink_0()
                                            .text_color(pal.text_dimmed),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(sec.title.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child(sec.items.len().to_string()),
                            ),
                    );
                }
                group = group.child(card);
                rel_col = rel_col.child(group);
            }

            content_col = content_col.child(rel_col);
        }

        v_flex()
            .w_full()
            .items_center()
            .px(px(36.))
            .py(px(32.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .gap(px(20.))
                    .child(header)
                    .child(version_strip)
                    .child(content_col),
            )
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

        // 卡片 2：当前版本说明（点击平滑进入设置内嵌版本详情页，内容直接同步自 CHANGELOG）
        let release_summary_desc = parsed_changelog(locale).first().map(|rel| {
            let count: usize = rel.sections.iter().map(|s| s.items.len()).sum();
            let count_label =
                locale.format("settings_release_notes_items_count", "count", &count);
            match &rel.date {
                Some(date) => format!("v{} · {date} · {count_label}", rel.version),
                None => format!("v{} · {count_label}", rel.version),
            }
        });
        let release_notes_card = standalone_card(
            settings_row(
                locale.text("settings_release_notes_title").to_string(),
                release_summary_desc,
                action_button("set-release-notes")
                    .outline()
                    .label(locale.text("settings_view_release_notes"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.about_release_notes_open = true;
                        this.release_notes_selected = Some(0);
                        this.settings_anim_epoch = this.settings_anim_epoch.wrapping_add(1);
                        this.settings_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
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

    #[test]
    fn changelog_parser_reads_embedded_and_multi_version_history() {
        let embedded_en = parse_changelog_releases(EMBEDDED_CHANGELOG_EN);
        let embedded_zh = parse_changelog_releases(EMBEDDED_CHANGELOG_ZH);
        assert!(!embedded_en.is_empty(), "CHANGELOG.md must contain at least one release");
        assert_eq!(embedded_en[0].version, env!("CARGO_PKG_VERSION"));
        assert!(!embedded_en[0].sections.is_empty());
        let en_versions: Vec<&str> = embedded_en.iter().map(|r| r.version.as_str()).collect();
        let zh_versions: Vec<&str> = embedded_zh.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(
            en_versions, zh_versions,
            "CHANGELOG.md and CHANGELOG.zh-CN.md must list identical release versions"
        );

        let sample = "# Changelog\n\n## [0.4.0] - 2026-12-20\n### 新增功能\n- **新特性**：支持插件\n\n## [0.3.1] - 2026-12-04\n### 问题修复\n- 修复问题 A\n";
        let parsed = parse_changelog_releases(sample);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].version, "0.4.0");
        assert_eq!(parsed[0].date.as_deref(), Some("2026-12-20"));
        assert_eq!(parsed[1].version, "0.3.1");
        assert_eq!(parsed[1].sections[0].items, vec!["修复问题 A".to_string()]);
    }

    #[test]
    fn changelog_inline_parser_handles_code_bold_and_utf8() {
        let (plain, spans) = parse_changelog_inline("支持 `<font>` 与 **中文高亮** 🎉 完整渲染");
        assert_eq!(plain, "支持 <font> 与 中文高亮 🎉 完整渲染");
        assert_eq!(spans.len(), 2);
        assert_eq!(&plain[spans[0].0.clone()], "<font>");
        assert_eq!(spans[0].1, InlineSpanKind::Code);
        assert_eq!(&plain[spans[1].0.clone()], "中文高亮");
        assert_eq!(spans[1].1, InlineSpanKind::Bold);
    }
}
