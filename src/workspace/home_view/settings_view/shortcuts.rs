//! 设置页「快捷键」分组：按类别列出全部快捷键。

use gpui_kit::BoxShadow;

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, div, px};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::component::input::Input;
use gpui_kit::prelude::*;

use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;

use super::settings_group_with_intro;

impl MarkdownWorkspace {
    pub(super) fn render_settings_shortcuts(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::workspace::chrome::shortcuts_drawer::{render_key_combos, shortcut_sections};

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
}
