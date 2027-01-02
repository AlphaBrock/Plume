//! 同步浮层里的提交记录：左边是带分支连线的提交，右边是所选提交改了哪些文件、改了什么。只能看。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{ActiveTheme, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, Context, Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, PathBuilder, Pixels,
    StatefulInteractiveElement, Styled, TestSupportExt, Window, canvas, div, fill, point, px, size, uniform_list,
};

use crate::sync::git::GitError;
use crate::sync::git::graph::{MAX_LANES, Row};
use crate::sync::git::history::Commit;
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_panel::when_text;
use crate::workspace::chrome::history_view::{centered_note, render_diff};
use crate::workspace::chrome::sync_view::{change_mark, path_label};
use crate::workspace::ops::sync_ops::git_error_text;
use crate::workspace::types::lucide_icon;

const LIST_W: f32 = 400.;
const ROW_H: f32 = 30.;
const LANE_W: f32 = 13.;
const LINE_W: f32 = 2.;
const DOT: f32 = 8.;
/// 文件多时最多露出几行，其余的滚动看
const FILE_ROWS: usize = 6;
/// 离底部还有多少行时接着取
const LOAD_AHEAD: usize = 60;

type LaneColors = [Hsla; MAX_LANES];

fn lane_colors(cx: &App) -> LaneColors {
    let theme = cx.theme();
    [theme.blue, theme.magenta, theme.green, theme.yellow, theme.cyan, theme.red]
}

fn paint_row(row: Row, colors: LaneColors, bounds: Bounds<Pixels>, window: &mut Window) {
    let (top, bottom) = (bounds.top(), bounds.bottom());
    let middle = top + bounds.size.height / 2.;
    let x = |lane: usize| bounds.left() + px(LANE_W * (lane as f32 + 0.5));
    let node = row.node as usize;
    let lanes = |bits: u8| (0..MAX_LANES).filter(move |&l| bits & (1 << l) != 0);
    let mut vertical = |lane: usize, from: Pixels, to: Pixels| {
        window.paint_quad(fill(Bounds::new(point(x(lane) - px(LINE_W / 2.), from), size(px(LINE_W), to - from)), colors[lane]));
    };
    for lane in lanes(row.pass) {
        vertical(lane, top, bottom);
    }
    for (bits, edge) in [(row.into, top), (row.out, bottom)] {
        for lane in lanes(bits) {
            if lane == node {
                vertical(lane, middle.min(edge), middle.max(edge));
            }
        }
    }
    for (bits, edge) in [(row.into, top), (row.out, bottom)] {
        for lane in lanes(bits).filter(|&l| l != node) {
            let mut path = PathBuilder::stroke(px(LINE_W));
            path.move_to(point(x(lane), edge));
            path.curve_to(point(x(node), middle), point(x(lane), middle));
            if let Ok(path) = path.build() {
                window.paint_path(path, colors[lane]);
            }
        }
    }
    let dot = Bounds::new(point(x(node) - px(DOT / 2.), middle - px(DOT / 2.)), size(px(DOT), px(DOT)));
    window.paint_quad(fill(dot, colors[node]).corner_radii(px(DOT / 2.)));
}

/// 列表里显示的提交说明。同步时自动合并的那句是英文的，还带着一长串分支名，换成一句好懂的
pub(in crate::workspace) fn subject_text(commit: &Commit, locale: Locale) -> String {
    match commit.subject.trim() {
        "" => locale.text("git_log_no_message").to_string(),
        text if commit.parents.len() > 1 && text.starts_with("Merge remote-tracking branch ") => locale.text("git_log_merge").to_string(),
        text => text.to_string(),
    }
}

