//! 版本历史浮层：左边是版本列表（本机每次保存的，或者提交到 Git 里的），右边是所选版本和现在内容的差异（红色是版本里有的，绿色是现在有的），
//! 可以恢复到所选版本。外框和进退场与命令面板、全局搜索一致。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable, FocusTrapElement, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, HighlightStyle, Hsla, InteractiveElement, IntoElement, KeyDownEvent, ListState, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledText, TestSupportExt, Window, div, list, px,
    rgba, uniform_list,
};

use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_panel::{file_name, when_text};
use crate::workspace::chrome::git_log_view::subject_text;
use crate::workspace::chrome::diff_mark::{DiffKind, Edge, emphasis, row_backdrop};
use crate::workspace::ops::sync_ops::git_error_text;
use crate::workspace::substates::{DiffRow, HistoryDiff, HistoryTab};
use crate::workspace::types::{action_button, lucide_icon};

const PANEL_W: f32 = 860.;
const PANEL_H: f32 = 560.;
const LIST_W: f32 = 210.;
const GIT_LIST_W: f32 = 270.;
const ROW_H: f32 = 30.;
const GIT_ROW_H: f32 = 46.;
pub(in crate::workspace) const FONT: f32 = 13.;
pub(in crate::workspace) const LINE: f32 = 21.;

fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

/// 一行差异：红色是只在所选版本里有的，绿色是只在现在的文档里有的。画法和 AI 改动审阅一样
pub(in crate::workspace) fn diff_line(kind: DiffKind, text: &str, changed: &[std::ops::Range<usize>], top: Edge, bottom: Edge, pal: Palette) -> Div {
    let word = HighlightStyle { background_color: Some(kind.word(pal)), ..Default::default() };
    div()
        .relative()
        .w_full()
        .text_size(px(FONT))
        .line_height(px(LINE))
        .text_color(pal.text)
        .child(row_backdrop(kind, pal, 0., top, bottom, true, 0.))
        .child(
            StyledText::new(SharedString::from(text.to_string()))
                .with_highlights(emphasis(text, changed).into_iter().map(|r| (r, word))),
        )
}

pub(in crate::workspace) fn render_row(row: &DiffRow, pal: Palette, locale: Locale) -> AnyElement {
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
        DiffRow::Removed(text) => diff_line(DiffKind::Removed, text, &[], Edge::END, Edge::END, pal),
        DiffRow::Added(text) => diff_line(DiffKind::Added, text, &[], Edge::END, Edge::END, pal),
        // 只多了字：旧的那行和新的一样，不用重复一遍
        DiffRow::Changed { deleted, new, inserted, .. } if deleted.is_empty() => {
            diff_line(DiffKind::Added, new, inserted, Edge::END, Edge::END, pal)
        }
        DiffRow::Changed { old, deleted, new, inserted } => div()
            .w_full()
            .child(diff_line(DiffKind::Removed, old, deleted, Edge::END, Edge::FLUSH, pal))
            .child(diff_line(DiffKind::Added, new, inserted, Edge::FLUSH, Edge::END, pal)),
    };
    div().w_full().pl(px(20.)).pr(px(18.)).py(px(4.)).child(body).into_any_element()
}

pub(in crate::workspace) fn legend(color: Hsla, text: &'static str, pal: Palette) -> Div {
    h_flex()
        .items_center()
        .gap(px(6.))
        .text_xs()
        .text_color(pal.text_muted)
        .child(div().size(px(8.)).rounded(px(2.)).bg(color))
        .child(text)
}

