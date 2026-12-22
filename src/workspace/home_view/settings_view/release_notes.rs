//! 设置页「关于」里的版本说明页：按时间倒序列出各版本，收起时只有版本号和日期，展开后按分类看说明。
//! 内容来自 `changelog.rs` 解析好的内置更新日志，不联网。

use std::ops::Range;

use gpui_kit::{
    AnyElement, BoxShadow, Context, Div, FontWeight, HighlightStyle, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledText, TextRun, Window, div, point, px, rgb, rgba,
    transparent_black,
};
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ElementExt, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::platform::updater::GITHUB_RELEASES_PAGE_URL;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::{NotesRow, NotesStep};
use crate::workspace::types::{SettingsPage, UpdateCheckState, action_button, lucide_icon};

use super::changelog::{
    ChangeKind, ChangelogItem, ChangelogRelease, ChangelogText, InlineSpanKind, parsed_changelog,
};

const PAGE_PAD_X: f32 = 36.0;
const PAGE_MAX_W: f32 = 680.0;
const CARD_PAD_X: f32 = 20.0;
/// 分类图标和圆点所在的左侧窄栏，说明文字和分类名都从它右边对齐
const GUTTER: f32 = 21.0;
/// 说明右侧留给展开箭头的宽度
const CHEVRON_W: f32 = 24.0;
const BODY_SIZE: f32 = 13.0;
const BODY_LINE: f32 = 20.5;

/// 超过 `FULL_LINES` 行的说明先收成 `CLAMPED_LINES` 行；只多出一行的不收，免得为了一行再点一次
const FULL_LINES: usize = 3;
const CLAMPED_LINES: usize = 2;

fn needs_clamp(lines: usize) -> bool {
    lines > FULL_LINES
}

/// 说明文字的可用宽度；`viewport_w` 是设置页滚动区的宽度
fn body_text_width(viewport_w: f32) -> f32 {
    let page = (viewport_w - PAGE_PAD_X * 2.0).min(PAGE_MAX_W);
    (page - 2.0 - CARD_PAD_X * 2.0 - GUTTER - CHEVRON_W).max(1.0)
}

/// 要让 `top..bottom` 露出来该滚到哪里（都是内容坐标），已经看得见时返回 `None`。
/// 比视口还高的一段先看到开头
fn scroll_to_show(top: f32, bottom: f32, scrolled: f32, view_h: f32) -> Option<f32> {
    const MARGIN: f32 = 16.0;
    let (top, bottom) = ((top - MARGIN).max(0.0), bottom + MARGIN);
    if top < scrolled || bottom - top > view_h {
        ((top - scrolled).abs() > 0.5).then_some(top)
    } else if bottom > scrolled + view_h {
        Some(bottom - view_h)
    } else {
        None
    }
}

/// 有新版本、正在下载或安装时，版本说明页也显示更新卡片
fn shows_update(state: &UpdateCheckState) -> bool {
    matches!(
        state,
        UpdateCheckState::Available(_)
            | UpdateCheckState::Downloading { .. }
            | UpdateCheckState::Installing { .. }
    )
}

fn kind_icon(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "icons/sparkles.svg",
        ChangeKind::Improved => "icons/sliders-horizontal.svg",
        ChangeKind::Fixed => "icons/check.svg",
        ChangeKind::Other => "icons/file-text.svg",
    }
}

fn styled_text(text: &ChangelogText, pal: Palette, dark: bool) -> StyledText {
    let code_bg: Hsla = if dark { rgba(0xffffff16).into() } else { rgb(0xf0f1f4).into() };
    let highlights: Vec<(Range<usize>, HighlightStyle)> = text
        .spans
        .iter()
        .map(|(range, kind)| {
            let mut style = HighlightStyle { color: Some(pal.text), ..Default::default() };
            match kind {
                InlineSpanKind::Code => style.background_color = Some(code_bg),
                InlineSpanKind::Bold => style.font_weight = Some(FontWeight::SEMIBOLD),
            }
            (range.clone(), style)
        })
        .collect();
    StyledText::new(text.text.clone()).with_highlights(highlights)
}

