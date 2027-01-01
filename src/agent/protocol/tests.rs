use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("plume-mcp-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn server_with(roots: Vec<PathBuf>) -> Server {
    let roots = crate::agent::paths::canonical_roots(roots);
    Server::new(
        Box::new(move || crate::agent::headless::HeadlessEnv::open(roots.clone(), false)),
        None,
    )
}

fn call(server: &mut Server, msg: Value) -> Value {
    let reply = server.handle_line(&msg.to_string()).expect("a reply");
    serde_json::from_str(&reply).unwrap()
}

fn read_doc(server: &mut Server, args: Value) -> (Value, bool) {
    let reply = call(
        server,
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "read_doc", "arguments": args}}),
    );
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().expect("text content");
    let is_error = result["isError"].as_bool().unwrap_or(false);
    if !is_error {
        assert_eq!(result["structuredContent"], serde_json::from_str::<Value>(text).unwrap());
    }
    (serde_json::from_str(text).unwrap(), is_error)
}

#[test]
fn initialize_negotiates_the_protocol_version() {
    let mut s = server_with(vec![]);
    let reply = call(
        &mut s,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.1.0"}
        }}),
    );
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(reply["result"]["serverInfo"]["name"], "plume");
    assert!(reply["result"]["capabilities"]["tools"].is_object());
    assert!(reply["result"]["instructions"].as_str().unwrap().contains("read_doc"));
    assert_eq!(s.client_name(), Some("claude-code"));

    // 不认识的版本回最新支持的版本；字符串 id 原样带回
    let reply = call(
        &mut s,
        json!({"jsonrpc": "2.0", "id": "a", "method": "initialize", "params": {"protocolVersion": "2099-01-01"}}),
    );
    assert_eq!(reply["id"], "a");
    assert_eq!(reply["result"]["protocolVersion"], SUPPORTED_VERSIONS[0]);
}

#[test]
fn notifications_ping_and_errors() {
    let mut s = server_with(vec![]);
    assert!(s
        .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .is_none());
    assert!(s
        .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#)
        .is_none());
    // 客户端发来的响应不回
    assert!(s.handle_line(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#).is_none());

    let reply = call(&mut s, json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    assert_eq!(reply["result"], json!({}));

    let reply = call(&mut s, json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}));
    assert_eq!(reply["error"]["code"], -32601);

    let reply: Value = serde_json::from_str(&s.handle_line("{not json").unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -32700);
    assert_eq!(reply["id"], Value::Null);

    let reply: Value = serde_json::from_str(&s.handle_line("[1,2]").unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -32600);

    let reply = call(
        &mut s,
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "rm_rf", "arguments": {}}}),
    );
    assert_eq!(reply["error"]["code"], -32602);
}

#[test]
fn tools_list_describes_every_tool() {
    let mut s = server_with(vec![]);
    let reply = call(&mut s, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let tools = reply["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "get_context", "list_files", "search", "read_doc", "create_doc", "edit_doc", "replace_text",
            "append_doc", "read_board", "draw_board", "edit_board", "rename_doc", "delete_doc", "report_progress", "open_doc"
        ]
    );
    let tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    assert_eq!(tool("read_doc")["inputSchema"]["required"], json!(["path"]));
    assert_eq!(tool("read_doc")["annotations"]["readOnlyHint"], true);
    // 声明成只读的工具才能在等确认时插队；report_progress 不改文档，但有先后顺序，照常排队
    for t in tools {
        let name = t["name"].as_str().unwrap();
        let hint = t["annotations"]["readOnlyHint"] == true;
        assert!(hint || !crate::agent::tools::is_read_only(name), "{name}");
    }
    assert!(crate::agent::tools::is_read_only(crate::agent::pipe::STATUS_TOOL));
    assert_eq!(tool("edit_doc")["annotations"]["readOnlyHint"], false);
    assert_eq!(tool("delete_doc")["annotations"]["destructiveHint"], true);
    assert_eq!(tool("create_doc")["annotations"]["destructiveHint"], false);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
        assert!(t["description"].as_str().is_some_and(|d| d.len() > 20));
    }
}

