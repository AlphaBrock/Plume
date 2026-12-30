//! 版本历史浮层：左边是版本列表，右边是所选版本和现在内容的差异（红色是版本里有的，绿色是现在有的），
//! 可以恢复到所选版本。外框和进退场与命令面板、全局搜索一致。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable, FocusTrapElement, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, HighlightStyle, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledText, TestSupportExt, Window, div, list, px,
    rgba, uniform_list,
};

use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_panel::{file_name, when_text};
use crate::workspace::chrome::agent_review_bar::{Ghost, render_ghost};
use crate::workspace::substates::{DiffRow, HistoryDiff};
use crate::workspace::types::{action_button, lucide_icon};

const PANEL_W: f32 = 860.;
const PANEL_H: f32 = 560.;
const LIST_W: f32 = 210.;
const ROW_H: f32 = 30.;
const FONT: f32 = 13.;
const LINE: f32 = 21.;

fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

/// 只在现在的文档里有的内容：左侧一道绿条，整块新加的铺淡绿底
fn added_block(text: &str, inserted: &[std::ops::Range<usize>], whole: bool, pal: Palette, dark: bool) -> Div {
    let green = HighlightStyle {
        background_color: Some(pal.diff_added.opacity(if dark { 0.28 } else { 0.22 })),
        ..Default::default()
    };
    div()
        .relative()
        .w_full()
        .my(px(2.))
        .text_size(px(FONT))
        .line_height(px(LINE))
        .text_color(pal.text)
        .child(div().absolute().left(px(-6.)).top_0().bottom_0().w(px(3.)).rounded_full().bg(pal.diff_added))
        .when(whole, |d| d.rounded(px(4.)).bg(pal.diff_added.opacity(if dark { 0.16 } else { 0.10 })))
        .child(StyledText::new(SharedString::from(text.to_string())).with_highlights(inserted.iter().map(|r| (r.clone(), green))))
}

fn render_row(row: &DiffRow, pal: Palette, dark: bool, locale: Locale) -> AnyElement {
    let ghost = |text: &str, struck: Vec<std::ops::Range<usize>>, whole| {
        render_ghost(&Ghost { text: text.to_string(), struck, whole }, pal, dark, FONT, LINE, &Default::default())
    };
    let body = match row {
        DiffRow::Same(text) => {
            div().w_full().text_size(px(FONT)).line_height(px(LINE)).text_color(pal.text_muted).child(text.clone())
        }
        DiffRow::Skipped(n) => h_flex()
            .w_full()
            .gap(px(8.))
            .items_center()
            .text_xs()
            .text_color(pal.text_dimmed)
            .child(div().flex_1().h(px(1.)).bg(pal.border))
            .child(locale.format("history_unchanged_blocks", "count", n))
            .child(div().flex_1().h(px(1.)).bg(pal.border)),
        DiffRow::Removed(text) => div().w_full().child(ghost(text, std::iter::once(0..text.len()).collect(), true)),
        DiffRow::Added(text) => added_block(text, &[], true, pal, dark),
        DiffRow::Changed { old, deleted, new, inserted } => div()
            .w_full()
            // 只多了字：旧的那行和新的一样，不用重复一遍
            .when(!deleted.is_empty(), |d| d.child(ghost(old, deleted.clone(), false)))
            .child(added_block(new, inserted, false, pal, dark)),
    };
    div().w_full().pl(px(20.)).pr(px(18.)).py(px(4.)).child(body).into_any_element()
}

fn legend(color: Hsla, text: &'static str, pal: Palette) -> Div {
    h_flex()
        .items_center()
        .gap(px(6.))
        .text_xs()
        .text_color(pal.text_muted)
        .child(div().size(px(8.)).rounded(px(2.)).bg(color))
        .child(text)
}

fn centered_note(text: impl IntoElement, pal: Palette) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.))
        .text_size(px(12.5))
        .text_color(pal.text_dimmed)
        .child(text)
        .into_any_element()
}

impl MarkdownWorkspace {
    /// 没打开且退场动画已播完时返回 `None`
    pub(in crate::workspace) fn render_history_overlay(
        &mut self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("history-presence", self.history.open, window, cx);
        if !presence.visible() {
            self.history.release();
            return None;
        }
        let max_h = (f32::from(window.viewport_size().height) - 38. - 96.).max(240.);
        let card = presence.apply(
            theme::overlay_card(cx)
                .id("history-card")
                .w(px(PANEL_W))
                .max_w_full()
                .h(px(PANEL_H.min(max_h)))
                .overflow_hidden()
                .when(presence.open, |d| d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
                .child(self.render_history_card(pal, cx)),
            motion::PopoverDirection::Down(14.0),
        );
        let scrim_base = Hsla::from(rgba(if theme::is_dark(cx) { 0x0000004d } else { 0x0f172a1c }));
        let backdrop = div()
            .id("history-backdrop")
            .absolute()
            .top(px(38.))
            .left_0()
            .right_0()
            .bottom_0()
            .bg(scrim_base.opacity(scrim_base.a * presence.scrim_opacity()))
            .child(div().size_full().flex().justify_center().items_start().pt(px(48.)).px(px(16.)).child(card));
        // 退场淡出期间不拦截事件，立即把交互还给编辑区
        if !presence.open {
            return Some(backdrop.into_any_element());
        }
        Some(
            backdrop
                .track_focus(&self.history_focus)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_history(window, cx);
                    }),
                )
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    match ev.keystroke.key.as_str() {
                        "escape" => this.close_history(window, cx),
                        "down" => this.move_history_selection(1, cx),
                        "up" => this.move_history_selection(-1, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .focus_trap("history-trap", &self.history_focus)
                .into_any_element(),
        )
    }

