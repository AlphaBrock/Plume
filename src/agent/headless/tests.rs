use super::*;

struct Ws {
    root: PathBuf,
    env: HeadlessEnv,
    log: PathBuf,
}

impl Ws {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!("plume-headless-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ws");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        let env = HeadlessEnv::open(paths::canonical_roots([&root]), true);
        Self { root, env, log: base.join("log") }
    }

    fn call(&self, name: &str, args: Value) -> Result<Value, ToolError> {
        let ctx = Ctx::headless(&self.env, Some("test-client"), Some(&self.log));
        call(name, &args, &ctx)
    }

    fn read(&self, rel: &str) -> String {
        String::from_utf8(fs::read(self.root.join(rel)).unwrap()).unwrap()
    }

    fn log_lines(&self) -> Vec<Value> {
        fs::read_to_string(self.log.join("activity.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.root.parent().unwrap());
    }
}

const WEEK: &str = "\u{feff}# Weekly\r\n\r\nIntro paragraph.\r\n\r\n## Done\r\n\r\n- item one\r\n- item two\r\n\r\n## Next\r\n\r\nPlan.\r\n";

fn refs(ws: &Ws, rel: &str) -> Vec<(String, String)> {
    let out = ws.call("read_doc", json!({"path": rel, "view": "blocks"})).unwrap();
    out["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["ref"].as_str().unwrap().to_string(), b["markdown"].as_str().unwrap().to_string()))
        .collect()
}

fn ref_for(ws: &Ws, rel: &str, markdown: &str) -> String {
    refs(ws, rel).into_iter().find(|(_, m)| m == markdown).unwrap().0
}

#[test]
fn create_doc_writes_a_new_file_with_the_default_line_ending() {
    let ws = Ws::new("create");
    let out = ws.call("create_doc", json!({"path": "drafts/new.md", "markdown": "# New\n\nBody"})).unwrap();
    assert_eq!(ws.read("drafts/new.md"), "# New\r\n\r\nBody\r\n");
    assert_eq!(out["created"], true);
    assert_eq!(out["changed_count"], 2);
    assert!(out["changed_blocks"][0]["ref"].as_str().unwrap().starts_with("b0~"));

    let err = ws.call("create_doc", json!({"path": "drafts/new.md", "markdown": "x"})).unwrap_err();
    assert_eq!(err.code, "already_exists");
    assert_eq!(ws.read("drafts/new.md"), "# New\r\n\r\nBody\r\n");

    let log = ws.log_lines();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0]["tool"], "create_doc");
    assert_eq!(log[0]["client"], "test-client");
    assert_eq!(log[0]["ok"], true);
    assert_eq!(log[1]["ok"], false);
    assert_eq!(log[1]["code"], "already_exists");
}

#[test]
fn new_paths_stay_inside_the_workspace() {
    let ws = Ws::new("sandbox");
    let reject = |path: &str| ws.call("create_doc", json!({"path": path, "markdown": "x"})).unwrap_err().code;
    assert_eq!(reject("../escape.md"), "outside_workspace");
    assert_eq!(reject("notes/../../escape.md"), "outside_workspace");
    assert_eq!(reject(".git/x.md"), "outside_workspace");
    assert_eq!(reject("notes/.hidden/x.md"), "outside_workspace");
    assert_eq!(reject("notes/x.txt"), "unsupported_file");
    assert_eq!(reject("notes/x.md:stream"), "invalid_arguments");
    assert_eq!(reject("notes/x.md."), "invalid_arguments");
    let outside = std::env::temp_dir().join("plume-outside.md");
    assert_eq!(reject(outside.to_str().unwrap()), "outside_workspace");
    assert!(!outside.exists());
    // 不在工作区里登记就什么都不能写
    let none = HeadlessEnv::open(vec![], false);
    let ctx = Ctx::headless(&none, None, None);
    assert_eq!(call("create_doc", &json!({"path": "a.md", "markdown": "x"}), &ctx).unwrap_err().code, "outside_workspace");
}

