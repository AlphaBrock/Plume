//! 桥接进程 ⇄ Plume 窗口之间命名管道上的消息（设计文档 8.4）。每条消息一行 JSON：
//!
//! ```text
//! 桥接 → 窗口  {"type":"hello","token":"…","protocol":1,"client":"claude-code"}
//! 窗口 → 桥接  {"type":"welcome","version":"0.6.0","protocol":1}   或 {"type":"error","code":…,"message":…} 后断开
//! 桥接 → 窗口  {"type":"call","id":7,"tool":"edit_doc","args":{…}}
//! 窗口 → 桥接  {"type":"result","id":7,"ok":{…}}                  或 {"type":"result","id":7,"error":{code,message}}
//! ```
//!
//! 工具名 `__status` 不对 AI 公开，桥接进程用它问窗口当前的工作区、打开的文件和焦点，按 8.2 选实例。

use std::io::{BufRead, Write};

use serde_json::{Value, json};

use super::tools::ToolError;

/// 管道协议版本。窗口和桥接进程不一致时（多半是热更新换了窗口进程）拒绝连接，提示重启 MCP
pub(crate) const PROTOCOL: u64 = 1;
/// 单条消息上限
pub(crate) const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// 路由用的内部工具
pub(crate) const STATUS_TOOL: &str = "__status";
/// 管道服务端内部用：一个桥接连接断开了
pub(crate) const SESSION_END_TOOL: &str = "__session_end";

/// 读一行；连接关闭返回 `Ok(None)`，超长报错
pub(crate) fn read_message(reader: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut buf = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            return Ok(if buf.is_empty() { None } else { parse(&buf).map(Some)? });
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return parse(&buf).map(Some);
        }
        let len = available.len();
        buf.extend_from_slice(available);
        reader.consume(len);
        if buf.len() > MAX_MESSAGE {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too large"));
        }
    }
}

fn parse(line: &[u8]) -> std::io::Result<Value> {
    serde_json::from_slice(line).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// 写一行并立刻刷出
pub(crate) fn write_message(writer: &mut impl Write, msg: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    if line.len() > MAX_MESSAGE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too large"));
    }
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

pub(crate) fn result_message(id: &Value, result: &Result<Value, ToolError>) -> Value {
    match result {
        Ok(v) => json!({ "type": "result", "id": id, "ok": v }),
        Err(e) => json!({ "type": "result", "id": id, "error": e.to_json() }),
    }
}

/// 把 `result` 消息还原成工具结果
pub(crate) fn parse_result(msg: &Value) -> Result<Value, ToolError> {
    if let Some(ok) = msg.get("ok") {
        return Ok(ok.clone());
    }
    let err = msg.get("error");
    let code = err.and_then(|e| e["code"].as_str()).unwrap_or("internal_error");
    let message = err.and_then(|e| e["message"].as_str()).unwrap_or("The Plume window returned an invalid reply");
    Err(ToolError::new(intern_code(code), message))
}

/// `ToolError::code` 是 `&'static str`：已知错误码映射回常量，未知的统一成 `internal_error`
fn intern_code(code: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "invalid_arguments", "not_found", "ambiguous", "outside_workspace", "unsupported_file", "stale_ref",
        "busy", "denied", "unsaved_conflict", "conflict", "already_exists", "too_large", "io_error",
        "unsupported_layout", "unknown_tool", "unavailable", "protocol_mismatch", "unsupported",
        "needs_confirmation", "edited_by_user",
    ];
    KNOWN.iter().copied().find(|k| *k == code).unwrap_or("internal_error")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_line_by_line() {
        let mut out = Vec::new();
        write_message(&mut out, &json!({"type": "hello", "text": "a\nb"})).unwrap();
        write_message(&mut out, &result_message(&json!(3), &Err(ToolError::new("stale_ref", "x")))).unwrap();
        assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 2);
        let mut reader = std::io::BufReader::new(&out[..]);
        assert_eq!(read_message(&mut reader).unwrap().unwrap()["text"], "a\nb");
        let res = read_message(&mut reader).unwrap().unwrap();
        assert_eq!(parse_result(&res).unwrap_err().code, "stale_ref");
        assert!(read_message(&mut reader).unwrap().is_none());
    }

    #[test]
    fn oversized_messages_are_rejected() {
        let big = vec![b'x'; MAX_MESSAGE + 10];
        let mut reader = std::io::BufReader::new(&big[..]);
        assert!(read_message(&mut reader).is_err());
        assert_eq!(parse_result(&json!({"error": {"code": "weird", "message": "m"}})).unwrap_err().code, "internal_error");
    }
}