fn badge(text: &'static str, pal: Palette) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .border_1()
        .border_color(pal.border)
        .text_size(px(10.5))
        .line_height(px(15.))
        .text_color(pal.text_muted)
        .child(text)
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn render_git_log(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let log = &self.sync.git.log;
        if log.commits.is_empty() {
            return match &log.error {
                Some(err) if *err != GitError::Cancelled => centered_note(git_error_text(locale, err), pal),
                _ if log.start.is_none() => centered_note(locale.text("git_log_loading"), pal),
                _ => centered_note(locale.text("git_log_empty"), pal),
            };
        }
        let colors = lane_colors(cx);
        let commits = uniform_list(
            "git-log",
            log.commits.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                if range.end + LOAD_AHEAD >= this.sync.git.log.commits.len() {
                    this.load_more_git_log(cx);
                }
                range.map(|ix| this.render_commit_row(ix, colors, pal, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&log.scroll)
        .size_full()
        .px(px(8.));
        h_flex()
            .size_full()
            .items_stretch()
            .child(
                div()
                    .flex_none()
                    .w(px(LIST_W))
                    .h_full()
                    .py(px(8.))
                    .border_r_1()
                    .border_color(pal.border)
                    .child(commits)
                    .vertical_scrollbar(&log.scroll),
            )
            .child(div().flex_1().min_w_0().h_full().overflow_hidden().child(self.render_commit(pal, cx)))
            .into_any_element()
    }

    fn render_commit_row(&self, ix: usize, colors: LaneColors, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let log = &self.sync.git.log;
        let (Some(commit), Some(&row)) = (log.commits.get(ix), log.graph.get(ix)) else { return div().into_any_element() };
        let on = ix == log.selected;
        let start = log.start.as_deref();
        let badge = match start {
            Some(s) if s.local.contains(&commit.id) => Some(badge(locale.text("git_log_unpushed"), pal)),
            Some(s) if s.remote.contains(&commit.id) => Some(badge(locale.text("git_log_unmerged"), pal)),
            _ => None,
        };
        let quiet = commit.parents.len() > 1 || commit.subject.trim().is_empty();
        h_flex()
            .id(("git-log-row", ix))
            .w_full()
            .h(px(ROW_H))
            .pl(px(4.))
            .pr(px(8.))
            .gap(px(6.))
            .items_center()
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(px(12.5))
            .when(on, |d| d.bg(pal.popover_active_bg))
            .when(!on, |d| d.hover(move |s| s.bg(pal.hover_bg)))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.sync_focus, cx);
                this.select_commit(ix, cx);
            }))
            .child(
                canvas(|_, _, _| (), move |bounds, _, window, _| paint_row(row, colors, bounds, window))
                    .flex_none()
                    .h_full()
                    .w(px(LANE_W * log.width as f32)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if quiet && !on { pal.text_muted } else { pal.text })
                    .child(subject_text(commit, locale)),
            )
            .children(badge)
            .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(when_text(commit.time_ms, locale)))
            .test_support()
            .into_any_element()
    }

    /// 所选的提交：说明、改了哪些文件、选中的文件改了什么
    fn render_commit(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let log = &self.sync.git.log;
        let Some(commit) = log.commit() else { return div().into_any_element() };
        let short: String = commit.id.chars().take(8).collect();
        let about = [commit.author.clone(), when_text(commit.time_ms, locale), short].into_iter().filter(|s| !s.is_empty());
        let subject = match commit.subject.trim() {
            "" => locale.text("git_log_no_message").to_string(),
            text => text.to_string(),
        };
        let header = v_flex()
            .flex_none()
            .w_full()
            .px(px(16.))
            .py(px(10.))
            .gap(px(4.))
            .border_b_1()
            .border_color(pal.border)
            .child(div().w_full().text_size(px(13.)).line_height(px(19.)).line_clamp(3).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(subject))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .items_center()
                    .text_xs()
                    .text_color(pal.text_dimmed)
                    .child(div().min_w_0().truncate().child(about.collect::<Vec<_>>().join(" · ")))
                    .child(
                        Button::new("git-log-copy")
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(lucide_icon("icons/copy.svg"))
                            .tooltip(locale.text("git_log_copy_id"))
                            .on_click(cx.listener(|this, _, window, cx| this.copy_commit_id(window, cx))),
                    ),
            );
        let files = match &log.files {
            None => return v_flex().size_full().child(header).into_any_element(),
            Some(Err(err)) => {
                let text = if *err == GitError::Cancelled { String::new() } else { git_error_text(locale, err) };
                return v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(centered_note(text, pal))).into_any_element();
            }
            Some(Ok(files)) if files.is_empty() => {
                let note = centered_note(locale.text("git_log_no_files"), pal);
                return v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(note)).into_any_element();
            }
            Some(Ok(files)) => files.clone(),
        };
        // 合并列出的是它从另一边带进来的改动
        let title = if commit.parents.len() > 1 {
            locale.format("git_log_merged_files", "count", &files.len())
        } else {
            locale.format("git_log_files", "count", &files.len())
        };
        let shown = files.len().min(FILE_ROWS);
        let count = files.len();
        let list = uniform_list(
            "git-log-files",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let (selected, focused) = (this.sync.git.log.file, this.sync.git.log.in_files);
                range
                    .map(|ix| {
                        let on = ix == selected;
                        let (mark, color) = change_mark(files[ix].kind, pal);
                        h_flex()
                            .id(("git-log-file", ix))
                            .w_full()
                            .h(px(ROW_H))
                            .px(px(8.))
                            .gap(px(8.))
                            .items_center()
                            .rounded(px(7.))
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .border_1()
                            // 键盘在文件列表里时框出来，看得出上下键动的是哪边
                            .border_color(if on && focused { pal.accent } else { gpui_kit::transparent_black() })
                            .when(on, |d| d.bg(pal.popover_active_bg))
                            .when(!on, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                window.focus(&this.sync_focus, cx);
                                this.sync.git.log.in_files = true;
                                this.select_commit_file(ix, cx);
                            }))
                            .child(div().flex_none().w(px(10.)).text_color(color).child(mark))
                            .child(path_label(&files[ix].path, if on { pal.text } else { pal.text_muted }, pal))
                            .test_support()
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&log.files_scroll)
        .size_full()
        .px(px(8.));
        v_flex()
            .size_full()
            .child(header)
            .child(div().flex_none().px(px(16.)).pt(px(8.)).pb(px(4.)).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(pal.text_muted).child(title))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(ROW_H * shown as f32 + 6.))
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(pal.border)
                    .child(list)
                    .vertical_scrollbar(&log.files_scroll),
            )
            .child(div().flex_1().min_h_0().w_full().child(render_diff(&log.diff, &log.rows, locale.text("sync_same_content"), pal, locale)))
            .into_any_element()
    }
}