#[test]
fn edit_doc_preserves_bom_crlf_and_untouched_bytes() {
    let ws = Ws::new("edit");
    fs::write(ws.root.join("notes/week.md"), WEEK).unwrap();
    let plan = ref_for(&ws, "notes/week.md", "Plan.");
    let two = ref_for(&ws, "notes/week.md", "- item two");
    let out = ws
        .call(
            "edit_doc",
            json!({"path": "notes/week.md", "edits": [
                {"op": "replace", "ref": plan, "markdown": "Plan A.\n\nPlan B."},
                {"op": "insert_after", "ref": two, "markdown": "- item three"},
            ]}),
        )
        .unwrap();
    assert_eq!(
        ws.read("notes/week.md"),
        WEEK.replace("- item two\r\n", "- item two\r\n- item three\r\n").replace("Plan.", "Plan A.\r\n\r\nPlan B.")
    );
    assert_eq!(out["saved"], true);
    assert_eq!(out["changed_count"], 3);
    assert_eq!(out["removed_count"], 1);
}

#[test]
fn stale_refs_leave_the_file_untouched() {
    let ws = Ws::new("stale");
    fs::write(ws.root.join("notes/week.md"), WEEK).unwrap();
    let plan = ref_for(&ws, "notes/week.md", "Plan.");
    let intro = ref_for(&ws, "notes/week.md", "Intro paragraph.");
    // 用户在 AI 读完之后改了 Plan.
    let edited = WEEK.replace("Plan.", "Plan (user).");
    fs::write(ws.root.join("notes/week.md"), &edited).unwrap();
    let err = ws
        .call(
            "edit_doc",
            json!({"path": "notes/week.md", "edits": [
                {"op": "replace", "ref": intro, "markdown": "New intro."},
                {"op": "delete", "ref": plan},
            ]}),
        )
        .unwrap_err();
    assert_eq!(err.code, "stale_ref");
    assert!(err.message.contains("Plan (user)."), "{}", err.message);
    assert_eq!(ws.read("notes/week.md"), edited);
}

#[test]
fn replace_text_and_append_doc() {
    let ws = Ws::new("replace");
    fs::write(ws.root.join("notes/week.md"), WEEK).unwrap();
    let out = ws
        .call("replace_text", json!({"path": "notes/week.md", "old_text": "item one", "new_text": "item 1"}))
        .unwrap();
    assert_eq!(out["replaced"], 1);
    assert_eq!(ws.read("notes/week.md"), WEEK.replace("item one", "item 1"));
    let err = ws.call("replace_text", json!({"path": "notes/week.md", "old_text": "item", "new_text": "x"})).unwrap_err();
    assert_eq!(err.code, "ambiguous");
    assert!(err.message.contains("2 times"));

    ws.call("append_doc", json!({"path": "notes/week.md", "markdown": "- item three", "after_heading": "Done"}))
        .unwrap();
    assert_eq!(
        ws.read("notes/week.md"),
        WEEK.replace("item one", "item 1").replace("- item two\r\n", "- item two\r\n\r\n- item three\r\n")
    );
    ws.call("append_doc", json!({"path": "notes/week.md", "markdown": "Footer."})).unwrap();
    assert!(ws.read("notes/week.md").ends_with("Plan.\r\n\r\nFooter.\r\n"));
}

#[test]
fn unchanged_content_is_not_rewritten() {
    let ws = Ws::new("noop");
    fs::write(ws.root.join("notes/a.md"), "Same\n").unwrap();
    let out = ws.call("replace_text", json!({"path": "notes/a.md", "old_text": "Same", "new_text": "Same"})).unwrap();
    assert!(out["note"].as_str().unwrap().contains("nothing was written"));
}

#[test]
fn store_refuses_to_overwrite_a_concurrent_change() {
    let ws = Ws::new("conflict");
    let path = ws.root.join("notes/a.md");
    fs::write(&path, "theirs\n").unwrap();
    let err = store(&path, b"mine\n", b"new\n").unwrap_err();
    assert_eq!(err.code, "conflict");
    assert_eq!(ws.read("notes/a.md"), "theirs\n");
}

