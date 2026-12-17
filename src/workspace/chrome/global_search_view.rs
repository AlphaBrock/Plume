//! 侧栏「搜索」页：搜索框（区分大小写 / 全词 / 正则开关）、可折叠的替换框、按文件分组的结果列表。

use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, FontWeight, HighlightStyle, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, StyledText, TestSupportExt, Window, div, px,
    uniform_list,
};

use crate::search::SearchOptions;
use crate::storage::sidebar;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::GlobalSearchRow;
use crate::workspace::types::lucide_icon;

/// 搜索框右侧的一个选项开关
fn option_toggle(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    on: bool,
    cx: &mut Context<MarkdownWorkspace>,
    flip: fn(&mut SearchOptions),
) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .compact()
        .icon(lucide_icon(icon))
        .selected(on)
        .tooltip(tip)
        .on_click(cx.listener(move |this, _, _, cx| {
            flip(&mut this.global_search.opts);
            this.run_global_search(cx);
        }))
}

/// 输入框外面那层实心圆角框（和大纲筛选框同一套样式）
fn input_shell(pal: Palette) -> gpui_kit::Div {
    div()
        .w_full()
        .min_w_0()
        .rounded(px(8.))
        .bg(pal.card_surface)
        .border_1()
        .border_color(pal.border)
        .px(px(2.))
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn render_global_search(
        &self,
        pal: Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = Self::locale(cx);
        let gs = &self.global_search;
        let opts = gs.opts.clone();

        let search_box = input_shell(pal).child(
            Input::new(&self.global_search_input)
                .small()
                .appearance(false)
                .bordered(false)
                .prefix(
                    Icon::default()
                        .path("icons/search.svg")
                        .size(px(13.5))
                        .text_color(pal.text_dimmed),
                )
                .suffix(
                    h_flex()
                        .items_center()
                        .gap(px(1.))
                        .child(option_toggle(
                            "gs-case",
                            "icons/case-sensitive.svg",
                            locale.text("search_match_case"),
                            opts.case_sensitive,
                            cx,
                            |o| o.case_sensitive = !o.case_sensitive,
                        ))
                        .child(option_toggle(
                            "gs-word",
                            "icons/whole-word.svg",
                            locale.text("find_whole_word"),
                            opts.whole_word,
                            cx,
                            |o| o.whole_word = !o.whole_word,
                        ))
                        .child(option_toggle(
                            "gs-regex",
                            "icons/regex.svg",
                            locale.text("search_use_regex"),
                            opts.regex,
                            cx,
                            |o| o.regex = !o.regex,
                        )),
                ),
        );

        let match_count = gs.results.as_ref().map_or(0, |r| r.match_count());
        let file_count = gs.results.as_ref().map_or(0, |r| r.files.len());
        let can_replace = match_count > 0 && !gs.replacing && !gs.running;

        let replace_row = gs.replace_open.then(|| {
            h_flex()
                .w_full()
                .items_center()
                .gap(px(4.))
                .child(input_shell(pal).flex_1().child(
                    Input::new(&self.global_replace_input).small().appearance(false).bordered(false),
                ))
                .child(
                    Button::new("gs-replace-all")
                        .ghost()
                        .small()
                        .compact()
                        .icon(lucide_icon("icons/replace-all.svg"))
                        .tooltip(locale.text("global_replace_all"))
                        .disabled(!can_replace)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.global_search.confirm_replace = true;
                            cx.notify();
                        })),
                )
        });

        // 全部替换会直接改磁盘上没打开的文件：先在面板里确认一次
        let confirm_row = (gs.confirm_replace && can_replace).then(|| {
            v_flex()
                .w_full()
                .gap(px(6.))
                .p(px(8.))
                .rounded(px(8.))
                .bg(pal.muted_surface)
                .border_1()
                .border_color(pal.border)
                .child(
                    div().text_xs().text_color(pal.text).child(
                        locale
                            .text("global_replace_confirm")
                            .replace("{count}", &match_count.to_string())
                            .replace("{files}", &file_count.to_string()),
                    ),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap(px(6.))
                        .child(
                            Button::new("gs-replace-cancel")
                                .ghost()
                                .xsmall()
                                .label(locale.text("cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.global_search.confirm_replace = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("gs-replace-confirm")
                                .primary()
                                .xsmall()
                                .label(locale.text("global_replace_all"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace_all_global(window, cx);
                                })),
                        ),
                )
        });

        let header = h_flex()
            .w_full()
            .items_start()
            .gap(px(2.))
            .child(
                Button::new("gs-toggle-replace")
                    .ghost()
                    .xsmall()
                    .compact()
                    .mt(px(4.))
                    .icon(lucide_icon(if gs.replace_open {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    }))
                    .tooltip(locale.text("global_toggle_replace"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.global_search.replace_open = !this.global_search.replace_open;
                        this.global_search.confirm_replace = false;
                        if this.global_search.replace_open {
                            this.global_replace_input.update(cx, |s, cx| s.focus(window, cx));
                        }
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(search_box)
                    .children(replace_row)
                    .children(confirm_row),
            );

        let status: Option<SharedString> = if let Some(err) = &gs.error {
            Some(locale.format("search_regex_error", "error", err).into())
        } else if gs.running && gs.results.is_none() {
            Some(locale.text("search_running").into())
        } else if let Some(r) = &gs.results {
            let mut s = if r.files.is_empty() {
                locale.text("search_no_results").to_string()
            } else {
                locale
                    .text("search_summary")
                    .replace("{count}", &match_count.to_string())
                    .replace("{files}", &file_count.to_string())
            };
            if r.truncated {
                s.push_str(locale.text("search_truncated"));
            }
            Some(s.into())
        } else if self.folder_root.is_none() {
            Some(locale.text("search_no_workspace").into())
        } else {
            None
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                v_flex()
                    .px(px(8.))
                    .py(px(10.))
                    .gap(px(6.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .child(header)
                    .children(status.map(|s| {
                        div()
                            .pl(px(28.))
                            .text_xs()
                            .text_color(if gs.error.is_some() { pal.accent } else { pal.text_dimmed })
                            .opacity(if gs.running { 0.6 } else { 1.0 })
                            .child(s)
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.render_global_search_results(pal, cx))
                    .vertical_scrollbar(&self.global_search_scroll),
            )
    }

    fn render_global_search_results(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(results) = self.global_search.results.clone() else {
            return div().into_any_element();
        };
        let rows = Rc::new(self.global_search.rows());
        let collapsed = Rc::new(self.global_search.collapsed.clone());
        let root = self.folder_root.clone();
        let weak = cx.entity().downgrade();
        let hit_style = HighlightStyle {
            background_color: Some(pal.match_bg),
            color: Some(pal.text),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        uniform_list("global-search-results", rows.len(), move |range, _window, _cx| {
            range
                .map(|ix| match rows[ix] {
                    GlobalSearchRow::File(fi) => {
                        let file = &results.files[fi];
                        let path = file.path.clone();
                        let name = path
                            .file_name()
                            .map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
                        let dir = relative_dir(&path, root.as_deref());
                        let is_collapsed = collapsed.contains(&path);
                        let weak = weak.clone();
                        h_flex()
                            .id(("gs-file", ix))
                            .w_full()
                            .h(px(26.))
                            .items_center()
                            .gap(px(4.))
                            .px(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.hover_bg))
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.global_search.toggle_collapsed(&path);
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::default()
                                    .path(if is_collapsed {
                                        "icons/chevron-right.svg"
                                    } else {
                                        "icons/chevron-down.svg"
                                    })
                                    .size(px(13.))
                                    .text_color(pal.text_dimmed),
                            )
                            .child(
                                Icon::default()
                                    .path("icons/file-text.svg")
                                    .size(px(13.))
                                    .text_color(pal.accent),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(180.))
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(pal.text_dimmed)
                                    .child(dir),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.))
                                    .rounded_full()
                                    .bg(pal.muted_surface)
                                    .text_xs()
                                    .text_color(pal.text_muted)
                                    .child(file.match_count().to_string()),
                            )
                            .test_support()
                            .into_any_element()
                    }
                    GlobalSearchRow::Line(fi, li) => {
                        let file = &results.files[fi];
                        let hit = &file.lines[li];
                        let (path, line, col) = (file.path.clone(), hit.line, hit.char_col);
                        let text = StyledText::new(SharedString::from(hit.preview.clone()))
                            .with_highlights(hit.ranges.iter().map(|r| (r.clone(), hit_style)));
                        let weak = weak.clone();
                        h_flex()
                            .id(("gs-line", ix))
                            .w_full()
                            .h(px(24.))
                            .items_center()
                            .gap(px(6.))
                            .pl(px(28.))
                            .pr(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.hover_bg))
                            .on_click(move |_, window, cx| {
                                let path = path.clone();
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_global_search_hit(path, line, col, window, cx);
                                });
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(pal.text_muted)
                                    .child(text),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(pal.text_dimmed)
                                    .child((line + 1).to_string()),
                            )
                            .test_support()
                            .into_any_element()
                    }
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.global_search_scroll)
        .size_full()
        .p(px(6.))
        .into_any_element()
    }
}

/// 文件所在目录，相对工作区根目录显示；不在工作区里的显示完整目录
fn relative_dir(path: &Path, root: Option<&Path>) -> String {
    let parent = path.parent().unwrap_or(path);
    if let Some(root) = root
        && sidebar::path_within(path, root)
        && let Ok(rel) = parent.strip_prefix(root)
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    parent.to_string_lossy().into_owned()
}
