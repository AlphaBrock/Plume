//! AI 工具接入在窗口里的界面状态：顶栏状态胶囊、被 AI 改过的块的闪烁（设计文档 7.1 / 7.2）。

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::source_mode::jump_beacon_intensity;

/// 操作结束多久后胶囊收成小圆点
pub(in crate::workspace) const PILL_EXPANDED: Duration = Duration::from_secs(10);
/// 小圆点再留多久
pub(in crate::workspace) const PILL_DOT: Duration = Duration::from_secs(120);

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
}

pub(in crate::workspace) struct AgentActivity {
    /// 显示用的客户端名（`Claude Code`、`Codex`…）
    pub(in crate::workspace) client: String,
    pub(in crate::workspace) writing: bool,
    /// 操作的文件名
    pub(in crate::workspace) file: Option<String>,
    pub(in crate::workspace) at: Instant,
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
    use super::*;

    #[test]
    fn client_names() {
        assert_eq!(friendly_client_name(Some("claude-code")), "Claude Code");
        assert_eq!(friendly_client_name(Some("codex-mcp-client")), "Codex");
        assert_eq!(friendly_client_name(Some("my-tool")), "my-tool");
        assert_eq!(friendly_client_name(None), "AI");
    }
}