/// 版本列表里的一行，点了就选中
fn version_row(id: (&'static str, usize), on: bool, pal: Palette, cx: &mut Context<MarkdownWorkspace>, ix: usize) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .px(px(8.))
        .items_center()
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(px(12.5))
        .when(on, |d| d.bg(pal.popover_active_bg))
        .when(!on, |d| d.hover(move |s| s.bg(pal.hover_bg)))
        .on_click(cx.listener(move |this, _, _, cx| this.select_history(ix, cx)))
}

pub(in crate::workspace) fn centered_note(text: impl IntoElement, pal: Palette) -> AnyElement {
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

/// 一份差异；`same` 是两边相同时的说明
pub(in crate::workspace) fn render_diff(diff: &HistoryDiff, state: &ListState, same: &'static str, pal: Palette, locale: Locale) -> AnyElement {
    match diff {
        HistoryDiff::Loading => div().into_any_element(),
        HistoryDiff::Failed(text) => centered_note(text.clone(), pal),
        HistoryDiff::Rows(rows) if rows.is_empty() => centered_note(same, pal),
        // 每一块都一样，字节却不同：差别只在空行这些地方
        HistoryDiff::Rows(rows) if matches!(rows[..], [DiffRow::Skipped(_)]) => centered_note(locale.text("history_only_spacing"), pal),
        HistoryDiff::Rows(rows) => {
            let rows = rows.clone();
            div()
                .size_full()
                .child(
                    list(state.clone(), move |ix, _, _| {
                        rows.get(ix).map_or_else(|| div().into_any_element(), |r| render_row(r, pal, locale))
                    })
                    .size_full()
                    .py(px(10.)),
                )
                .vertical_scrollbar(state)
                .into_any_element()
        }
    }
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
            .children(self.history.git.root.is_some().then(|| {
                TabBar::new("history-tabs")
                    .segmented()
                    .small()
                    .selected_index((self.history.tab == HistoryTab::Git) as usize)
                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                        let tab = if *ix == 1 { HistoryTab::Git } else { HistoryTab::Local };
                        this.show_history_tab(tab, window, cx);
                    }))
                    .child(Tab::new().label(locale.text("history_tab_local")))
                    .child(Tab::new().label("Git"))
            }))
            .child(
                Button::new("history-close")
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(lucide_icon("icons/x.svg"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_history(window, cx))),
            );
        let (count, _) = self.history.position();
        let body = if count > 0 {
            let (list, width) = match self.history.tab {
                HistoryTab::Local => (self.render_local_versions(pal, cx), LIST_W),
                HistoryTab::Git => (self.render_git_versions(pal, cx), GIT_LIST_W),
            };
            let diff = render_diff(&self.history.diff, &self.history.rows, locale.text("history_same"), pal, locale);
            h_flex()
                .size_full()
                .items_stretch()
                .child(div().flex_none().w(px(width)).h_full().border_r_1().border_color(pal.border).child(list))
                .child(div().flex_1().min_w_0().h_full().overflow_hidden().child(diff))
                .into_any_element()
        } else {
            match self.history.tab {
                HistoryTab::Local if self.history.versions.is_none() => div().into_any_element(),
                HistoryTab::Local => centered_note(locale.text("history_empty"), pal),
                HistoryTab::Git => match &self.history.git.error {
                    Some(err) => centered_note(git_error_text(locale, err), pal),
                    None if self.history.git.done => centered_note(locale.text("history_git_empty"), pal),
                    None => centered_note(locale.text("history_git_searching"), pal),
                },
            }
        };
        let body = div().flex_1().min_h_0().w_full().child(body);
        if count == 0 {
            return v_flex().size_full().child(header).child(body).into_any_element();
        }
        let can_restore = matches!(&self.history.diff, HistoryDiff::Rows(rows) if !rows.is_empty());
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
                    .disabled(!can_restore)
                    .on_click(cx.listener(|this, _, window, cx| this.restore_history(window, cx))),
            );
        v_flex().size_full().child(header).child(body).child(footer).into_any_element()
    }

    fn render_local_versions(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let selected = self.history.selected;
        let versions = self.history.versions.clone().unwrap_or_default();
        let scroll = &self.history.versions_scroll;
        let list = uniform_list(
            "history-versions",
            versions.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| {
                        let on = ix == selected;
                        version_row(("history-version", ix), on, pal, cx, ix)
                            .h(px(ROW_H))
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if on { pal.text } else { pal.text_muted })
                                    .child(when_text(versions[ix].time_ms, locale)),
                            )
                            .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(size_text(versions[ix].size)))
                            .test_support()
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(scroll)
        .size_full()
        .p(px(8.));
        div().size_full().child(list).vertical_scrollbar(scroll).into_any_element()
    }

    /// 提交过的版本：说明在上，作者和时间在下。底下一行说明还在找，或者更早的不在本机
    fn render_git_versions(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let log = &self.history.git;
        let now = file_name(&self.history.path);
        let list = uniform_list(
            "history-git-versions",
            log.versions.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let selected = this.history.git.selected;
                range
                    .filter_map(|ix| {
                        let version = this.history.git.versions.get(ix)?;
                        let commit = &version.commit;
                        let on = ix == selected;
                        let name = version.path.rsplit('/').next().unwrap_or_default();
                        // 那时候叫别的名字
                        let renamed = (!name.eq_ignore_ascii_case(&now)).then(|| name.to_string());
                        let about = [Some(commit.author.clone()), Some(when_text(commit.time_ms, locale)), renamed];
                        let about: Vec<String> = about.into_iter().flatten().filter(|s| !s.is_empty()).collect();
                        let row = version_row(("history-git-version", ix), on, pal, cx, ix).h(px(GIT_ROW_H)).child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().w_full().truncate().text_color(if on { pal.text } else { pal.text_muted }).child(subject_text(commit, locale)))
                                .child(div().w_full().truncate().text_xs().text_color(pal.text_dimmed).child(about.join(" · "))),
                        );
                        Some(row.test_support().into_any_element())
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&log.scroll)
        .size_full()
        .p(px(8.));
        let note = match &log.error {
            Some(err) => Some(git_error_text(locale, err)),
            None if !log.done => Some(locale.text("history_git_searching").to_string()),
            None if log.shallow => Some(locale.text("git_log_shallow").to_string()),
            None => None,
        };
        v_flex()
            .size_full()
            .child(div().relative().flex_1().min_h_0().w_full().child(list).vertical_scrollbar(&log.scroll))
            .children(note.map(|text| div().flex_none().w_full().px(px(16.)).py(px(8.)).text_xs().text_color(pal.text_dimmed).child(text)))
            .into_any_element()
    }
}
