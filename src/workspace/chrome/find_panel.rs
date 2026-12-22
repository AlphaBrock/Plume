//! 统一浮动「查找 / 替换」面板视图、匹配索引刷新、跳转步进与全文替换。

use std::ops::Range;

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Styled, Window, div, px,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::input::Position;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::prelude::*;

use crate::markdown::richtext::{LeafAddr, RichBlock, SearchHit, clamp_str_boundary};
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, OverlayKind, lucide_icon};

impl MarkdownWorkspace {
    pub(in crate::workspace) fn close_find_panel(
        &mut self,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_source_hit = if focus_editor && self.mode != EditorViewMode::Wysiwyg {
            self.find.current_hit().map(|h| h.byte_range.start)
        } else {
            None
        };
        self.find.close();
        self.source_editor.update(cx, |ed, cx| {
            ed.close_search(cx);
        });
        if focus_editor {
            if let Some(byte_start) = active_source_hit {
                let raw = self.source_editor.read(cx).text().to_string();
                let pos = clamp_str_boundary(&raw, byte_start);
                let prefix = &raw[..pos];
                let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
                let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
                let col = prefix[line_start..].chars().count() as u32;
                self.source_editor.update(cx, |ed, cx| {
                    ed.set_cursor_position(Position::new(line, col), window, cx);
                });
            } else {
                self.focus_active_editor(window, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::workspace) fn toggle_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.open && !self.find.replace_tab {
            self.close_find_panel(true, window, cx);
        } else if !self.just_dismissed(OverlayKind::Find) {
            self.open_find_panel(false, window, cx);
        }
    }

    pub(in crate::workspace) fn open_find_panel(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        // 顶栏和菜单里的入口在命令面板、全局搜索开着时也点得到，先收起它们
        self.dismiss_centered_overlays();
        self.find.open_tab(replace);
        self.overlay.slash_menu = None;
        self.overlay.fence_menu = None;
        self.overlay.block_menu = None;
        self.overlay.emoji_picker = None;
        // 源码模式下若用户已选中单行短词，自动预填到查找框，与主流编辑器体验一致
        if self.mode != EditorViewMode::Wysiwyg {
            let selected = self.source_editor.read(cx).selected_text().to_string();
            if !selected.is_empty() && !selected.contains('\n') && !selected.contains('\r') && selected.len() <= 120 {
                self.find_input.update(cx, |s, cx| {
                    s.set_value(selected, window, cx);
                });
            }
        }
        self.find_input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.refresh_search(cx);
        if self.mode != EditorViewMode::Wysiwyg && !self.find.hits.is_empty() {
            self.jump_to_current_hit(window, cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        if !self.find.open {
            self.find.clear_hits();
            self.source_editor.update(cx, |ed, cx| {
                if ed.search_session().is_active() {
                    ed.close_search(cx);
                }
            });
            return;
        }
        let query = self.find_input.read(cx).value().to_string();
        if self.mode == EditorViewMode::Wysiwyg {
            self.source_editor.update(cx, |ed, cx| {
                if ed.search_session().is_active() {
                    ed.close_search(cx);
                }
            });
            self.find
                .set_hits(self.doc.search_with(&query, self.find.whole_word));
        } else {
            // 查询词原样使用（不去首尾空白），才能搜带首尾空格的内容
            if query.is_empty() {
                self.source_editor.update(cx, |ed, cx| {
                    if ed.search_session().is_active() {
                        ed.close_search(cx);
                    }
                });
                self.find.clear_hits();
                return;
            }
            let whole_word = self.find.whole_word;
            let (ranges, active_ix) = self.source_editor.update(cx, |ed, cx| {
                ed.set_search_whole_word(whole_word, cx);
                ed.set_search_query(&query, true, cx);
                let session = ed.search_session();
                (
                    session.matcher.matched_ranges(),
                    session.matcher.current_match_index(),
                )
            });
            self.find.hits = ranges
                .iter()
                .cloned()
                .map(|byte_range| SearchHit {
                    block_index: 0,
                    leaf_key: 0,
                    addr: LeafAddr::Block(0),
                    byte_range,
                })
                .collect();
            self.find.set_current_clamped(active_ix);
        }
    }

    pub(in crate::workspace) fn jump_to_current_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            if self.find.hits.is_empty() {
                return;
            }
            // 不调用 set_cursor_position（会抢走查找框焦点），通过原生搜索步进回环将当前匹配项平滑滚入视口
            let active_ix = self.source_editor.update(cx, |ed, cx| {
                let _ = ed.previous_search_match(cx);
                let _ = ed.next_search_match(cx);
                ed.search_session().matcher.current_match_index()
            });
            self.find.set_current_clamped(active_ix);
            return;
        }
        let Some(hit) = self.find.current_hit().cloned() else {
            return;
        };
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
        self.smooth_scroll_to_leaf(hit.addr, window, cx);
    }

    pub(in crate::workspace) fn step_search(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.hits.is_empty() {
            return;
        }
        if self.mode != EditorViewMode::Wysiwyg {
            let active_ix = self.source_editor.update(cx, |ed, cx| {
                if forward {
                    let _ = ed.next_search_match(cx);
                } else {
                    let _ = ed.previous_search_match(cx);
                }
                ed.search_session().matcher.current_match_index()
            });
            self.find.set_current_clamped(active_ix);
            cx.notify();
            return;
        }
        self.find.step(forward);
        self.jump_to_current_hit(window, cx);
        cx.notify();
    }

    /// 用整篇新的 Markdown 换掉当前文档内容（记撤销、标为已修改）；源码模式下同步改写源码编辑器。
    pub(in crate::workspace) fn replace_active_markdown(
        &mut self,
        markdown: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.doc.replace_from_markdown(&markdown);
        self.doc.dirty = true;
        // 主页上源码编辑器已清空时只改文档，回到编辑区再载入
        if self.source_editor_live() {
            self.doc.bump_revision();
            self.source.prev_len.set(markdown.len());
            self.with_sync_suppressed(|this| {
                this.source_editor
                    .update(cx, |s, cx| s.set_value(markdown, window, cx));
            });
            self.source.synced_key = Some(self.doc_cache_key());
            self.source.edited_since_sync = false;
        }
        self.clamp_cursor_after_doc_change();
    }

    pub(in crate::workspace) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let query = self.find_input.read(cx).value().to_string();
        let replacement = self.replace_input.read(cx).value().to_string();
        let whole_word = self.find.whole_word;
        let count = if self.mode == EditorViewMode::Wysiwyg {
            let n = self.doc.replace_all_with(&query, &replacement, whole_word);
            if n > 0 {
                self.clamp_cursor_after_doc_change();
                self.refresh_search(cx);
            }
            n
        } else {
            let raw = self.source_editor.read(cx).text().to_string();
            let ranges = {
                let ed = self.source_editor.read(cx);
                if ed.search_session().is_active() {
                    ed.search_session().matcher.matched_ranges().as_ref().clone()
                } else {
                    search_source_ranges(&raw, &query, whole_word)
                }
            };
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
                self.replace_active_markdown(replaced, window, cx);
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

    /// 右上角浮动「查找 / 替换」卡片（不挤压正文布局，支持 Presence 进退场与替换框弹性折叠展开）。
    pub(in crate::workspace) fn render_find_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("find-panel-presence", self.find.open, window, cx);
        if !presence.visible() {
            return None;
        }
        let locale = Self::locale(cx);
        let has_hits = !self.find.hits.is_empty();
        let count_text = if has_hits {
            format!("{} / {}", self.find.current + 1, self.find.hits.len())
        } else {
            "0 / 0".to_string()
        };
        let replace = self.find.replace_tab;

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
                        this.find.replace_tab = is_replace;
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
                        this.close_find_panel(true, window, cx);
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
                                text_field::input(&self.find_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .suffix(
                                        h_flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .px(px(6.))
                                                    .text_xs()
                                                    .text_color(if has_hits {
                                                        pal.text
                                                    } else {
                                                        pal.text_dimmed
                                                    })
                                                    .child(count_text),
                                            )
                                            .child(
                                                Button::new("btn-find-whole-word")
                                                    .ghost()
                                                    .xsmall()
                                                    .compact()
                                                    .icon(lucide_icon("icons/whole-word.svg"))
                                                    .selected(self.find.whole_word)
                                                    .tooltip(locale.text("find_whole_word"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.find.whole_word = !this.find.whole_word;
                                                        this.refresh_search(cx);
                                                        if !this.find.hits.is_empty() {
                                                            this.jump_to_current_hit(window, cx);
                                                        }
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            ),
                    ),
            )
            .child(motion::reveal_vertical(
                "find-replace-reveal",
                replace,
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
                                text_field::input(&self.replace_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .cleanable(true),
                            ),
                    ),
                window,
                cx,
            ))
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

        let panel = presence.apply(
            theme::floating_panel(cx)
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(header)
                .child(body),
            motion::PopoverDirection::Down(12.0),
        );

        Some(
            div()
                .absolute()
                .top(px(12.))
                .right(px(20.))
                .w(px(384.))
                // 面板盖在编辑区上方：空白处显式用默认箭头，否则会沿用下层编辑区的输入光标；
                // 退场期间放行所有鼠标事件，不阻挡用户立即编辑正文
                .when(presence.open, |d| {
                    d.cursor_default()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                            this.dismiss_on_outside(OverlayKind::Find, window, cx)
                        }))
                })
                .child(panel)
                .into_any_element(),
        )
    }
}

/// 源码模式大小写不敏感查找：按字符折叠并保留原文精确 UTF-8 字节范围，兼容 `İ` / `ẞ` 等变长大小写字符。
fn search_source_ranges(text: &str, query: &str, whole_word: bool) -> Vec<Range<usize>> {
    let q = query.to_lowercase();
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
            let word_ok = !whole_word || {
                let is_word = |c: char| c.is_alphanumeric() || c == '_';
                !text[..orig_start].chars().next_back().is_some_and(is_word)
                    && !text[orig_end..].chars().next().is_some_and(is_word)
            };
            if orig_start < orig_end
                && word_ok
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