#[test]
fn rename_doc_moves_within_the_workspace() {
    let ws = Ws::new("rename");
    fs::write(ws.root.join("notes/a.md"), "A\n").unwrap();
    fs::write(ws.root.join("notes/b.md"), "B\n").unwrap();
    assert_eq!(
        ws.call("rename_doc", json!({"path": "notes/a.md", "new_path": "notes/b.md"})).unwrap_err().code,
        "already_exists"
    );
    let out = ws.call("rename_doc", json!({"path": "notes/a.md", "new_path": "archive/2026/a.md"})).unwrap();
    assert_eq!(out["renamed"], true);
    assert!(!ws.root.join("notes/a.md").exists());
    assert_eq!(ws.read("archive/2026/a.md"), "A\n");
    assert_eq!(
        ws.call("rename_doc", json!({"path": "notes/b.md", "new_path": "../b.md"})).unwrap_err().code,
        "outside_workspace"
    );
    let log = ws.log_lines();
    assert!(log.iter().any(|e| e["tool"] == "rename_doc" && e["ok"] == true && e["new_path"].is_string()));
}

#[test]
fn writes_are_limited_to_md_files() {
    let ws = Ws::new("ext");
    fs::write(ws.root.join("notes/a.txt"), "text\n").unwrap();
    let err = ws.call("replace_text", json!({"path": "notes/a.txt", "old_text": "text", "new_text": "x"})).unwrap_err();
    assert_eq!(err.code, "unsupported_file");
    assert_eq!(ws.call("delete_doc", json!({"path": "notes/a.txt"})).unwrap_err().code, "unsupported_file");
    assert_eq!(ws.read("notes/a.txt"), "text\n");
}

#[test]
fn list_files_and_search_cover_the_workspace() {
    let ws = Ws::new("list");
    fs::write(ws.root.join("notes/week.md"), WEEK).unwrap();
    fs::write(ws.root.join("top.md"), "# Top\n\nNothing here.\n").unwrap();
    fs::write(ws.root.join(".git/secret.md"), "item\n").unwrap();

    let all = ws.call("list_files", json!({})).unwrap();
    let rel: Vec<&str> = all["files"].as_array().unwrap().iter().map(|f| f["relative"].as_str().unwrap()).collect();
    assert_eq!(rel, ["notes/week.md", "top.md"]);
    let only = ws.call("list_files", json!({"glob": "notes/**/*.md"})).unwrap();
    assert_eq!(only["total"], 1);
    let by_name = ws.call("list_files", json!({"glob": "t*.{md,markdown}"})).unwrap();
    assert_eq!(by_name["files"][0]["relative"], "top.md");

    let found = ws.call("search", json!({"query": "item"})).unwrap();
    assert_eq!(found["files"].as_array().unwrap().len(), 1);
    let hits = found["files"][0]["matches"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["line"], 7);
    assert_eq!(hits[0]["ref"], ref_for(&ws, "notes/week.md", "- item one").as_str());
    assert_eq!(found["match_count"], 2);
    let err = ws.call("search", json!({"query": "(", "regex": true})).unwrap_err();
    assert_eq!(err.code, "invalid_arguments");
}

#[test]
fn get_context_reports_headless_mode() {
    let ws = Ws::new("ctx");
    let out = ws.call("get_context", json!({})).unwrap();
    assert_eq!(out["mode"], "headless");
    assert_eq!(out["workspaces"].as_array().unwrap().len(), 1);
    assert!(ws.log_lines().is_empty(), "reads are not logged");
}

#[test]
fn glob_translation() {
    let m = |g: &str, p: &str| glob_matches(&glob_regex(g).unwrap(), g, p);
    assert!(m("*.md", "a/b/c.md"));
    assert!(m("**/*.md", "c.md"));
    assert!(m("a/**/c.md", "a/c.md"));
    assert!(m("a/**/c.md", "a/x/y/c.md"));
    assert!(!m("a/*.md", "a/x/c.md"));
    assert!(m("A/{x,y}.MD", "a/y.md"));
    assert!(!m("a/?.md", "a/xy.md"));
    assert!(glob_regex("{a,b").is_err());
}

