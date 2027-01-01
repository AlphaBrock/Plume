//! 右侧 AI 面板（设计文档 7.3）：和左侧栏对称的可收起浮卡，默认收起，顶栏右侧的图标开合。
//!
//! 分两页：「对话」是和 Claude Code 聊天（[`super::chat_view`]）；「活动」按段往下排：进行中（进度）、待审阅的文件、时间线。
//! 面板本身只管外框、标签和开合，每一段各自渲染。

use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable, Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Context, FontFeatures, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt, Window, div, pulsating_between, px,
};

use crate::agent::activity;
use crate::storage;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::when;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::agent::{AgentLogItem, ProgressNote};
use crate::workspace::substates::chat::PanelTab;
use crate::workspace::types::{PANEL_HEADER_BTN_SIZE, PANEL_HEADER_HEIGHT, SettingsPage, lucide_icon};

/// 面板宽度（不含和编辑区之间的间隙）
pub(in crate::workspace) const AGENT_PANEL_W: f32 = 320.0;
/// 左右两个侧栏都开着时，编辑区至少要留这么宽，不够就收起另一边
const MIN_EDITOR_W: f32 = 520.0;

pub(in crate::workspace) fn tool_label(tool: &str, locale: Locale) -> &'static str {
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

pub(in crate::workspace) fn when_text(ts_ms: u64, locale: Locale) -> String {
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

// 面板里的字号层次（`docs/DESIGN.md`：caption 14 / fine-print 12 / micro 10，字重只用 400 / 600）：
// 段落小标题 15/600（卡片外，最醒目）→ 卡片标题 14/600 → 步骤标题 13/600 → 操作行 13/400
// → 次要说明 12 → 时间 11
const T_CARD: f32 = 14.;
const T_STEP: f32 = 13.;
const T_ROW: f32 = 13.;
const T_SECONDARY: f32 = 12.;
const T_TIME: f32 = 11.;
const T_SECTION: f32 = 15.;
/// 步骤第一行的行高：和左侧 22px 的节点对齐
const STEP_LINE: f32 = 22.;

/// 等宽数字（时间、增删词数上下对齐）
fn tabular() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".to_string(), 1)]))
}

/// “+12 −3”：新加的词用系统绿，删去的用系统红（和正文里的对比标记一致）
fn word_stat(added: usize, removed: usize, pal: Palette) -> gpui_kit::Div {
    h_flex()
        .flex_none()
        .gap(px(4.))
        .text_size(px(T_SECONDARY))
        .font_features(tabular())
        .when(added > 0, |d| d.child(div().text_color(pal.diff_added).child(format!("+{added}"))))
        .when(removed > 0, |d| d.child(div().text_color(pal.diff_removed).child(format!("−{removed}"))))
}

