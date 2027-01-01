//! 右侧 AI 面板里和 Claude Code 对话：检测和下载、启动会话、收发消息。

use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Window};

use crate::agent::acp::adapter;
use crate::agent::acp::session::{Event, Failure, Launch, Session};
use crate::agent::setup;
use crate::storage;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::chat::{Outgoing, PanelTab, Setup};

impl MarkdownWorkspace {
    /// 打开面板的「对话」页（设置页上的入口）：没允许 AI 工具连接的话一并打开
    pub(in crate::workspace) fn open_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_agent_enabled(true, cx);
        self.chat.tab = PanelTab::Chat;
        self.set_agent_panel_open(true, window, cx);
        self.chat_input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// 总开关。关掉时正在进行的对话也停下
    pub(in crate::workspace) fn set_agent_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.prefs.agent_enabled == enabled {
            return;
        }
        self.prefs.agent_enabled = enabled;
        if !enabled {
            self.chat.close();
        }
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    /// 后台检测 Claude Code 和适配器在不在
    pub(in crate::workspace) fn refresh_chat_setup(&mut self, cx: &mut Context<Self>) {
        if self.chat.setup_refreshing {
            return;
        }
        self.chat.setup_refreshing = true;
        cx.spawn(async move |this, cx| {
            let setup = cx
                .background_executor()
                .spawn(async { Setup { claude: setup::claude_cli(), adapter: adapter::installed() } })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.chat.setup_refreshing = false;
                this.chat.setup = Some(setup);
                cx.notify();
            });
        })
        .detach();
    }

    /// 下载适配器
    #[cfg(windows)]
    pub(in crate::workspace) fn chat_download_adapter(&mut self, cx: &mut Context<Self>) {
        if self.chat.download.is_some() {
            return;
        }
        let cancel = self.chat.begin_download();
        let flag = cancel.clone();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let task = cx.background_executor().spawn(async move {
            let mut last = 0;
            adapter::install(&flag, |percent| {
                if percent != last {
                    last = percent;
                    let _ = tx.unbounded_send(percent);
                }
            })
        });
        cx.spawn(async move |this, cx| {
            while let Some(percent) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(d) = this.chat.download.as_mut() {
                        d.percent = percent;
                        cx.notify();
                    }
                });
            }
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                // 取消了：界面已经退回去，可能又开始了新的一次
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                this.chat.download = None;
                this.chat.download_error = result.err().map(|e| e.to_string());
                this.refresh_chat_setup(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 随消息附上的文档：编辑区里正打开着、存过盘的那篇
    pub(in crate::workspace) fn chat_current_doc(&self) -> Option<&Path> {
        if self.show_home { None } else { self.doc.file_path.as_deref() }
    }

    /// 会话的工作目录：当前工作区；没打开工作区就用当前文档所在的文件夹，再没有就用最近的工作区
    pub(in crate::workspace) fn chat_folder(&self) -> Option<PathBuf> {
        self.folder_root
            .clone()
            .or_else(|| self.chat_current_doc().and_then(Path::parent).map(Path::to_path_buf))
            .or_else(|| self.prefs.workspaces.first().map(PathBuf::from))
    }

    /// 发送输入框里的内容
    pub(in crate::workspace) fn chat_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.chat_input.read(cx).value().trim().to_string();
        let Some(Setup { claude: Some(claude), adapter: Some(adapter) }) = self.chat.setup.clone() else {
            return;
        };
        let (Some(cwd), Ok(plume)) = (self.chat_folder(), std::env::current_exe()) else {
            return;
        };
        if text.is_empty() || self.chat.busy() || !self.prefs.agent_enabled {
            return;
        }
        let doc = self.chat_current_doc().filter(|_| !self.chat.detach_doc).map(Path::to_path_buf);
        self.chat_input.update(cx, |input, cx| input.set_value("", window, cx));
        if self.chat.send(Outgoing { text, doc }) {
            self.chat_start(Launch { adapter, claude, plume, cwd }, window, cx);
        }
        self.chat.scroll.scroll_to_bottom();
        cx.notify();
    }

    fn chat_start(&mut self, launch: Launch, window: &mut Window, cx: &mut Context<Self>) {
        let epoch = self.chat.epoch;
        cx.spawn_in(window, async move |this, cx| {
            // 第一次启动时杀毒软件可能要扫一遍，不能卡住界面
            let started = cx.background_executor().spawn(async move { Session::start(&launch) }).await;
            let Ok(Some(events)) = this.update(cx, |this, cx| {
                if this.chat.epoch != epoch {
                    return None;
                }
                cx.notify();
                match started {
                    Ok((session, events)) => {
                        this.chat.session = Some(session);
                        Some(events)
                    }
                    Err(err) => {
                        this.chat.fail(Failure { message: err.to_string(), auth: false });
                        None
                    }
                }
            }) else {
                return;
            };
            // 回复一个字一个字地来：攒在一起的一次处理完，只重画一次
            let mut events = events.ready_chunks(64);
            while let Some(batch) = events.next().await {
                let live = this.update_in(cx, |this, window, cx| {
                    for event in batch {
                        if this.chat.epoch != epoch {
                            return false;
                        }
                        this.chat_event(event, window, cx);
                    }
                    true
                });
                if !matches!(live, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    fn chat_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let follow = self.chat.at_bottom();
        if let Event::Permission(p) = &event
            && !window.is_window_active()
        {
            // 窗口在后台时发一条系统通知，免得用户不知道 AI 在等
            let title = Self::locale(cx).text("chat_permission");
            window.push_notification(Notification::warning(p.title.clone()).title(title).system(), cx);
        }
        self.chat.handle(event);
        if follow {
            self.chat.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    pub(in crate::workspace) fn chat_answer(&mut self, allow: bool, cx: &mut Context<Self>) {
        self.chat.answer(allow);
        cx.notify();
    }

    pub(in crate::workspace) fn chat_stop(&mut self, cx: &mut Context<Self>) {
        self.chat.stop();
        cx.notify();
    }

    /// 新对话
    pub(in crate::workspace) fn chat_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.reset();
        self.chat_input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// 点了回复里的链接。回复可能受网页或文档内容影响，所以只开网页和 Markdown 文档，
    /// 不把别的本地文件（比如程序）交给系统打开
    pub(in crate::workspace) fn chat_open_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let base = self.chat_folder();
        if link_is_safe(url) {
            self.open_document_link(url, base.as_deref(), window, cx);
        }
    }
}

fn link_is_safe(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if ["http://", "https://", "mailto:"].iter().any(|scheme| lower.starts_with(scheme)) {
        return true;
    }
    // 网络共享：一碰就会连过去，还会带上 Windows 登录凭据
    let local = lower.strip_prefix("file:").unwrap_or(&lower).replace('\\', "/");
    if local.starts_with("//") && !local.starts_with("///") {
        return false;
    }
    let path = lower.split_once('#').map_or(lower.as_str(), |(path, _)| path);
    [".md", ".markdown"].iter().any(|ext| path.ends_with(ext))
}

#[cfg(test)]
mod tests {
    use super::link_is_safe;

    #[test]
    fn only_web_pages_and_documents_open_from_a_reply() {
        for url in ["https://example.com/a.exe", "mailto:a@b.c", "notes/周报.md", "file:///C:/n/a.MD#标题"] {
            assert!(link_is_safe(url), "{url}");
        }
        for url in ["file:///C:/Windows/System32/calc.exe", "run.bat", "ms-settings:display", r"\\host\share\x.md", "//host/x.md", "file://host/x.md", "a.exe#b.md"] {
            assert!(!link_is_safe(url), "{url}");
        }
    }
}
