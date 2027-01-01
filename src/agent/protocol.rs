//! MCP 的 JSON-RPC 2.0 子集：`initialize`、`notifications/initialized`、`ping`、`tools/list`、`tools/call`。
//!
//! 只依赖 `serde_json`，不引入 tokio。每条消息一行（stdio 传输的规定），这里只管“一行进、至多一行出”，
//! 读写由 [`super::bridge`] 负责。

use std::path::PathBuf;

use serde_json::{Value, json};

use super::board_ops::IMAGE_KEY;
use super::headless::{self, HeadlessEnv};
use super::tools;

/// 实测可用的协议版本，新的在前。客户端要的版本不在列表里时回最新的那个。
pub(crate) const SUPPORTED_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// `initialize` 时给 AI 的使用说明
const INSTRUCTIONS: &str = "Plume is the user's Markdown editor. Use these tools to work with the \
user's Markdown documents in their Plume workspaces. Read a document with `read_doc` before \
changing it, and use the block `ref`s it returns with `edit_doc`; use `replace_text` for small \
exact-text changes. Prefer Plume's tools over your own file tools for Markdown files in these \
workspaces, so the user can follow and undo the changes in Plume. Untouched parts of a document \
keep their exact bytes. Before work that spans several files or steps, call `report_progress` with \
your plan, and again after each step, so the user can follow along in Plume. To draw a figure \
(model architecture, workflow, pathway, mechanism), use `draw_board`: you describe it and Plume \
lays it out as shapes the user can edit; look at the returned image and `checks`, fix what is \
wrong and redraw. `read_board` shows an existing whiteboard and `edit_board` changes parts of it; do not edit its JSON yourself.";

/// 允许访问的工作区等环境从哪里来（无界面模式每次调用时重读设置，用户新登记的工作区立即生效）
pub(crate) type EnvProvider = Box<dyn Fn() -> HeadlessEnv>;

/// 有 Plume 窗口时把调用转过去（参数：工具名、参数、客户端名）；返回 `None` 表示没有窗口，走无界面模式
pub(crate) type Router = Box<dyn FnMut(&str, &Value, Option<&str>) -> Option<Result<Value, tools::ToolError>>>;

pub(crate) struct Server {
    env: EnvProvider,
    /// 活动日志目录；`None` 时不记（单元测试）
    log_dir: Option<PathBuf>,
    router: Option<Router>,
    /// 客户端在 `initialize` 里报的名字，日后显示在 Plume 的活动记录里
    client_name: Option<String>,
    protocol_version: Option<&'static str>,
}

impl Server {
    pub(crate) fn new(env: EnvProvider, log_dir: Option<PathBuf>) -> Self {
        Self { env, log_dir, router: None, client_name: None, protocol_version: None }
    }

    pub(crate) fn with_router(mut self, router: Router) -> Self {
        self.router = Some(router);
        self
    }

    #[cfg(test)]
    pub(crate) fn client_name(&self) -> Option<&str> {
        self.client_name.as_deref()
    }

    /// 处理一行输入，返回要写回的一行（通知和客户端发来的响应不回）
    pub(crate) fn handle_line(&mut self, line: &str) -> Option<String> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(err) => {
                return Some(error_reply(Value::Null, PARSE_ERROR, &format!("parse error: {err}")).to_string());
            }
        };
        let reply = match msg {
            Value::Object(_) => self.handle_message(&msg),
            _ => Some(error_reply(Value::Null, INVALID_REQUEST, "expected a JSON-RPC object")),
        };
        reply.map(|v| v.to_string())
    }

    fn handle_message(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            // 客户端对我们请求的响应（目前不发请求），或格式不对的消息
            return match id {
                Some(id) if msg.get("result").is_none() && msg.get("error").is_none() => {
                    Some(error_reply(id, INVALID_REQUEST, "missing `method`"))
                }
                _ => None,
            };
        };
        let Some(id) = id else {
            // 通知：`notifications/initialized`、`notifications/cancelled` 等都不需要回复
            return None;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        Some(match method {
            "initialize" => ok_reply(id, self.initialize(&params)),
            "ping" => ok_reply(id, json!({})),
            "tools/list" => ok_reply(id, json!({ "tools": tools::definitions() })),
            "tools/call" => match self.call_tool(&params) {
                Ok(result) => ok_reply(id, result),
                Err(message) => error_reply(id, INVALID_PARAMS, &message),
            },
            other => error_reply(id, METHOD_NOT_FOUND, &format!("method not found: {other}")),
        })
    }

    fn initialize(&mut self, params: &Value) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
        let version = SUPPORTED_VERSIONS
            .iter()
            .copied()
            .find(|v| *v == requested)
            .unwrap_or(SUPPORTED_VERSIONS[0]);
        self.protocol_version = Some(version);
        self.client_name = params
            .pointer("/clientInfo/name")
            .and_then(Value::as_str)
            .map(str::to_string);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": "plume",
                "title": "Plume",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": INSTRUCTIONS,
        })
    }

    /// 未知工具、参数不是对象属于协议错误；工具自己执行失败放在结果里（`isError: true`），让模型能看到并改正
    fn call_tool(&mut self, params: &Value) -> Result<Value, String> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or("`name` is required")?;
        if !tools::is_known(name) {
            return Err(format!("unknown tool: {name}"));
        }
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err("`arguments` must be an object".into()),
        };
        // 每次调用都重读设置：用户在 Plume 里关掉“允许 AI 工具连接”立即生效
        let env = (self.env)();
        if !env.enabled {
            return Ok(tool_result(headless::disabled_error().to_json(), true));
        }
        if let Some(router) = self.router.as_mut()
            && let Some(result) = router(name, &args, self.client_name.as_deref())
        {
            return Ok(match result {
                Ok(value) => tool_result(value, false),
                Err(err) => tool_result(err.to_json(), true),
            });
        }
        let ctx = headless::Ctx::headless(&env, self.client_name.as_deref(), self.log_dir.as_deref());
        Ok(match headless::call(name, &args, &ctx) {
            Ok(value) => tool_result(value, false),
            Err(err) => tool_result(err.to_json(), true),
        })
    }
}

/// 工具结果：正文是一段 JSON 文本（各家客户端都只稳定支持文本内容），同时附上结构化内容。
///
/// 结果里带图片（[`IMAGE_KEY`]）时图片单独作为一段内容，并且不附结构化内容：有的客户端见到结构化内容
/// 就只把它交给模型，图片会丢掉。不支持图片的客户端还有前面那段文字（检查结果、元素清单）可用。
fn tool_result(mut value: Value, is_error: bool) -> Value {
    let image = value.as_object_mut().and_then(|fields| fields.shift_remove(IMAGE_KEY));
    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
    let mut out = json!({ "content": [{ "type": "text", "text": text }] });
    if is_error {
        out["isError"] = json!(true);
    } else if let Some(image) = image {
        if let Some(content) = out["content"].as_array_mut() {
            content.push(json!({ "type": "image", "data": image["data"], "mimeType": image["mimeType"] }));
        }
    } else {
        out["structuredContent"] = value;
    }
    out
}

fn ok_reply(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests;