fn workspace(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(
        dir.join("notes/week.md"),
        "\u{feff}# Weekly\r\n\r\nIntro paragraph.\r\n\r\n## Done\r\n\r\n- item one\r\n- item two\r\n\r\n## Next\r\n\r\nPlan.\r\n",
    )
    .unwrap();
    fs::write(dir.join(".git/hidden.md"), "secret").unwrap();
    fs::write(dir.join("image.png"), "png").unwrap();
    dir
}

#[test]
fn read_doc_markdown_view_keeps_text_and_reports_format() {
    let dir = workspace("markdown");
    let mut s = server_with(vec![dir.clone()]);
    let (out, is_error) = read_doc(&mut s, json!({"path": "notes/week.md"}));
    assert!(!is_error, "{out}");
    assert_eq!(out["view"], "markdown");
    assert_eq!(out["mode"], "headless");
    assert_eq!(out["unsaved"], false);
    assert_eq!(out["bom"], true);
    assert_eq!(out["line_ending"], "crlf");
    assert!(out["markdown"].as_str().unwrap().starts_with("# Weekly\n\nIntro paragraph."));
    assert!(!out["path"].as_str().unwrap().starts_with(r"\\?\"));

    // 绝对路径也行
    let (out, is_error) = read_doc(&mut s, json!({"path": dir.join("notes/week.md")}));
    assert!(!is_error, "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_doc_blocks_and_outline_views_use_stable_refs() {
    let dir = workspace("blocks");
    let mut s = server_with(vec![dir.clone()]);
    let (out, is_error) = read_doc(&mut s, json!({"path": "notes/week.md", "view": "blocks"}));
    assert!(!is_error, "{out}");
    let blocks = out["blocks"].as_array().unwrap();
    assert_eq!(out["block_count"], blocks.len());
    let kinds: Vec<&str> = blocks.iter().map(|b| b["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["heading", "paragraph", "heading", "bullet_item", "bullet_item", "heading", "paragraph"]);
    assert_eq!(blocks[0]["level"], 1);
    assert_eq!(blocks[0]["markdown"], "# Weekly");
    assert_eq!(blocks[3]["markdown"], "- item one");
    let first_ref = blocks[0]["ref"].as_str().unwrap();
    assert!(first_ref.starts_with("b0~") && first_ref.len() == 11, "{first_ref}");

    // 分页
    let (page, _) = read_doc(&mut s, json!({"path": "notes/week.md", "view": "blocks", "start_block": 2, "max_blocks": 2}));
    let page_blocks = page["blocks"].as_array().unwrap();
    assert_eq!(page_blocks.len(), 2);
    assert_eq!(page_blocks[0]["ref"], blocks[2]["ref"]);
    assert_eq!(page["next_block"], 4);

    // 大纲里的引用和块视图一致
    let (outline, _) = read_doc(&mut s, json!({"path": "notes/week.md", "view": "outline"}));
    let items = outline["outline"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[1]["title"], "Done");
    assert_eq!(items[1]["level"], 2);
    assert_eq!(items[1]["ref"], blocks[2]["ref"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn block_ref_fingerprint_follows_content_not_position() {
    let a = crate::markdown::richtext::RichDoc::from_markdown("intro\n\n# Title\n", None);
    let b = crate::markdown::richtext::RichDoc::from_markdown("# Title\n", None);
    let ra = crate::agent::tools::block_ref(1, &a.blocks[1]);
    let rb = crate::agent::tools::block_ref(0, &b.blocks[0]);
    assert_eq!(ra.split('~').nth(1), rb.split('~').nth(1));
    assert_ne!(ra, rb);
}

fn error_code(out: &Value) -> &str {
    out["code"].as_str().unwrap()
}

#[test]
fn read_doc_stays_inside_registered_workspaces() {
    let dir = workspace("sandbox");
    let outside = temp_dir("sandbox-outside");
    fs::write(outside.join("other.md"), "# other").unwrap();
    let mut s = server_with(vec![dir.clone()]);

    let cases: Vec<(Value, &str)> = vec![
        (json!({"path": outside.join("other.md")}), "outside_workspace"),
        (json!({"path": "../plume-mcp-sandbox-outside-x/other.md"}), "not_found"),
        (json!({"path": "notes/../../other.md"}), "not_found"),
        (json!({"path": ".git/hidden.md"}), "outside_workspace"),
        (json!({"path": "image.png"}), "unsupported_file"),
        (json!({"path": "notes/missing.md"}), "not_found"),
        (json!({"path": "notes"}), "not_found"),
        (json!({"path": ""}), "invalid_arguments"),
        (json!({}), "invalid_arguments"),
        (json!({"path": "notes/week.md", "view": "html"}), "invalid_arguments"),
        (json!({"path": "notes/week.md", "max_blocks": -1}), "invalid_arguments"),
    ];
    for (args, code) in cases {
        let (out, is_error) = read_doc(&mut s, args.clone());
        assert!(is_error, "{args} -> {out}");
        assert_eq!(error_code(&out), code, "{args} -> {out}");
    }

    // 一个工作区都没登记时也说明怎么做
    let mut empty = server_with(vec![]);
    let (out, is_error) = read_doc(&mut empty, json!({"path": dir.join("notes/week.md")}));
    assert!(is_error);
    assert_eq!(error_code(&out), "outside_workspace");
    assert!(out["message"].as_str().unwrap().contains("Open Folder"));

    // 两个工作区里都有同名相对路径时要求写绝对路径
    let other = workspace("sandbox-second");
    let mut both = server_with(vec![dir.clone(), other.clone()]);
    let (out, is_error) = read_doc(&mut both, json!({"path": "notes/week.md"}));
    assert!(is_error);
    assert_eq!(error_code(&out), "ambiguous");

    for d in [&dir, &outside, &other] {
        let _ = fs::remove_dir_all(d);
    }
}

#[test]
fn read_doc_rejects_non_utf8_files() {
    let dir = temp_dir("gbk");
    fs::write(dir.join("gbk.md"), [0xd6u8, 0xd0, 0xce, 0xc4]).unwrap();
    let mut s = server_with(vec![dir.clone()]);
    let (out, is_error) = read_doc(&mut s, json!({"path": "gbk.md"}));
    assert!(is_error);
    assert_eq!(error_code(&out), "unsupported_file");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn canonical_roots_drop_missing_and_duplicate_folders() {
    let dir = temp_dir("roots");
    let roots = crate::agent::paths::canonical_roots([
        dir.clone(),
        dir.join("."),
        Path::new("Z:/definitely/not/here").to_path_buf(),
    ]);
    assert_eq!(roots.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn every_tool_is_denied_while_access_is_turned_off() {
    let mut s = Server::new(
        Box::new(|| crate::agent::headless::HeadlessEnv {
            enabled: false,
            ..crate::agent::headless::HeadlessEnv::open(vec![], false)
        }),
        None,
    );
    // 工具列表照样给，调用一律拒绝
    let list = call(&mut s, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    assert!(!list["result"]["tools"].as_array().unwrap().is_empty());
    let reply = call(
        &mut s,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "get_context", "arguments": {}}}),
    );
    assert_eq!(reply["result"]["isError"], true);
    let body: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["code"], "denied");
    assert!(body["message"].as_str().unwrap().contains("Allow AI tools to connect"));
}

#[test]
fn images_become_image_content_and_leave_the_json() {
    let plain = tool_result(json!({"path": "a.md"}), false);
    assert_eq!(plain["content"].as_array().unwrap().len(), 1);
    assert_eq!(plain["structuredContent"], json!({"path": "a.md"}));

    let out = tool_result(json!({"ref": "b1~0", IMAGE_KEY: {"mimeType": "image/png", "data": "QUJD"}, "checks": []}), false);
    let content = out["content"].as_array().unwrap();
    assert_eq!(content[1], json!({"type": "image", "data": "QUJD", "mimeType": "image/png"}));
    let text: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, json!({"ref": "b1~0", "checks": []}));
    // 只认结构化内容的客户端会丢掉图片，所以带图时不附
    assert!(out.get("structuredContent").is_none());
}
