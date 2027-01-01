//! AI 工具接入在窗口里的界面状态（设计文档 7）：正文里待审阅的改动、编辑区底部的审阅条（进度、确认请求）、
//! 被 AI 改过的块的闪烁、右侧 AI 面板的时间线。

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::channel::oneshot;
use serde_json::Value;

use super::source_mode::jump_beacon_intensity;
use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::RichBlock;

/// 最后一次调用之后多久内算“AI 正在操作”（审阅条显示操作中）
pub(in crate::workspace) const ACTIVE_FOR: Duration = Duration::from_secs(8);
/// 报了进度、还没报完成时，最多等多久没有新调用就不再显示进度
pub(in crate::workspace) const PROGRESS_FOR: Duration = Duration::from_secs(120);
/// 活动页最多留多少条
pub(in crate::workspace) const LOG_LIMIT: usize = 300;
/// 多久没动静的会话显示为“已结束”（桥接进程被强杀时收不到断开通知）
pub(in crate::workspace) const SESSION_IDLE_MS: u64 = 10 * 60 * 1000;

#[derive(Default)]
pub(in crate::workspace) struct AgentUiState {
    /// 最近一次 AI 操作
    pub(in crate::workspace) activity: Option<AgentActivity>,
    /// 被 AI 改过、正在闪烁的块
    pub(in crate::workspace) flash: Option<AgentFlash>,
    /// 窗口最近一次获得焦点（Unix 毫秒），桥接进程按它选“最近用过的窗口”
    pub(in crate::workspace) last_active_ms: u64,
    /// 操作状态的刷新代数：新操作来了，旧的到时刷新作废
    pub(in crate::workspace) activity_epoch: u64,
    /// 正文里待审阅的 AI 改动（用户点“保留”或“撤销”前一直标着），旧的在前
    pub(in crate::workspace) reviews: Vec<ReviewChange>,
    /// 审阅条上当前停在第几处改动
    pub(in crate::workspace) review_cursor: usize,
    /// 等用户在审阅条上确认的操作
    pub(in crate::workspace) confirm: Option<PendingConfirm>,
    /// 本次运行里有 AI 工具连上来操作过（顶栏的 AI 面板图标从这时起才出现）
    pub(in crate::workspace) used_this_run: bool,
    /// 审阅时在正文里显示前后对比（审阅条上的开关，默认开）
    pub(in crate::workspace) hide_diff: bool,
    /// 这一帧审阅条显示着（正文底部据此多留空白）
    pub(in crate::workspace) bar_shown: bool,
    /// 审阅条最后一帧的内容（退场动画按它重画）
    pub(in crate::workspace) bar_last: Option<crate::workspace::chrome::agent_review_bar::BarModel>,
    /// 活动记录，旧的在前
    pub(in crate::workspace) log: VecDeque<AgentLogItem>,
    /// 已断开的会话
    pub(in crate::workspace) ended_sessions: HashSet<u32>,
    /// 时间线里展开了的“读了 N 个文件”（按这一串里第一条的编号）
    pub(in crate::workspace) expanded_reads: HashSet<u64>,
    /// 下一条记录的编号
    pub(in crate::workspace) next_item_id: u64,
    /// 刚执行完的修改留下的撤销 / 定位信息，记录活动时取走
    pub(in crate::workspace) last_edit: Option<EditTrace>,
    /// 确认卡片编号
    pub(in crate::workspace) confirm_seq: u64,
    /// 设置页：各客户端的接入状态（`None` 表示还没检测）
    pub(in crate::workspace) setup_status: Option<Vec<(crate::agent::setup::Client, crate::agent::setup::Status)>>,
    pub(in crate::workspace) setup_refreshing: bool,
    /// 正在一键接入的客户端
    pub(in crate::workspace) setup_busy: Option<crate::agent::setup::Client>,
}

pub(in crate::workspace) struct AgentActivity {
    /// 显示用的客户端名（`Claude Code`、`Codex`…）
    pub(in crate::workspace) client: String,
    pub(in crate::workspace) writing: bool,
    /// 操作的文件名
    pub(in crate::workspace) file: Option<String>,
    /// AI 用 `report_progress` 报的进度
    pub(in crate::workspace) progress: Option<ProgressNote>,
    pub(in crate::workspace) at: Instant,
}