/// 面板里一段的小标题
fn section_title(text: &'static str, pal: Palette) -> gpui_kit::Div {
    div()
        .px(px(4.))
        .pt(px(20.))
        .pb(px(8.))
        .text_size(px(T_SECTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal.text)
        .whitespace_nowrap()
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
        self.agent_save_after_undo(saved, cx);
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

        // 和左侧栏一样的分段标签：对话 / 活动
        let tabs = TabBar::new("agent-panel-tabs")
            .segmented()
            .flex_1()
            .selected_index(self.chat.tab.index())
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.chat.tab = PanelTab::from_index(*ix);
                cx.notify();
            }))
            .child(Tab::new().flex_1().label(locale.text("chat_tab")))
            .child(Tab::new().flex_1().label(locale.text("chat_tab_activity")));
        let header_button = |id: &'static str, icon: &'static str| {
            Button::new(id)
                .ghost()
                .w(px(PANEL_HEADER_BTN_SIZE))
                .h(px(PANEL_HEADER_BTN_SIZE))
                .rounded(px(8.))
                .p_0()
                .child(Icon::default().path(icon).size(px(15.)).text_color(pal.text_muted))
        };
        let chatting = self.chat.tab == PanelTab::Chat;
        let header = h_flex()
            .w_full()
            .flex_none()
            .h(px(PANEL_HEADER_HEIGHT))
            .items_end()
            .gap(px(4.))
            .px(px(8.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(tabs)
            .child(
                h_flex()
                    .h_full()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .when(chatting && !self.chat.transcript.entries.is_empty(), |d| {
                        d.child(
                            header_button("btn-chat-new", "icons/message-square-plus.svg")
                                .tooltip(locale.text("chat_new"))
                                .on_click(cx.listener(|this, _, window, cx| this.chat_reset(window, cx))),
                        )
                    })
                    .child(
                        header_button("btn-agent-panel-close", "icons/x.svg")
                            .on_click(cx.listener(|this, _, window, cx| this.set_agent_panel_open(false, window, cx))),
                    ),
            );
        // 等着确认的操作在哪个标签下都显示
        let confirm = self
            .render_agent_panel_confirm(pal, locale, cx)
            .map(|confirm| div().flex_none().px(px(8.)).pt(px(8.)).child(confirm));
        // 对话里的权限请求：「对话」页显示在输入框上方，「活动」页显示在这里
        let permission = (!chatting)
            .then(|| self.render_chat_permission(pal, locale, cx))
            .flatten()
            .map(|card| div().flex_none().pt(px(8.)).child(card));
        let content = match self.chat.tab {
            PanelTab::Chat => self.render_chat(pal, locale, window, cx),
            PanelTab::Activity => self.render_agent_activity(pal, locale, window, cx),
        };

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
            .children(confirm)
            .children(permission)
            .child(content);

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

    /// 活动：进行中、待审阅的文件、时间线
    fn render_agent_activity(&self, pal: Palette, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut body = v_flex().w_full().px(px(8.)).pb(px(12.));
        let mut empty = true;
        if let Some(now) = self.render_agent_now(pal, locale, cx) {
            body = body.child(section_title(locale.text("agent_section_now"), pal)).child(now);
            empty = false;
        }
        if let Some(review) = self.render_agent_review_files(pal, locale, cx) {
            body = body.child(section_title(locale.text("agent_section_review"), pal)).child(review);
            empty = false;
        }
        if let Some(timeline) = self.render_agent_timeline(pal, locale, window, cx) {
            body = body.child(section_title(locale.text("agent_section_timeline"), pal)).child(timeline);
            empty = false;
        }
        if empty {
            body = body.child(Self::render_agent_empty(pal, locale, cx));
        }
        div().id("agent-panel-scroll").flex_1().min_h_0().overflow_y_scrollbar().child(body).into_any_element()
    }

    /// 还没有任何活动：告诉用户对话在 AI 工具里进行，三步怎么用起来
    fn render_agent_empty(pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let steps = [
            locale.text("agent_empty_step_connect").to_string(),
            locale.text("agent_empty_step_folder").to_string(),
            locale.format("agent_empty_step_chat", "example", &locale.text("agent_example_prompt")),
        ];
        v_flex()
            .w_full()
            .px(px(6.))
            .pt(px(20.))
            .gap(px(10.))
            .child(div().text_size(px(T_CARD)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(locale.text("agent_empty")))
            .children(steps.into_iter().enumerate().map(|(ix, step)| {
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(6.))
                    .text_size(px(T_ROW))
                    .line_height(px(20.))
                    .text_color(pal.text_muted)
                    .child(div().flex_none().font_features(tabular()).child(format!("{}.", ix + 1)))
                    .child(div().flex_1().min_w_0().child(step))
            }))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(
                        Button::new("btn-agent-empty-settings")
                            .outline()
                            .small()
                            .label(locale.text("agent_empty_open_settings"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_settings_page(Some(SettingsPage::Agent), window, cx))),
                    )
                    .child(
                        Button::new("btn-agent-empty-copy")
                            .outline()
                            .small()
                            .label(locale.text("agent_copy_example"))
                            .on_click(cx.listener(|this, _, window, cx| this.copy_agent_example(window, cx))),
                    ),
            )
            .into_any_element()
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
                        .child(div().flex_none().text_size(px(T_CARD)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(c.client.clone()))
                        .child(div().min_w_0().truncate().text_size(px(T_ROW)).text_color(pal.text_muted).child(c.what.clone())),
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
                        .child(div().text_size(px(T_CARD)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(a.client.clone()))
                        .child(div().min_w_0().truncate().text_size(px(T_SECONDARY)).text_color(pal.text_dimmed).child(status)),
                )
                .children(progress.map(|p| {
                    h_flex()
                        .items_baseline()
                        .gap(px(6.))
                        .children(step_text(p, locale).map(|s| {
                            div().flex_none().text_size(px(T_SECONDARY)).text_color(pal.text_muted).font_features(tabular()).child(s)
                        }))
                        .child(div().min_w_0().truncate().text_size(px(T_STEP)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(p.message.clone()))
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
                    .child(div().flex_none().max_w(px(150.)).truncate().text_size(px(T_ROW)).text_color(pal.text).child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(T_SECONDARY))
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

    /// 时间线：每个会话一张卡片，卡片里一条竖线串起每一步；连着的读取合成一行“读了 N 个文件”
    fn render_agent_timeline(&self, pal: Palette, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let offline = self.agent.offline_changed_files(self.prefs.agent_seen_ms);
        let banner = (offline > 0).then(|| {
            h_flex()
                .w_full()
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
        if self.agent.log.is_empty() && banner.is_none() {
            return None;
        }
        // 新的会话在上；会话里的步骤也是新的在上
        let mut sessions: Vec<Vec<&AgentLogItem>> = Vec::new();
        for item in self.agent.log.iter().rev() {
            match sessions.last_mut() {
                Some(g) if g[0].session == item.session && g[0].client == item.client && g[0].mode == item.mode => g.push(item),
                _ => sessions.push(vec![item]),
            }
        }
        let mut list = v_flex().w_full().gap(px(10.)).children(banner);
        for (si, session) in sessions.into_iter().enumerate() {
            list = list.child(self.render_agent_session(&session, si == 0, pal, locale, window, cx));
        }
        Some(list.into_any_element())
    }

    /// 一个会话的卡片：标题行（状态、客户端、开始时间和用时、总的增删词数），下面是步骤
    fn render_agent_session(
        &self,
        steps: &[&AgentLogItem],
        newest: bool,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let first = steps[0];
        let live = first.mode == "live" && self.agent.session_active(first.session, first.ts_ms, activity::now_ms());
        // 最新的会话、AI 真的还在操作（刚调用过，或报了进度还没报完成）：卡片描边和当前步骤的节点用强调色，节点转圈
        let working = newest
            && live
            && self.agent.activity.as_ref().is_some_and(|a| a.client == first.client && a.active_at(std::time::Instant::now()));
        // 最后一次进度报告还没说完成、客户端就断开了：算“已断开”，否则停下来就是“已完成”
        let unfinished = steps.iter().find(|i| i.tool == "report_progress").is_some_and(|p| !p.progress_done);
        let started = steps.last().map_or(first.ts_ms, |i| i.ts_ms);
        let minutes = first.ts_ms.saturating_sub(started) / 60_000;
        let (added, removed) = steps
            .iter()
            .filter(|i| !i.undone)
            .filter_map(|i| i.words)
            .fold((0, 0), |(a, r), (x, y)| (a + x, r + y));
        let external = first.mode == "external";
        let who = if external { locale.text("agent_external_source").to_string() } else { first.client.clone() };
        // 时间按最后一步算（“刚刚”“3 分钟前”），跑了一分钟以上再加用时
        let mut meta = when_text(first.ts_ms, locale);
        if minutes > 0 {
            meta = format!("{meta} · {}", locale.format("agent_elapsed", "min", &minutes));
        }
        enum Phase {
            Working,
            Done,
            Disconnected,
        }
        let phase = if working {
            Phase::Working
        } else if !live && unfinished && first.mode == "live" {
            Phase::Disconnected
        } else {
            Phase::Done
        };
        let state = match (first.mode.as_str(), &phase) {
            ("external", _) => None,
            ("headless", _) => Some(locale.text("agent_session_offline")),
            (_, Phase::Working) => Some(locale.text("agent_session_active")),
            (_, Phase::Done) => Some(locale.text("agent_session_done")),
            (_, Phase::Disconnected) => Some(locale.text("agent_session_disconnected")),
        };
        let status_node = match phase {
            // 操作中：强调色圆点呼吸（减少动态效果时不动）
            Phase::Working if cx.reduce_motion() => {
                div().size(px(8.)).flex_none().rounded_full().bg(pal.accent).into_any_element()
            }
            Phase::Working => div()
                .size(px(8.))
                .flex_none()
                .rounded_full()
                .bg(pal.accent)
                .with_animation(
                    ("agent-session-pulse", first.id),
                    Animation::new(std::time::Duration::from_millis(1400)).repeat().with_easing(pulsating_between(0.35, 1.0)),
                    |d, t| d.opacity(t),
                )
                .into_any_element(),
            Phase::Done => Icon::default()
                .path("icons/circle-check.svg")
                .size(px(14.))
                .flex_none()
                .text_color(pal.text_muted)
                .into_any_element(),
            Phase::Disconnected => Icon::default()
                .path("icons/circle-x.svg")
                .size(px(14.))
                .flex_none()
                .text_color(pal.text_dimmed)
                .into_any_element(),
        };
        let header = h_flex()
            .w_full()
            .items_center()
            .gap(px(6.))
            .child(div().w(px(22.)).flex_none().flex().justify_center().child(status_node))
            .child(div().flex_none().text_size(px(T_CARD)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(who))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(T_SECONDARY))
                    .text_color(pal.text_dimmed)
                    .child(match state {
                        Some(s) => format!("{s} · {meta}"),
                        None => meta,
                    }),
            )
            .when(added + removed > 0, |d| d.child(word_stat(added, removed, pal)));

        // 连着的读取合成一行
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut i = 0;
        let mut row_ix = 0;
        while i < steps.len() {
            if steps[i].is_read() && steps[i].ok {
                let start = i;
                while i < steps.len() && steps[i].is_read() && steps[i].ok {
                    i += 1;
                }
                rows.push(self.render_read_run(&steps[start..i], row_ix, pal, locale, window, cx));
            } else {
                let current = working && i == 0;
                rows.push(self.render_agent_step(steps[i], current, row_ix, pal, locale, cx));
                i += 1;
            }
            row_ix += 1;
        }
        let rail = div()
            .relative()
            .w_full()
            // 竖线：从第一个节点中心到最后一个节点中心
            .child(div().absolute().left(px(10.5)).top(px(12.)).bottom(px(12.)).w(px(1.)).bg(pal.subtle_border))
            .child(v_flex().w_full().gap(px(2.)).children(rows));

        v_flex()
            .w_full()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(11.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(if working { pal.accent.opacity(0.45) } else { pal.subtle_border })
            .child(header)
            .child(rail)
            .into_any_element()
    }

    /// 时间线上一个圆形节点
    fn step_node(icon: &'static str, current: bool, faded: bool, pal: Palette, reduce_motion: bool) -> AnyElement {
        let node = div()
            .size(px(22.))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(if current { pal.accent.opacity(0.12) } else { pal.card_surface })
            .border_1()
            .border_color(if current { pal.accent } else { pal.border });
        if current && !reduce_motion {
            node.child(Spinner::new().xsmall().color(pal.accent)).into_any_element()
        } else {
            node.child(Icon::default().path(icon).size(px(12.)).text_color(if current {
                pal.accent
            } else if faded {
                pal.text_dimmed
            } else {
                pal.text_muted
            }))
            .into_any_element()
        }
    }

    /// 一串连着的读取：“读了 3 个文件”，点开列出读过的文件
    fn render_read_run(&self, run: &[&AgentLogItem], row_ix: usize, pal: Palette, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let key = run.last().map_or(0, |i| i.id);
        // 读过的文件按不同的文件数；没有文件的（查看状态、列目录、搜索）另算“查看了 N 次”
        let mut files: Vec<String> = Vec::new();
        let mut looks = 0usize;
        for item in run.iter().rev() {
            match item.path.as_deref().map(file_name) {
                Some(name) if !files.contains(&name) => files.push(name),
                Some(_) => {}
                None => looks += 1,
            }
        }
        let expanded = self.agent.expanded_reads.contains(&key);
        let title = match (files.len(), looks) {
            (0, n) => locale.format("agent_read_looks", "count", &n),
            (f, 0) => locale.format("agent_read_files", "count", &f),
            (f, n) => format!("{} · {}", locale.format("agent_read_files", "count", &f), locale.format("agent_read_looks", "count", &n)),
        };
        let list = v_flex()
            .w_full()
            .pl(px(30.))
            .pb(px(4.))
            .children(files.into_iter().map(|f| div().text_size(px(T_SECONDARY)).text_color(pal.text_dimmed).truncate().child(f)));
        let row = v_flex()
            .w_full()
            .child(
                h_flex()
                    .id(("agent-read-run", key))
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .py(px(3.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.agent.expanded_reads.remove(&key) {
                            this.agent.expanded_reads.insert(key);
                        }
                        cx.notify();
                    }))
                    .child(Self::step_node("icons/book-open.svg", false, true, pal, cx.reduce_motion()))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(T_SECONDARY)).text_color(pal.text_muted).child(title))
                    .child(
                        Icon::default()
                            .path(if expanded { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                            .size(px(13.))
                            .text_color(pal.text_dimmed),
                    ),
            )
            .child(motion::reveal_vertical(("agent-read-list", key), expanded, list, window, cx));
        motion::stagger_enter(row, ("agent-step-enter", key), row_ix, 6, 6.0).into_any_element()
    }

    /// 一步操作：图标节点、标题和增删词数，下面一句摘录；鼠标移上去出现定位和撤销
    fn render_agent_step(&self, item: &AgentLogItem, current: bool, row_ix: usize, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let id = item.id;
        let name = item.path.as_deref().map(file_name).unwrap_or_default();
        let progress = item.tool == "report_progress";
        let icon = if !item.ok {
            "icons/x.svg"
        } else {
            match item.tool.as_str() {
                "edit_doc" | "replace_text" => "icons/pen-line.svg",
                "append_doc" | "create_doc" => "icons/file-plus.svg",
                "rename_doc" => "icons/text-cursor-input.svg",
                "delete_doc" => "icons/trash.svg",
                "external" => "icons/refresh-cw.svg",
                "report_progress" if item.progress_done => "icons/circle-check.svg",
                "report_progress" => "icons/flag.svg",
                _ => "icons/circle-check.svg",
            }
        };
        // 进度上报：AI 报的那句话就是这一步的标题（13.5/600）；操作行是“动词 文件名”（13/400，动词淡一级）
        let title: AnyElement = if progress {
            div()
                .min_w_0()
                .truncate()
                .text_size(px(T_STEP))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if item.undone || !item.ok { pal.text_dimmed } else { pal.text })
                .child(item.message.clone().unwrap_or_default())
                .into_any_element()
        } else {
            h_flex()
                .min_w_0()
                .gap(px(5.))
                .text_size(px(T_ROW))
                .when(item.undone, |d| d.line_through())
                .child(div().flex_none().text_color(if item.ok { pal.text_muted } else { pal.text_dimmed }).child(tool_label(&item.tool, locale)))
                .child(div().min_w_0().truncate().text_color(if item.undone || !item.ok { pal.text_dimmed } else { pal.text }).child(name))
                .into_any_element()
        };
        let detail: Option<AnyElement> = if !item.ok {
            Some(div().text_size(px(T_SECONDARY)).text_color(pal.text_muted).child(summary(item, locale)).into_any_element())
        } else if let Some((text, deleted)) = item.excerpt.clone() {
            Some(
                div()
                    .text_size(px(T_SECONDARY))
                    .truncate()
                    .text_color(if deleted { pal.text_dimmed } else { pal.text_muted })
                    .when(deleted, |d| d.line_through())
                    .child(if deleted { text } else { format!("“{text}”") })
                    .into_any_element(),
            )
        } else if !progress {
            let s = summary(item, locale);
            (!s.is_empty()).then(|| div().text_size(px(T_SECONDARY)).text_color(pal.text_muted).truncate().child(s).into_any_element())
        } else {
            None
        };
        let can_locate = item.ok
            && !matches!(item.tool.as_str(), "delete_doc" | "report_progress" | "get_context" | "list_files" | "search")
            && (item.path.is_some() || item.new_path.is_some());
        let show_undo = item.trace.as_ref().is_some_and(|t| !t.source_mode) && !item.undone;
        let can_undo = self.agent_can_undo(item);
        let group = SharedString::from(format!("agent-step-{id}"));
        let time = crate::platform::local_minute_stamp_at(item.ts_ms);
        let clock = time.get(11..).unwrap_or_default().to_string();
        let faded = item.undone || !item.ok;

        // 定位、撤销：鼠标移上去才浮在行的右上角（不占宽度，各行的时间对齐）
        let actions = h_flex()
            .absolute()
            .top(px(0.))
            .right(px(0.))
            .h(px(STEP_LINE))
            .items_center()
            .pl(px(6.))
            .rounded(px(8.))
            .bg(pal.card_surface)
            .opacity(0.)
            .group_hover(group.clone(), |s| s.opacity(1.))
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
            });

        let row = h_flex()
            .id(("agent-item", id))
            .group(group)
            .relative()
            .w_full()
            .items_start()
            .gap(px(8.))
            .py(px(3.))
            .child(Self::step_node(icon, current, faded, pal, cx.reduce_motion()))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        // 第一行和左侧节点一样高，节点正对第一行
                        h_flex()
                            .w_full()
                            .h(px(STEP_LINE))
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().flex().child(title))
                            .when_some(item.words.filter(|(a, r)| a + r > 0 && !item.undone), |d, (a, r)| d.child(word_stat(a, r, pal)))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(T_TIME))
                                    .font_features(tabular())
                                    .text_color(pal.text_dimmed)
                                    .child(clock),
                            ),
                    )
                    .children(detail),
            )
            .child(actions)
            .test_support();
        motion::stagger_enter(row, ("agent-step-enter", id), row_ix, 6, 6.0).into_any_element()
    }
}
