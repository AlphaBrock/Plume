//! 统一浮动「查找 / 替换」面板视图、匹配索引刷新、跳转步进与全文替换。

use super::super::*;

impl MarkdownWorkspace {
    pub(in crate::workspace) fn toggle_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_open && !self.find_replace_tab {
            self.find_open = false;
            self.search_hits.clear();
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else if !self.just_dismissed(OverlayKind::Find) {
            self.open_find_panel(false, window, cx);
        }
    }


    pub(in crate::workspace) fn open_find_panel(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            self.find_anim_epoch = self.find_anim_epoch.wrapping_add(1);
        }
        self.find_open = true;
        self.find_replace_tab = replace;
        self.slash_menu = None;
        self.fence_menu = None;
        self.block_menu = None;
        self.emoji_picker = None;
        self.find_input.update(cx, |s, cx| s.focus(window, cx));
        self.refresh_search(cx);
        cx.notify();
    }


    pub(in crate::workspace) fn refresh_search(&mut self, cx: &App) {
        if !self.find_open {
            self.search_hits.clear();
            self.current_hit = 0;
            return;
        }
        let query = self.find_input.read(cx).value().to_string();
        self.search_hits = self.doc.search(&query);
        if self.current_hit >= self.search_hits.len() {
            self.current_hit = 0;
        }
    }

    pub(in crate::workspace) fn jump_to_current_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self.search_hits.get(self.current_hit).cloned() {
            self.editing_html_id = match self.doc.blocks.get(hit.addr.block_index()) {
                Some(RichBlock::HtmlBlock { id, .. }) => Some(*id),
                _ => None,
            };
            self.cursor_leaf = Some(hit.addr);
            self.anchor_leaf = None;
            self.cursor_anchor = hit.byte_range.start;
            self.cursor_head = Caret::new(hit.byte_range.end);
            self.sync_doc_cursor();
            self.reset_caret_blink();
            if self.mode == EditorViewMode::Wysiwyg {
                self.scroll_to_leaf(hit.addr, window, cx);
            }
        }
    }

    pub(in crate::workspace) fn step_search(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_hits.is_empty() {
            return;
        }
        if forward {
            self.current_hit = (self.current_hit + 1) % self.search_hits.len();
        } else {
            self.current_hit = if self.current_hit == 0 {
                self.search_hits.len() - 1
            } else {
                self.current_hit - 1
            };
        }
        self.jump_to_current_hit(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let query = self.find_input.read(cx).value().to_string();
        let replacement = self.replace_input.read(cx).value().to_string();
        let count = if self.mode == EditorViewMode::Wysiwyg {
            self.doc.replace_all(&query, &replacement)
        } else {
            self.doc.replace_all_in_source(&query, &replacement)
        };
        if count > 0 {
            if self.mode != EditorViewMode::Wysiwyg {
                self.sync_source_editor_from_doc(false, window, cx);
            }
            self.clamp_cursor_after_doc_change();
            self.refresh_search(cx);
        }
        window.push_notification(
            Notification::success(locale.format("replaced_notice", "count", &count)),
            cx,
        );
        cx.notify();
    }

    /// 右上角浮动「查找 / 替换」卡片（不挤压正文布局）。
    pub(in crate::workspace) fn render_find_overlay(&self, pal: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.find_open {
            return None;
        }
        let locale = Self::locale(cx);
        let has_hits = !self.search_hits.is_empty();
        let count_text = if has_hits {
            format!("{} / {}", self.current_hit + 1, self.search_hits.len())
        } else {
            "0 / 0".to_string()
        };
        let replace = self.find_replace_tab;

        let header = h_flex()
            .w_full()
            .h(px(44.))
            .px(px(20.))
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(
                TabBar::new("find-tabs")
                    .underline()
                    .h_full()
                    .selected_index(usize::from(replace))
                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                        let is_replace = *ix == 1;
                        this.find_replace_tab = is_replace;
                        if is_replace {
                            this.replace_input.update(cx, |s, cx| s.focus(window, cx));
                        } else {
                            this.find_input.update(cx, |s, cx| s.focus(window, cx));
                        }
                        cx.notify();
                    }))
                    .child(Tab::new().label(locale.text("find_tab_find")))
                    .child(Tab::new().label(locale.text("find_tab_replace"))),
            )
            .child(
                Button::new("btn-find-close")
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(lucide_icon("icons/x.svg"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.find_open = false;
                        this.search_hits.clear();
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    })),
            );

        let body = v_flex()
            .px(px(20.))
            .pt(px(16.))
            .pb(px(18.))
            .gap(px(12.))
            .child(
                v_flex()
                    .gap(px(6.))
                    .when(replace, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_muted)
                                .child(locale.text("find_tab_find")),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .rounded(px(8.))
                            .bg(pal.paper_bg)
                            .border_1()
                            .border_color(pal.border)
                            .px(px(4.))
                            .child(
                                Input::new(&self.find_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .suffix(
                                        div()
                                            .px(px(6.))
                                            .text_xs()
                                            .text_color(if has_hits {
                                                pal.text
                                            } else {
                                                pal.text_dimmed
                                            })
                                            .child(count_text),
                                    ),
                            ),
                    ),
            )
            .when(replace, |d| {
                d.child(
                    v_flex()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_muted)
                                .child(locale.text("find_replace_with")),
                        )
                        .child(
                            div()
                                .w_full()
                                .rounded(px(8.))
                                .bg(pal.paper_bg)
                                .border_1()
                                .border_color(pal.border)
                                .px(px(4.))
                                .child(
                                    Input::new(&self.replace_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .cleanable(true),
                                ),
                        ),
                )
            })
            .child(
                h_flex()
                    .pt(px(4.))
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .when(replace, |d| {
                        d.child(
                            Button::new("btn-replace-all")
                                .outline()
                                .small()
                                .label(locale.text("replace_all"))
                                .disabled(!has_hits)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace_all(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("btn-find-prev")
                            .outline()
                            .small()
                            .label(locale.text("find_prev"))
                            .disabled(!has_hits)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.step_search(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-find-next")
                            .outline()
                            .small()
                            .label(locale.text("find_next"))
                            .disabled(!has_hits)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.step_search(true, window, cx);
                            })),
                    ),
            );

        Some(
            div()
                .absolute()
                .top(px(12.))
                .right(px(20.))
                .w(px(384.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                    this.dismiss_on_outside(OverlayKind::Find, window, cx)
                }))
                .child(motion::animate_popover(
                    theme::floating_panel(cx)
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(header)
                        .child(body),
                    ("find-pop-anim", self.find_anim_epoch),
                    -8.0,
                ))
                .into_any_element(),
        )
    }
}