#[derive(Clone)]
pub(in crate::workspace) struct ProgressNote {
    pub(in crate::workspace) message: String,
    pub(in crate::workspace) step: Option<usize>,
    pub(in crate::workspace) total: Option<usize>,
    pub(in crate::workspace) done: bool,
}

impl AgentActivity {
    /// AI 是否还在操作：刚调用过，或报了进度、还没报完成
    pub(in crate::workspace) fn active_at(&self, now: Instant) -> bool {
        let since = now.saturating_duration_since(self.at);
        since < ACTIVE_FOR || (self.progress.as_ref().is_some_and(|p| !p.done) && since < PROGRESS_FOR)
    }
}

/// 一块文字改前改后的对比（审阅时新加的字高亮，旧版本里删去的字划掉）
#[derive(Clone, Debug)]
pub(in crate::workspace) struct BlockDiff {
    /// 改后的块
    pub(in crate::workspace) block: u64,
    /// 改后这块显示的文字：和当前文字不一样了（用户又改过）就不再高亮
    pub(in crate::workspace) new_text: String,
    pub(in crate::workspace) inserted: Vec<std::ops::Range<usize>>,
    /// 改前是旧文档里的第几块
    pub(in crate::workspace) old_index: usize,
    /// 改前这块的文字和其中删去的部分；没有删去的字就不显示旧版本
    pub(in crate::workspace) old_text: String,
    pub(in crate::workspace) deleted: Vec<std::ops::Range<usize>>,
    pub(in crate::workspace) old: OldBlock,
}

/// 改前的一块，审阅时照它原来的样子（标题、列表、加粗…）只读地画出来。
/// 换过块 ID：没改过的旧块和现在文档里的块 ID 相同，照用会和正文抢同一个叶子的位置记录
#[derive(Clone, Debug)]
pub(in crate::workspace) struct OldBlock {
    pub(in crate::workspace) block: Rc<RichBlock>,
    pub(in crate::workspace) nest: Rc<[Ctn]>,
}

/// 整块删掉的内容显示在哪
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::workspace) enum GhostAnchor {
    Before(u64),
    After(u64),
}

/// 一块被整块删掉的内容（审阅时在原位置显示划掉的旧文字）
#[derive(Clone, Debug)]
pub(in crate::workspace) struct GhostBlock {
    pub(in crate::workspace) anchor: GhostAnchor,
    pub(in crate::workspace) text: String,
    pub(in crate::workspace) old: OldBlock,
}

/// 改前改后都是表格时，某一格里变了的字
#[derive(Clone, Debug)]
pub(in crate::workspace) struct CellDiff {
    /// 格子的叶子键（旧表格用它留底那份的块 ID）
    pub(in crate::workspace) key: u64,
    /// 新表格里的位置，用来核对用户之后有没有又改过；旧表格为 `None`
    pub(in crate::workspace) now: Option<(u64, Option<usize>, usize)>,
    pub(in crate::workspace) text: String,
    pub(in crate::workspace) ranges: Vec<std::ops::Range<usize>>,
}

/// 一次 AI 修改的全部前后对比
#[derive(Clone, Debug, Default)]
pub(in crate::workspace) struct ChangeDiff {
    pub(in crate::workspace) blocks: Vec<BlockDiff>,
    pub(in crate::workspace) ghosts: Vec<GhostBlock>,
    /// 表格里变了的格子
    pub(in crate::workspace) cells: Vec<CellDiff>,
    pub(in crate::workspace) words_added: usize,
    pub(in crate::workspace) words_removed: usize,
    /// 时间线上显示的一句摘录：新加的第一段文字（没有新加就是删去的第一段），以及它是不是删去的
    pub(in crate::workspace) excerpt: Option<(String, bool)>,
}

