//! 对话内容：把 `session/update` 一条条攒成界面要画的样子。

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::session::Failure;

/// 最多留多少条，旧的先丢
const MAX_ENTRIES: usize = 400;
/// 工具名里 Plume 自己的 MCP 服务的前缀
const PLUME_TOOL: &str = "mcp__plume__";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// 用户的消息，和随它附上的文档
    User { text: String, doc: Option<PathBuf> },
    /// AI 的回复（Markdown），一段一段接上来
    Assistant { message: String, text: String },
    Tool(ToolCall),
    /// 这一轮出错了，或会话断了
    Error(Failure),
    /// 会话重新开始了：AI 不记得上面的内容
    Restarted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolCall {
    pub(crate) id: String,
    /// Plume 自己的工具名（`edit_doc`…）；别的工具为 `None`，直接显示 `title`
    pub(crate) plume: Option<String>,
    pub(crate) title: String,
    /// 操作的文件
    pub(crate) path: Option<PathBuf>,
    pub(crate) status: ToolStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlanItem {
    pub(crate) text: String,
    pub(crate) status: PlanStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanStatus {
    Pending,
    Active,
    Done,
}

#[derive(Default)]
pub(crate) struct Transcript {
    pub(crate) entries: Vec<Entry>,
    /// 已经从开头丢掉的条数：加上下标就是一条内容固定不变的编号，界面拿它当元素 ID
    pub(crate) dropped: usize,
    /// AI 列的计划
    pub(crate) plan: Vec<PlanItem>,
}

impl Transcript {
    pub(crate) fn push_user(&mut self, text: &str, doc: Option<PathBuf>) {
        // 上一轮做完的计划不留到这一轮
        if self.plan.iter().all(|p| p.status == PlanStatus::Done) {
            self.plan.clear();
        }
        self.push(Entry::User { text: text.to_string(), doc });
    }

    pub(crate) fn push_error(&mut self, failure: Failure) {
        self.push(Entry::Error(failure));
    }

    /// 上一个会话断了、新会话要开始：在已有的对话后面标一下
    pub(crate) fn mark_restart(&mut self) {
        if !self.entries.is_empty() {
            self.plan.clear();
            self.push(Entry::Restarted);
        }
    }

    /// 一轮停下来了：还在转圈的工具不会再有结果
    pub(crate) fn settle(&mut self) {
        for entry in &mut self.entries {
            if let Entry::Tool(t) = entry
                && t.status == ToolStatus::Running
            {
                t.status = ToolStatus::Failed;
            }
        }
    }

    pub(crate) fn apply(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    self.append_reply(update["messageId"].as_str().unwrap_or_default(), text);
                }
            }
            Some("tool_call" | "tool_call_update") => self.apply_tool(update),
            Some("plan") => {
                self.plan = update["entries"].as_array().into_iter().flatten().map(plan_item).collect();
            }
            // 思考过程、用量、可用命令、模式……暂不显示
            _ => {}
        }
    }

    fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
        let over = self.entries.len().saturating_sub(MAX_ENTRIES);
        self.entries.drain(..over);
        self.dropped += over;
    }

    fn append_reply(&mut self, id: &str, chunk: &str) {
        match self.entries.last_mut() {
            Some(Entry::Assistant { message, text }) if message == id => text.push_str(chunk),
            _ => self.push(Entry::Assistant { message: id.to_string(), text: chunk.to_string() }),
        }
    }

    fn apply_tool(&mut self, update: &Value) {
        let Some(id) = update["toolCallId"].as_str() else {
            return;
        };
        let known = self.entries.iter_mut().rev().find_map(|e| match e {
            Entry::Tool(t) if t.id == id => Some(t),
            _ => None,
        });
        if let Some(tool) = known {
            tool.merge(update);
            return;
        }
        let name = update["_meta"]["claudeCode"]["toolName"].as_str().or(update["name"].as_str()).unwrap_or_default();
        // 列任务清单的工具不单独显示：结果就是上面的计划
        if name == "TodoWrite" || name.starts_with("Task") || update["sessionUpdate"] == "tool_call_update" {
            return;
        }
        let mut tool = ToolCall {
            id: id.to_string(),
            plume: name.strip_prefix(PLUME_TOOL).map(str::to_string),
            title: name.to_string(),
            path: None,
            status: ToolStatus::Running,
        };
        tool.merge(update);
        self.push(Entry::Tool(tool));
    }
}

