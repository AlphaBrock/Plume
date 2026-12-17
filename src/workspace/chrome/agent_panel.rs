//! 右侧 AI 面板（设计文档 7.3）：和左侧栏对称的可收起浮卡，默认收起，顶栏右侧的图标开合。
//!
//! 内容按“段”往下排：进行中（进度）、待审阅的文件、时间线。以后 ACP 对话也作为一段（或面板里的一页）放进来，
//! 所以面板本身只管外框、标题和开合，每一段各自渲染。

use std::collections::HashSet;
use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Disableable, Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    TestSupportExt, Window, div, px,
};

use crate::agent::activity;
use crate::storage;
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::when;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::agent::{AgentLogItem, ProgressNote};
use crate::workspace::types::{PANEL_HEADER_BTN_SIZE, PANEL_HEADER_HEIGHT, lucide_icon};

/// 面板宽度（不含和编辑区之间的间隙）
pub(in crate::workspace) const AGENT_PANEL_W: f32 = 320.0;
/// 左右两个侧栏都开着时，编辑区至少要留这么宽，不够就收起另一边
const MIN_EDITOR_W: f32 = 520.0;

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

pub(in crate::workspace) fn file_name(path: &Path) -> String {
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

/// “第 2/5 步”
pub(in crate::workspace) fn step_text(p: &ProgressNote, locale: Locale) -> Option<String> {
    let step = p.step?;
    Some(match p.total {
        Some(total) => locale.text("agent_step_of").replace("{step}", &step.to_string()).replace("{total}", &total.to_string()),
        None => locale.format("agent_step", "step", &step),
    })
}

/// 时间线一行的说明：改了几块、未保存、失败原因……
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
    if net_removed > 0 {
        parts.push(locale.format("agent_item_removed", "count", &net_removed));
    }
    if item.saved == Some(false) {
        parts.push(locale.text("agent_item_unsaved").to_string());
    }
    if item.undone {
        parts.push(locale.text("agent_item_undone").to_string());
    }
    parts.join(" · ")
}

