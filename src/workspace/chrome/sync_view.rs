//! 同步浮层：冲突副本逐处选择合并、Git 同步、对象存储与 WebDAV 同步。外框和进退场与版本历史一致。

use std::rc::Rc;
use std::sync::atomic::Ordering;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable, FocusTrapElement, Icon, Selectable, Sizable, Size, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, TestSupportExt, Window, div, list, px, rgba,
    uniform_list,
};
use gpui_kit::component::input::InputState;

use crate::sync::config::RemoteKind;
use crate::sync::engine::Report;
use crate::sync::git::{self, Change, ChangeKind, GitError};
use crate::sync::merge::Choice;
use crate::sync::placeholder::CloudDrive;
use crate::sync::plan::{Action, Item};
use crate::sync::scan::{SkipReason, Skipped};
use crate::ui::i18n::Locale;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::ui::motion;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_panel::when_text;
use crate::workspace::chrome::diff_mark::{DiffKind, Edge};
use crate::workspace::chrome::history_view::{FONT, LINE, centered_note, diff_line, legend, render_diff};
use crate::workspace::ops::sync_ops::{failure_text, file_label, git_error_text, remote_error_text};
use crate::workspace::substates::{CommitLog, Compare, CompareRow, GitSection, JobKind, SyncTab};
use crate::workspace::types::{action_button, lucide_icon};

const PANEL_W: f32 = 900.;
const PANEL_H: f32 = 600.;
const LIST_W: f32 = 250.;
const ROW_H: f32 = 30.;

/// 左边列表里的一行
enum ListRow {
    Header(String),
    Git { change: Change, incoming: bool },
    Cloud(Item),
    Skipped(Skipped),
    Failed(String, String),
}

fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').map_or(("", path), |(dir, name)| (dir, name))
}

/// 文件名在前，所在文件夹跟在后面显示得淡一些
pub(in crate::workspace) fn path_label(path: &str, color: Hsla, pal: Palette) -> Div {
    let (dir, name) = split_path(path);
    h_flex()
        .flex_1()
        .min_w_0()
        .gap(px(6.))
        .items_baseline()
        .child(div().flex_none().max_w_full().truncate().text_color(color).child(name.to_string()))
        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(pal.text_dimmed).child(dir.to_string()))
}

fn group_header(text: String, pal: Palette) -> Div {
    h_flex().h(px(ROW_H)).px(px(8.)).items_center().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(pal.text_muted).child(text)
}

pub(in crate::workspace) fn change_mark(kind: ChangeKind, pal: Palette) -> (&'static str, Hsla) {
    match kind {
        ChangeKind::Added => ("+", pal.diff_added),
        ChangeKind::Modified => ("•", pal.accent),
        ChangeKind::Deleted => ("−", pal.diff_removed),
    }
}

fn action_icon(action: Action) -> &'static str {
    match action {
        Action::Upload => "icons/arrow-up.svg",
        Action::Download => "icons/arrow-down.svg",
        Action::DeleteLocal | Action::DeleteRemote => "icons/trash.svg",
        _ => "icons/git-compare.svg",
    }
}

fn action_text(action: Action, locale: Locale) -> &'static str {
    match action {
        Action::Upload => locale.text("sync_act_upload"),
        Action::Download => locale.text("sync_act_download"),
        Action::DeleteLocal => locale.text("sync_act_delete_local"),
        Action::DeleteRemote => locale.text("sync_act_delete_remote"),
        Action::Conflict | Action::Record | Action::Forget => locale.text("sync_act_compare"),
    }
}

fn skip_text(reason: SkipReason, locale: Locale) -> &'static str {
    match reason {
        SkipReason::OnlineOnly => locale.text("sync_skip_online_only"),
        SkipReason::TooLarge => locale.text("sync_skip_too_large"),
        SkipReason::BadName => locale.text("sync_skip_bad_name"),
        SkipReason::PendingConflict => locale.text("sync_skip_conflict"),
        SkipReason::Unsaved => locale.text("sync_skip_unsaved"),
    }
}

fn notice_bar(icon: &'static str, color: Hsla, text: impl Into<SharedString>, pal: Palette) -> Div {
    h_flex()
        .flex_none()
        .w_full()
        .px(px(14.))
        .py(px(9.))
        .gap(px(8.))
        .items_start()
        .border_b_1()
        .border_color(pal.border)
        .text_size(px(12.5))
        .line_height(px(18.))
        .text_color(pal.text_muted)
        .child(Icon::default().path(icon).size(px(14.)).mt(px(2.)).flex_none().text_color(color))
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// 居中的一段说明，下面放按钮
fn intro(title: &'static str, body: impl Into<SharedString>, pal: Palette) -> Div {
    v_flex()
        .w_full()
        .max_w(px(520.))
        .gap(px(10.))
        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(title))
        .child(div().text_size(px(13.)).line_height(px(21.)).text_color(pal.text_muted).child(body.into()))
}