impl ToolCall {
    fn merge(&mut self, update: &Value) {
        if let Some(title) = update["title"].as_str() {
            self.title = title.to_string();
        }
        let path = update["rawInput"]["path"].as_str().or(update["rawInput"]["file_path"].as_str());
        if let Some(path) = path {
            self.path = Some(Path::new(path).to_path_buf());
        }
        match update["status"].as_str() {
            Some("completed") => self.status = ToolStatus::Done,
            Some("failed") => self.status = ToolStatus::Failed,
            _ => {}
        }
    }
}

fn plan_item(entry: &Value) -> PlanItem {
    PlanItem {
        text: entry["content"].as_str().unwrap_or_default().to_string(),
        status: match entry["status"].as_str() {
            Some("completed") => PlanStatus::Done,
            Some("in_progress") => PlanStatus::Active,
            _ => PlanStatus::Pending,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn chunk(id: &str, text: &str) -> Value {
        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}, "messageId": id})
    }

    #[test]
    fn replies_are_joined_until_something_else_comes() {
        let mut t = Transcript::default();
        t.push_user("hi", None);
        t.apply(&chunk("m1", "He"));
        t.apply(&json!({"sessionUpdate": "usage_update", "used": 1}));
        t.apply(&chunk("m1", "llo"));
        t.apply(&chunk("m2", "Next"));
        assert_eq!(t.entries.len(), 3);
        assert_eq!(t.entries[1], Entry::Assistant { message: "m1".into(), text: "Hello".into() });
    }

    /// 消息按适配器 0.120.1 实际发来的样子
    #[test]
    fn a_tool_call_fills_in_as_updates_arrive() {
        let meta = json!({"claudeCode": {"toolName": "mcp__plume__append_doc"}});
        let mut t = Transcript::default();
        t.apply(&json!({"_meta": meta, "toolCallId": "a", "sessionUpdate": "tool_call", "rawInput": {}, "status": "pending", "title": "plume: append_doc"}));
        t.apply(&json!({"_meta": meta, "toolCallId": "a", "sessionUpdate": "tool_call_update", "rawInput": {"path": "C:/n/周报.md"}}));
        let Entry::Tool(tool) = &t.entries[0] else { panic!() };
        assert_eq!((tool.plume.as_deref(), tool.status), (Some("append_doc"), ToolStatus::Running));
        assert_eq!(tool.path.as_deref(), Some(Path::new("C:/n/周报.md")));
        t.apply(&json!({"toolCallId": "a", "sessionUpdate": "tool_call_update", "status": "completed"}));
        let Entry::Tool(tool) = &t.entries[0] else { panic!() };
        assert_eq!(tool.status, ToolStatus::Done);
        assert_eq!(t.entries.len(), 1);
    }

    #[test]
    fn stopping_settles_running_tools_and_a_finished_plan_goes_away() {
        let mut t = Transcript::default();
        t.apply(&json!({"_meta": {"claudeCode": {"toolName": "WebFetch"}}, "toolCallId": "a", "sessionUpdate": "tool_call", "title": "Fetch"}));
        t.apply(&json!({"_meta": {"claudeCode": {"toolName": "TaskCreate"}}, "toolCallId": "b", "sessionUpdate": "tool_call", "title": "Task"}));
        assert_eq!(t.entries.len(), 1);
        t.settle();
        assert!(matches!(&t.entries[0], Entry::Tool(t) if t.status == ToolStatus::Failed));

        t.apply(&json!({"sessionUpdate": "plan", "entries": [{"content": "x", "status": "in_progress"}]}));
        t.push_user("next", None);
        assert_eq!(t.plan[0].status, PlanStatus::Active);
        t.apply(&json!({"sessionUpdate": "plan", "entries": [{"content": "x", "status": "completed"}]}));
        t.push_user("next", None);
        assert!(t.plan.is_empty());
    }

    #[test]
    fn long_chats_drop_the_oldest_entries() {
        let mut t = Transcript::default();
        for i in 0..MAX_ENTRIES + 3 {
            t.push_user(&i.to_string(), None);
        }
        assert_eq!((t.entries.len(), t.dropped), (MAX_ENTRIES, 3));
        assert_eq!(t.entries[0], Entry::User { text: "3".into(), doc: None });
    }
}
