//! 设置页「快捷键」：按标签分页列出全部快捷键，搜索时跨标签查找。

use gpui_kit::{AnyElement, Context, FontWeight, IntoElement, ParentElement, Styled, div, px};
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::ui::{motion, text_field};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::shortcuts_drawer::{
    ShortcutPage, ShortcutSection, render_key_combos, shortcut_sections,
};

impl MarkdownWorkspace {
    pub(super) fn render_settings_shortcuts(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let query = self.shortcuts_filter_input.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let page = self.shortcuts_page;

        let search_box = h_flex()
            .w_full()
            .h(px(38.))
            .gap(px(8.))
            .rounded(px(10.))
            .bg(pal.text.opacity(0.05))
            .px(px(12.))
            .child(
                Icon::default()
                    .path("icons/search.svg")
                    .size(px(15.))
                    .flex_shrink_0()
                    .text_color(pal.text_dimmed),
            )
            .child(
                div().flex_1().min_w_0().child(
                    text_field::input(&self.shortcuts_filter_input)
                        .appearance(false)
                        .bordered(false)
                        .cleanable(true),
                ),
            );

        let sections: Vec<ShortcutSection> = shortcut_sections(locale)
            .into_iter()
            .filter(|section| searching || section.group.page() == page)
            .map(|section| section.filtered(&query))
            .filter(|section| !section.rows.is_empty())
            .collect();
        // 只有一组时标签已经说明了是什么，不再写一遍标题
        let titled = searching || sections.len() > 1;
        let mut list = v_flex().w_full().gap(px(24.));
        if sections.is_empty() {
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
        for section in sections {
            list = list.child(render_section(section, titled, pal));
        }

        let body = v_flex().w_full().gap(px(16.)).child(search_box);
        if searching {
            return body.child(list).into_any_element();
        }
        body.child(
            TabBar::new("settings-shortcut-pages")
                .segmented()
                .w_full()
                .selected_index(page as usize)
                .on_click(cx.listener(|this, ix: &usize, _, cx| {
                    this.shortcuts_page = ShortcutPage::ALL[*ix];
                    cx.notify();
                }))
                .children(ShortcutPage::ALL.map(|page| Tab::new().flex_1().label(page.label(locale)))),
        )
        .child(motion::fade_in(list, ("settings-shortcut-page", page as usize)))
        .into_any_element()
    }
}

fn render_section(section: ShortcutSection, titled: bool, pal: Palette) -> impl IntoElement {
    let mut card = v_flex()
        .w_full()
        .rounded(px(12.))
        .bg(pal.card_surface)
        .border_1()
        .border_color(pal.border)
        .overflow_hidden();
    for (ix, row) in section.rows.into_iter().enumerate() {
        if ix > 0 {
            card = card.child(div().w_full().px(px(16.)).child(Separator::horizontal()));
        }
        card = card.child(
            h_flex()
                .w_full()
                .min_h(px(44.))
                .justify_between()
                .gap(px(16.))
                .px(px(16.))
                .py(px(8.))
                .child(div().flex_1().min_w_0().text_size(px(13.5)).text_color(pal.text).child(row.label))
                .child(render_key_combos(row.combos, 340.0, pal)),
        );
    }
    v_flex()
        .w_full()
        .gap(px(10.))
        .when(titled, |d| {
            d.child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text)
                    .child(section.title),
            )
        })
        .child(card)
}
