//! 主页软件设置内容视图（常规与外观、编辑器、存储与系统、关于与版本更新检查）。

mod about;
mod agent;
mod changelog;
mod editor;
mod general;
mod image;
mod shortcuts;
mod system;

use std::sync::{Arc, OnceLock};

use gpui_kit::{BoxShadow, Div, RenderImage};

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled, Window,
    div, px,
};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::component::separator::Separator;
use gpui_kit::prelude::*;

use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::SettingsPage;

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
}
