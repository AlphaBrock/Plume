//! 设置页「AI 工具」：允许连接的总开关、确认策略、严格模式和一键接入（设计文档 7.4 / 9.3 / 10）。

use std::path::PathBuf;

use gpui_kit::{Anchor, AnyElement, BoxShadow, ClipboardItem, Context, IntoElement, ParentElement, Styled, Window, px};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable, Sizable, WindowExt, v_flex};
use gpui_kit::prelude::*;

use crate::agent::setup::{self, Client, Status};
use crate::storage::{self, AgentConfirmLevel};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::home_view::settings_view::{settings_dropdown_trigger, settings_group, settings_row, standalone_card};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::action_button;

fn level_label(level: AgentConfirmLevel, locale: Locale) -> &'static str {
    match level {
        AgentConfirmLevel::Relaxed => locale.text("settings_agent_confirm_relaxed"),
        AgentConfirmLevel::Standard => locale.text("settings_agent_confirm_standard"),
        AgentConfirmLevel::Cautious => locale.text("settings_agent_confirm_cautious"),
        AgentConfirmLevel::Always => locale.text("settings_agent_confirm_always"),
    }
}

fn current_exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

impl MarkdownWorkspace {
    /// 后台重新检测各客户端的接入状态（读配置文件，不放在渲染里做）
    pub(in crate::workspace) fn refresh_agent_setup_status(&mut self, cx: &mut Context<Self>) {
        if self.agent.setup_refreshing {
            return;
        }
        self.agent.setup_refreshing = true;
        cx.spawn(async move |this, cx| {
            let statuses = cx
                .background_executor()
                .spawn(async move {
                    let exe = current_exe().unwrap_or_default();
                    Client::ALL.iter().map(|&c| (c, setup::status(c, &exe))).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.agent.setup_refreshing = false;
                this.agent.setup_status = Some(statuses);
                cx.notify();
            });
        })
        .detach();
    }