fn centered(body: impl IntoElement) -> AnyElement {
    div().flex_1().min_h_0().w_full().flex().items_center().justify_center().p(px(24.)).child(body).into_any_element()
}

fn field(label: &'static str, hint: Option<&'static str>, input: AnyElement, pal: Palette) -> Div {
    h_flex()
        .w_full()
        .gap(px(14.))
        .items_start()
        .child(div().flex_none().w(px(120.)).pt(px(7.)).text_size(px(13.)).text_color(pal.text).child(label))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(input)
                .when_some(hint, |d, hint| d.child(div().text_xs().line_height(px(16.)).text_color(pal.text_dimmed).child(hint))),
        )
}

fn text_input(state: &Entity<InputState>) -> AnyElement {
    text_field::input(state).h(px(34.)).into_any_element()
}

fn footer(pal: Palette) -> Div {
    h_flex().flex_none().w_full().h(px(52.)).px(px(14.)).gap(px(10.)).items_center().border_t_1().border_color(pal.border)
}

fn spinner() -> Spinner {
    Spinner::new().icon(lucide_icon("icons/loader-circle.svg")).with_size(Size::Size(px(14.))).ease(gpui_kit::linear)
}

/// 一处不同：上面三个按钮选留哪边，没选中的那边显示得淡
#[allow(clippy::too_many_arguments)]
fn difference(index: usize, ours: &str, theirs: &str, choice: Choice, pal: Palette, locale: Locale, pick: impl Fn(Choice, &mut gpui_kit::App) + Clone + 'static) -> AnyElement {
    // 只有一边有内容时问的是“要不要”，两边都有时问的是“留哪边”
    let options: &[(Choice, &'static str)] = &match (ours.is_empty(), theirs.is_empty()) {
        (true, _) => vec![(Choice::Theirs, locale.text("sync_add_it")), (Choice::Ours, locale.text("sync_leave_it_out"))],
        (_, true) => vec![(Choice::Ours, locale.text("sync_keep_it")), (Choice::Theirs, locale.text("sync_remove_it"))],
        _ => vec![
            (Choice::Ours, locale.text("sync_use_current")),
            (Choice::Theirs, locale.text("sync_use_copy")),
            (Choice::Both, locale.text("sync_use_both")),
        ],
    };
    let side = |kind, text: &str, on: bool| {
        div().w_full().opacity(if on { 1. } else { 0.38 }).child(diff_line(kind, text.trim_matches(['\r', '\n']), &[], Edge::END, Edge::END, pal))
    };
    let ours_on = matches!(choice, Choice::Ours | Choice::Both);
    let theirs_on = matches!(choice, Choice::Theirs | Choice::Both);
    v_flex()
        .w_full()
        .gap(px(6.))
        .py(px(6.))
        .child(h_flex().gap(px(6.)).children(options.iter().enumerate().map(|(n, &(value, label))| {
            let pick = pick.clone();
            Button::new(("sync-choice", index * 4 + n))
                .xsmall()
                .outline()
                .selected(choice == value)
                .when(choice == value, |b| b.icon(lucide_icon("icons/check.svg")))
                .label(label)
                .on_click(move |_, _, cx| pick(value, cx))
        })))
        .when(!ours.is_empty(), |d| d.child(side(DiffKind::Added, ours, ours_on)))
        .when(!theirs.is_empty(), |d| d.child(side(DiffKind::Removed, theirs, theirs_on)))
        .into_any_element()
}

impl MarkdownWorkspace {
    /// 没打开且退场动画已播完时返回 `None`
    pub(in crate::workspace) fn render_sync_overlay(&mut self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let presence = motion::overlay_presence("sync-presence", self.sync.open, window, cx);
        if !presence.visible() {
            // 提交记录可能有几万条，关掉就放掉
            if self.sync.git.log.start.is_some() {
                self.sync.git.log = CommitLog::default();
            }
            return None;
        }
        let max_h = (f32::from(window.viewport_size().height) - 38. - 80.).max(240.);
        let card = presence.apply(
            theme::overlay_card(cx)
                .id("sync-card")
                .w(px(PANEL_W))
                .max_w_full()
                .h(px(PANEL_H.min(max_h)))
                .overflow_hidden()
                .when(presence.open, |d| d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
                .child(self.render_sync_card(pal, cx)),
            motion::PopoverDirection::Down(14.0),
        );
        let scrim_base = Hsla::from(rgba(if theme::is_dark(cx) { 0x0000004d } else { 0x0f172a1c }));
        let backdrop = div()
            .id("sync-backdrop")
            .absolute()
            .top(px(38.))
            .left_0()
            .right_0()
            .bottom_0()
            .bg(scrim_base.opacity(scrim_base.a * presence.scrim_opacity()))
            .child(div().size_full().flex().justify_center().items_start().pt(px(40.)).px(px(16.)).child(card));
        // 退场淡出期间不拦截事件，立即把交互还给编辑区
        if !presence.open {
            return Some(backdrop.into_any_element());
        }
        Some(
            backdrop
                .track_focus(&self.sync_focus)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_sync(window, cx);
                    }),
                )
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    // 焦点在按钮上时，回车和空格归按钮
                    if this.sync_focus.is_focused(window) && this.git_log_key(&ev.keystroke.key, cx) {
                        cx.stop_propagation();
                    } else if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_sync(window, cx);
                    }
                }))
                .focus_trap("sync-trap", &self.sync_focus)
                .into_any_element(),
        )
    }

    fn render_sync_card(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let copies = self.sync.copies.len();
        let conflicts = if copies == 0 { locale.text("sync_tab_conflicts").to_string() } else { format!("{} {copies}", locale.text("sync_tab_conflicts")) };
        let tabs = TabBar::new("sync-tabs")
            .segmented()
            .small()
            .selected_index(SyncTab::ALL.iter().position(|t| *t == self.sync.tab).unwrap_or(0))
            .on_click(cx.listener(|this, ix: &usize, window, cx| {
                if let Some(tab) = SyncTab::ALL.get(*ix).copied().filter(|t| *t != this.sync.tab) {
                    this.show_sync_tab(tab, window, cx);
                }
            }))
            .child(Tab::new().label(conflicts))
            .child(Tab::new().label("Git"))
            .child(Tab::new().label(locale.text("sync_tab_cloud")));
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(48.))
            .px(px(14.))
            .gap(px(8.))
            .items_center()
            .border_b_1()
            .border_color(pal.border)
            .child(Icon::default().path("icons/folder-sync.svg").size(px(15.)).flex_none().text_color(pal.text_muted))
            .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(locale.text("sync_title")))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(pal.text_dimmed)
                    .child(self.sync.root.as_deref().map(file_label).unwrap_or_default()),
            )
            .child(tabs)
            .child(
                Button::new("sync-close")
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(lucide_icon("icons/x.svg"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_sync(window, cx))),
            );
        let body = if self.sync.root.is_none() {
            centered(
                intro(locale.text("sync_no_folder"), locale.text("sync_no_folder_desc"), pal).child(
                    h_flex().child(action_button("sync-open-folder").primary().label(locale.text("open_folder")).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.close_sync(window, cx);
                            this.open_folder_dialog(window, cx);
                        },
                    ))),
                ),
            )
        } else {
            match self.sync.tab {
                SyncTab::Conflicts => self.render_sync_conflicts(pal, cx),
                SyncTab::Git => self.render_sync_git(pal, cx),
                SyncTab::Cloud => self.render_sync_cloud(pal, cx),
            }
        };
        let drive = self.drive_warning().map(|drive| {
            notice_bar("icons/triangle-alert.svg", pal.accent, locale.format("sync_drive_warning", "name", &drive.name()), pal)
        });
        let icloud = (self.sync.drive == Some(CloudDrive::ICloud))
            .then(|| notice_bar("icons/triangle-alert.svg", pal.accent, locale.text("sync_icloud_warning"), pal));
        let strays = self.render_stray_notice(pal, cx);
        v_flex().size_full().child(header).children(drive).children(icloud).children(strays).child(body).into_any_element()
    }

    /// 有图片在别的电脑上会打不开时的提醒，旁边的按钮把它们放进工作区
    fn render_stray_notice(&self, pal: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let locale = Self::locale(cx);
        let strays = self.stray_warning()?;
        let mut text = Vec::new();
        if strays.files > 0 {
            let size = format!("{:.1} MB", (strays.bytes as f64 / 1_048_576.).max(0.1));
            text.push(locale.text("sync_strays").replace("{count}", &strays.files.to_string()).replace("{size}", &size));
        }
        if strays.absolute > 0 {
            text.push(locale.format("sync_absolute", "count", &strays.absolute));
        }
        text.push(locale.text("sync_strays_fix").into());
        let bar = notice_bar("icons/image.svg", pal.accent, text.join(" "), pal).child(
            action_button("sync-gather")
                .outline()
                .label(locale.text("sync_gather"))
                .disabled(self.sync.job.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.gather_strays(window, cx))),
        );
        Some(bar)
    }

    /// 左边列表、右边内容的两栏
    fn sync_columns(&self, left: impl IntoElement, right: impl IntoElement, pal: Palette) -> Div {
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
                    .child(left)
                    .vertical_scrollbar(&self.sync.list_scroll),
            )
            .child(div().flex_1().min_w_0().h_full().overflow_hidden().child(right))
    }

    // ---- 冲突副本 ----

    fn render_sync_conflicts(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let copies = self.sync.copies.clone();
        if copies.is_empty() {
            return centered(intro(locale.text("sync_no_conflicts"), locale.text("sync_no_conflicts_desc"), pal));
        }
        let selected = self.sync.selected_copy_index();
        let root = self.sync.root.clone().unwrap_or_default();
        let weak = cx.entity().downgrade();
        let left = uniform_list("sync-copies", copies.len(), move |range, _, _| {
            range
                .map(|ix| {
                    let copy = &copies[ix];
                    let on = Some(ix) == selected;
                    let weak = weak.clone();
                    let path = copy.original.strip_prefix(&root).unwrap_or(&copy.original).to_string_lossy().replace('\\', "/");
                    h_flex()
                        .id(("sync-copy", ix))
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
                            let _ = weak.update(cx, |this, cx| this.select_copy(ix, cx));
                        })
                        .child(path_label(&path, if on { pal.text } else { pal.text_muted }, pal))
                        .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(copy.source.name()))
                        .test_support()
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.sync.list_scroll)
        .size_full()
        .p(px(8.));

        let (ready, text) = match &self.sync.compare {
            Compare::Ready { text, .. } => (true, text.as_ref()),
            _ => (false, None),
        };
        let right = match (&self.sync.compare, text) {
            (Compare::Loading, _) => div().into_any_element(),
            (Compare::Failed(err), _) => centered_note(locale.format("error_notice", "error", err), pal),
            (_, None) => centered_note(locale.text("sync_whole_only"), pal),
            (_, Some(text)) if !text.rows.iter().any(|r| matches!(r, CompareRow::Differ { .. })) => {
                centered_note(locale.text("sync_same_content"), pal)
            }
            (_, Some(text)) => {
                let (rows, choices) = (text.rows.clone(), text.choices.clone());
                let weak = cx.entity().downgrade();
                let quiet = move |text: &str| div().w_full().text_size(px(FONT)).line_height(px(LINE)).text_color(pal.text_muted).child(text.to_string());
                div()
                    .size_full()
                    .child(
                        list(self.sync.rows.clone(), move |ix, _, _| {
                            let row = match rows.get(ix) {
                                None => return div().into_any_element(),
                                Some(CompareRow::Same(text)) => quiet(text).into_any_element(),
                                Some(CompareRow::Skipped(n)) => {
                                    div().text_xs().text_color(pal.text_dimmed).child(locale.format("sync_same_lines", "count", n)).into_any_element()
                                }
                                Some(CompareRow::Differ { index, ours, theirs }) => {
                                    let (index, weak) = (*index, weak.clone());
                                    let choice = choices.get(index).copied().unwrap_or(Choice::Ours);
                                    difference(index, ours, theirs, choice, pal, locale, move |choice, cx| {
                                        let _ = weak.update(cx, |this, cx| this.choose_side(index, choice, cx));
                                    })
                                }
                            };
                            div().w_full().pl(px(20.)).pr(px(18.)).py(px(4.)).child(row).into_any_element()
                        })
                        .size_full()
                        .py(px(10.)),
                    )
                    .vertical_scrollbar(&self.sync.rows)
                    .into_any_element()
            }
        };
        let whole = |id: &'static str, label: &'static str, choice: Choice, cx: &mut Context<Self>| {
            action_button(id)
                .outline()
                .label(label)
                .disabled(!ready)
                .on_click(cx.listener(move |this, _, window, cx| this.resolve_selected_copy(Some(choice), window, cx)))
        };
        let footer = footer(pal)
            .child(legend(pal.diff_added, locale.text("sync_legend_current"), pal))
            .child(legend(pal.diff_removed, locale.text("sync_legend_copy"), pal))
            .child(div().flex_1())
            .child(whole("sync-keep-current", locale.text("sync_keep_current"), Choice::Ours, cx))
            .child(whole("sync-take-copy", locale.text("sync_take_copy"), Choice::Theirs, cx))
            .when(text.is_some(), |d| {
                d.child(
                    action_button("sync-merge")
                        .primary()
                        .label(locale.text("sync_merge"))
                        .on_click(cx.listener(|this, _, window, cx| this.resolve_selected_copy(None, window, cx))),
                )
            });
        v_flex().flex_1().min_h_0().w_full().child(self.sync_columns(left, right, pal)).child(footer).into_any_element()
    }

    // ---- 两种同步共用 ----

    fn render_sync_list(&self, id: &'static str, rows: Vec<ListRow>, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let rows = Rc::new(rows);
        let selected = self.sync.git.selected.clone();
        let weak = cx.entity().downgrade();
        uniform_list(id, rows.len(), move |range, _, _| {
            range
                .map(|ix| {
                    let line = h_flex().w_full().h(px(ROW_H)).px(px(8.)).gap(px(8.)).items_center().rounded(px(7.)).text_size(px(12.5));
                    let note = |text: SharedString| div().flex_none().max_w(px(420.)).truncate().text_xs().text_color(pal.text_dimmed).child(text);
                    match &rows[ix] {
                        ListRow::Header(text) => group_header(text.clone(), pal).into_any_element(),
                        ListRow::Git { change, incoming } => {
                            let on = selected.as_ref().is_some_and(|(c, i)| c == change && i == incoming);
                            let (mark, color) = change_mark(change.kind, pal);
                            let (weak, picked) = (weak.clone(), (change.clone(), *incoming));
                            line.id((id, ix))
                                .cursor_pointer()
                                .when(on, |d| d.bg(pal.popover_active_bg))
                                .when(!on, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                                .on_click(move |_, _, cx| {
                                    let (change, incoming) = picked.clone();
                                    let _ = weak.update(cx, |this, cx| this.select_git_change(change, incoming, cx));
                                })
                                .child(div().flex_none().w(px(10.)).text_color(color).child(mark))
                                .child(path_label(&change.path, if on { pal.text } else { pal.text_muted }, pal))
                                .test_support()
                                .into_any_element()
                        }
                        ListRow::Cloud(item) => line
                            .child(Icon::default().path(action_icon(item.action)).size(px(13.)).flex_none().text_color(pal.text_muted))
                            .child(path_label(&item.path, pal.text, pal))
                            .child(note(action_text(item.action, locale).into()))
                            .into_any_element(),
                        ListRow::Skipped(skipped) => line
                            .child(path_label(&skipped.path, pal.text_muted, pal))
                            .child(note(skip_text(skipped.reason, locale).into()))
                            .into_any_element(),
                        ListRow::Failed(path, why) => line
                            .child(path_label(path, pal.text, pal))
                            .child(note(why.clone().into()))
                            .into_any_element(),
                    }
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.sync.list_scroll)
        .size_full()
        .p(px(8.))
        .into_any_element()
    }

    /// 正在跑的操作的说明和“取消”；没在跑时为 `None`
    fn render_sync_progress(&self, pal: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.sync.job.as_ref()?;
        let locale = Self::locale(cx);
        let (done, total) = (job.progress.0.load(Ordering::Relaxed), job.progress.1.load(Ordering::Relaxed));
        let text = match job.kind {
            _ if job.cancel.load(Ordering::Relaxed) => locale.text("sync_cancelling").to_string(),
            JobKind::GitRefresh => locale.text("sync_checking").into(),
            JobKind::GitCreate | JobKind::CloudTest => locale.text("sync_connecting").into(),
            JobKind::GitSync => [
                locale.text("sync_step_commit"),
                locale.text("sync_step_fetch"),
                locale.text("sync_step_merge"),
                locale.text("sync_step_push"),
            ][done.min(3)]
            .into(),
            JobKind::CloudPreview => locale.text("sync_comparing").into(),
            JobKind::CloudSync => format!("{} {done} / {total}", locale.text("sync_transferring")),
            JobKind::GatherMedia => format!("{} {done} / {total}", locale.text("sync_gathering")),
        };
        Some(
            h_flex()
                .gap(px(8.))
                .items_center()
                .text_size(px(12.5))
                .text_color(pal.text_muted)
                .child(spinner())
                .child(text)
                .child(
                    Button::new("sync-cancel")
                        .ghost()
                        .xsmall()
                        .label(locale.text("cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_sync_job(cx))),
                )
                .into_any_element(),
        )
    }

    // ---- Git ----

    fn render_sync_git(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let panel = &self.sync.git;
        let busy = self.sync.job.is_some();
        let progress = self.render_sync_progress(pal, cx);
        let missing = match &panel.git {
            Some(Err(err)) => Some(err.clone()),
            _ => panel.error.clone().filter(|e| matches!(e, GitError::NotInstalled | GitError::TooOld(_))),
        };
        // 没装 Git，或者太旧：引导下载，装好后再检测一次
        if let Some(err) = missing {
            return centered(
                intro(locale.text("sync_git_install_title"), git_error_text(locale, &err), pal)
                    .child(div().text_size(px(13.)).line_height(px(21.)).text_color(pal.text_muted).child(locale.text("sync_git_install_desc")))
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(
                                action_button("sync-git-download")
                                    .primary()
                                    .icon(lucide_icon("icons/download.svg"))
                                    .label(locale.text("sync_git_download"))
                                    .on_click(|_, _, cx| cx.open_url(git::DOWNLOAD_URL)),
                            )
                            .child(
                                action_button("sync-git-retry")
                                    .outline()
                                    .label(locale.text("sync_git_retry"))
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, window, cx| this.retry_git(window, cx))),
                            ),
                    ),
            );
        }
        // 提交记录取到一半失败；一条都没取到时说明显示在正中
        let log_error = panel.log.error.as_ref().filter(|_| panel.section == GitSection::Log && !panel.log.commits.is_empty());
        let error = panel.error.as_ref().or(log_error);
        let error = error.map(|err| notice_bar("icons/triangle-alert.svg", pal.diff_removed, git_error_text(locale, err), pal));
        let enabled = self.sync.root.as_deref().is_some_and(|r| self.prefs.uses_git_sync(r));
        if !enabled && !panel.in_repository {
            return v_flex()
                .flex_1()
                .min_h_0()
                .children(error)
                .child(centered(
                    intro(locale.text("sync_git_create_title"), locale.text("sync_git_create_desc"), pal)
                        .child(text_input(&self.sync.inputs.git_url))
                        .child(
                            h_flex()
                                .gap(px(12.))
                                .child(
                                    action_button("sync-git-create")
                                        .primary()
                                        .label(locale.text("sync_git_create"))
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, window, cx| this.create_git_repository(window, cx))),
                                )
                                .children(progress),
                        ),
                ))
                .into_any_element();
        }
        if !enabled {
            return centered(intro(locale.text("sync_git_enable_title"), locale.text("sync_git_enable_desc"), pal).child(
                h_flex().child(
                    action_button("sync-git-enable")
                        .primary()
                        .label(locale.text("sync_git_enable"))
                        .on_click(cx.listener(|this, _, window, cx| this.enable_git(true, window, cx))),
                ),
            ));
        }

        let sections = h_flex().flex_none().w_full().px(px(14.)).py(px(8.)).border_b_1().border_color(pal.border).child(
            TabBar::new("sync-git-sections")
                .segmented()
                .small()
                .selected_index((panel.section == GitSection::Log) as usize)
                .on_click(cx.listener(|this, ix: &usize, window, cx| {
                    let section = if *ix == 1 { GitSection::Log } else { GitSection::Changes };
                    this.show_git_section(section, window, cx);
                }))
                .child(Tab::new().label(locale.text("git_log_changes")))
                .child(Tab::new().label(locale.text("git_log_title"))),
        );
        let status = panel.status.clone();
        let in_log = panel.section == GitSection::Log;
        let content = match &status {
            _ if in_log => self.render_git_log(pal, cx),
            None => centered_note(if busy { "" } else { locale.text("sync_nothing_yet") }, pal),
            Some(s) if s.local.is_empty() && s.incoming.is_empty() => {
                let text = if s.copies > 0 {
                    locale.format("sync_unresolved_copies", "count", &s.copies)
                } else if s.ahead > 0 {
                    locale.format("sync_git_ahead", "count", &s.ahead)
                } else {
                    locale.text("sync_up_to_date").to_string()
                };
                centered_note(text, pal)
            }
            Some(s) => {
                let mut rows = Vec::new();
                for (title, changes, incoming) in
                    [(locale.text("sync_git_local"), &s.local, false), (locale.text("sync_git_incoming"), &s.incoming, true)]
                {
                    if !changes.is_empty() {
                        rows.push(ListRow::Header(format!("{title} {}", changes.len())));
                        rows.extend(changes.iter().map(|c| ListRow::Git { change: c.clone(), incoming }));
                    }
                }
                let left = self.render_sync_list("sync-git-changes", rows, pal, cx);
                self.sync_columns(left, self.render_sync_diff(pal, locale), pal).size_full().into_any_element()
            }
        };
        let branch = status.as_ref().map(|s| {
            let text = match (&s.upstream, &s.remote) {
                (Some(up), _) => format!("{} → {up}", s.branch),
                (None, Some((name, _))) => format!("{} → {name}", s.branch),
                (None, None) => s.branch.clone(),
            };
            h_flex()
                .flex_none()
                .max_w(px(220.))
                .gap(px(6.))
                .items_center()
                .text_size(px(12.5))
                .text_color(pal.text_muted)
                .child(Icon::default().path("icons/git-branch.svg").size(px(13.)).flex_none())
                .child(div().min_w_0().truncate().child(text))
        });
        let has_local = !in_log && status.as_ref().is_some_and(|s| !s.local.is_empty());
        let shallow = in_log && panel.log.done && panel.log.start.as_ref().is_some_and(|s| s.shallow);
        let can_sync = !busy && status.as_ref().is_some_and(|s| s.remote.is_some() && s.copies == 0);
        let footer = footer(pal)
            .children(branch)
            .child(
                Button::new("sync-git-menu-off")
                    .ghost()
                    .xsmall()
                    .icon(lucide_icon("icons/unplug.svg"))
                    .tooltip(locale.text("sync_git_disable"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.enable_git(false, window, cx))),
            )
            .map(|d| match progress {
                Some(progress) => d.child(div().flex_1()).child(progress),
                None => d
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(has_local, |d| d.child(text_input(&self.sync.inputs.git_message)))
                            .when(shallow, |d| d.truncate().text_xs().text_color(pal.text_dimmed).child(locale.text("git_log_shallow"))),
                    )
                    .child(
                        action_button("sync-git-refresh")
                            .outline()
                            .label(locale.text("sync_refresh"))
                            .on_click(cx.listener(|this, _, window, cx| this.refresh_git(window, cx))),
                    ),
            })
            .child(
                action_button("sync-git-run")
                    .primary()
                    .label(locale.text("sync_run"))
                    .disabled(!can_sync)
                    .on_click(cx.listener(|this, _, window, cx| this.run_git_sync(window, cx))),
            );
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(sections)
            .children(error)
            .child(div().flex_1().min_h_0().w_full().child(content))
            .child(footer)
            .into_any_element()
    }

    fn render_sync_diff(&self, pal: Palette, locale: Locale) -> AnyElement {
        render_diff(&self.sync.diff, &self.sync.rows, locale.text("sync_same_content"), pal, locale)
    }

    // ---- 对象存储和 WebDAV ----

    fn render_sync_cloud(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let panel = &self.sync.cloud;
        let busy = self.sync.job.is_some();
        let progress = self.render_sync_progress(pal, cx);
        let error = panel.error.as_ref().map(|err| notice_bar("icons/triangle-alert.svg", pal.diff_removed, err.clone(), pal));
        let config = self.sync.root.as_deref().and_then(|r| self.prefs.sync_remote(r));
        let Some(config) = config.filter(|_| !panel.editing) else {
            return self.render_cloud_form(config.is_some(), error, progress, pal, cx);
        };

        let full_list = |list: AnyElement| div().size_full().child(list).vertical_scrollbar(&self.sync.list_scroll).into_any_element();
        let content = if let Some(report) = &panel.report {
            let clean = report.stopped.is_none() && report.failed.is_empty();
            let counts = report_text(report, locale);
            let title = if clean { format!("{} · {counts}", locale.text("sync_cloud_done")) } else { counts };
            let mut rows = vec![ListRow::Header(title)];
            if let Some(err) = &report.stopped {
                rows.push(ListRow::Header(locale.format("sync_stopped", "reason", &remote_error_text(locale, err))));
            }
            if !report.failed.is_empty() {
                rows.push(ListRow::Header(locale.format("sync_some_failed", "count", &report.failed.len())));
                rows.extend(report.failed.iter().map(|(path, why)| ListRow::Failed(path.clone(), failure_text(locale, why))));
            }
            full_list(self.render_sync_list("sync-cloud-report", rows, pal, cx))
        } else if let Some(preview) = &panel.preview {
            let mut rows: Vec<ListRow> = preview.visible().cloned().map(ListRow::Cloud).collect();
            if rows.is_empty() {
                rows.push(ListRow::Header(locale.text("sync_up_to_date").into()));
            } else {
                rows.insert(0, ListRow::Header(locale.format("sync_cloud_changes", "count", &rows.len())));
            }
            if !preview.skipped.is_empty() {
                rows.push(ListRow::Header(locale.format("sync_cloud_skipped", "count", &preview.skipped.len())));
                rows.extend(preview.skipped.iter().cloned().map(ListRow::Skipped));
            }
            full_list(self.render_sync_list("sync-cloud-items", rows, pal, cx))
        } else {
            centered_note(if busy { "" } else { locale.text("sync_nothing_yet") }, pal)
        };
        let first = panel.preview.as_ref().is_some_and(|p| p.known == 0 && p.visible().next().is_some());
        let first = first.then(|| notice_bar("icons/info.svg", pal.accent, locale.text("sync_first_time"), pal));
        // 服务器不拦着旧内容盖新内容：如实告诉用户还剩多大的风险
        let unguarded = (!config.abilities.match_on_write)
            .then(|| notice_bar("icons/info.svg", pal.text_muted, locale.text("sync_unguarded"), pal));
        let confirm = panel.confirm_deletes.then(|| {
            notice_bar("icons/triangle-alert.svg", pal.diff_removed, locale.text("sync_confirm_deletes"), pal)
        });
        let place = [config.bucket.as_str(), &config.clean_prefix()].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/");
        let host = config.check().map_or_else(|_| config.endpoint.clone(), |e| e.host);
        let synced = panel.preview.as_ref().map(|p| p.synced_at).filter(|at| *at > 0);
        let synced = synced.map(|at| locale.format("sync_last_time", "time", &when_text(at * 1000, locale)));
        let can_sync = !busy && panel.preview.as_ref().is_some_and(|p| !p.items.is_empty());
        let footer = footer(pal)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(px(12.5)).text_color(pal.text_muted).child(format!("{host} {place}")))
                    .children(synced.map(|t| div().truncate().text_xs().text_color(pal.text_dimmed).child(t))),
            )
            .map(|d| match progress {
                Some(progress) => d.child(progress),
                None => d
                    .child(
                        action_button("sync-cloud-edit")
                            .ghost()
                            .label(locale.text("sync_cloud_edit"))
                            .on_click(cx.listener(|this, _, window, cx| this.edit_cloud(window, cx))),
                    )
                    .child(
                        action_button("sync-cloud-refresh")
                            .outline()
                            .label(locale.text("sync_refresh"))
                            .on_click(cx.listener(|this, _, window, cx| this.preview_cloud(window, cx))),
                    ),
            })
            .child({
                let button = action_button("sync-cloud-run").disabled(!can_sync);
                let button = if panel.confirm_deletes {
                    button.danger().label(locale.text("sync_run_with_deletes"))
                } else {
                    button.primary().label(locale.text("sync_run"))
                };
                button.on_click(cx.listener(|this, _, window, cx| this.run_cloud_sync(window, cx)))
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(error)
            .children(unguarded)
            .children(first)
            .children(confirm)
            .child(div().flex_1().min_h_0().w_full().child(content))
            .child(footer)
            .into_any_element()
    }

    fn render_cloud_form(&self, connected: bool, error: Option<Div>, progress: Option<AnyElement>, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let inputs = &self.sync.inputs;
        let kind = self.sync.cloud.kind;
        let s3 = kind == RemoteKind::S3;
        let busy = self.sync.job.is_some();
        let kinds = TabBar::new("sync-cloud-kind")
            .segmented()
            .small()
            .selected_index(usize::from(!s3))
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.set_cloud_kind(if *ix == 0 { RemoteKind::S3 } else { RemoteKind::WebDav }, cx);
            }))
            .child(Tab::new().label(locale.text("sync_kind_s3")))
            .child(Tab::new().label("WebDAV"));
        let secret = text_field::input(&inputs.secret).mask_toggle().h(px(34.)).into_any_element();
        let secret_hint = connected.then(|| locale.text("sync_secret_unchanged")).or(Some(locale.text("sync_secret_hint")));
        let plain_http = self.sync.cloud.plain_http.as_ref().is_some_and(|url| *url == inputs.endpoint.read(cx).value().trim());
        let plain_http_note =
            plain_http.then(|| notice_bar("icons/triangle-alert.svg", pal.accent, locale.text("sync_plain_http"), pal));
        let form = v_flex()
            .w_full()
            .max_w(px(620.))
            .gap(px(13.))
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(px(21.))
                    .text_color(pal.text_muted)
                    .child(if s3 { locale.text("sync_s3_desc") } else { locale.text("sync_webdav_desc") }),
            )
            .child(h_flex().child(kinds))
            .child(field(
                locale.text("sync_endpoint"),
                Some(if s3 { locale.text("sync_endpoint_s3_hint") } else { locale.text("sync_endpoint_webdav_hint") }),
                text_input(&inputs.endpoint),
                pal,
            ))
            .when(s3, |d| {
                d.child(field(locale.text("sync_bucket"), None, text_input(&inputs.bucket), pal)).child(field(
                    locale.text("sync_region"),
                    Some(locale.text("sync_region_hint")),
                    text_input(&inputs.region),
                    pal,
                ))
            })
            .child(field(locale.text("sync_prefix"), Some(locale.text("sync_prefix_hint")), text_input(&inputs.prefix), pal))
            .child(field(if s3 { "Access Key ID" } else { locale.text("sync_user") }, None, text_input(&inputs.user), pal))
            .child(field(if s3 { "Secret Access Key" } else { locale.text("sync_password") }, secret_hint, secret, pal))
            .when(s3, |d| {
                d.child(field(
                    locale.text("sync_s3_policy"),
                    Some(locale.text("sync_s3_policy_hint")),
                    h_flex()
                        .child(action_button("sync-s3-policy").outline().label(locale.text("sync_s3_policy_copy")).on_click(cx.listener(
                            |this, _, window, cx| this.copy_s3_policy(window, cx),
                        )))
                        .into_any_element(),
                    pal,
                ))
            });
        let footer = footer(pal)
            .when(connected, |d| {
                d.child(
                    action_button("sync-cloud-disconnect")
                        .ghost()
                        .label(locale.text("sync_disconnect"))
                        .tooltip(locale.text("sync_disconnect_hint"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.disconnect_cloud(window, cx))),
                )
            })
            .child(div().flex_1())
            .children(progress)
            .when(connected, |d| {
                d.child(action_button("sync-cloud-back").outline().label(locale.text("cancel")).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.sync.cloud.editing = false;
                        this.sync.cloud.error = None;
                        this.show_sync_tab(SyncTab::Cloud, window, cx);
                    },
                )))
            })
            .child(
                action_button("sync-cloud-test")
                    .primary()
                    .label(if plain_http { locale.text("sync_connect_anyway") } else { locale.text("sync_test_and_save") })
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.test_cloud(window, cx))),
            );
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .children(error)
            .children(plain_http_note)
            .child(
                div()
                    .id("sync-cloud-form")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(div().w_full().flex().justify_center().px(px(24.)).py(px(20.)).child(form)),
            )
            .child(footer)
            .into_any_element()
    }
}

fn report_text(report: &Report, locale: Locale) -> String {
    locale
        .text("sync_cloud_report")
        .replace("{up}", &report.uploaded.to_string())
        .replace("{down}", &report.downloaded.to_string())
        .replace("{deleted}", &(report.deleted_local + report.deleted_remote).to_string())
        .replace("{conflicts}", &report.conflicts.len().to_string())
}
