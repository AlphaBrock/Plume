//! 全局搜索浮层（`Ctrl+Shift+F`，JetBrains「在文件中查找」式）：
//! 和命令面板同一套外框与进退场动效；上面搜索框（区分大小写 / 全词 / 正则）和可展开的替换行，
//! 中间按文件分组的结果，下面是选中命中处的上下文预览；方向键选择，回车打开。

use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable, FocusTrapElement, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Focusable, FontWeight, HighlightStyle, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    Keystroke, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledText,
    TestSupportExt, Window, div, px, rgba, uniform_list,
};

use crate::search::SearchOptions;
use crate::storage::sidebar;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::GlobalSearchRow;
use crate::workspace::types::lucide_icon;

/// 浮层宽度（和命令面板同一水平中线，稍宽放得下预览）
const PANEL_W: f32 = 720.;
/// 结果列表最高多高（结果少时按行数收矮）
const LIST_H: f32 = 280.;
/// 结果列表每行的高度（`uniform_list` 要求每行一样高）
const ROW_H: f32 = 28.;
/// 预览区上下各显示几行
const PREVIEW_CONTEXT: usize = 3;
/// 预览里一行最多排版多少字符；内嵌图片之类的行可能有几 MB，整行排版会卡住界面
const PREVIEW_LINE_CHARS: usize = 400;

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

fn kbd_hint(spec: &'static str) -> Kbd {
    Kbd::new(Keystroke::parse(spec).unwrap_or_default()).outline().text_size(px(10.5))
}

