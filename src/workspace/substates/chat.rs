//! 右侧 AI 面板「对话」页的状态（设计文档第 13 节）。会话怎么起、消息怎么收发在 `agent::acp` 里，
//! 这里只管“现在处在哪一步”，不依赖界面就能单测。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::ScrollHandle;

use crate::agent::acp::session::{Event, Failure, Permission, Session};
use crate::agent::acp::transcript::Transcript;

/// 右侧 AI 面板的两页
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum PanelTab {
    #[default]
    Chat,
    Activity,
}

impl PanelTab {
    pub(in crate::workspace) fn index(self) -> usize {
        self as usize
    }

    pub(in crate::workspace) fn from_index(ix: usize) -> Self {
        if ix == 0 { Self::Chat } else { Self::Activity }
    }
}

/// 对话要用的两个程序在不在
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) struct Setup {
    pub(in crate::workspace) claude: Option<PathBuf>,
    pub(in crate::workspace) adapter: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum Phase {
    /// 没有会话，发第一条消息时再启动
    #[default]
    Idle,
    /// 正在启动，消息排着
    Starting,
    /// 等用户说话
    Ready,
    /// AI 正在回答
    Running,
}

/// 一条要发的消息和随它附上的文档
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct Outgoing {
    pub(in crate::workspace) text: String,
    pub(in crate::workspace) doc: Option<PathBuf>,
}

pub(in crate::workspace) struct Download {
    pub(in crate::workspace) percent: u8,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(in crate::workspace) struct ChatState {
    pub(in crate::workspace) tab: PanelTab,
    /// `None` 表示还没检测
    pub(in crate::workspace) setup: Option<Setup>,
    pub(in crate::workspace) setup_refreshing: bool,
    /// 正在下载适配器
    pub(in crate::workspace) download: Option<Download>,
    pub(in crate::workspace) download_error: Option<String>,
    pub(in crate::workspace) session: Option<Session>,
    pub(in crate::workspace) phase: Phase,
    /// 会话代数：换了会话，旧会话迟到的事件作废
    pub(in crate::workspace) epoch: u64,
    /// 会话启动好之后要发的消息
    queued: Option<Outgoing>,
    pub(in crate::workspace) transcript: Transcript,
    /// 等用户答复的权限请求，先来的在前
    pub(in crate::workspace) permissions: Vec<Permission>,
    /// 不随消息附上当前文档
    pub(in crate::workspace) detach_doc: bool,
    pub(in crate::workspace) scroll: ScrollHandle,
}

impl ChatState {
    pub(in crate::workspace) fn busy(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Running)
    }

    /// 发一条消息。返回 `true` 表示要先启动会话
    pub(in crate::workspace) fn send(&mut self, message: Outgoing) -> bool {
        let start = self.phase == Phase::Idle;
        if start {
            self.transcript.mark_restart();
        }
        self.transcript.push_user(&message.text, message.doc.clone());
        if start {
            self.epoch += 1;
            self.phase = Phase::Starting;
            self.queued = Some(message);
        } else {
            self.dispatch(&message);
        }
        start
    }

    fn dispatch(&mut self, message: &Outgoing) {
        self.phase = Phase::Running;
        if let Some(session) = &self.session {
            session.prompt(&message.text, message.doc.as_deref());
        }
    }

    pub(in crate::workspace) fn handle(&mut self, event: Event) {
        match event {
            Event::Ready => {
                self.phase = Phase::Ready;
                if let Some(message) = self.queued.take() {
                    self.dispatch(&message);
                }
            }
            Event::Update(update) => self.transcript.apply(&update),
            Event::Permission(permission) => self.permissions.push(permission),
            Event::PermissionWithdrawn(id) => self.permissions.retain(|p| p.id != id),
            Event::TurnEnded { error, .. } => {
                self.phase = Phase::Ready;
                self.permissions.clear();
                self.transcript.settle();
                if let Some(error) = error {
                    self.transcript.push_error(error);
                }
            }
            Event::Closed(failure) => self.fail(failure),
        }
    }

    /// 会话没建起来或断了；下一条消息会开新会话
    pub(in crate::workspace) fn fail(&mut self, failure: Failure) {
        self.close();
        self.transcript.push_error(failure);
    }

    /// 答复排在最前的权限请求
    pub(in crate::workspace) fn answer(&mut self, allow: bool) {
        if self.permissions.is_empty() {
            return;
        }
        let p = self.permissions.remove(0);
        if let Some(session) = &self.session {
            session.answer(&p.id, if allow { p.allow.as_deref() } else { p.reject.as_deref() });
        }
    }

    /// 停下这一轮；还在启动就直接放弃启动
    pub(in crate::workspace) fn stop(&mut self) {
        if self.phase == Phase::Starting {
            self.close();
            return;
        }
        if let Some(session) = &self.session {
            for p in self.permissions.drain(..) {
                session.answer(&p.id, None);
            }
            session.cancel();
        }
    }

    /// 关掉会话，对话内容留着
    pub(in crate::workspace) fn close(&mut self) {
        self.epoch += 1;
        self.session = None;
        self.phase = Phase::Idle;
        self.queued = None;
        self.permissions.clear();
        self.transcript.settle();
    }

    /// 开始新对话
    pub(in crate::workspace) fn reset(&mut self) {
        self.close();
        self.transcript = Transcript::default();
    }

    pub(in crate::workspace) fn begin_download(&mut self) -> Arc<AtomicBool> {
        let cancel = Arc::new(AtomicBool::new(false));
        self.download_error = None;
        self.download = Some(Download { percent: 0, cancel: cancel.clone() });
        cancel
    }

    pub(in crate::workspace) fn cancel_download(&mut self) {
        if let Some(d) = self.download.take() {
            d.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// 内容增加之前看着底部的话，增加之后跟着滚下去；用户往上翻着看时不打扰
    pub(in crate::workspace) fn at_bottom(&self) -> bool {
        f32::from(self.scroll.max_offset().y) + f32::from(self.scroll.offset().y) < 48.0
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agent::acp::transcript::Entry;

    fn message(text: &str) -> Outgoing {
        Outgoing { text: text.into(), doc: None }
    }

    fn permission(id: u64) -> Permission {
        Permission { id: json!(id), title: "Fetch".into(), allow: Some("y".into()), reject: Some("n".into()) }
    }

    #[test]
    fn the_first_message_starts_a_session_and_waits_for_it() {
        let mut chat = ChatState::default();
        assert!(chat.send(message("hi")));
        assert_eq!((chat.phase, chat.busy()), (Phase::Starting, true));
        chat.handle(Event::Ready);
        assert_eq!(chat.phase, Phase::Running);
        chat.handle(Event::TurnEnded { stop: "end_turn".into(), error: None });
        assert_eq!(chat.phase, Phase::Ready);
        assert!(!chat.send(message("more")), "the session is reused");
    }

    #[test]
    fn a_closed_session_is_reported_and_the_next_message_starts_over() {
        let mut chat = ChatState::default();
        chat.send(message("hi"));
        chat.handle(Event::Ready);
        chat.handle(Event::Permission(permission(1)));
        let epoch = chat.epoch;
        let failure = Failure { message: "gone".into(), auth: false };
        chat.handle(Event::Closed(failure.clone()));
        assert!(chat.permissions.is_empty());
        assert_ne!(chat.epoch, epoch, "late events of the old session are ignored");
        assert!(chat.send(message("again")));
        assert_eq!(chat.transcript.entries[1..3], [Entry::Error(failure), Entry::Restarted]);
    }

    #[test]
    fn permission_requests_are_answered_in_order_and_can_be_withdrawn() {
        let mut chat = ChatState::default();
        for id in 1..=3 {
            chat.handle(Event::Permission(permission(id)));
        }
        chat.handle(Event::PermissionWithdrawn(json!(2)));
        chat.answer(true);
        assert_eq!(chat.permissions, [permission(3)]);
    }

    #[test]
    fn stopping_while_starting_gives_up_on_the_session() {
        let mut chat = ChatState::default();
        chat.send(message("hi"));
        chat.stop();
        assert_eq!(chat.phase, Phase::Idle);
        chat.handle(Event::Ready);
        assert_eq!(chat.phase, Phase::Ready, "the dropped message is not sent later");
    }
}