/// 一次改了已打开标签的 AI 修改，等用户审阅
#[derive(Clone, Debug)]
pub(in crate::workspace) struct ReviewChange {
    /// 对应的时间线条目
    pub(in crate::workspace) item_id: u64,
    pub(in crate::workspace) tab_id: u64,
    pub(in crate::workspace) client: String,
    /// 改过的块
    pub(in crate::workspace) blocks: Vec<u64>,
    /// 改完之后文档的修订号：还相等说明之后没被改过，可以直接撤销
    pub(in crate::workspace) revision: u64,
    /// 改完之后的撤销栈深度：连着撤销几次 AI 修改时用它核对
    pub(in crate::workspace) undo_depth: usize,
    /// 这次修改当时就存了盘：撤销后也存盘，磁盘上回到改之前
    pub(in crate::workspace) saved: bool,
    /// 改前改后的对比
    pub(in crate::workspace) diff: Rc<ChangeDiff>,
    /// `blocks` 里只因为旁边有整块删掉的内容才算进来的块（不画绿色竖条）
    pub(in crate::workspace) anchors: Vec<u64>,
}

/// 等用户确认的一次操作
pub(in crate::workspace) struct PendingConfirm {
    pub(in crate::workspace) key: u64,
    pub(in crate::workspace) client: String,
    /// “把 b.md 移入回收站”之类
    pub(in crate::workspace) what: String,
    pub(in crate::workspace) reply: Rc<RefCell<Option<oneshot::Sender<bool>>>>,
}

impl PendingConfirm {
    pub(in crate::workspace) fn answer(&self, allow: bool) {
        if let Some(tx) = self.reply.borrow_mut().take() {
            let _ = tx.send(allow);
        }
    }
}

pub(in crate::workspace) struct AgentFlash {
    pub(in crate::workspace) tab_id: u64,
    pub(in crate::workspace) blocks: HashSet<u64>,
    pub(in crate::workspace) started: Instant,
    pub(in crate::workspace) reduced_motion: bool,
}

impl AgentFlash {
    pub(in crate::workspace) fn intensity_at(&self, now: Instant) -> f32 {
        jump_beacon_intensity(now.saturating_duration_since(self.started), self.reduced_motion)
    }

    pub(in crate::workspace) fn is_active_at(&self, now: Instant) -> bool {
        self.intensity_at(now) > 0.002
    }
}

/// 一次改已打开标签的修改留下的痕迹：撤销按钮据此判断这一步之后文档有没有再被改过
#[derive(Clone)]
pub(in crate::workspace) struct EditTrace {
    pub(in crate::workspace) tab_id: u64,
    /// 改完之后文档的修订号；还相等说明之后没有别的修改，可以直接撤销
    pub(in crate::workspace) revision: u64,
    /// 改完之后的撤销栈深度
    pub(in crate::workspace) undo_depth: usize,
    /// 改过的块（定位时闪一下）
    pub(in crate::workspace) blocks: Vec<u64>,
    /// 改的是源码编辑器里的文本：撤销交给编辑器，活动页不提供撤销按钮
    pub(in crate::workspace) source_mode: bool,
    /// 改前改后的对比（源码模式下没有）
    pub(in crate::workspace) diff: Option<Rc<ChangeDiff>>,
}

/// 活动页里的一行
pub(in crate::workspace) struct AgentLogItem {
    pub(in crate::workspace) id: u64,
    pub(in crate::workspace) ts_ms: u64,
    pub(in crate::workspace) session: Option<u32>,
    /// 显示用的客户端名
    pub(in crate::workspace) client: String,
    /// 工具名；`external` 表示文件被 Plume 以外的程序直接改了，`report_progress` 是进度上报
    pub(in crate::workspace) tool: String,
    /// `live` / `headless` / `external`
    pub(in crate::workspace) mode: String,
    pub(in crate::workspace) path: Option<PathBuf>,
    pub(in crate::workspace) new_path: Option<PathBuf>,
    pub(in crate::workspace) ok: bool,
    pub(in crate::workspace) code: Option<String>,
    pub(in crate::workspace) changed: Option<u64>,
    pub(in crate::workspace) removed: Option<u64>,
    pub(in crate::workspace) saved: Option<bool>,
    pub(in crate::workspace) message: Option<String>,
    pub(in crate::workspace) trace: Option<EditTrace>,
    /// 新加 / 删去了几个词（改了已打开的标签时才有）
    pub(in crate::workspace) words: Option<(usize, usize)>,
    /// 改动的一句摘录，以及它是不是删去的文字
    pub(in crate::workspace) excerpt: Option<(String, bool)>,
    /// 进度上报里说“做完了”
    pub(in crate::workspace) progress_done: bool,
    /// 已经从活动页撤销过
    pub(in crate::workspace) undone: bool,
}