    /// 复制示例指令，给用户粘贴到 AI 工具的对话里（设置页和空的 AI 面板共用）
    pub(in crate::workspace) fn copy_agent_example(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(locale.text("agent_example_prompt").to_string()));
        window.push_notification(Notification::success(locale.text("copied_notice")), cx);
    }

    fn run_agent_setup(&mut self, client: Client, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.setup_busy.is_some() {
            return;
        }
        self.agent.setup_busy = Some(client);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let exe = current_exe().ok_or_else(|| "Cannot find Plume.exe".to_string())?;
                    setup::install(client, &exe)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                this.agent.setup_busy = None;
                let note = match result {
                    Ok(_) => {
                        // 接入了就该能用：顺手打开总开关
                        if !this.prefs.agent_enabled {
                            this.prefs.agent_enabled = true;
                            storage::save_prefs(&this.prefs);
                        }
                        Notification::success(locale.format("settings_agent_setup_done", "client", &client.name()))
                    }
                    Err(err) => Notification::error(locale.format("settings_agent_setup_failed", "error", &err)),
                };
                window.push_notification(note, cx);
                this.agent.setup_status = None;
                this.refresh_agent_setup_status(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_settings_agent(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 打开这一页时检测一次各客户端的接入状态
        if self.agent.setup_status.is_none() && !self.agent.setup_refreshing {
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| this.refresh_agent_setup_status(cx));
            });
        }
        // ---- 用法：对话在 AI 工具里进行，Plume 没有聊天窗口 ----
        let usage = standalone_card(
            settings_row(
                locale.text("settings_agent_usage").to_string(),
                Some(locale.format("settings_agent_usage_desc", "example", &locale.text("agent_example_prompt"))),
                action_button("set-agent-copy-example")
                    .outline()
                    .label(locale.text("agent_copy_example"))
                    .on_click(cx.listener(|this, _, window, cx| this.copy_agent_example(window, cx)))
                    .into_any_element(),
                pal,
            ),
            pal,
            card_shadow,
        );

        // ---- 连接 ----
        let enabled = self.prefs.agent_enabled;
        let level = self.prefs.agent_confirm;
        let level_key = menu_key("settings-dd-agent-confirm", 0);
        let level_control = self
            .menu_trigger(
                level_key,
                settings_dropdown_trigger(
                    "set-agent-confirm-dropdown",
                    level_label(level, locale),
                    self.app_menu_key() == Some(level_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.agent_confirm;
                    let entries = AgentConfirmLevel::ALL
                        .iter()
                        .map(|&lv| {
                            MenuEntry::item(level_label(lv, loc), move |this, _, cx| {
                                if this.prefs.agent_confirm != lv {
                                    this.prefs.agent_confirm = lv;
                                    storage::save_prefs(&this.prefs);
                                    cx.notify();
                                }
                            })
                            .checked(cur == lv)
                        })
                        .collect();
                    this.toggle_trigger_menu(level_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();
        let connection = settings_group(
            locale.text("settings_agent_group_connection"),
            vec![
                settings_row(
                    locale.text("settings_agent_enabled").to_string(),
                    Some(locale.text("settings_agent_enabled_desc").to_string()),
                    Switch::new("set-agent-enabled")
                        .small()
                        .checked(enabled)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.agent_enabled = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_agent_confirm").to_string(),
                    Some(locale.text("settings_agent_confirm_desc").to_string()),
                    level_control,
                    pal,
                ),
                settings_row(
                    locale.text("settings_agent_strict").to_string(),
                    Some(locale.text("settings_agent_strict_desc").to_string()),
                    Switch::new("set-agent-strict")
                        .small()
                        .checked(self.prefs.agent_strict_unsaved)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.agent_strict_unsaved = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        // ---- 客户端：名称、状态、接入；“复制配置”也在这张表里 ----
        let statuses = self.agent.setup_status.clone();
        let mut client_rows: Vec<AnyElement> = Client::ALL
            .iter()
            .enumerate()
            .map(|(ix, &client)| {
                let status = statuses
                    .as_ref()
                    .and_then(|s| s.iter().find(|(c, _)| *c == client).map(|(_, st)| st.clone()));
                let (desc, connected) = match &status {
                    None => (locale.text("settings_agent_status_checking").to_string(), false),
                    Some(Status::NotFound) => (locale.text("settings_agent_status_not_found").to_string(), false),
                    Some(Status::NotConfigured) => (locale.text("settings_agent_status_not_configured").to_string(), false),
                    Some(Status::Configured) => (locale.text("settings_agent_status_configured").to_string(), true),
                    Some(Status::OtherExe(_)) => (locale.text("settings_agent_status_other").to_string(), true),
                };
                let button = action_button(("set-agent-setup", ix))
                    .outline()
                    .label(if connected { locale.text("settings_agent_setup_again") } else { locale.text("settings_agent_setup") })
                    .loading(self.agent.setup_busy == Some(client))
                    .disabled(self.agent.setup_busy.is_some() || matches!(status, None | Some(Status::NotFound)))
                    .on_click(cx.listener(move |this, _, window, cx| this.run_agent_setup(client, window, cx)))
                    .into_any_element();
                settings_row(client.name().to_string(), Some(desc), button, pal)
            })
            .collect();
        client_rows.push(settings_row(
            locale.text("settings_agent_other_clients").to_string(),
            Some(locale.text("settings_agent_other_clients_desc").to_string()),
            action_button("set-agent-copy-snippet")
                .outline()
                .label(locale.text("settings_agent_copy_snippet"))
                .on_click(cx.listener(|_this, _, window, cx| {
                    let exe = current_exe().unwrap_or_default();
                    cx.write_to_clipboard(ClipboardItem::new_string(setup::snippet(&exe)));
                    window.push_notification(Notification::success(Self::locale(cx).text("copied_notice")), cx);
                }))
                .into_any_element(),
            pal,
        ));
        let clients = settings_group(locale.text("settings_agent_group_setup"), client_rows, pal, card_shadow);

        v_flex().w_full().gap(px(20.)).child(usage).child(connection).child(clients).into_any_element()
    }
}
