//! 模态弹窗（通用确认 AlertDialog、表格/链接/网络图片弹窗）与浮层外点关闭防抖。

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{
    App, Context, FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px, rgb, rgba,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, WindowExt, h_flex, v_flex};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::dialog::{DialogFooter, DialogTitle};
use gpui_kit::component::input::InputState;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::ui::text_field;
use crate::markdown::richtext::{LeafAddr, LinkChange, LinkDraft, RichDoc};
use crate::ui::{motion, theme};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, OverlayKind, action_button, lucide_icon};

/// 对话框确认回调：返回 true 表示可以关掉对话框
pub(in crate::workspace) type SubmitFn = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

impl MarkdownWorkspace {
    /// 通用弹窗底部「取消 / 确定」操作栏（使用 `gpui-kit` 原生 `DialogFooter` + `Button`）。
    /// `gpui-kit` 的普通 `Dialog` 不会根据 `button_props` 渲染按钮，故由所有表单弹窗统一复用此方法。
    pub(in crate::workspace) fn dialog_action_footer(
        id_prefix: &'static str,
        cancel: &'static str,
        ok: &'static str,
        danger: bool,
        submit: SubmitFn,
    ) -> DialogFooter {
        let ok_btn = action_button(gpui_kit::SharedString::from(format!("{id_prefix}-ok")))
            .label(ok);
        let ok_btn = if danger { ok_btn.danger() } else { ok_btn.primary() };
        DialogFooter::new()
            .font(theme::ui_font())
            .w_full()
            .justify_end()
            .gap_2()
            .child(
                action_button(gpui_kit::SharedString::from(format!("{id_prefix}-cancel")))
                    .outline()
                    .label(cancel)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(ok_btn.on_click(move |_, window, cx| {
                if submit(window, cx) {
                    window.close_dialog(cx);
                }
            }))
    }

    /// `initial_focus`：打开时聚焦的按钮，回车就是按它；`None` 时聚焦第一个按钮，
    /// 所以第一个按钮会丢东西的弹窗必须传
    pub(in crate::workspace) fn open_confirm_alert_dialog<F>(
        title: String,
        initial_focus: Option<FocusHandle>,
        build_footer: F,
        window: &mut Window,
        cx: &mut App,
    ) where
        F: Fn(DialogFooter, &mut Window, &mut App) -> DialogFooter + 'static,
    {
        let build_footer = Rc::new(build_footer);
        let initial_focus = Cell::new(initial_focus);
        window.open_alert_dialog(cx, move |alert, window, cx| {
            if let Some(focus) = initial_focus.take() {
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
            let footer = build_footer(
                DialogFooter::new()
                    .font(theme::ui_font())
                    .w_full()
                    .items_center()
                    .px(px(24.))
                    .pt(px(20.))
                    .pb(px(24.)),
                window,
                cx,
            );
            let title = title.clone();
            theme::dialog_surface(alert, cx)
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .close_button(false)
                .keyboard(true)
                .centered()
                .width(px(420.))
                .p_0()
                .gap_0()
                .rounded(px(12.))
                .overflow_hidden()
                .content(move |content, _, cx| {
                    let pal = theme::palette(cx);
                    content.child(
                        v_flex()
                            .font(theme::ui_font())
                            .w_full()
                            .px(px(24.))
                            .pt(px(24.))
                            .child(
                                DialogTitle::new()
                                    .text_size(px(16.))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(title.clone()),
                            ),
                    )
                })
                .footer(footer)
        });
    }

    /// `Ctrl+T` 插入表格弹窗（支持列数/行数输入与快捷网格点选）。
    pub(in crate::workspace) fn open_table_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_home {
            return;
        }
        self.close_transient_overlays();
        let locale = Self::locale(cx);
        let cols_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("3")
                .validate(|t, _| t.chars().all(|c| c.is_ascii_digit()))
        });
        let rows_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("4")
                .validate(|t, _| t.chars().all(|c| c.is_ascii_digit()))
        });
        let focus_guard = Rc::new(Cell::new(true));
        let hover_cell: Rc<Cell<Option<(usize, usize)>>> = Rc::new(Cell::new(None));
        let weak = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, window, cx| {
            if focus_guard.replace(false) {
                let fh = cols_input.focus_handle(cx);
                window.defer(cx, move |window, cx| fh.focus(window, cx));
            }
            let cur_cols = cols_input
                .read(cx)
                .value()
                .trim()
                .parse::<usize>()
                .unwrap_or(3)
                .clamp(1, 20);
            let cur_rows = rows_input
                .read(cx)
                .value()
                .trim()
                .parse::<usize>()
                .unwrap_or(4)
                .clamp(2, 50);
            let (preview_cols, preview_rows) = hover_cell.get().unwrap_or((cur_cols, cur_rows));
            let dark = theme::is_dark(cx);
            let hdr_on: Hsla = rgb(if dark { 0xd4d4d8 } else { 0x3f3f46 }).into();
            let hdr_off: Hsla = rgb(if dark { 0x3f3f46 } else { 0xd4d4d8 }).into();
            let body_on: Hsla = rgb(if dark { 0x71717a } else { 0x9ca3af }).into();
            let body_off: Hsla = if dark {
                rgba(0xffffff0a).into()
            } else {
                rgb(0xf4f4f5).into()
            };
            let cell_bd: Hsla = if dark {
                rgba(0xffffff1a).into()
            } else {
                rgb(0xd4d4d8).into()
            };

            let mut grid = v_flex().gap(px(3.)).items_center();
            for r in 1..=6usize {
                let mut row_el = h_flex().gap(px(3.));
                for c in 1..=6usize {
                    let selected = c <= preview_cols && r <= preview_rows;
                    let fill = match (r == 1, selected) {
                        (true, true) => hdr_on,
                        (true, false) => hdr_off,
                        (false, true) => body_on,
                        (false, false) => body_off,
                    };
                    let hc = hover_cell.clone();
                    let w_pick = weak.clone();
                    row_el = row_el.child(
                        div()
                            .id(("dlg-tbl-cell", r * 16 + c))
                            .size(px(20.))
                            .rounded(px(3.))
                            .bg(fill)
                            .border_1()
                            .border_color(cell_bd)
                            .cursor_pointer()
                            .on_hover(move |hovering, window, _cx| {
                                if *hovering {
                                    hc.set(Some((c, r.max(2))));
                                    window.refresh();
                                }
                            })
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = w_pick.update(cx, |this, cx| {
                                    this.insert_table_sized(c, r.max(2), window, cx);
                                });
                            }),
                    );
                }
                grid = grid.child(row_el);
            }

            let cols_in = cols_input.clone();
            let rows_in = rows_input.clone();
            let weak_ok = weak.clone();
            let submit: SubmitFn = Rc::new(move |window, cx| {
                let cols = cols_in
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(3)
                    .clamp(1, 20);
                let rows = rows_in
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(4)
                    .clamp(2, 50);
                let _ = weak_ok.update(cx, |this, cx| {
                    this.insert_table_sized(cols, rows, window, cx);
                });
                true
            });
            let submit_enter = submit.clone();
            theme::dialog_surface(dialog, cx)
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .centered()
                .w(px(340.))
                .title(locale.text("table_dialog_title"))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().muted_foreground)
                                                .child(locale.text("table_cols_label")),
                                        )
                                        .child(text_field::input(&cols_input)),
                                )
                                .child(
                                    div()
                                        .pt(px(18.))
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("×"),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().muted_foreground)
                                                .child(locale.text("table_rows_label")),
                                        )
                                        .child(text_field::input(&rows_input)),
                                ),
                        )
                        .child(
                            v_flex()
                                .items_center()
                                .gap(px(6.))
                                .pt(px(4.))
                                .pb(px(2.))
                                .child(grid)
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("{preview_cols} × {preview_rows}")),
                                ),
                        ),
                )
                .footer(Self::dialog_action_footer(
                    "table-dlg",
                    locale.text("cancel"),
                    locale.text("table_insert_ok"),
                    false,
                    submit,
                ))
                .on_ok(move |_, window, cx| submit_enter(window, cx))
        });
    }

    // ---- gpui-kit 原生弹窗体系：未保存确认、编辑链接、网络图片、全局命令面板 ----

    pub(in crate::workspace) fn open_link_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            self.source_editor.update(cx, |ed, cx| {
                let sel = ed.selected_value().to_string();
                let repl = if sel.is_empty() {
                    "[link](https://)".to_string()
                } else {
                    format!("[{sel}](https://)")
                };
                ed.replace(repl, window, cx);
            });
            return;
        }
        let locale = Self::locale(cx);
        let Some(addr) = self.cursor_leaf else {
            return;
        };
        let (Some(rt), Some(block)) = (self.doc.leaf_rich_text(addr), self.doc.blocks.get(addr.block_index())) else {
            return;
        };
        let block_id = block.id();
        let mut draft = rt.link_draft(self.selected_byte_range(), self.cursor_head.index);
        if draft.url.is_empty() {
            draft.url = "https://".to_string();
        }
        let draft = Rc::new(draft);

        let text_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.text("link_text_placeholder"))
                .default_value(draft.text.clone())
        });
        let url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.text("link_url_placeholder"))
                .default_value(draft.url.clone())
        });
        let focus_guard = Rc::new(Cell::new(true));
        let shake_epoch = Rc::new(Cell::new(0u64));
        let text_shake_epoch = Rc::new(Cell::new(0u64));
        let weak = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, window, cx| {
            if focus_guard.replace(false) {
                let target_focus = if text_input.read(cx).value().is_empty() {
                    text_input.focus_handle(cx)
                } else {
                    url_input.focus_handle(cx)
                };
                window.defer(cx, move |window, cx| {
                    target_focus.focus(window, cx);
                });
            }
            let text_in = text_input.clone();
            let url_in = url_input.clone();
            let weak_ok = weak.clone();
            let draft = draft.clone();
            let shake_submit = shake_epoch.clone();
            let text_shake_submit = text_shake_epoch.clone();
            let submit: SubmitFn = Rc::new(move |window, cx| {
                let display = text_in.read(cx).value().trim().to_string();
                let link_url = url_in.read(cx).value().trim().to_string();
                if link_url.is_empty() {
                    shake_submit.set(shake_submit.get().wrapping_add(1));
                    url_in.update(cx, |s, cx| s.focus(window, cx));
                    window.refresh();
                    return false;
                }
                let done = weak_ok.update(cx, |this, cx| this.apply_link(block_id, addr, &draft, &display, &link_url, window, cx));
                if matches!(done, Ok(false)) {
                    text_shake_submit.set(text_shake_submit.get().wrapping_add(1));
                    text_in.update(cx, |s, cx| s.focus(window, cx));
                    window.refresh();
                    return false;
                }
                true
            });
            let submit_enter = submit.clone();
            let shake_x = motion::shake_offset_px("link-url-shake", shake_epoch.get(), window, cx);
            let text_shake_x = motion::shake_offset_px("link-text-shake", text_shake_epoch.get(), window, cx);
            theme::dialog_surface(dialog, cx)
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .centered()
                .w(px(440.))
                .title(locale.text("link_dialog_title"))
                .child(
                    v_flex()
                        .gap_3()
                        .child(motion::offset(
                            text_shake_x,
                            0.0,
                            div().w_full().child(text_field::input(&text_input).cleanable(true)),
                        ))
                        .child(motion::offset(
                            shake_x,
                            0.0,
                            div().w_full().child(
                                text_field::input(&url_input)
                                    .prefix(lucide_icon("icons/globe.svg"))
                                    .cleanable(true),
                            ),
                        )),
                )
                .footer(Self::dialog_action_footer(
                    "link-dlg",
                    locale.text("cancel"),
                    locale.text("link_apply"),
                    false,
                    submit,
                ))
                .on_ok(move |_, window, cx| submit_enter(window, cx))
        });
    }

    /// 应用链接对话框。显示文字写不成链接时返回 `false`，对话框留着让用户改
    #[allow(clippy::too_many_arguments)]
    fn apply_link(
        &mut self,
        block_id: u64,
        addr: LeafAddr,
        draft: &LinkDraft,
        text: &str,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // 对话框开着时 AI 或外部程序可能改过文档：按块 ID 重新找到这一段
        let addr = self.block_index_of(block_id).map(|ix| match addr {
            LeafAddr::Block(_) => LeafAddr::Block(ix),
            LeafAddr::TableCell { row, col, .. } => LeafAddr::TableCell { block: ix, row, col },
        });
        let found = addr.and_then(|addr| Some((addr, self.doc.leaf_rich_text(addr)?.link_change(draft, text, url))));
        match found {
            Some((_, LinkChange::BadText)) => return false,
            Some((_, LinkChange::Unchanged)) => {}
            Some((addr, LinkChange::Replace { src, caret })) => self.replace_leaf_source(addr, src, caret),
            Some((_, LinkChange::Stale)) | None => {
                window.push_notification(Notification::warning(Self::locale(cx).text("link_changed_notice")), cx);
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
        true
    }

    /// 换掉一段的源码，记一步撤销，光标放在源码偏移 `caret`
    pub(in crate::workspace) fn replace_leaf_source(&mut self, addr: LeafAddr, src: String, caret: usize) {
        self.doc.push_undo();
        let Some(rt) = self.doc.leaf_rich_text_mut(addr) else {
            return;
        };
        let at = rt.replace_source(src, caret);
        self.doc.dirty = true;
        self.doc.bump_revision();
        self.place_caret(addr, Caret::new(at), false);
    }

    /// 打开脚注编辑对话框：同时支持修改脚注标识与说明内容，并自动同步全文所有 `[^label]` 引用与目标定义。
    pub(in crate::workspace) fn open_footnote_dialog(
        &mut self,
        def_block_id: Option<u64>,
        initial_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let (init_label, init_content) = match def_block_id.and_then(|id| self.doc.footnote_def_by_id(id)) {
            Some((_, lbl, body)) => (lbl, body),
            None => (
                initial_label,
                locale.text("footnote_sample").to_string(),
            ),
        };
        let label_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.text("footnote_label_placeholder"))
                .default_value(init_label)
        });
        let content_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.text("footnote_content_placeholder"))
                .default_value(init_content)
        });
        let focus_guard = Rc::new(Cell::new(true));
        let shake_epoch = Rc::new(Cell::new(0u64));
        let weak = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, window, cx| {
            if focus_guard.replace(false) {
                let fh = label_input.focus_handle(cx);
                window.defer(cx, move |window, cx| fh.focus(window, cx));
            }
            let lbl_in = label_input.clone();
            let body_in = content_input.clone();
            let weak_ok = weak.clone();
            let shake_submit = shake_epoch.clone();
            let submit: SubmitFn = Rc::new(move |window, cx| {
                let raw_label = lbl_in.read(cx).value().to_string();
                let Some(clean_label) = RichDoc::sanitize_footnote_label(&raw_label) else {
                    shake_submit.set(shake_submit.get().wrapping_add(1));
                    lbl_in.update(cx, |s, cx| s.focus(window, cx));
                    window.refresh();
                    return false;
                };
                let body = body_in.read(cx).value().to_string();
                let _ = weak_ok.update(cx, |this, cx| {
                    if let Some(def_id) = def_block_id {
                        this.doc.update_footnote_by_id(def_id, &clean_label, Some(&body));
                    } else if let Some(new_idx) = this.doc.ensure_footnote_def(&clean_label, &body) {
                        let target = LeafAddr::Block(new_idx);
                        this.smooth_scroll_to_leaf(target, window, cx);
                    }
                    this.editing_footnote_def = None;
                    this.clamp_cursor_after_doc_change();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                });
                true
            });
            let submit_enter = submit.clone();
            let shake_x = motion::shake_offset_px("footnote-lbl-shake", shake_epoch.get(), window, cx);
            theme::dialog_surface(dialog, cx)
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .centered()
                .w(px(460.))
                .title(locale.text("footnote_dialog_title"))
                .child(
                    v_flex()
                        .gap_3()
                        .child(motion::offset(
                            shake_x,
                            0.0,
                            div().w_full().child(
                                text_field::input(&label_input)
                                    .prefix(lucide_icon("icons/hash.svg"))
                                    .cleanable(true),
                            ),
                        ))
                        .child(
                            text_field::input(&content_input)
                                .prefix(lucide_icon("icons/bookmark-plus.svg"))
                                .cleanable(true),
                        ),
                )
                .footer(Self::dialog_action_footer(
                    "footnote-dlg",
                    locale.text("cancel"),
                    locale.text("footnote_apply"),
                    false,
                    submit,
                ))
                .on_ok(move |_, window, cx| submit_enter(window, cx))
        });
    }

    pub(in crate::workspace) fn open_image_url_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("image_url_placeholder"))
        });
        let alt_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("image_alt_placeholder"))
        });
        let focus_guard = Rc::new(Cell::new(true));
        let shake_epoch = Rc::new(Cell::new(0u64));
        let weak = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, window, cx| {
            if focus_guard.replace(false) {
                let fh = url_input.focus_handle(cx);
                window.defer(cx, move |window, cx| fh.focus(window, cx));
            }
            let url_in = url_input.clone();
            let alt_in = alt_input.clone();
            let weak_ok = weak.clone();
            let shake_submit = shake_epoch.clone();
            let submit: SubmitFn = Rc::new(move |window, cx| {
                let url = url_in.read(cx).value().trim().to_string();
                if url.is_empty() {
                    shake_submit.set(shake_submit.get().wrapping_add(1));
                    url_in.update(cx, |s, cx| s.focus(window, cx));
                    window.refresh();
                    return false;
                }
                let alt = alt_in.read(cx).value().trim().to_string();
                let alt = if alt.is_empty() {
                    "image".to_string()
                } else {
                    alt
                };
                let _ = weak_ok.update(cx, |this, cx| {
                    this.insert_image_raw(alt, url, window, cx);
                });
                true
            });
            let submit_enter = submit.clone();
            let shake_x = motion::shake_offset_px("img-url-shake", shake_epoch.get(), window, cx);
            theme::dialog_surface(dialog, cx)
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .centered()
                .w(px(460.))
                .title(locale.text("image_dialog_title"))
                .child(
                    v_flex()
                        .gap_3()
                        .child(motion::offset(
                            shake_x,
                            0.0,
                            div().w_full().child(
                                text_field::input(&url_input)
                                    .prefix(lucide_icon("icons/globe.svg"))
                                    .cleanable(true),
                            ),
                        ))
                        .child(text_field::input(&alt_input).cleanable(true)),
                )
                .footer(Self::dialog_action_footer(
                    "image-dlg",
                    locale.text("cancel"),
                    locale.text("image_insert_ok"),
                    false,
                    submit,
                ))
                .on_ok(move |_, window, cx| submit_enter(window, cx))
        });
    }


    /// 在浮层外按下鼠标（左右键都算）时收起它。搜索框里已经输了内容就留着，结果还要看。
    pub(in crate::workspace) fn dismiss_on_outside(&mut self, kind: OverlayKind, window: &mut Window, cx: &mut Context<Self>) {
        // 菜单自己只在真点到外面时才来
        if !matches!(kind, OverlayKind::Menu(_)) && self.pressing_text_menu(window) {
            return;
        }
        let closed = match kind {
            OverlayKind::Slash => self.overlay.slash_menu.take().is_some(),
            OverlayKind::Fence => self.overlay.fence_menu.take().is_some(),
            OverlayKind::Block(_) => self.overlay.block_menu.take().is_some(),
            OverlayKind::Emoji(_) => self.overlay.emoji_picker.take().is_some(),
            OverlayKind::Menu(key) => {
                let open = self.app_menu_key() == Some(key);
                if open {
                    self.close_app_menu(cx);
                }
                open
            }
            OverlayKind::Find => {
                let empty = self.find_input.read(cx).value().is_empty();
                let close = self.find.open && empty;
                if close {
                    self.find.close();
                    self.source_editor.update(cx, |ed, cx| {
                        if ed.search_session().is_active() {
                            ed.close_search(cx);
                        }
                    });
                }
                close
            }
        };
        if closed {
            self.last_out_dismiss = Some((kind, Instant::now()));
            // 输入框随浮层收起了，焦点交回编辑区；点的是别的输入框时它随后会自己拿走焦点
            if matches!(kind, OverlayKind::Find) {
                self.focus_active_editor(window, cx);
            } else if matches!(kind, OverlayKind::Emoji(_)) {
                window.focus(&self.focus_handle, cx);
            }
            cx.notify();
        }
    }

    /// 这个浮层是不是刚被同一次点击收起（点的正好是它的触发按钮），是的话触发按钮不要再打开。
    pub(in crate::workspace) fn just_dismissed(&mut self, kind: OverlayKind) -> bool {
        matches!(
            self.last_out_dismiss.take(),
            Some((k, at)) if k == kind && at.elapsed() < Duration::from_millis(600)
        )
    }
}