impl MarkdownWorkspace {
    /// 全局搜索浮层；没打开且退场动画已播完时返回 `None`
    pub(in crate::workspace) fn render_global_search_overlay(
        &mut self,
        pal: Palette,
        sidebar_outer_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("global-search-presence", self.global_search.open, window, cx);
        if !presence.visible() {
            // 预览留着整个文件的文本，浮层收起后不再占着
            self.global_search.preview = None;
            return None;
        }
        let card = presence.apply(
            theme::overlay_card(cx)
                .id("global-search-card")
                .w(px(PANEL_W))
                .max_w_full()
                .overflow_hidden()
                .when(presence.open, |d| d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
                .child(self.render_global_search_card(pal, window, cx)),
            motion::PopoverDirection::Down(14.0),
        );

        let dark = theme::is_dark(cx);
        let scrim_base = Hsla::from(rgba(if dark { 0x0000004d } else { 0x0f172a1c }));
        let scrim = scrim_base.opacity(scrim_base.a * presence.scrim_opacity());
        let left_offset = if self.show_home { 232.0 + theme::GAP } else { sidebar_outer_w };
        let content = h_flex()
            .size_full()
            .px(px(theme::GAP))
            .pb(px(theme::GAP))
            .when(left_offset > 0.5, |row| row.child(div().flex_none().w(px(left_offset))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .items_start()
                    .pt(px(64.))
                    .px(px(16.))
                    .child(card),
            );
        let backdrop = div()
            .id("global-search-backdrop")
            .absolute()
            .top(px(38.))
            .left_0()
            .right_0()
            .bottom_0()
            .bg(scrim)
            .child(content);
        // 退场淡出期间不拦截事件，立即把交互还给编辑区
        if !presence.open {
            return Some(backdrop.into_any_element());
        }
        Some(
            backdrop
                .track_focus(&self.global_search_focus)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_global_search(true, window, cx);
                    }),
                )
                // 方向键、回车在输入框处理之前截下来，用来在结果里移动和打开
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    let ks = &ev.keystroke;
                    let ctrl = ks.modifiers.control || ks.modifiers.platform;
                    let in_replace = this.global_replace_input.read(cx).focus_handle(cx).is_focused(window);
                    match ks.key.as_str() {
                        "escape" => this.close_global_search(true, window, cx),
                        "f" if ctrl && ks.modifiers.shift && !ks.modifiers.alt => this.close_global_search(true, window, cx),
                        "down" => this.move_global_selection(1, cx),
                        "up" => this.move_global_selection(-1, cx),
                        "pagedown" => this.move_global_selection(8, cx),
                        "pageup" => this.move_global_selection(-8, cx),
                        "enter" if !in_replace && !ks.modifiers.shift => this.confirm_global_search(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .focus_trap("global-search-trap", &self.global_search_focus)
                .into_any_element(),
        )
    }

    fn render_global_search_card(&self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let gs = &self.global_search;
        let opts = gs.opts.clone();
        let match_count = gs.results.as_ref().map_or(0, |r| r.match_count());
        let file_count = gs.results.as_ref().map_or(0, |r| r.files.len());
        // 查询刚改、新结果还没出来时不让替换：显示的命中数是旧查询的
        // 结果被截断时还有命中没列出来，不让全部替换
        let truncated = gs.results.as_ref().is_some_and(|r| r.truncated);
        let can_replace = match_count > 0
            && !truncated
            && !gs.replacing
            && !gs.running()
            && gs.answers(&self.global_search_input.read(cx).value());

        let search_row = h_flex()
            .w_full()
            .items_center()
            .gap(px(4.))
            .child(
                Button::new("gs-toggle-replace")
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(lucide_icon(if gs.replace_open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" }))
                    .tooltip(locale.text("global_toggle_replace"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.global_search.replace_open = !this.global_search.replace_open;
                        this.global_search.confirm_replace = false;
                        if this.global_search.replace_open {
                            this.global_replace_input.update(cx, |s, cx| s.focus(window, cx));
                        } else {
                            this.global_search_input.update(cx, |s, cx| s.focus(window, cx));
                        }
                        cx.notify();
                    })),
            )
            .child(
                div().flex_1().min_w_0().child(
                    text_field::input(&self.global_search_input)
                        .appearance(false)
                        .bordered(false)
                        .prefix(Icon::default().path("icons/search.svg").size(px(14.)).text_color(pal.text_dimmed))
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
                ),
            );

        // 替换是可展开的第二行；全部替换会直接改没打开的文件，先在这一行里确认一次
        let replace_body = if gs.confirm_replace && can_replace {
            h_flex()
                .w_full()
                .items_center()
                .gap(px(6.))
                .pl(px(30.))
                .child(
                    div().flex_1().min_w_0().text_size(px(12.5)).text_color(pal.text).child(
                        locale
                            .text("global_replace_confirm")
                            .replace("{count}", &match_count.to_string())
                            .replace("{files}", &file_count.to_string()),
                    ),
                )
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
                        .on_click(cx.listener(|this, _, window, cx| this.replace_all_global(window, cx))),
                )
        } else {
            h_flex()
                .w_full()
                .items_center()
                .gap(px(4.))
                .pl(px(26.))
                .child(
                    div().flex_1().min_w_0().child(
                        text_field::input(&self.global_replace_input)
                            .appearance(false)
                            .bordered(false)
                            .prefix(Icon::default().path("icons/replace.svg").size(px(14.)).text_color(pal.text_dimmed)),
                    ),
                )
                .child(
                    Button::new("gs-replace-all")
                        .ghost()
                        .xsmall()
                        .compact()
                        .icon(lucide_icon("icons/replace-all.svg"))
                        .tooltip(if truncated {
                            locale.text("global_replace_too_many")
                        } else {
                            locale.text("global_replace_all")
                        })
                        .disabled(!can_replace)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.global_search.confirm_replace = true;
                            cx.notify();
                        })),
                )
        };
        let replace_row = motion::reveal_vertical("gs-replace-reveal", gs.replace_open, replace_body, window, cx);

        let status: SharedString = if let Some(err) = &gs.error {
            locale.format("search_regex_error", "error", err).into()
        } else if gs.running() && gs.results.is_none() {
            locale.text("search_running").into()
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
            if !r.skipped.is_empty() {
                const SHOWN: usize = 3;
                let mut names: Vec<String> = r
                    .skipped
                    .iter()
                    .take(SHOWN)
                    .map(|p| p.file_name().map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy()).into_owned())
                    .collect();
                if r.skipped.len() > SHOWN {
                    names.push("…".into());
                }
                s.push_str(
                    &locale
                        .text("search_skipped")
                        .replace("{count}", &r.skipped.len().to_string())
                        .replace("{files}", &names.join(locale.text("list_separator"))),
                );
            }
            s.into()
        } else if self.folder_root.is_none() {
            locale.text("search_no_workspace").into()
        } else {
            locale.text("global_search_hint").into()
        };
        let has_results = gs.results.as_ref().is_some_and(|r| !r.files.is_empty());
        let list_h = (gs.rows().len() as f32 * ROW_H + 12.).min(LIST_H);

        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .px(px(12.))
            .py(px(7.))
            .border_t_1()
            .border_color(pal.subtle_border)
            .text_size(px(11.5))
            .text_color(pal.text_dimmed)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(if gs.error.is_some() { pal.text } else { pal.text_dimmed })
                    .opacity(if gs.running() { 0.6 } else { 1.0 })
                    .child(status),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .child(h_flex().items_center().gap(px(4.)).child(kbd_hint("up")).child(kbd_hint("down")).child(locale.text("global_search_nav")))
                    .child(h_flex().items_center().gap(px(4.)).child(kbd_hint("enter")).child(locale.text("global_search_open")))
                    .child(h_flex().items_center().gap(px(4.)).child(kbd_hint("escape")).child(locale.text("global_search_close"))),
            );

        v_flex()
            .w_full()
            .child(
                v_flex()
                    .w_full()
                    .gap(px(2.))
                    .px(px(8.))
                    .py(px(6.))
                    .child(search_row)
                    .child(replace_row),
            )
            .when(has_results, |d| {
                d.child(
                    div()
                        .w_full()
                        .h(px(list_h))
                        .border_t_1()
                        .border_color(pal.subtle_border)
                        .child(self.render_global_search_results(pal, cx))
                        .vertical_scrollbar(&self.global_search_scroll),
                )
                .children(self.render_global_search_preview(pal))
            })
            .child(footer)
            .into_any_element()
    }

    fn render_global_search_results(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(results) = self.global_search.results.clone() else {
            return div().into_any_element();
        };
        let rows = Rc::new(self.global_search.rows());
        let collapsed = Rc::new(self.global_search.collapsed.clone());
        let selected = self.global_search.selected;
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
                            .h(px(ROW_H))
                            .items_center()
                            .gap(px(6.))
                            .px(px(8.))
                            .rounded(px(8.))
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
                                    .path(if is_collapsed { "icons/chevron-right.svg" } else { "icons/chevron-down.svg" })
                                    .size(px(13.))
                                    .text_color(pal.text_dimmed),
                            )
                            .child(Icon::default().path("icons/file-text.svg").size(px(13.)).text_color(pal.text_muted))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(260.))
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(name),
                            )
                            .child(div().flex_1().min_w_0().truncate().text_xs().text_color(pal.text_dimmed).child(dir))
                            .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(file.match_count().to_string()))
                            .test_support()
                            .into_any_element()
                    }
                    GlobalSearchRow::Line(fi, li) => {
                        let file = &results.files[fi];
                        let hit = &file.lines[li];
                        let is_selected = selected == Some((fi, li));
                        let text = StyledText::new(SharedString::from(hit.preview.clone()))
                            .with_highlights(hit.ranges.iter().map(|r| (r.clone(), hit_style)));
                        let weak = weak.clone();
                        h_flex()
                            .id(("gs-line", ix))
                            .w_full()
                            .h(px(ROW_H))
                            .items_center()
                            .gap(px(8.))
                            .pl(px(34.))
                            .pr(px(8.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .when(is_selected, |d| d.bg(pal.accent.opacity(0.10)))
                            .when(!is_selected, |d| d.hover(move |s| s.bg(pal.hover_bg)))
                            .on_click(move |ev, window, cx| {
                                let double = ev.click_count() >= 2;
                                let _ = weak.update(cx, |this, cx| {
                                    this.select_global_hit((fi, li), cx);
                                    if double {
                                        this.open_selected_global_hit(window, cx);
                                    }
                                });
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(text),
                            )
                            .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child((hit.line + 1).to_string()))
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

    /// 选中命中处前后几行的预览；命中行高亮
    fn render_global_search_preview(&self, pal: Palette) -> Option<AnyElement> {
        let (fi, li) = self.global_search.selected?;
        let results = self.global_search.results.as_ref()?;
        let file = results.files.get(fi)?;
        let hit = file.lines.get(li)?;
        let preview = self.global_search.preview.as_ref().filter(|p| p.path == file.path);
        let matcher = self.global_search.query.as_ref().map(|q| &q.matcher);
        let first = hit.line.saturating_sub(PREVIEW_CONTEXT);
        let hit_style = HighlightStyle {
            background_color: Some(pal.match_bg),
            color: Some(pal.text),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let mut body = v_flex().w_full().py(px(8.)).font_family(theme::MONO_FONT).text_size(px(12.));
        for n in first..=hit.line + PREVIEW_CONTEXT {
            let line: Option<&str> = match preview {
                Some(p) => p.lines.get(n).map(String::as_str),
                // 文件还没读进来：只先显示命中这一行
                None => (n == hit.line).then_some(hit.preview.as_str()),
            };
            let Some(line) = line else { continue };
            let is_hit = n == hit.line;
            let clip = line.char_indices().nth(PREVIEW_LINE_CHARS).map(|(i, _)| i);
            let content: AnyElement = match (matcher, is_hit) {
                // 太长的命中行显示命中附近那一段（和结果列表里的一样）
                (_, true) if clip.is_some() => StyledText::new(SharedString::from(hit.preview.clone()))
                    .with_highlights(hit.ranges.iter().map(|r| (r.clone(), hit_style)))
                    .into_any_element(),
                (Some(m), true) => StyledText::new(SharedString::from(line.to_string()))
                    .with_highlights(m.find_in_line(line).into_iter().map(|r| (r, hit_style)))
                    .into_any_element(),
                _ => SharedString::from(line[..clip.unwrap_or(line.len())].to_string()).into_any_element(),
            };
            body = body.child(
                h_flex()
                    .w_full()
                    .h(px(20.))
                    .items_center()
                    .when(is_hit, |d| d.bg(pal.accent.opacity(0.08)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(44.))
                            .pr(px(12.))
                            .text_right()
                            .text_color(pal.text_dimmed)
                            .child((n + 1).to_string()),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_color(if is_hit { pal.text } else { pal.text_muted }).child(content)),
            );
        }
        Some(
            div()
                .w_full()
                .border_t_1()
                .border_color(pal.subtle_border)
                .bg(pal.muted_surface)
                .child(body)
                .into_any_element(),
        )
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
