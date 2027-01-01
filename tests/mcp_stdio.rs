//! 端到端：像 MCP 客户端那样用管道启动真正的 `Plume.exe mcp`，跑一遍 JSON-RPC 会话。
//!
//! 重点验证 Windows 下 GUI 子系统（`windows_subsystem = "windows"`）的程序在父进程重定向标准输入输出时
//! 照样能读写（设计文档 3.2），以及 `mcp` 子命令不开窗口、不转交给已在运行的 Plume，标准输入关闭后自行退出。

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("plume-mcp-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn mcp_session_over_stdio() {
    let profile = temp_dir("profile");
    let workspace = temp_dir("workspace");
    std::fs::write(workspace.join("hello.md"), "# Hello\r\n\r\n中文段落。\r\n").unwrap();
    // 在独立的配置目录里登记工作区，不碰真实用户的设置
    std::fs::create_dir_all(profile.join("Plume")).unwrap();
    std::fs::write(
        profile.join("Plume").join("settings.json"),
        serde_json::json!({ "workspaces": [workspace.to_string_lossy()], "agent_enabled": true }).to_string(),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_Plume"))
        .arg("mcp")
        .env("APPDATA", &profile)
        .env("LOCALAPPDATA", &profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn Plume.exe mcp");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let mut send = move |msg: serde_json::Value| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let recv = || -> serde_json::Value {
        let line = rx.recv_timeout(Duration::from_secs(20)).expect("a reply line");
        serde_json::from_str(&line).unwrap()
    };

    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1"}}
    }));
    let init = recv();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "plume");

    // 通知不回复：紧接着收到的必须是 ping 自己的回复
    send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    assert_eq!(recv()["id"], 2);

    send(serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}));
    let list = recv();
    let names: Vec<&str> =
        list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"read_doc") && names.contains(&"edit_doc"), "{names:?}");

    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "read_doc", "arguments": {"path": "hello.md"}}
    }));
    let read = recv();
    let content = &read["result"]["structuredContent"];
    assert_eq!(content["markdown"], "# Hello\n\n中文段落。\n", "{read}");
    assert_eq!(content["line_ending"], "crlf");

    // 写：按块替换，再新建一篇
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": {"name": "read_doc", "arguments": {"path": "hello.md", "view": "blocks"}}
    }));
    let blocks = recv();
    let para_ref = blocks["result"]["structuredContent"]["blocks"][1]["ref"].as_str().unwrap().to_string();
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 6, "method": "tools/call",
        "params": {"name": "edit_doc", "arguments": {"path": "hello.md", "edits": [
            {"op": "replace", "ref": para_ref, "markdown": "改写后的段落。"}
        ]}}
    }));
    let edited = recv();
    assert_eq!(edited["result"]["structuredContent"]["changed_count"], 1, "{edited}");
    assert_eq!(std::fs::read_to_string(workspace.join("hello.md")).unwrap(), "# Hello\r\n\r\n改写后的段落。\r\n");

    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": "edit_doc", "arguments": {"path": "hello.md", "edits": [
            {"op": "delete", "ref": para_ref}
        ]}}
    }));
    let stale = recv();
    assert_eq!(stale["result"]["isError"], true);
    assert!(stale["result"]["content"][0]["text"].as_str().unwrap().contains("stale_ref"));

    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 8, "method": "tools/call",
        "params": {"name": "create_doc", "arguments": {"path": "sub/new.md", "markdown": "# New"}}
    }));
    assert_eq!(recv()["result"]["structuredContent"]["created"], true);
    assert!(workspace.join("sub").join("new.md").is_file());

    // 画图：结果里带图片，文档里多一块白板
    send(serde_json::json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {"name": "draw_board", "arguments": {"path": "sub/new.md", "mermaid": "flowchart LR\n A[输入]:::input --> B[模型]"}}
    }));
    let drawn = recv();
    assert_eq!(drawn["result"]["content"][1]["type"], "image", "{drawn}");
    assert!(std::fs::read_to_string(workspace.join("sub").join("new.md")).unwrap().contains("```excalidraw"));

    drop(send); // 关闭标准输入，桥接进程应自行退出
    let status = child.wait().unwrap();
    assert!(status.success(), "exit status {status:?}");

    // 写操作记在独立配置目录下的活动日志里
    let log = std::fs::read_to_string(profile.join("Plume").join("agent").join("activity.log")).unwrap();
    let tools: Vec<String> = log
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["tool"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(tools, ["edit_doc", "edit_doc", "create_doc", "draw_board"]);
    assert!(log.contains("\"client\":\"e2e\""));

    let _ = std::fs::remove_dir_all(&profile);
    let _ = std::fs::remove_dir_all(&workspace);
}
