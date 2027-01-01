//! 右侧 AI 面板的「对话」页：消息列表、权限请求、输入框，以及还不能用时的引导。

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{MarkdownExtensions, TextView, TextViewStyle};
use gpui_kit::component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled, Window, div, px};

use crate::agent::acp::adapter;
use crate::agent::acp::session::Failure;
use crate::agent::acp::transcript::{Entry, PlanStatus, ToolCall, ToolStatus};
use crate::ui::i18n::Locale;
use crate::ui::text_field;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_panel::{file_name, tool_label};
use crate::workspace::substates::chat::{Phase, Setup};

const CLAUDE_CODE_DOCS: &str = "https://code.claude.com/docs";

// 字号和「活动」页一致：正文 13、次要说明 12
const T_TEXT: f32 = 13.;
const T_SECONDARY: f32 = 12.;
const LINE: f32 = 20.;

impl MarkdownWorkspace {
    pub(super) fn render_chat(&self, pal: Palette, locale: Locale, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // 第一次打开这一页时检测一次
        if self.chat.setup.is_none() && !self.chat.setup_refreshing {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| this.refresh_chat_setup(cx));
            });
        }
        let blocked = self.render_chat_setup(pal, locale, cx);
        let can_type = blocked.is_none();
        let mut list = v_flex().w_full().px(px(12.)).py(px(12.)).gap(px(10.));
        if self.chat.transcript.entries.is_empty() {
            list = list.child(blocked.unwrap_or_else(|| {
                notice(locale.text("chat_intro"), locale.text("chat_intro_desc").to_string(), pal).into_any_element()
            }));
        } else {
            let first = self.chat.transcript.dropped;
            list = list
                .children(self.chat.transcript.entries.iter().enumerate().map(|(ix, e)| Self::render_chat_entry(first + ix, e, pal, locale, cx)))
                .children(self.render_chat_plan(pal, locale))
                .children(self.render_chat_status(pal, locale))
                .children(blocked);
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(div().id("chat-scroll").size_full().overflow_y_scroll().track_scroll(&self.chat.scroll).child(list))
                    .vertical_scrollbar(&self.chat.scroll),
            )
            .children(self.render_chat_permission(pal, locale, cx))
            .when(can_type, |d| d.child(self.render_chat_composer(pal, locale, cx)))
            .into_any_element()
    }

    /// 还不能对话时要先做什么；都齐了返回 `None`
    fn render_chat_setup(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(setup) = &self.chat.setup else {
            return Some(hint(locale.text("settings_agent_status_checking").to_string(), pal).into_any_element());
        };
        let button = |id: &'static str, label: &'static str| Button::new(id).outline().small().label(label);
        let (title, desc, actions) = match setup {
            Setup { claude: None, .. } => (
                locale.text("chat_need_claude"),
                locale.text("chat_need_claude_desc").to_string(),
                h_flex()
                    .child(button("chat-claude-docs", locale.text("chat_install_guide")).on_click(|_, _, cx| cx.open_url(CLAUDE_CODE_DOCS)))
                    .child(
                        button("chat-recheck", locale.text("chat_recheck"))
                            .loading(self.chat.setup_refreshing)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_chat_setup(cx))),
                    ),
            ),
            Setup { adapter: None, .. } => {
                let actions = match &self.chat.download {
                    Some(d) => h_flex()
                        .child(Spinner::new().xsmall().color(pal.accent))
                        .child(hint(locale.format("chat_downloading", "percent", &d.percent), pal))
                        .child(button("chat-download-cancel", locale.text("cancel")).on_click(cx.listener(|this, _, _, cx| {
                            this.chat.cancel_download();
                            cx.notify();
                        }))),
                    None => h_flex().child(
                        Button::new("chat-download")
                            .primary()
                            .small()
                            .label(locale.text("chat_download"))
                            .on_click(cx.listener(|this, _, _, cx| this.chat_download_adapter(cx))),
                    ),
                };
                let desc = match &self.chat.download_error {
                    Some(err) => locale.format("chat_download_failed", "error", err),
                    None => locale.format("chat_need_adapter_desc", "size", &adapter::DOWNLOAD_MB),
                };
                (locale.text("chat_need_adapter"), desc, actions)
            }
            _ if self.chat_folder().is_none() => (
                locale.text("chat_need_folder"),
                locale.text("chat_need_folder_desc").to_string(),
                h_flex().child(
                    button("chat-open-folder", locale.text("open_folder"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_folder_dialog(window, cx))),
                ),
            ),
            _ => return None,
        };
        Some(notice(title, desc, pal).child(actions.flex_wrap().items_center().gap(px(8.)).pt(px(4.))).into_any_element())
    }

    fn render_chat_entry(key: usize, entry: &Entry, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        match entry {
            Entry::User { text, doc } => v_flex()
                .w_full()
                .gap(px(4.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(11.))
                .bg(pal.card_surface)
                .border_1()
                .border_color(pal.subtle_border)
                .text_size(px(T_TEXT))
                .line_height(px(LINE))
                .text_color(pal.text)
                .children(text.lines().map(|line| div().min_h(px(LINE)).child(line.to_string())))
                .children(doc.as_deref().map(|p| doc_label(file_name(p), pal)))
                .into_any_element(),
            Entry::Assistant { text, .. } => {
                let ws = cx.entity().downgrade();
                div()
                    .w_full()
                    .px(px(2.))
                    .text_size(px(T_TEXT))
                    .line_height(px(LINE))
                    .text_color(pal.text)
                    .child(
                        TextView::markdown(("chat-reply", key), text.clone())
                            .selectable(true)
                            .style(reply_style())
                            .markdown_extensions(MarkdownExtensions::default().raw_html(false))
                            // 图片一律不加载：被网页内容带偏的回复，能把读到的文字拼进图片地址发出去
                            .image_source(|_| "icons/image-off.svg".into())
                            .on_link_click(move |url, _, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.chat_open_link(url, window, cx));
                            }),
                    )
                    .into_any_element()
            }
            Entry::Tool(tool) => render_tool(tool, pal, locale),
            Entry::Error(failure) => h_flex()
                .w_full()
                .items_start()
                .gap(px(6.))
                .child(Icon::default().path("icons/triangle-alert.svg").size(px(14.)).mt(px(3.)).flex_none().text_color(pal.diff_removed))
                .child(
                    div().flex_1().min_w_0().text_size(px(T_SECONDARY)).line_height(px(LINE)).text_color(pal.text).child(failure_text(failure, locale)),
                )
                .into_any_element(),
            Entry::Restarted => hint(locale.text("chat_restarted").to_string(), pal).into_any_element(),
        }
    }

    /// AI 列的计划
    fn render_chat_plan(&self, pal: Palette, locale: Locale) -> Option<AnyElement> {
        let plan = &self.chat.transcript.plan;
        if plan.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .gap(px(4.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(11.))
                .border_1()
                .border_color(pal.subtle_border)
                .child(div().text_size(px(T_SECONDARY)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text_muted).child(locale.text("chat_plan")))
                .children(plan.iter().map(|item| {
                    let (icon, color) = match item.status {
                        PlanStatus::Done => ("icons/circle-check.svg", pal.text_dimmed),
                        PlanStatus::Active => ("icons/circle-dot.svg", pal.accent),
                        PlanStatus::Pending => ("icons/circle.svg", pal.text_dimmed),
                    };
                    row(icon, color).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(if item.status == PlanStatus::Done { pal.text_dimmed } else { pal.text })
                            .child(item.text.clone()),
                    )
                }))
                .into_any_element(),
        )
    }

    fn render_chat_status(&self, pal: Palette, locale: Locale) -> Option<AnyElement> {
        let text = match self.chat.phase {
            Phase::Starting => locale.text("chat_starting"),
            Phase::Running if self.chat.permissions.is_empty() => locale.text("chat_working"),
            _ => return None,
        };
        Some(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(Spinner::new().xsmall().color(pal.accent))
                .child(hint(text.to_string(), pal))
                .into_any_element(),
        )
    }

    /// AI 等着用户允许的操作（联网等）。改文档要不要确认走 Plume 自己的设置，不在这里
    pub(super) fn render_chat_permission(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.chat.permissions.first()?;
        Some(
            v_flex()
                .id("chat-permission")
                .flex_none()
                .mx(px(8.))
                .mb(px(8.))
                .gap(px(8.))
                .px(px(10.))
                .py(px(10.))
                .rounded(px(11.))
                .bg(pal.accent.opacity(0.08))
                .border_1()
                .border_color(pal.accent.opacity(0.45))
                .child(div().text_size(px(T_TEXT)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(locale.text("chat_permission")))
                // 完整显示，不截断：用户要看清地址再决定；太长就滚动
                .child(
                    div()
                        .id("chat-permission-title")
                        .max_h(px(LINE * 6.))
                        .overflow_y_scroll()
                        .text_size(px(T_SECONDARY))
                        .line_height(px(LINE))
                        .text_color(pal.text)
                        .child(p.title.clone()),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(
                            Button::new("chat-permission-allow")
                                .primary()
                                .small()
                                .rounded_full()
                                .label(locale.text("agent_confirm_allow"))
                                .on_click(cx.listener(|this, _, _, cx| this.chat_answer(true, cx))),
                        )
                        .child(
                            Button::new("chat-permission-deny")
                                .ghost()
                                .small()
                                .rounded_full()
                                .label(locale.text("agent_confirm_deny"))
                                .on_click(cx.listener(|this, _, _, cx| this.chat_answer(false, cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_chat_composer(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let empty = self.chat_input.read(cx).value().trim().is_empty();
        let attached = !self.chat.detach_doc;
        // 点一下切换要不要附上当前文档
        let doc = self.chat_current_doc().map(|path| {
            Button::new("chat-attach-doc")
                .ghost()
                .xsmall()
                .max_w(px(220.))
                .tooltip(locale.text("chat_attach_doc"))
                .child(doc_label(file_name(path), pal).when(!attached, |d| d.line_through().opacity(0.6)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chat.detach_doc = !this.chat.detach_doc;
                    cx.notify();
                }))
        });
        let round = |id: &'static str, icon: &'static str| {
            Button::new(id).primary().small().rounded_full().w(px(26.)).h(px(26.)).p_0().child(Icon::default().path(icon).size(px(14.)))
        };
        let action = if self.chat.busy() {
            round("chat-stop", "icons/square.svg")
                .tooltip(locale.text("chat_stop"))
                .on_click(cx.listener(|this, _, _, cx| this.chat_stop(cx)))
        } else {
            round("chat-send", "icons/arrow-up.svg")
                .tooltip(locale.text("chat_send"))
                .disabled(empty)
                .on_click(cx.listener(|this, _, window, cx| this.chat_send(window, cx)))
        };
        v_flex()
            .flex_none()
            .mx(px(8.))
            .mb(px(8.))
            .p(px(6.))
            .gap(px(4.))
            .rounded(px(11.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.border)
            .child(text_field::textarea(&self.chat_input).appearance(false).text_size(px(T_TEXT)).line_height(px(LINE)))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(h_flex().flex_1().min_w_0().children(doc))
                    .child(action),
            )
            .into_any_element()
    }
}

/// 面板窄，标题只比正文大一点
fn reply_style() -> TextViewStyle {
    TextViewStyle {
        heading_font_size: Some(Arc::new(|level, _| {
            px(match level {
                1 => 16.,
                2 => 15.,
                _ => 14.,
            })
        })),
        ..Default::default()
    }
}

fn notice(title: &'static str, desc: String, pal: Palette) -> Div {
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(pal.text).child(title))
        .child(div().text_size(px(T_TEXT)).line_height(px(LINE)).text_color(pal.text_muted).child(desc))
}

fn hint(text: String, pal: Palette) -> Div {
    div().text_size(px(T_SECONDARY)).text_color(pal.text_dimmed).child(text)
}

fn doc_label(name: String, pal: Palette) -> Div {
    h_flex()
        .min_w_0()
        .gap(px(4.))
        .items_center()
        .text_size(px(T_SECONDARY))
        .text_color(pal.text_muted)
        .child(Icon::default().path("icons/file-text.svg").size(px(12.)).flex_none())
        .child(div().min_w_0().truncate().child(name))
}

fn row(icon: &'static str, color: gpui_kit::Hsla) -> Div {
    h_flex()
        .w_full()
        .items_start()
        .gap(px(6.))
        .text_size(px(T_SECONDARY))
        .line_height(px(LINE))
        .child(Icon::default().path(icon).size(px(13.)).mt(px(3.)).flex_none().text_color(color))
}

/// 一次工具调用：Plume 的工具写“修改 周报.md”，别的写适配器给的标题
fn render_tool(tool: &ToolCall, pal: Palette, locale: Locale) -> AnyElement {
    let (icon, color) = match tool.status {
        ToolStatus::Running => ("icons/circle-dot.svg", pal.accent),
        ToolStatus::Done => ("icons/circle-check.svg", pal.text_dimmed),
        ToolStatus::Failed => ("icons/circle-x.svg", pal.text_dimmed),
    };
    let text = match &tool.plume {
        Some(name) => {
            let file = tool.path.as_deref().map(file_name).unwrap_or_default();
            format!("{} {file}", tool_label(name, locale)).trim_end().to_string()
        }
        None => tool.title.clone(),
    };
    row(icon, color).child(div().flex_1().min_w_0().truncate().text_color(pal.text_muted).child(text)).into_any_element()
}

fn failure_text(failure: &Failure, locale: Locale) -> String {
    if failure.auth {
        locale.text("chat_login").to_string()
    } else if failure.message.is_empty() {
        locale.text("chat_exited").to_string()
    } else {
        locale.format("chat_error", "error", &failure.message)
    }
}