impl AgentLogItem {
    pub(in crate::workspace) fn new(tool: &str, mode: &str, client: String, session: Option<u32>) -> Self {
        Self {
            id: 0,
            ts_ms: crate::agent::activity::now_ms(),
            session,
            client,
            tool: tool.to_string(),
            mode: mode.to_string(),
            path: None,
            new_path: None,
            ok: true,
            code: None,
            changed: None,
            removed: None,
            saved: None,
            message: None,
            trace: None,
            words: None,
            excerpt: None,
            progress_done: false,
            undone: false,
        }
    }

    pub(in crate::workspace) fn is_read(&self) -> bool {
        matches!(self.tool.as_str(), "get_context" | "list_files" | "search" | "read_doc" | "read_board" | "open_doc")
    }

    /// 从活动日志里的一行还原（Plume 启动时载入，含无界面模式下的离线操作）
    pub(in crate::workspace) fn from_log(v: &Value) -> Option<Self> {
        let tool = v["tool"].as_str()?;
        let num = |k: &str| v[k].as_u64();
        let mut item = Self::new(
            tool,
            v["mode"].as_str().unwrap_or("headless"),
            friendly_client_name(v["client"].as_str()),
            num("session").and_then(|s| u32::try_from(s).ok()),
        );
        item.ts_ms = num("ts").unwrap_or(0);
        item.path = v["path"].as_str().map(PathBuf::from);
        item.new_path = v["new_path"].as_str().map(PathBuf::from);
        item.ok = v["ok"].as_bool().unwrap_or(true);
        item.code = v["code"].as_str().map(str::to_string);
        item.changed = num("changed_count").or_else(|| num("replaced"));
        item.removed = num("removed_count");
        item.saved = v["saved"].as_bool();
        Some(item)
    }
}

impl AgentUiState {
    pub(in crate::workspace) fn push_item(&mut self, mut item: AgentLogItem) {
        item.id = self.next_item_id;
        self.next_item_id += 1;
        self.log.push_back(item);
        while self.log.len() > LOG_LIMIT {
            self.log.pop_front();
        }
    }

    /// 启动时载入的历史记录（排在本次运行的记录前面）
    pub(in crate::workspace) fn load_history(&mut self, entries: &[Value]) {
        let current = std::mem::take(&mut self.log);
        for item in entries.iter().filter_map(AgentLogItem::from_log) {
            self.push_item(item);
        }
        // 历史会话都已经结束了
        self.ended_sessions.extend(self.log.iter().filter_map(|i| i.session));
        for item in current {
            self.push_item(item);
        }
    }

    /// 上次看过活动页之后，无界面模式下（Plume 没开着时）AI 改过的文件数
    pub(in crate::workspace) fn offline_changed_files(&self, seen_ms: u64) -> usize {
        let files: HashSet<&PathBuf> = self
            .log
            .iter()
            .filter(|i| i.mode == "headless" && i.ok && i.ts_ms > seen_ms && !i.is_read() && i.tool != "report_progress")
            .filter_map(|i| i.new_path.as_ref().or(i.path.as_ref()))
            .collect();
        files.len()
    }

    /// 某个标签还标着的改动：块都已不在文档里的（被撤销了）不算
    pub(in crate::workspace) fn reviews_for<'a>(
        &'a self,
        tab_id: u64,
        present: &'a dyn Fn(u64) -> bool,
    ) -> impl Iterator<Item = &'a ReviewChange> + 'a {
        self.reviews.iter().filter(move |r| r.tab_id == tab_id && r.blocks.iter().any(|b| present(*b)))
    }

    /// 清掉某个标签的标记（“保留”）
    pub(in crate::workspace) fn keep_reviews(&mut self, tab_id: u64) {
        self.reviews.retain(|r| r.tab_id != tab_id);
        self.review_cursor = 0;
    }

    pub(in crate::workspace) fn session_active(&self, session: Option<u32>, last_ts: u64, now_ms: u64) -> bool {
        session.is_some_and(|s| !self.ended_sessions.contains(&s)) && now_ms.saturating_sub(last_ts) < SESSION_IDLE_MS
    }
}

