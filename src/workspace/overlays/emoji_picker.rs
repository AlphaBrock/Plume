//! Emoji 表情符号选择器浮层（支持双语搜索、最近使用、随机抽选与分类导航）。

use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, Window, anchored, deferred, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;

use crate::markdown::emoji;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EmojiPickerState, EmojiTarget, OverlayKind};

impl MarkdownWorkspace {
    /// Emoji 表情符号选择器（支持双向进退场与 `reduce_motion`）。
    pub(in crate::workspace) fn render_emoji_picker_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active = self.overlay.emoji_picker.clone();
        let last_slot =
            window.use_keyed_state("emoji-picker-last", cx, |_, _| None::<EmojiPickerState>);
        if let Some(cur) = active.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let presence = motion::overlay_presence_with(
            "emoji-picker-presence",
            active.is_some(),
            self.overlay.emoji_anim_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        if !presence.visible() {
            if last_slot.read(cx).is_some() {
                last_slot.update(cx, |s, _| *s = None);
            }
            return None;
        }
        let picker = active.or_else(|| last_slot.read(cx).clone())?;
        let interactive = presence.open;
        let emoji_target = picker.target;
        let locale = Self::locale(cx);
        let query = self.emoji_search_input.read(cx).value().trim().to_string();
        let searching = !query.is_empty();
        let cats = emoji::categories();
        let active_cat = picker.category_idx.min(cats.len());

        let mut grid_box = v_flex()
            .id("emoji-picker-scroll")
            .w_full()
            .h(px(264.))
            .px(px(12.))
            .py(px(6.))
            .gap(px(8.));

        let render_emoji_grid = |glyphs: Vec<(&'static str, &'static str)>,
                                 id_base: usize,
                                 cx: &mut Context<Self>| {
            let mut rows = v_flex().gap(px(2.));
            for (r_ix, chunk) in glyphs.chunks(emoji::PER_LINE).enumerate() {
                let mut row = h_flex().items_center().gap(px(2.));
                for (c_ix, &(glyph, tip)) in chunk.iter().enumerate() {
                    let g_str = glyph.to_string();
                    row = row.child(
                        div()
                            .id(("em-cell", id_base + r_ix * 100 + c_ix))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(7.))
                            .cursor_pointer()
                            .text_size(px(21.))
                            .hover(move |s| s.bg(pal.hover_bg))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_picked_emoji(&g_str, true, window, cx);
                            }))
                            .child(glyph),
                    );
                }
                rows = rows.child(row);
            }
            rows
        };

        let emoji_cat_label = |cat_key: &str| -> &'static str {
            match cat_key {
                "emoji_cat_smileys" => locale.text("emoji_cat_smileys"),
                "emoji_cat_animals" => locale.text("emoji_cat_animals"),
                "emoji_cat_food" => locale.text("emoji_cat_food"),
                "emoji_cat_activities" => locale.text("emoji_cat_activities"),
                "emoji_cat_places" => locale.text("emoji_cat_places"),
                "emoji_cat_objects" => locale.text("emoji_cat_objects"),
                _ => locale.text("emoji_cat_symbols"),
            }
        };

        if searching {
            let hits = emoji::search(&query);
            if hits.is_empty() {
                grid_box = grid_box.child(
                    div()
                        .w_full()
                        .py(px(40.))
                        .text_center()
                        .text_xs()
                        .text_color(pal.text_dimmed)
                        .child(locale.text("emoji_empty")),
                );
            } else {
                let items: Vec<(&'static str, &'static str)> =
                    hits.into_iter().map(|e| (e.as_str(), e.name())).collect();
                grid_box = grid_box.child(render_emoji_grid(items, 90_000, cx));
            }
        } else if active_cat == 0 {
            // 「最近」+ 常用「表情符号」首屏预览
            let mut recent_glyphs: Vec<(&'static str, &'static str)> = Vec::new();
            for s in &self.prefs.recent_emojis {
                if let Some(e) = emojis::get(s).filter(|e| emoji::is_supported_emoji(e)) {
                    recent_glyphs.push((e.as_str(), e.name()));
                }
            }
            for &def in emoji::DEFAULT_RECENT {
                if recent_glyphs.len() >= emoji::PER_LINE {
                    break;
                }
                if !recent_glyphs.iter().any(|(g, _)| *g == def)
                    && let Some(e) = emojis::get(def).filter(|e| emoji::is_supported_emoji(e))
                {
                    recent_glyphs.push((e.as_str(), e.name()));
                }
            }
            grid_box = grid_box
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .child(locale.text("emoji_cat_recent")),
                )
                .child(render_emoji_grid(recent_glyphs, 10_000, cx));

            if let Some(smileys) = cats.first() {
                let preview: Vec<(&'static str, &'static str)> = smileys
                    .emojis
                    .iter()
                    .take(60)
                    .map(|e| (e.as_str(), e.name()))
                    .collect();
                grid_box = grid_box
                    .child(
                        div()
                            .pt(px(4.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_muted)
                            .child(emoji_cat_label(smileys.locale_key)),
                    )
                    .child(render_emoji_grid(preview, 20_000, cx));
            }
        } else if let Some(cat) = cats.get(active_cat - 1) {
            let items: Vec<(&'static str, &'static str)> =
                cat.emojis.iter().map(|e| (e.as_str(), e.name())).collect();
            grid_box = grid_box
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .child(emoji_cat_label(cat.locale_key)),
                )
                .child(render_emoji_grid(items, active_cat * 10_000, cx));
        }

        // 底部 8 个分类图标导航栏（最近 + 7 个分类）
        let mut nav_bar = h_flex()
            .w_full()
            .h(px(42.))
            .px(px(10.))
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(pal.subtle_border);

        let nav_tabs: Vec<(usize, &'static str, &'static str)> = std::iter::once((
            0usize,
            "icons/clock.svg",
            locale.text("emoji_cat_recent"),
        ))
        .chain(
            cats.iter()
                .enumerate()
                .map(|(i, c)| (i + 1, c.icon, emoji_cat_label(c.locale_key))),
        )
        .collect();

        for (tab_idx, icon_path, tip) in nav_tabs {
            let is_active = !searching && active_cat == tab_idx;
            nav_bar = nav_bar.child(
                Button::new(("em-nav", tab_idx))
                    .ghost()
                    .size(px(32.))
                    .p_0()
                    .rounded(px(8.))
                    .selected(is_active)
                    .tooltip(tip)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(p) = &mut this.overlay.emoji_picker {
                            p.category_idx = tab_idx;
                            cx.notify();
                        }
                    }))
                    .child(
                        Icon::default()
                            .path(icon_path)
                            .size(px(17.))
                            .text_color(if is_active { pal.text } else { pal.text_dimmed }),
                    ),
            );
        }

        let is_alert_target = matches!(picker.target, EmojiTarget::AlertBlock(_));
        let shuffle_tip = locale.text("emoji_random");

        let panel = theme::floating_panel(cx)
            .w(px(388.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .w_full()
                    .px(px(12.))
                    .pt(px(12.))
                    .pb(px(6.))
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .rounded(px(8.))
                            .bg(pal.paper_bg)
                            .border_1()
                            .border_color(pal.border)
                            .px(px(4.))
                            .child(
                                text_field::input(&self.emoji_search_input)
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
                            ),
                    )
                    .child(
                        Button::new("emoji-random-btn")
                            .outline()
                            .size(px(32.))
                            .p_0()
                            .rounded(px(8.))
                            .tooltip(shuffle_tip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let em = emoji::random_emoji(this.overlay.next_emoji_seed(7));
                                this.apply_picked_emoji(em, false, window, cx);
                            }))
                            .child(
                                Icon::default()
                                    .path("icons/shuffle.svg")
                                    .size(px(15.))
                                    .text_color(pal.text_muted),
                            ),
                    )
                    .when(is_alert_target, |d| {
                        let reset_tip = locale.text("emoji_reset_default");
                        d.child(
                            Button::new("emoji-reset-btn")
                                .outline()
                                .size(px(32.))
                                .p_0()
                                .rounded(px(8.))
                                .tooltip(reset_tip)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_picked_emoji("", false, window, cx);
                                }))
                                .child(
                                    Icon::default()
                                        .path("icons/x.svg")
                                        .size(px(14.))
                                        .text_color(pal.text_muted),
                                ),
                        )
                    }),
            )
            .child(grid_box.overflow_y_scrollbar())
            .child(nav_bar);

        let panel = panel.when(interactive, |d| {
            d.on_mouse_down_out(cx.listener(move |this, _, window, cx| {
                this.dismiss_on_outside(OverlayKind::Emoji(emoji_target), window, cx)
            }))
        });

        Some(
            deferred(
                anchored()
                    .position(picker.anchor)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(12.))
                    .child(presence.apply(panel, motion::PopoverDirection::Down(6.0))),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

}
