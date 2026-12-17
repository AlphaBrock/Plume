//! 侧栏「AI 活动」页（设计文档 7.3）：按会话分组、按时间倒序列出 AI 做过的操作，可定位、撤销。

use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, FontWeight, IntoElement, ParentElement, Styled, TestSupportExt, Window, div, px};

use crate::agent::activity;
use crate::storage;
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::whiteboard::core::when;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::agent::{AgentFlash, AgentLogItem};
use crate::workspace::types::{SidebarTab, lucide_icon};

fn tool_label(tool: &str, locale: Locale) -> &'static str {
    match tool {
        "read_doc" => locale.text("agent_tool_read"),
        "search" => locale.text("agent_tool_search"),
        "list_files" => locale.text("agent_tool_list"),
        "get_context" => locale.text("agent_tool_context"),
        "open_doc" => locale.text("agent_tool_open"),
        "create_doc" => locale.text("agent_tool_create"),
        "edit_doc" => locale.text("agent_tool_edit"),
        "replace_text" => locale.text("agent_tool_replace"),
        "append_doc" => locale.text("agent_tool_append"),
        "rename_doc" => locale.text("agent_tool_rename"),
        "delete_doc" => locale.text("agent_tool_delete"),
        "report_progress" => locale.text("agent_tool_progress"),
        "external" => locale.text("agent_tool_external"),
        _ => locale.text("agent_tool_other"),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

fn when_text(ts_ms: u64, locale: Locale) -> String {
    let words = when::Words {
        just_now: locale.text("wb_just_now"),
        minutes_ago: locale.text("wb_minutes_ago"),
        today: locale.text("wb_today"),
        yesterday: locale.text("wb_yesterday"),
    };
    let stamp = crate::platform::local_minute_stamp_at(ts_ms);
    when::friendly(&stamp, &crate::platform::local_minute_stamp(), &words)
}

/// 一行的说明：改了几块、未保存、失败原因……
fn summary(item: &AgentLogItem, locale: Locale) -> String {
    if !item.ok {
        return match item.code.as_deref() {
            Some("denied") => locale.text("agent_item_denied").to_string(),
            Some("needs_confirmation") => locale.text("agent_item_needs_window").to_string(),
            code => locale.format("agent_item_failed", "code", &code.unwrap_or("error")),
        };
    }
    if let Some(msg) = &item.message {
        return msg.clone();
    }
    let mut parts = Vec::new();
    if let Some(new) = &item.new_path {
        parts.push(format!("→ {}", file_name(new)));
    }
    if let Some(n) = item.changed.filter(|n| *n > 0) {
        parts.push(locale.format("agent_item_changed", "count", &n));
    }
    // 改写一块在计数里是“删一块、加一块”，这里只报净删掉的块
    let net_removed = item.removed.unwrap_or(0).saturating_sub(item.changed.unwrap_or(0));
    if let Some(n) = Some(net_removed).filter(|n| *n > 0) {
        parts.push(locale.format("agent_item_removed", "count", &n));
    }
    if item.saved == Some(false) {
        parts.push(locale.text("agent_item_unsaved").to_string());
    }
    if item.undone {
        parts.push(locale.text("agent_item_undone").to_string());
    }
    parts.join(" · ")
}

impl MarkdownWorkspace {
    /// 打开侧栏的 AI 活动页（点顶栏胶囊时）
    pub(in crate::workspace) fn open_agent_panel(&mut self, cx: &mut Context<Self>) {
        if !self.prefs.agent_enabled {
            return;
        }
        self.set_sidebar_open(true, cx);
        self.switch_sidebar_tab(SidebarTab::Agent);
        cx.notify();
    }

    /// 这条记录现在能不能直接撤销：改的是已打开的标签，而且之后文档没再被改过
    fn agent_can_undo(&self, item: &AgentLogItem) -> bool {
        let Some(trace) = item.trace.as_ref().filter(|t| !t.source_mode && !item.undone) else {
            return false;
        };
        self.tabs
            .iter()
            .position(|t| t.id == trace.tab_id)
            .is_some_and(|ix| self.tab_doc(ix).revision == trace.revision)
    }

    fn agent_undo_item(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.agent.log.iter().position(|i| i.id == item_id) else {
            return;
        };
        if !self.agent_can_undo(&self.agent.log[pos]) {
            let msg = Self::locale(cx).text("agent_undo_unavailable");
            window.push_notification(Notification::warning(msg), cx);
            return;
        }
        let Some(trace) = self.agent.log[pos].trace.clone() else {
            return;
        };
        let Some(ix) = self.tabs.iter().position(|t| t.id == trace.tab_id) else {
            return;
        };
        if ix != self.active_tab {
            self.switch_tab(ix, window, cx);
        }
        // 切标签不改文档，修订号应当没变；保险起见再核对一次
        if self.doc.revision != trace.revision {
            return;
        }
        self.do_undo(window, cx);
        self.agent.log[pos].undone = true;
        cx.notify();
    }

    /// 打开记录里的文件；改过已打开的标签时滚到改动处并闪一下
    fn agent_locate_item(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.agent.log.iter().find(|i| i.id == item_id) else {
            return;
        };
        let trace = item.trace.clone();
        let Some(path) = item.new_path.clone().or_else(|| item.path.clone()).filter(|p| p.is_file()) else {
            let msg = Self::locale(cx).text("agent_file_missing");
            window.push_notification(Notification::warning(msg), cx);
            return;
        };
        self.open_file_from_path(path, window, cx);
        let Some(trace) = trace.filter(|t| t.tab_id == self.active_tab_id()) else {
            return;
        };
        if let Some(index) = self.doc.blocks.iter().position(|b| trace.blocks.contains(&b.id())) {
            self.pending_scroll_leaf = Some((crate::markdown::richtext::LeafAddr::Block(index), Some(0.3)));
            self.agent.flash = Some(AgentFlash {
                tab_id: trace.tab_id,
                blocks: trace.blocks.iter().copied().collect(),
                started: std::time::Instant::now(),
                reduced_motion: cx.reduce_motion(),
            });
            window.refresh();
        }
    }

    pub(in crate::workspace) fn render_agent_panel(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let now_ms = activity::now_ms();
        let show_reads = self.agent.show_reads;

        let toolbar = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .px(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(div().text_xs().text_color(pal.text_dimmed).child(locale.text("agent_panel_title")))
            .child(
                Button::new("agent-toggle-reads")
                    .ghost()
                    .xsmall()
                    .label(if show_reads { locale.text("agent_hide_reads") } else { locale.text("agent_show_reads") })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.agent.show_reads = !this.agent.show_reads;
                        cx.notify();
                    })),
            );

        let offline = self.agent.offline_changed_files(self.prefs.agent_seen_ms);
        let banner = (offline > 0).then(|| {
            h_flex()
                .mx(px(8.))
                .mt(px(8.))
                .px(px(10.))
                .py(px(8.))
                .gap(px(8.))
                .items_center()
                .rounded(px(8.))
                .bg(pal.accent.opacity(0.1))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(pal.text)
                        .child(locale.format("agent_offline_notice", "count", &offline)),
                )
                .child(
                    Button::new("agent-offline-dismiss")
                        .ghost()
                        .xsmall()
                        .label(locale.text("agent_offline_dismiss"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.prefs.agent_seen_ms = activity::now_ms();
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })),
                )
        });

        // 新的在上：按会话（连续的同一会话、同一客户端）分组
        let visible: Vec<&AgentLogItem> =
            self.agent.log.iter().rev().filter(|i| show_reads || !i.is_read()).collect();
        let mut groups: Vec<Vec<&AgentLogItem>> = Vec::new();
        for item in visible {
            match groups.last_mut() {
                Some(g) if g[0].session == item.session && g[0].client == item.client && g[0].mode == item.mode => g.push(item),
                _ => groups.push(vec![item]),
            }
        }

        let mut list = v_flex().w_full().gap(px(10.)).px(px(8.)).py(px(8.));
        if groups.is_empty() {
            list = list.child(
                div()
                    .px(px(6.))
                    .py(px(16.))
                    .text_xs()
                    .text_color(pal.text_dimmed)
                    .child(locale.text("agent_empty")),
            );
        }
        for group in groups {
            let first = group[0];
            let started = group.last().map_or(first.ts_ms, |i| i.ts_ms);
            let active = first.mode == "live" && self.agent.session_active(first.session, first.ts_ms, now_ms);
            let state = if first.mode == "external" {
                String::new()
            } else if first.mode == "headless" {
                format!(" · {}", locale.text("agent_session_offline"))
            } else if active {
                format!(" · {}", locale.text("agent_session_active"))
            } else {
                format!(" · {}", locale.text("agent_session_ended"))
            };
            let who = if first.mode == "external" { locale.text("agent_external_source").to_string() } else { first.client.clone() };
            let header = h_flex()
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .child(div().size(px(7.)).rounded_full().bg(if active { pal.accent } else { pal.text_dimmed.opacity(0.5) }))
                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(who))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(pal.text_dimmed)
                        .child(format!("· {}{state}", when_text(started, locale))),
                );
            let mut rows = v_flex().w_full().gap(px(2.)).pl(px(10.)).border_l_1().border_color(pal.subtle_border).ml(px(7.));
            for item in group {
                rows = rows.child(self.render_agent_item(item, pal, locale, cx));
            }
            list = list.child(v_flex().w_full().gap(px(4.)).child(header).child(rows));
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(toolbar)
            .children(banner)
            .child(div().id("agent-log").flex_1().min_h_0().overflow_y_scroll().child(list))
            .into_any_element()
    }

    fn render_agent_item(&self, item: &AgentLogItem, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let id = item.id;
        let name = item.path.as_deref().map(file_name).unwrap_or_default();
        let detail = summary(item, locale);
        let can_locate = item.ok && !matches!(item.tool.as_str(), "delete_doc" | "report_progress" | "get_context" | "list_files" | "search")
            && (item.path.is_some() || item.new_path.is_some());
        let can_undo = self.agent_can_undo(item);
        let show_undo = item.trace.as_ref().is_some_and(|t| !t.source_mode) && !item.undone;
        let danger = cx.theme().danger;
        let time = crate::platform::local_minute_stamp_at(item.ts_ms);
        let clock = time.get(11..).unwrap_or_default().to_string();
        v_flex()
            .id(("agent-item", id))
            .w_full()
            .px(px(6.))
            .py(px(4.))
            .rounded(px(6.))
            .hover(move |s| s.bg(pal.hover_bg))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .child(div().flex_shrink_0().text_color(pal.text_dimmed).child(clock))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if item.ok { pal.text } else { danger })
                            .child(tool_label(&item.tool, locale)),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_color(pal.text_muted).child(name))
                    .when(can_locate, |d| {
                        d.child(
                            Button::new(("agent-locate", id))
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/locate-fixed.svg"))
                                .tooltip(locale.text("agent_locate"))
                                .on_click(cx.listener(move |this, _, window, cx| this.agent_locate_item(id, window, cx))),
                        )
                    })
                    .when(show_undo, |d| {
                        d.child(
                            Button::new(("agent-undo", id))
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/undo-2.svg"))
                                .tooltip(if can_undo { locale.text("agent_undo") } else { locale.text("agent_undo_unavailable") })
                                .disabled(!can_undo)
                                .on_click(cx.listener(move |this, _, window, cx| this.agent_undo_item(id, window, cx))),
                        )
                    }),
            )
            .when(!detail.is_empty(), |d| {
                d.child(div().pl(px(38.)).text_xs().text_color(pal.text_dimmed).truncate().child(detail))
            })
            .test_support()
            .into_any_element()
    }
}