/// 面板里一段的小标题
fn section_title(text: &'static str, pal: Palette) -> gpui_kit::Div {
    div()
        .px(px(4.))
        .pt(px(12.))
        .pb(px(6.))
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text_dimmed)
        .child(text)
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn agent_panel_open(&self) -> bool {
        self.prefs.agent_enabled && self.prefs.agent_panel_open
    }

    /// 动画该停在的宽度（含间隙）
    pub(in crate::workspace) fn agent_panel_target(&self) -> f32 {
        if self.agent_panel_open() && !self.chrome_hidden() { AGENT_PANEL_W + theme::GAP } else { 0.0 }
    }

    pub(in crate::workspace) fn set_agent_panel_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.prefs.agent_panel_open == open {
            return;
        }
        self.prefs.agent_panel_open = open;
        if open {
            // 右侧只放一个面板：快捷键抽屉让位
            self.set_shortcuts_open(false, window, cx);
            if !self.editor_has_room_for_both() {
                self.set_sidebar_open(false, cx);
            }
            self.prefs.agent_seen_ms = activity::now_ms();
        }
        self.agent_panel_tween.animate_to(self.agent_panel_target());
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    /// 左右两个侧栏都开着时编辑区够不够宽
    pub(in crate::workspace) fn editor_has_room_for_both(&self) -> bool {
        let body = f32::from(self.body_area_bounds.get().size.width);
        if body <= 1.0 {
            return true; // 还没量到尺寸
        }
        let left = self.prefs.sidebar_width.clamp(210.0, 420.0) + theme::GAP;
        body - left - (AGENT_PANEL_W + theme::GAP) >= MIN_EDITOR_W
    }

    /// 窗口变窄、两边都开着放不下时收起右侧面板（每帧渲染前调用）
    pub(in crate::workspace) fn fit_side_panels(&mut self, cx: &mut Context<Self>) {
        if self.prefs.sidebar_open && self.agent_panel_open() && !self.editor_has_room_for_both() {
            self.prefs.agent_panel_open = false;
            self.agent_panel_tween.animate_to(0.0);
            storage::save_prefs(&self.prefs);
            cx.notify();
        }
    }

    /// 打开右侧面板（点审阅条上的文字时）
    pub(in crate::workspace) fn open_agent_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prefs.agent_enabled {
            self.set_agent_panel_open(true, window, cx);
        }
    }

    /// 时间线里这一条能不能单独撤销：改的是已打开的标签，而且之后文档没再被改过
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
        if self.doc.revision != trace.revision {
            return;
        }
        self.do_undo(window, cx);
        self.agent.log[pos].undone = true;
        let saved = self.agent.log[pos].saved == Some(true);
        self.agent.reviews.retain(|r| r.item_id != item_id);
        self.agent_save_after_undo(saved);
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
        if let Some(trace) = trace.filter(|t| t.tab_id == self.active_tab_id()) {
            self.agent_reveal_blocks(&trace.blocks, window, cx);
        }
    }

    /// 右侧面板；收起且动画播完时返回 `None`
    pub(in crate::workspace) fn render_agent_side_panel(
        &self,
        pal: Palette,
        anim_outer_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if anim_outer_w <= 0.5 || !self.prefs.agent_enabled {
            return None;
        }
        let locale = Self::locale(cx);
        let full_outer_w = AGENT_PANEL_W + theme::GAP;
        let opacity = (anim_outer_w / full_outer_w).clamp(0.0, 1.0);

        let header = h_flex()
            .w_full()
            .flex_none()
            .h(px(PANEL_HEADER_HEIGHT))
            .items_center()
            .justify_between()
            .pl(px(12.))
            .pr(px(8.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .child(Icon::default().path("icons/sparkles.svg").size(px(15.)).flex_shrink_0().text_color(pal.text_muted))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text)
                            .truncate()
                            .child(locale.text("agent_panel_title")),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        Button::new("agent-toggle-reads")
                            .ghost()
                            .xsmall()
                            .label(if self.agent.show_reads { locale.text("agent_hide_reads") } else { locale.text("agent_show_reads") })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agent.show_reads = !this.agent.show_reads;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-agent-panel-close")
                            .ghost()
                            .w(px(PANEL_HEADER_BTN_SIZE))
                            .h(px(PANEL_HEADER_BTN_SIZE))
                            .rounded(px(8.))
                            .p_0()
                            .child(Icon::default().path("icons/x.svg").size(px(15.)).text_color(pal.text_muted))
                            .on_click(cx.listener(|this, _, window, cx| this.set_agent_panel_open(false, window, cx))),
                    ),
            );

        let mut body = v_flex().w_full().px(px(8.)).pb(px(12.));
        let mut empty = true;
        if let Some(confirm) = self.render_agent_panel_confirm(pal, locale, cx) {
            body = body.child(section_title(locale.text("agent_section_confirm"), pal)).child(confirm);
            empty = false;
        }
        if let Some(now) = self.render_agent_now(pal, locale, cx) {
            body = body.child(section_title(locale.text("agent_section_now"), pal)).child(now);
            empty = false;
        }
        if let Some(review) = self.render_agent_review_files(pal, locale, cx) {
            body = body.child(section_title(locale.text("agent_section_review"), pal)).child(review);
            empty = false;
        }
        if let Some(timeline) = self.render_agent_timeline(pal, locale, cx) {
            body = body.child(section_title(locale.text("agent_section_timeline"), pal)).child(timeline);
            empty = false;
        }
        if empty {
            body = body.child(
                div()
                    .px(px(6.))
                    .py(px(20.))
                    .text_size(px(12.5))
                    .text_color(pal.text_dimmed)
                    .child(locale.text("agent_empty")),
            );
        }
        let _ = window;

        let card = v_flex()
            .flex_none()
            .w(px(AGENT_PANEL_W.max(anim_outer_w - theme::GAP)))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.sidebar_bg)
            .border_1()
            .border_color(pal.panel_border)
            .child(header)
            .child(div().id("agent-panel-scroll").flex_1().min_h_0().overflow_y_scrollbar().child(body));

        Some(
            h_flex()
                .id("agent-panel-slot")
                .flex_none()
                .w(px(anim_outer_w))
                .h_full()
                .overflow_hidden()
                .opacity(opacity)
                .child(div().flex_none().w(px(theme::GAP)))
                .child(card)
                .into_any_element(),
        )
    }

    /// 待确认：AI 等着用户点头的操作（编辑区的审阅条上也有同一个请求）
    fn render_agent_panel_confirm(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.agent.confirm.as_ref()?;
        Some(
            v_flex()
                .w_full()
                .gap(px(8.))
                .px(px(10.))
                .py(px(10.))
                .rounded(px(11.))
                .bg(pal.accent.opacity(0.08))
                .border_1()
                .border_color(pal.accent.opacity(0.45))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(Icon::default().path("icons/shield-alert.svg").size(px(15.)).flex_none().text_color(pal.accent))
                        .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(c.client.clone()))
                        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(pal.text_muted).child(c.what.clone())),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(
                            Button::new("agent-panel-confirm-allow")
                                .primary()
                                .small()
                                .rounded_full()
                                .label(locale.text("agent_confirm_allow"))
                                .on_click(cx.listener(|this, _, _, cx| this.agent_answer_confirm(true, cx))),
                        )
                        .child(
                            Button::new("agent-panel-confirm-deny")
                                .ghost()
                                .small()
                                .rounded_full()
                                .label(locale.text("agent_confirm_deny"))
                                .on_click(cx.listener(|this, _, _, cx| this.agent_answer_confirm(false, cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    /// 进行中：哪个工具在做什么、报的进度
    fn render_agent_now(&self, pal: Palette, locale: Locale, _cx: &mut Context<Self>) -> Option<AnyElement> {
        let a = self.agent.activity.as_ref().filter(|a| a.active_at(std::time::Instant::now()))?;
        let status = match (&a.file, a.writing) {
            (Some(f), true) => locale.format("agent_status_writing", "file", f),
            (Some(f), false) => locale.format("agent_status_reading", "file", f),
            (None, _) => locale.text("agent_status_working").to_string(),
        };
        let progress = a.progress.as_ref();
        let fraction = progress.and_then(|p| Some(p.step? as f32 / p.total? as f32)).map(|f| f.clamp(0.0, 1.0));
        Some(
            v_flex()
                .w_full()
                .gap(px(6.))
                .px(px(10.))
                .py(px(10.))
                .rounded(px(11.))
                .bg(pal.card_surface)
                .border_1()
                .border_color(pal.subtle_border)
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().size(px(7.)).rounded_full().bg(pal.accent))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(a.client.clone()))
                        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(pal.text_muted).child(status)),
                )
                .children(progress.map(|p| {
                    let steps = step_text(p, locale).map(|s| format!("{s} · ")).unwrap_or_default();
                    div().text_size(px(12.5)).text_color(pal.text).child(format!("{steps}{}", p.message))
                }))
                .children(fraction.map(|f| {
                    div()
                        .w_full()
                        .h(px(3.))
                        .rounded_full()
                        .bg(pal.subtle_border)
                        .child(div().h_full().w(gpui_kit::relative(f)).rounded_full().bg(pal.accent))
                }))
                .into_any_element(),
        )
    }

    /// 待审阅：每个有未审阅改动的标签一行，可整份保留或撤销
    fn render_agent_review_files(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut rows = Vec::new();
        for ix in 0..self.tabs.len() {
            let count = self.agent_review_hunks(ix).len();
            if count == 0 {
                continue;
            }
            let tab_id = self.tabs[ix].id;
            let name = self.tab_title(ix, locale);
            let client = self.agent.reviews.iter().rev().find(|r| r.tab_id == tab_id).map(|r| r.client.clone()).unwrap_or_default();
            rows.push(
                h_flex()
                    .id(("agent-review-file", tab_id))
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| t.id == tab_id) {
                            if ix != this.active_tab {
                                this.switch_tab(ix, window, cx);
                            }
                            this.agent.review_cursor = 0;
                            this.agent_review_jump(0, window, cx);
                        }
                    }))
                    .child(div().size(px(6.)).rounded_full().bg(pal.accent).flex_none())
                    .child(div().flex_none().max_w(px(150.)).truncate().text_size(px(13.)).text_color(pal.text).child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(pal.text_dimmed)
                            .child(locale.text("agent_review_summary").replace("{client}", &client).replace("{count}", &count.to_string())),
                    )
                    .child(
                        Button::new(("agent-review-file-keep", tab_id))
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(lucide_icon("icons/check.svg"))
                            .tooltip(locale.text("agent_review_keep"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.agent.keep_reviews(tab_id);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("agent-review-file-undo", tab_id))
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(lucide_icon("icons/undo-2.svg"))
                            .tooltip(locale.text("agent_review_undo"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(ix) = this.tabs.iter().position(|t| t.id == tab_id) {
                                    if ix != this.active_tab {
                                        this.switch_tab(ix, window, cx);
                                    }
                                    this.agent_undo_active_reviews(window, cx);
                                }
                            })),
                    )
                    .test_support()
                    .into_any_element(),
            );
        }
        (!rows.is_empty()).then(|| v_flex().w_full().gap(px(2.)).children(rows).into_any_element())
    }

    /// 时间线：按会话分组，新的在上
    fn render_agent_timeline(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now_ms = activity::now_ms();
        let show_reads = self.agent.show_reads;
        let offline = self.agent.offline_changed_files(self.prefs.agent_seen_ms);
        let banner = (offline > 0).then(|| {
            h_flex()
                .w_full()
                .mb(px(8.))
                .px(px(10.))
                .py(px(8.))
                .gap(px(8.))
                .items_center()
                .rounded(px(8.))
                .bg(pal.accent.opacity(0.08))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(pal.text).child(locale.format("agent_offline_notice", "count", &offline)))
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

        let visible: Vec<&AgentLogItem> = self.agent.log.iter().rev().filter(|i| show_reads || !i.is_read()).collect();
        if visible.is_empty() && banner.is_none() {
            return None;
        }
        let mut groups: Vec<Vec<&AgentLogItem>> = Vec::new();
        for item in visible {
            match groups.last_mut() {
                Some(g) if g[0].session == item.session && g[0].client == item.client && g[0].mode == item.mode => g.push(item),
                _ => groups.push(vec![item]),
            }
        }
        let undoable: HashSet<u64> =
            self.agent.log.iter().filter(|i| self.agent_can_undo(i)).map(|i| i.id).collect();

        let mut list = v_flex().w_full().gap(px(10.)).children(banner);
        for group in groups {
            let first = group[0];
            let started = group.last().map_or(first.ts_ms, |i| i.ts_ms);
            let active = first.mode == "live" && self.agent.session_active(first.session, first.ts_ms, now_ms);
            let state = match first.mode.as_str() {
                "external" => String::new(),
                "headless" => format!(" · {}", locale.text("agent_session_offline")),
                _ if active => format!(" · {}", locale.text("agent_session_active")),
                _ => format!(" · {}", locale.text("agent_session_ended")),
            };
            let who = if first.mode == "external" { locale.text("agent_external_source").to_string() } else { first.client.clone() };
            let header = h_flex()
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .child(div().size(px(7.)).rounded_full().bg(if active { pal.accent } else { pal.text_dimmed.opacity(0.5) }))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(who))
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(pal.text_dimmed).child(format!("· {}{state}", when_text(started, locale))));
            let mut rows = v_flex().w_full().gap(px(2.)).pl(px(10.)).ml(px(7.)).border_l_1().border_color(pal.subtle_border);
            for item in group {
                rows = rows.child(self.render_agent_item(item, undoable.contains(&item.id), pal, locale, cx));
            }
            list = list.child(v_flex().w_full().gap(px(4.)).child(header).child(rows));
        }
        Some(list.into_any_element())
    }

    fn render_agent_item(&self, item: &AgentLogItem, can_undo: bool, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let id = item.id;
        let name = item.path.as_deref().map(file_name).unwrap_or_default();
        let detail = summary(item, locale);
        let can_locate = item.ok
            && !matches!(item.tool.as_str(), "delete_doc" | "report_progress" | "get_context" | "list_files" | "search")
            && (item.path.is_some() || item.new_path.is_some());
        let show_undo = item.trace.as_ref().is_some_and(|t| !t.source_mode) && !item.undone;
        let time = crate::platform::local_minute_stamp_at(item.ts_ms);
        let clock = time.get(11..).unwrap_or_default().to_string();
        v_flex()
            .id(("agent-item", id))
            .w_full()
            .px(px(6.))
            .py(px(4.))
            .rounded(px(8.))
            .hover(move |s| s.bg(pal.hover_bg))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.5))
                    .child(div().flex_shrink_0().text_color(pal.text_dimmed).child(clock))
                    .child(div().flex_shrink_0().text_color(if item.ok { pal.text } else { pal.text_dimmed }).child(tool_label(&item.tool, locale)))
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
            .when(!detail.is_empty(), |d| d.child(div().pl(px(38.)).text_size(px(12.)).text_color(pal.text_dimmed).truncate().child(detail)))
            .test_support()
            .into_any_element()
    }
}