/// 说明按 `width` 折行后有几行。排版结果由 GPUI 按帧缓存，画的时候不会再排一次
fn wrapped_lines(text: &ChangelogText, width: f32, window: &Window) -> usize {
    let mut runs = Vec::new();
    let mut push = |len: usize, bold: bool| {
        let mut font = theme::ui_font();
        if bold {
            font.weight = FontWeight::SEMIBOLD;
        }
        runs.push(TextRun {
            len,
            font,
            color: transparent_black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    };
    let mut at = 0;
    for (range, kind) in &text.spans {
        push(range.start - at, false);
        push(range.len(), *kind == InlineSpanKind::Bold);
        at = range.end;
    }
    push(text.text.len() - at, false);
    window
        .text_system()
        .shape_text(text.text.clone(), px(BODY_SIZE), &runs, Some(px(width)), None)
        .map_or(1, |lines| lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum())
}

/// 键盘选中的行画一圈描边，刚选中时滚到看得见的地方
fn focusable_row(
    row: Stateful<Div>,
    focused: bool,
    first: bool,
    reveal: &std::rc::Rc<std::cell::Cell<bool>>,
    scroll: &ScrollHandle,
    pal: Palette,
) -> Stateful<Div> {
    let ring = if focused { pal.accent } else { transparent_black() };
    let row = row.border_1().border_color(ring).when(focused, |d| d.rounded(px(8.)));
    if !focused || !reveal.get() {
        return row;
    }
    let (reveal, scroll) = (reveal.clone(), scroll.clone());
    row.on_prepaint(move |bounds, window, _| {
        if !reveal.replace(false) {
            return;
        }
        let view = scroll.bounds();
        let offset = scroll.offset();
        let scrolled = -f32::from(offset.y);
        let top = f32::from(bounds.top() - view.top()) + scrolled;
        let bottom = top + f32::from(bounds.size.height);
        // 选中第一个版本时把页面标题也露出来
        let top = if first { 0.0 } else { top };
        if let Some(to) = scroll_to_show(top, bottom, scrolled, f32::from(view.size.height)) {
            scroll.set_offset(point(offset.x, px(-to)));
            window.request_animation_frame();
        }
    })
}

impl MarkdownWorkspace {
    /// 版本说明页的方向键、回车、空格和翻页键（Esc 返回「关于」在 `on_key_down` 里）。返回是否处理了
    pub(in crate::workspace) fn handle_release_notes_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = &ev.keystroke.modifiers;
        if !self.show_home
            || !self.home.settings_open
            || self.home.settings_page != SettingsPage::About
            || !self.home.release_notes_open
            || self.shortcuts_open
            || m.control
            || m.platform
            || m.alt
            || m.shift
        {
            return false;
        }
        let key = ev.keystroke.key.as_str();
        // 焦点在「发行记录」这类按钮上时，回车和空格归按钮
        if matches!(key, "enter" | "space") && !self.focus_handle.is_focused(window) {
            return false;
        }
        let counts: Vec<usize> = parsed_changelog(Self::locale(cx))
            .iter()
            .map(ChangelogRelease::item_count)
            .collect();
        let notes = &mut self.home.release_notes;
        let handled = match key {
            "up" => {
                notes.step(NotesStep::Up, &counts);
                true
            }
            "down" => {
                notes.step(NotesStep::Down, &counts);
                true
            }
            "home" => {
                notes.step(NotesStep::First, &counts);
                true
            }
            "end" => {
                notes.step(NotesStep::Last, &counts);
                true
            }
            "enter" | "space" => notes.activate(),
            "right" => notes.open_selected(&counts),
            "left" => notes.close_selected(),
            "pageup" | "pagedown" => {
                self.page_release_notes(key == "pagedown");
                true
            }
            _ => false,
        };
        if handled {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
        handled
    }

    /// 翻一页，留一点上一页的内容好接着读
    fn page_release_notes(&self, down: bool) {
        let scroll = &self.home.settings_scroll;
        let page = scroll.bounds().size.height * 0.88;
        let offset = scroll.offset();
        let y = if down { offset.y - page } else { offset.y + page };
        scroll.set_offset(point(offset.x, y.clamp(-scroll.max_offset().y, px(0.))));
    }

    pub(super) fn render_settings_release_notes(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // 哪些说明要收起按上一帧的宽度算；宽度变了就再画一帧
        let viewport_w = f32::from(self.home.settings_scroll.bounds().size.width);
        let text_w = body_text_width(viewport_w);

        let back = h_flex()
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
                this.home.close_release_notes();
                cx.notify();
            }))
            .child(Icon::default().path("icons/arrow-left.svg").size(px(13.5)).flex_shrink_0())
            .child(locale.text("settings_release_notes_back_about"));

        let header = v_flex()
            .w_full()
            .gap(px(6.))
            .child(h_flex().child(back))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text)
                            .child(locale.text("settings_release_notes_title")),
                    )
                    .child(
                        action_button("rn-open-github-releases")
                            .outline()
                            .icon(lucide_icon("icons/external-link.svg"))
                            .label(locale.text("settings_release_notes_github"))
                            .on_click(|_, _, cx| cx.open_url(GITHUB_RELEASES_PAGE_URL)),
                    ),
            );

        let mut list = v_flex()
            .w_full()
            .rounded(px(12.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.border)
            .shadow(card_shadow.to_vec())
            .overflow_hidden();
        for (ix, release) in parsed_changelog(locale).iter().enumerate() {
            if ix > 0 {
                list = list.child(Separator::horizontal());
            }
            list = list.child(self.render_release(ix, release, text_w, pal, locale, window, cx));
        }

        let update_card = shows_update(&self.home.update_check)
            .then(|| self.render_update_card(pal, locale, card_shadow, cx));

        v_flex()
            .w_full()
            .items_center()
            .px(px(PAGE_PAD_X))
            .py(px(32.))
            .on_prepaint(move |bounds, window, _| {
                if (f32::from(bounds.size.width) - viewport_w).abs() > 0.5 {
                    window.request_animation_frame();
                }
            })
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(PAGE_MAX_W))
                    .gap(px(18.))
                    .child(header)
                    .children(update_card)
                    .child(list),
            )
    }

    /// 一个版本：标题行始终在，展开后下面是按分类排的说明
    #[allow(clippy::too_many_arguments)]
    fn render_release(
        &self,
        ix: usize,
        release: &'static ChangelogRelease,
        text_w: f32,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let notes = &self.home.release_notes;
        let expanded = notes.is_expanded(ix);
        let row = NotesRow::Release(ix);
        let is_current = release.version == env!("CARGO_PKG_VERSION");

        let title_row = h_flex()
            .w_full()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(14.5))
                    .line_height(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text)
                    .child(SharedString::from(format!("v{}", release.version))),
            )
            .when(is_current, |d| {
                d.child(
                    Tag::custom(pal.accent.opacity(0.11), pal.accent, transparent_black())
                        .xsmall()
                        .rounded_full()
                        .px(px(7.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(locale.text("settings_release_notes_current")),
                )
            })
            .child(div().flex_1())
            .children(release.date.clone().map(|date| {
                div().flex_shrink_0().text_size(px(12.)).text_color(pal.text_dimmed).child(date)
            }))
            .child(disclosure_icon(expanded, pal));

        let head = v_flex()
            .id(("rn-release", ix))
            .w_full()
            // 外圈留给键盘选中的描边，文字仍和其他设置行对齐
            .px(px(CARD_PAD_X - 1.0))
            .py(px(12.))
            .cursor_pointer()
            .hover(move |s| s.bg(pal.hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.home.release_notes.click(row);
                cx.notify();
            }))
            .child(title_row);
        let head = focusable_row(head, notes.shows_focus(row), ix == 0, &notes.reveal, &self.home.settings_scroll, pal);

        // 收起的版本不构造说明，免得每帧给一百多条说明排版
        let body = motion::reveal_progress(("rn-body", ix), expanded, window, cx).map(|progress| {
            let body = self.render_release_body(ix, release, text_w, pal, window, cx);
            motion::reveal_at(("rn-body", ix), progress, body)
        });
        v_flex().w_full().child(head).children(body)
    }

    fn render_release_body(
        &self,
        release_ix: usize,
        release: &'static ChangelogRelease,
        text_w: f32,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = v_flex().w_full().pt(px(4.)).pb(px(14.)).gap(px(14.));
        let mut item_ix = 0;
        for section in &release.sections {
            let mut group = v_flex().w_full();
            if !section.title.is_empty() {
                group = group.child(
                    h_flex()
                        .px(px(CARD_PAD_X))
                        .pb(px(2.))
                        .items_center()
                        .child(
                            div().w(px(GUTTER)).flex_shrink_0().child(
                                Icon::default()
                                    .path(kind_icon(section.kind))
                                    .size(px(13.))
                                    .text_color(pal.accent),
                            ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_muted)
                                .child(section.title.clone()),
                        ),
                );
            }
            for item in &section.items {
                group = group.child(self.render_change((release_ix, item_ix), item, text_w, pal, window, cx));
                item_ix += 1;
            }
            body = body.child(group);
        }
        body
    }

    /// 一条说明。文字太长的先收起，整条可以点开
    fn render_change(
        &self,
        (release_ix, item_ix): (usize, usize),
        item: &'static ChangelogItem,
        text_w: f32,
        pal: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = theme::is_dark(cx);
        let notes = &self.home.release_notes;
        let row = NotesRow::Item(release_ix, item_ix);
        let long = needs_clamp(wrapped_lines(&item.body, text_w, window));
        let full = notes.is_full(release_ix, item_ix);

        let body = (!item.body.text.is_empty()).then(|| {
            div()
                .w_full()
                .text_size(px(BODY_SIZE))
                .line_height(px(BODY_LINE))
                // 没有标题的条目（多半是问题修复）本身就是要看的内容，用正文颜色
                .text_color(if item.title.is_some() { pal.text_muted } else { pal.text })
                .when(long && !full, |d| d.line_clamp(CLAMPED_LINES).text_ellipsis())
                .child(styled_text(&item.body, pal, dark))
        });
        let title = item.title.as_ref().map(|title| {
            div()
                .w_full()
                .text_size(px(13.5))
                .line_height(px(BODY_LINE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text)
                .child(styled_text(title, pal, dark))
        });

        let el = h_flex()
            .id(("rn-change", release_ix * 1000 + item_ix))
            .w_full()
            .items_start()
            .px(px(CARD_PAD_X - 1.0))
            .py(px(5.))
            .when(long, |d| {
                d.cursor_pointer().hover(move |s| s.bg(pal.hover_bg)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.home.release_notes.click(row);
                        cx.notify();
                    },
                ))
            })
            .child(
                div().w(px(GUTTER)).h(px(BODY_LINE)).flex_shrink_0().flex().items_center().child(
                    div().ml(px(4.)).size(px(4.5)).rounded_full().bg(pal.text_dimmed.opacity(0.65)),
                ),
            )
            .child(v_flex().flex_1().min_w_0().gap(px(1.)).children(title).children(body))
            .child(
                h_flex()
                    .w(px(CHEVRON_W))
                    .h(px(BODY_LINE))
                    .flex_shrink_0()
                    .items_center()
                    .justify_end()
                    .when(long, |d| d.child(disclosure_icon(full, pal))),
            );
        focusable_row(el, notes.shows_focus(row), false, &notes.reveal, &self.home.settings_scroll, pal)
            .into_any_element()
    }
}