/// `clientInfo.name` 换成好认的名字；不认识的原样显示
pub(in crate::workspace) fn friendly_client_name(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "AI".into();
    };
    let lower = raw.to_ascii_lowercase();
    let known = [
        ("claude-code", "Claude Code"),
        ("claude", "Claude"),
        ("codex", "Codex"),
        ("antigravity", "Antigravity"),
        ("gemini", "Gemini CLI"),
        ("cursor", "Cursor"),
        ("vscode", "VS Code"),
        ("visual studio code", "VS Code"),
        ("zed", "Zed"),
    ];
    known
        .iter()
        .find(|(key, _)| lower.starts_with(key))
        .map_or_else(|| raw.to_string(), |(_, name)| (*name).to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn client_names() {
        assert_eq!(friendly_client_name(Some("claude-code")), "Claude Code");
        assert_eq!(friendly_client_name(Some("codex-mcp-client")), "Codex");
        assert_eq!(friendly_client_name(Some("my-tool")), "my-tool");
        assert_eq!(friendly_client_name(None), "AI");
    }

    #[test]
    fn history_and_offline_count() {
        let mut st = AgentUiState::default();
        st.push_item(AgentLogItem::from_log(&json!({"ts": 50, "tool": "read_doc", "mode": "live", "session": 9})).unwrap());
        st.load_history(&[
            json!({"ts": 10, "tool": "edit_doc", "mode": "headless", "path": "C:\\a.md", "ok": true, "session": 1}),
            json!({"ts": 20, "tool": "edit_doc", "mode": "headless", "path": "C:\\a.md", "ok": true, "session": 1}),
            json!({"ts": 30, "tool": "rename_doc", "mode": "headless", "path": "C:\\b.md", "new_path": "C:\\c.md", "ok": true}),
            json!({"ts": 40, "tool": "delete_doc", "mode": "headless", "path": "C:\\d.md", "ok": false}),
            json!({"no_tool": true}),
        ]);
        assert_eq!(st.log.len(), 5);
        assert_eq!(st.log.back().unwrap().tool, "read_doc", "this run's items stay after the history");
        assert_eq!(st.offline_changed_files(0), 2);
        assert_eq!(st.offline_changed_files(25), 1);
        assert!(st.ended_sessions.contains(&1));
        assert!(!st.session_active(Some(1), 20, 30));
        assert!(st.session_active(Some(9), 50, 60));
    }

    #[test]
    fn reviews_skip_changes_whose_blocks_are_gone() {
        let mut st = AgentUiState::default();
        let change = |tab_id, blocks: Vec<u64>| ReviewChange {
            item_id: 0,
            tab_id,
            client: "AI".into(),
            blocks,
            revision: 0,
            undo_depth: 0,
            saved: true,
            diff: Rc::default(),
            anchors: Vec::new(),
        };
        st.reviews = vec![change(1, vec![10, 11]), change(1, vec![20]), change(2, vec![30])];
        let present = |b: u64| b != 20;
        assert_eq!(st.reviews_for(1, &present).count(), 1, "the second change was undone");
        assert_eq!(st.reviews_for(2, &present).count(), 1);
        st.keep_reviews(1);
        assert_eq!(st.reviews.len(), 1);
    }

    #[test]
    fn progress_keeps_the_activity_alive_until_done() {
        let at = Instant::now();
        let mut a = AgentActivity { client: "AI".into(), writing: false, file: None, progress: None, at };
        assert!(a.active_at(at + Duration::from_secs(2)));
        assert!(!a.active_at(at + Duration::from_secs(30)));
        a.progress = Some(ProgressNote { message: "x".into(), step: Some(1), total: Some(3), done: false });
        assert!(a.active_at(at + Duration::from_secs(30)));
        a.progress.as_mut().unwrap().done = true;
        assert!(!a.active_at(at + Duration::from_secs(30)));
    }
}
