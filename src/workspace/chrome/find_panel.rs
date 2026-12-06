//! 统一浮动「查找 / 替换」面板视图、匹配索引刷新、跳转步进与全文替换。

use super::super::*;

impl MarkdownWorkspace {
    pub(in crate::workspace) fn toggle_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_open && !self.find_replace_tab {
            self.find_open = false;
            self.search_hits.clear();
            self.focus_active_editor(window, cx);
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
        if self.mode == EditorViewMode::Wysiwyg {
            self.search_hits = self.doc.search(&query);
        } else {
            let raw = self.source_editor.read(cx).value().to_string();
            self.search_hits = search_source_ranges(&raw, &query)
                .into_iter()
                .map(|byte_range| SearchHit {
                    block_index: 0,
                    leaf_key: 0,
                    addr: LeafAddr::Block(0),
                    byte_range,
                })
                .collect();
        }
        if self.current_hit >= self.search_hits.len() {
            self.current_hit = 0;
        }
    }

    pub(in crate::workspace) fn jump_to_current_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.search_hits.get(self.current_hit).cloned() else {
            return;
        };
        if self.mode != EditorViewMode::Wysiwyg {
            let raw = self.source_editor.read(cx).value().to_string();
            let pos = clamp_str_boundary(&raw, hit.byte_range.start);
            let prefix = &raw[..pos];
            let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
            let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
            let col = prefix[line_start..].chars().count() as u32;
            self.source_editor.update(cx, |ed, cx| {
                ed.set_cursor_position(Position::new(line, col), window, cx);
            });
            return;
        }
        self.editing_html_id = match self.doc.blocks.get(hit.addr.block_index()) {
            Some(RichBlock::HtmlBlock { id, .. }) => Some(*id),
            _ => None,
        };
        let text = self.doc.leaf_rendered_text(hit.addr);
        let start = clamp_str_boundary(&text, hit.byte_range.start);
        let end = clamp_str_boundary(&text, hit.byte_range.end);
        self.cursor_leaf = Some(hit.addr);
        self.anchor_leaf = None;
        self.cursor_anchor = start;
        self.cursor_head = Caret::new(end);
        self.sync_doc_cursor();
        self.reset_caret_blink();
        self.scroll_to_leaf(hit.addr, window, cx);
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
            let n = self.doc.replace_all(&query, &replacement);
            if n > 0 {
                self.clamp_cursor_after_doc_change();
                self.refresh_search(cx);
            }
            n
        } else {
            let raw = self.source_editor.read(cx).value().to_string();
            let ranges = search_source_ranges(&raw, &query);
            let n = ranges.len();
            if n > 0 {
                let mut replaced = String::with_capacity(raw.len());
                let mut last = 0usize;
                for r in ranges {
                    replaced.push_str(&raw[last..r.start]);
                    replaced.push_str(&replacement);
                    last = r.end;
                }
                replaced.push_str(&raw[last..]);
                self.doc.replace_from_markdown(&replaced);
                self.source_prev_len.set(replaced.len());
                self.with_sync_suppressed(|this| {
                    this.source_editor
                        .update(cx, |s, cx| s.set_value(replaced, window, cx));
                });
                self.clamp_cursor_after_doc_change();
                self.refresh_search(cx);
            }
            n
        };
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
                        this.focus_active_editor(window, cx);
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

/// 源码模式大小写不敏感查找：按字符折叠并保留原文精确 UTF-8 字节范围，兼容 `İ` / `ẞ` 等变长大小写字符。
fn search_source_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut folded = String::with_capacity(text.len());
    let mut map: Vec<(usize, usize)> = Vec::new(); // (folded_byte_start, orig_byte_start)
    for (orig_start, ch) in text.char_indices() {
        let f_start = folded.len();
        for lc in ch.to_lowercase() {
            folded.push(lc);
        }
        map.push((f_start, orig_start));
    }
    map.push((folded.len(), text.len()));

    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = folded[from..].find(&q) {
        let f_start = from + rel;
        let f_end = f_start + q.len();
        if let (Ok(si), Ok(ei)) = (
            map.binary_search_by_key(&f_start, |(fb, _)| *fb),
            map.binary_search_by_key(&f_end, |(fb, _)| *fb),
        ) {
            let orig_start = map[si].1;
            let orig_end = map[ei].1;
            if orig_start < orig_end
                && text.is_char_boundary(orig_start)
                && text.is_char_boundary(orig_end)
            {
                out.push(orig_start..orig_end);
            }
        }
        from = f_end;
    }
    out
}