fn disclosure_icon(open: bool, pal: Palette) -> Icon {
    Icon::default()
        .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
        .size(px(14.))
        .flex_shrink_0()
        .text_color(pal.text_dimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::updater::ReleaseUpdateInfo;

    #[test]
    fn only_clearly_long_entries_are_clamped() {
        assert!(!needs_clamp(1) && !needs_clamp(FULL_LINES));
        assert!(needs_clamp(FULL_LINES + 1));
        const { assert!(FULL_LINES > CLAMPED_LINES) };
    }

    #[test]
    fn text_width_follows_the_page_until_its_max_width() {
        assert_eq!(body_text_width(5000.0), body_text_width(PAGE_MAX_W + PAGE_PAD_X * 2.0));
        assert!(body_text_width(500.0) < body_text_width(600.0));
        assert_eq!(body_text_width(0.0), 1.0);
    }

    #[test]
    fn keyboard_selection_scrolls_just_enough() {
        assert_eq!(scroll_to_show(100.0, 200.0, 0.0, 500.0), None);
        assert_eq!(scroll_to_show(100.0, 200.0, 300.0, 500.0), Some(84.0), "在上方：滚到它的开头");
        assert_eq!(scroll_to_show(700.0, 800.0, 0.0, 500.0), Some(316.0), "在下方：刚好露出来");
        assert_eq!(scroll_to_show(700.0, 1500.0, 0.0, 500.0), Some(684.0), "比视口高：先看开头");
        assert_eq!(scroll_to_show(0.0, 60.0, 0.0, 500.0), None);
    }

    #[test]
    fn update_card_shows_only_when_there_is_something_newer() {
        let info = ReleaseUpdateInfo {
            version: "9.0.0".into(),
            html_url: String::new(),
            exe_asset_url: None,
            exe_asset_name: None,
            sha256_asset_url: None,
            expected_size: None,
        };
        assert!(shows_update(&UpdateCheckState::Available(info)));
        assert!(shows_update(&UpdateCheckState::Installing { version: "9.0.0".into() }));
        for quiet in [UpdateCheckState::Idle, UpdateCheckState::Checking, UpdateCheckState::UpToDate, UpdateCheckState::Failed("x".into())] {
            assert!(!shows_update(&quiet));
        }
    }
}
