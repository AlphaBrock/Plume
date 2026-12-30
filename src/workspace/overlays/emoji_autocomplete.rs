//! 输入 `:keyword` 触发的行内 Emoji 自动补全浮层（受设置中心「开启 Emoji 自动补全」开关控制）。

use gpui_kit::{
    AnyElement, Bounds, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, StatefulInteractiveElement, Styled, Window, deferred, div, px,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::markdown::emoji;
use crate::markdown::richtext::{LeafAddr, clamp_str_boundary};
use crate::storage;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::overlays::anchor::typing_menu;
use crate::workspace::types::EmojiAutocompleteState;

const MAX_EMOJI_SUGGESTIONS: usize = 8;

impl MarkdownWorkspace {
    /// 根据当前叶子与光标位置同步 `:keyword` Emoji 自动补全浮层状态。
    pub(in crate::workspace) fn sync_emoji_autocomplete(&mut self, addr: LeafAddr, caret: usize, cx: &mut Context<Self>) {
        // 光标在 `[[…` 里时补的是文件名
        if self.sync_wiki_autocomplete(addr, caret, cx)
            || !self.prefs.emoji_autocomplete
            || self.doc.leaf_rich_text(addr).is_none()
            || self.overlay.slash_menu.is_some()
            || self.overlay.fence_menu.is_some()
        {
            self.overlay.emoji_autocomplete = None;
            return;
        }
        let text = self.doc.leaf_rendered_text(addr);
        let end = clamp_str_boundary(&text, caret);
        let before = &text[..end];
        let Some(colon) = before.rfind(':') else {
            self.overlay.emoji_autocomplete = None;
            return;
        };
        // 冒号必须在行首或空白/标点之后，避免网址 `https://` 或时间 `12:30` 误触发
        let before_colon = &before[..colon];
        let valid_boundary = before_colon.is_empty()
            || before_colon
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '[' | '（' | '【' | '「' | '，' | '。'));
        if !valid_boundary {
            self.overlay.emoji_autocomplete = None;
            return;
        }
        let query = &before[colon + 1..];
        if query.is_empty()
            || query.chars().count() > 24
            || query.chars().any(|c| c.is_whitespace() || c == ':' || c == '/')
        {
            self.overlay.emoji_autocomplete = None;
            return;
        }
        let matches = emoji::search(query);
        if matches.is_empty() {
            self.overlay.emoji_autocomplete = None;
            return;
        }
        let count = matches.len().min(MAX_EMOJI_SUGGESTIONS);
        let was_none = self.overlay.emoji_autocomplete.is_none();
        let selected = self
            .overlay.emoji_autocomplete
            .as_ref()
            .filter(|st| st.addr == addr && st.trigger_offset == colon)
            .map_or(0, |st| st.selected.min(count.saturating_sub(1)));
        if was_none {
            self.overlay.bump_emoji_ac_anim();
        }
        self.overlay.emoji_autocomplete = Some(EmojiAutocompleteState {
            addr,
            trigger_offset: colon,
            query: query.to_string(),
            selected,
        });
    }

    pub(in crate::workspace) fn emoji_autocomplete_matches(
        &self,
    ) -> Vec<&'static emojis::Emoji> {
        let Some(ac) = self.overlay.emoji_autocomplete.as_ref() else {
            return Vec::new();
        };
        emoji::search(&ac.query)
            .into_iter()
            .take(MAX_EMOJI_SUGGESTIONS)
            .collect()
    }

    /// 选中并应用自动补全的 Emoji，替换 `:keyword` 并记录最近使用。
    pub(in crate::workspace) fn apply_emoji_autocomplete(
        &mut self,
        glyph: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ac) = self.overlay.emoji_autocomplete.take() else {
            return;
        };
        let end = self.cursor_head.index;
        let text = self.doc.leaf_rendered_text(ac.addr);
        let start = clamp_str_boundary(&text, ac.trigger_offset);
        let stop = clamp_str_boundary(&text, end).max(start);
        let (pos, _) = self.doc.replace_in_leaf(ac.addr, start..stop, glyph);
        self.prefs.record_emoji(glyph);
        storage::save_prefs(&self.prefs);
        self.place_caret(ac.addr, Caret::new(pos), false);
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn render_emoji_autocomplete_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active: Option<(Bounds<Pixels>, EmojiAutocompleteState)> =
            self.overlay.emoji_autocomplete.as_ref().and_then(|ac| {
                if emoji::search(&ac.query).is_empty() {
                    return None;
                }
                Some((self.typing_spot(ac.addr, ac.trigger_offset)?, ac.clone()))
            });

        let last_slot = window.use_keyed_state(
            "emoji-ac-last",
            cx,
            |_, _| None::<(Bounds<Pixels>, EmojiAutocompleteState)>,
        );
        if let Some(cur) = active.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let presence = motion::overlay_presence_with(
            "emoji-ac-presence",
            active.is_some(),
            self.overlay.emoji_ac_anim_epoch,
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
        let (spot, ac) = active.or_else(|| last_slot.read(cx).clone())?;
        let items: Vec<&'static emojis::Emoji> = emoji::search(&ac.query)
            .into_iter()
            .take(MAX_EMOJI_SUGGESTIONS)
            .collect();
        if items.is_empty() {
            return None;
        }
        let interactive = presence.open;
        let selected = ac.selected.min(items.len() - 1);
        let lens_y = motion::spring_px(
            "emoji-ac-lens-y",
            selected as f32 * motion::lens_pitch(30.0, 2.0, window),
            motion::LENS_SPRING,
            window,
            cx,
        );

        let mut list = v_flex()
            .relative()
            .w_full()
            .gap(px(2.))
            .child(motion::offset(
                0.0,
                lens_y,
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(30.))
                    .rounded(px(6.))
                    .bg(pal.popover_active_bg),
            ));
        for (ix, em) in items.into_iter().enumerate() {
            let is_sel = ix == selected;
            let glyph = em.as_str().to_string();
            let code_label = em
                .shortcode()
                .map(|s| format!(":{s}:"))
                .unwrap_or_else(|| em.name().to_string());
            let hover_bg = pal.hover_bg;
            list = list.child(
                h_flex()
                    .id(("emoji-ac-item", ix))
                    .w_full()
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(!is_sel, |d| d.hover(move |s| s.bg(hover_bg)))
                    .when(interactive, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_emoji_autocomplete(&glyph, window, cx);
                            }))
                    })
                    .child(div().text_size(px(15.)).child(em.as_str()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font(theme::mono_font())
                            .text_size(px(12.))
                            .text_color(if is_sel { pal.text } else { pal.text_muted })
                            .child(code_label),
                    ),
            );
        }

        let card = theme::floating_panel(cx)
            .w(px(230.))
            .p(px(6.))
            .when(interactive, |d| {
                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .child(list);

        let (place, dir) = typing_menu(spot, px(32. * MAX_EMOJI_SUGGESTIONS as f32 + 12.), window);
        Some(deferred(place.child(presence.apply(card, dir))).with_priority(2).into_any_element())
    }
}
