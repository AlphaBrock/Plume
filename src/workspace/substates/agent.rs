//! AI 工具接入在窗口里的界面状态：顶栏状态胶囊、被 AI 改过的块的闪烁、AI 活动页（设计文档 7.1 / 7.2 / 7.3）。

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::source_mode::jump_beacon_intensity;

/// 操作结束多久后胶囊收成小圆点
pub(in crate::workspace) const PILL_EXPANDED: Duration = Duration::from_secs(10);
/// 小圆点再留多久
pub(in crate::workspace) const PILL_DOT: Duration = Duration::from_secs(120);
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
    /// 状态胶囊的刷新代数：新操作来了，旧的收起定时器作废
    pub(in crate::workspace) pill_epoch: u64,
    /// 活动记录，旧的在前
    pub(in crate::workspace) log: VecDeque<AgentLogItem>,
    /// 已断开的会话
    pub(in crate::workspace) ended_sessions: HashSet<u32>,
    /// 活动页显示读取操作（默认折叠）
    pub(in crate::workspace) show_reads: bool,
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
    /// 上次一键接入的结果（是否成功、提示文字）
    pub(in crate::workspace) setup_message: Option<(bool, String)>,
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
    pub(in crate::workspace) fn expanded_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < PILL_EXPANDED
    }

    pub(in crate::workspace) fn visible_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < PILL_EXPANDED + PILL_DOT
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
    /// 改过的块（定位时闪一下）
    pub(in crate::workspace) blocks: Vec<u64>,
    /// 改的是源码编辑器里的文本：撤销交给编辑器，活动页不提供撤销按钮
    pub(in crate::workspace) source_mode: bool,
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
            undone: false,
        }
    }

    pub(in crate::workspace) fn is_read(&self) -> bool {
        matches!(self.tool.as_str(), "get_context" | "list_files" | "search" | "read_doc" | "open_doc")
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
}