#[test]
fn operations_needing_confirmation_are_refused_without_a_window() {
    let mut ws = Ws::new("confirm");
    fs::write(ws.root.join("notes/a.md"), "# A\n").unwrap();
    ws.env.confirm = AgentConfirmLevel::Standard;
    let err = ws.call("delete_doc", json!({"path": "notes/a.md"})).unwrap_err();
    assert_eq!(err.code, "needs_confirmation");
    assert!(ws.root.join("notes/a.md").exists());
    // 不需要确认的照常执行
    assert!(ws.call("append_doc", json!({"path": "notes/a.md", "markdown": "x"})).is_ok());
    ws.env.confirm = AgentConfirmLevel::Cautious;
    assert_eq!(ws.call("rename_doc", json!({"path": "notes/a.md", "new_path": "notes/b.md"})).unwrap_err().code, "needs_confirmation");
    let log = ws.log_lines();
    assert_eq!(log[0]["code"], "needs_confirmation");
    assert_eq!(log[0]["session"], std::process::id());
}

#[test]
fn progress_without_a_window_is_accepted_but_not_shown() {
    let ws = Ws::new("progress");
    let out = ws.call("report_progress", json!({"message": "Step one", "step": 1, "total": 3})).unwrap();
    assert_eq!(out["shown"], false);
    assert_eq!(ws.call("report_progress", json!({"message": "  "})).unwrap_err().code, "invalid_arguments");
    assert!(ws.log_lines().is_empty(), "progress is not a write");
}

#[test]
fn confirm_levels() {
    use AgentConfirmLevel::*;
    assert!(!Relaxed.requires("delete_doc"));
    assert!(Standard.requires("delete_doc") && !Standard.requires("rename_doc"));
    assert!(Cautious.requires("rename_doc") && !Cautious.requires("edit_doc"));
    assert!(Always.requires("create_doc") && Always.requires("append_doc") && !Always.requires("read_doc"));
}

#[test]
fn search_truncation_flag_is_exact_at_limit() {
    let ws = Ws::new("search_trunc");
    fs::write(ws.root.join("notes/a.md"), "needle one\nneedle two\n").unwrap();
    fs::write(ws.root.join("notes/b.md"), "no match here\n").unwrap();

    // 刚好命中 2 行且 limit == 2 时不应误报 truncated
    let exact = ws.call("search", json!({"query": "needle", "limit": 2})).unwrap();
    assert_eq!(exact["match_count"], 2);
    assert_eq!(exact["truncated"], false);

    // limit == 1 时确实还有第 2 行未返回，应报告 truncated
    let cut = ws.call("search", json!({"query": "needle", "limit": 1})).unwrap();
    assert_eq!(cut["match_count"], 1);
    assert_eq!(cut["truncated"], true);
}

#[test]
fn rename_doc_allows_case_only_rename_and_rejects_existing_target() {
    let ws = Ws::new("rename_case");
    fs::write(ws.root.join("notes/alpha.md"), "# A\n").unwrap();
    fs::write(ws.root.join("notes/beta.md"), "# B\n").unwrap();

    // 不允许覆盖另一个已存在的目标文件
    let err = ws
        .call("rename_doc", json!({"path": "notes/alpha.md", "new_path": "notes/beta.md"}))
        .unwrap_err();
    assert_eq!(err.code, "already_exists");

    // 纯大小写重命名应成功（Windows 大小写不敏感文件系统回归）
    let out = ws
        .call("rename_doc", json!({"path": "notes/alpha.md", "new_path": "notes/Alpha.md"}))
        .unwrap();
    assert_eq!(out["renamed"], true);
    let entries: Vec<String> = fs::read_dir(ws.root.join("notes"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.iter().any(|n| n == "Alpha.md"), "expected Alpha.md in {entries:?}");
}