    fn render_history_card(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(44.))
            .px(px(14.))
            .gap(px(8.))
            .items_center()
            .border_b_1()
            .border_color(pal.border)
            .child(Icon::default().path("icons/rotate-ccw-clock.svg").size(px(15.)).flex_none().text_color(pal.text_muted))
            .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(locale.text("history_title")))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(pal.text_dimmed).child(file_name(&self.history.path)))
            .child(
                Button::new("history-close")
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(lucide_icon("icons/x.svg"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_history(window, cx))),
            );
        let Some(versions) = self.history.versions.clone().filter(|v| !v.is_empty()) else {
            let loading = self.history.versions.is_none();
            return v_flex()
                .size_full()
                .child(header)
                .child(div().flex_1().min_h_0().when(!loading, |d| d.child(centered_note(locale.text("history_empty"), pal))))
                .into_any_element();
        };

        let selected = self.history.selected;
        let weak = cx.entity().downgrade();
        let count = versions.len();
        let list_view = uniform_list("history-versions", count, move |range, _, _| {
            range
                .map(|ix| {
                    let v = versions[ix];
                    let on = ix == selected;
                    let weak = weak.clone();
                    h_flex()
                        .id(("history-version", ix))
                        .w_full()
                        .h(px(ROW_H))
                        .px(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .when(on, |d| d.bg(pal.popover_active_bg))
                        .when(!on, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| this.select_history(ix, cx));
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if on { pal.text } else { pal.text_muted })
                                .child(when_text(v.time_ms, locale)),
                        )
                        .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(size_text(v.size)))
                        .test_support()
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.history.versions_scroll)
        .size_full()
        .p(px(8.));

        let dark = theme::is_dark(cx);
        let same = matches!(&self.history.diff, HistoryDiff::Rows(rows) if rows.is_empty());
        let ready = matches!(&self.history.diff, HistoryDiff::Rows(_));
        let diff_view = match &self.history.diff {
            HistoryDiff::Loading => div().into_any_element(),
            HistoryDiff::Failed(err) => centered_note(locale.format("error_notice", "error", err), pal),
            HistoryDiff::Rows(rows) if rows.is_empty() => centered_note(locale.text("history_same"), pal),
            // 每一块都一样，字节却不同：差别只在空行这些地方
            HistoryDiff::Rows(rows) if matches!(rows[..], [DiffRow::Skipped(_)]) => {
                centered_note(locale.text("history_only_spacing"), pal)
            }
            HistoryDiff::Rows(rows) => {
                let rows = rows.clone();
                div()
                    .size_full()
                    .child(
                        list(self.history.rows.clone(), move |ix, _, _| {
                            rows.get(ix).map_or_else(|| div().into_any_element(), |r| render_row(r, pal, dark, locale))
                        })
                        .size_full()
                        .py(px(10.)),
                    )
                    .vertical_scrollbar(&self.history.rows)
                    .into_any_element()
            }
        };
        let footer = h_flex()
            .flex_none()
            .w_full()
            .h(px(48.))
            .px(px(14.))
            .gap(px(14.))
            .items_center()
            .border_t_1()
            .border_color(pal.border)
            .child(legend(pal.diff_removed, locale.text("history_legend_version"), pal))
            .child(legend(pal.diff_added, locale.text("history_legend_current"), pal))
            .child(div().flex_1())
            .child(
                action_button("history-restore")
                    .primary()
                    .label(locale.text("history_restore"))
                    .disabled(!ready || same)
                    .on_click(cx.listener(|this, _, window, cx| this.restore_history(window, cx))),
            );
        v_flex()
            .size_full()
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_stretch()
                    .child(
                        div()
                            .flex_none()
                            .w(px(LIST_W))
                            .h_full()
                            .border_r_1()
                            .border_color(pal.border)
                            .child(list_view)
                            .vertical_scrollbar(&self.history.versions_scroll),
                    )
                    .child(div().flex_1().min_w_0().h_full().overflow_hidden().child(diff_view)),
            )
            .child(footer)
            .into_any_element()
    }
}
