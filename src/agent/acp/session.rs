//! 一个 ACP 会话：启动适配器进程，按 JSON-RPC 2.0（每行一条）收发消息。
//!
//! 三个线程：读标准输出、写标准输入（界面线程只往队列里放，管道满了也不卡）、收集标准错误的末尾几行。
//! 握手（`initialize` → `session/new` → `session/set_mode`）在读线程里接着走完，界面只看到 [`Event`]。

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};

/// 用的是 ACP v1
const PROTOCOL_VERSION: u64 = 1;
const ID_INITIALIZE: u64 = 1;
const ID_NEW_SESSION: u64 = 2;
const ID_SET_MODE: u64 = 3;
/// 协议规定的“需要登录”
const AUTH_REQUIRED: i64 = -32000;
const METHOD_NOT_FOUND: i64 = -32601;
/// 关掉标准输入后，等适配器自己收尾多久；过了就强行结束
const EXIT_GRACE: Duration = Duration::from_secs(5);
const STDERR_LINES: usize = 12;

/// 会话里开放的 Claude Code 内置工具：只有联网查询和任务清单。命令行和它自己的读写文件工具不在其中，
/// 读写文档只能走 Plume 的 MCP 工具：范围限制在工作区里，读得到还没保存的内容，每处改动都能在正文里审阅和撤销。
/// 用白名单而不是黑名单：以后 Claude Code 新增了会碰文件的工具，也不会悄悄放进来。
const BUILTIN_TOOLS: &[&str] = &["WebFetch", "WebSearch", "TodoWrite", "TaskCreate", "TaskUpdate", "TaskList", "TaskGet"];
/// 会话里 Plume 自己的 MCP 服务名
const PLUME_SERVER: &str = "plume";
/// “每次都先问”的权限模式。用户自己的 Claude Code 可能设成了自动放行，这里不沿用
const MANUAL_MODE: &str = "default";

/// 怎么启动
#[derive(Clone, Debug)]
pub(crate) struct Launch {
    /// 适配器程序
    pub(crate) adapter: PathBuf,
    /// 用户装的 Claude Code
    pub(crate) claude: PathBuf,
    /// Plume 自己（作为 MCP 服务启动）
    pub(crate) plume: PathBuf,
    /// 会话的工作目录
    pub(crate) cwd: PathBuf,
}

/// AI 请求用户允许一个操作
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Permission {
    /// 请求编号，答复时原样带回
    pub(crate) id: Value,
    /// 说明，比如 `Fetch https://example.com`
    pub(crate) title: String,
    /// 允许这一次
    pub(crate) allow: Option<String>,
    /// 拒绝这一次
    pub(crate) reject: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    /// 握手完成，可以发消息了
    Ready,
    /// `session/update` 里的 `update`
    Update(Value),
    Permission(Permission),
    /// AI 撤回了权限请求
    PermissionWithdrawn(Value),
    /// 一轮结束。`error` 是这一轮失败的原因
    TurnEnded { stop: String, error: Option<Failure> },
    /// 会话没能建起来，或适配器退出了；之后不会再有事件
    Closed(Failure),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Failure {
    pub(crate) message: String,
    /// 是因为 Claude Code 没登录
    pub(crate) auth: bool,
}

enum Out {
    Line(Value),
    Close,
}

#[derive(Default)]
struct Shared {
    session_id: Option<String>,
    next_id: u64,
    /// 还没收到答复的 `session/prompt`
    prompts: HashSet<u64>,
}

/// 会话句柄。销毁时关掉适配器
pub(crate) struct Session {
    out: Sender<Out>,
    shared: Arc<Mutex<Shared>>,
    child: Option<Child>,
}

impl Session {
    pub(crate) fn start(launch: &Launch) -> std::io::Result<(Self, UnboundedReceiver<Event>)> {
        let mut cmd = Command::new(&launch.adapter);
        cmd.current_dir(&launch.cwd)
            .env("CLAUDE_CODE_EXECUTABLE", &launch.claude)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn()?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            return Err(std::io::Error::other("the adapter has no pipes"));
        };
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let sink = tail.clone();
        spawn("plume-acp-err", move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()) {
                if let Ok(mut t) = sink.lock() {
                    if t.len() == STDERR_LINES {
                        t.pop_front();
                    }
                    t.push_back(line);
                }
            }
        })?;
        let (mut session, events) = Self::over(stdout, stdin, launch, tail)?;
        session.child = Some(child);
        Ok((session, events))
    }

    /// 在一对读写端上跑协议（测试里用管道代替进程）
    fn over(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        launch: &Launch,
        stderr: Arc<Mutex<VecDeque<String>>>,
    ) -> std::io::Result<(Self, UnboundedReceiver<Event>)> {
        let (out, out_rx) = mpsc::channel();
        let (events, events_rx) = unbounded();
        let shared = Arc::new(Mutex::new(Shared { next_id: 10, ..Shared::default() }));
        spawn("plume-acp-out", move || write_loop(writer, &out_rx))?;
        let _ = out.send(Out::Line(request(
            ID_INITIALIZE,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "plume", "title": "Plume", "version": env!("CARGO_PKG_VERSION") },
            }),
        )));
        let peer = Peer { out: out.clone(), shared: shared.clone(), events, new_session: new_session_params(launch), stderr };
        spawn("plume-acp-in", move || peer.read_loop(reader))?;
        Ok((Self { out, shared, child: None }, events_rx))
    }

    /// 发一条消息。`doc` 是当前打开的文档，作为链接附上
    pub(crate) fn prompt(&self, text: &str, doc: Option<&Path>) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        let Some(session_id) = shared.session_id.clone() else {
            return;
        };
        let id = shared.next_id;
        shared.next_id += 1;
        shared.prompts.insert(id);
        let mut prompt = vec![json!({ "type": "text", "text": text })];
        if let Some(path) = doc {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            prompt.push(json!({ "type": "resource_link", "uri": file_uri(path), "name": name }));
        }
        let _ = self.out.send(Out::Line(request(id, "session/prompt", json!({ "sessionId": session_id, "prompt": prompt }))));
    }

    /// 停下当前这一轮。还没答复的权限请求要由调用方按取消答复（协议要求）
    pub(crate) fn cancel(&self) {
        if let Some(id) = self.shared.lock().ok().and_then(|s| s.session_id.clone()) {
            let _ = self.out.send(Out::Line(json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": id } })));
        }
    }

    /// 答复权限请求；`option` 是选中的选项，`None` 表示取消
    pub(crate) fn answer(&self, id: &Value, option: Option<&str>) {
        let outcome = match option {
            Some(option) => json!({ "outcome": "selected", "optionId": option }),
            None => json!({ "outcome": "cancelled" }),
        };
        let _ = self.out.send(Out::Line(json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } })));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 关掉标准输入，适配器会结束它启动的 Claude Code 再退出；没动静才强行结束
        let _ = self.out.send(Out::Close);
        if let Some(mut child) = self.child.take() {
            let _ = spawn("plume-acp-reap", move || {
                let started = std::time::Instant::now();
                while matches!(child.try_wait(), Ok(None)) {
                    if started.elapsed() > EXIT_GRACE {
                        crate::platform::kill_with_grace(&mut child);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(drop)
}

fn write_loop(mut writer: impl Write, lines: &Receiver<Out>) {
    while let Ok(Out::Line(msg)) = lines.recv() {
        let mut line = msg.to_string();
        line.push('\n');
        if writer.write_all(line.as_bytes()).and_then(|()| writer.flush()).is_err() {
            return;
        }
    }
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn new_session_params(launch: &Launch) -> Value {
    json!({
        "cwd": launch.cwd.to_string_lossy(),
        "mcpServers": [{
            "name": PLUME_SERVER,
            "command": launch.plume.to_string_lossy(),
            "args": ["mcp"],
            "env": [],
        }],
        "_meta": { "claudeCode": { "options": {
            "tools": BUILTIN_TOOLS,
            // Plume 的工具不用 Claude Code 再问一遍：要不要确认由 Plume 的设置决定
            "allowedTools": [format!("mcp__{PLUME_SERVER}")],
            // 只用用户自己的设置，不读文件夹里的 `.claude/`：那里面可以写钩子命令，
            // 打开别人给的文件夹说句话就会执行
            "settingSources": ["user"],
            // 用户另外配置的 MCP 服务也不带进来：它们可能会写文件，改动就绕过了审阅
            "strictMcpConfig": true,
        } } },
    })
}

/// 读线程
struct Peer {
    out: Sender<Out>,
    shared: Arc<Mutex<Shared>>,
    events: UnboundedSender<Event>,
    new_session: Value,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl Peer {
    fn read_loop(self, reader: impl Read) {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // 不是 JSON 的行（有的运行环境会往标准输出打警告）跳过
            let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if let Err(failure) = self.handle(&msg) {
                let _ = self.events.unbounded_send(Event::Closed(failure));
                let _ = self.out.send(Out::Close);
                return;
            }
        }
        // 标准错误由另一个线程读，给它一点时间把最后几行收完
        std::thread::sleep(Duration::from_millis(100));
        let message = self.stderr.lock().map(|t| t.iter().cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default();
        let _ = self.events.unbounded_send(Event::Closed(Failure { message, auth: false }));
    }

    fn send(&self, msg: Value) {
        let _ = self.out.send(Out::Line(msg));
    }

    fn emit(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }

    /// 处理一条消息；返回错误表示会话建不起来
    fn handle(&self, msg: &Value) -> Result<(), Failure> {
        let Some(method) = msg["method"].as_str() else {
            return self.handle_response(msg);
        };
        let params = &msg["params"];
        match (method, msg.get("id")) {
            ("session/update", None) => self.emit(Event::Update(params["update"].clone())),
            ("session/request_permission", Some(id)) => self.emit(Event::Permission(permission(id, params))),
            ("$/cancel_request", None) => self.emit(Event::PermissionWithdrawn(params["requestId"].clone())),
            // 没声明支持的请求（读写文件、终端……）
            (_, Some(id)) => self.send(json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": METHOD_NOT_FOUND, "message": format!("method not found: {method}") },
            })),
            (_, None) => {}
        }
        Ok(())
    }

    fn handle_response(&self, msg: &Value) -> Result<(), Failure> {
        let Some(id) = msg["id"].as_u64() else {
            return Ok(());
        };
        let error = msg.get("error").map(failure);
        let result = &msg["result"];
        if self.shared.lock().is_ok_and(|mut s| s.prompts.remove(&id)) {
            let stop = result["stopReason"].as_str().unwrap_or_default().to_string();
            self.emit(Event::TurnEnded { stop, error });
            return Ok(());
        }
        if let Some(error) = error {
            return Err(error);
        }
        match id {
            ID_INITIALIZE => {
                if result["protocolVersion"].as_u64() != Some(PROTOCOL_VERSION) {
                    return Err(Failure { message: "The adapter speaks another ACP version".into(), auth: false });
                }
                self.send(request(ID_NEW_SESSION, "session/new", self.new_session.clone()));
            }
            ID_NEW_SESSION => {
                let Some(session_id) = result["sessionId"].as_str() else {
                    return Err(Failure { message: "The adapter did not return a session".into(), auth: false });
                };
                if let Ok(mut s) = self.shared.lock() {
                    s.session_id = Some(session_id.to_string());
                }
                self.send(request(ID_SET_MODE, "session/set_mode", json!({ "sessionId": session_id, "modeId": MANUAL_MODE })));
            }
            ID_SET_MODE => self.emit(Event::Ready),
            _ => {}
        }
        Ok(())
    }
}

fn permission(id: &Value, params: &Value) -> Permission {
    let option = |kind: &str| {
        params["options"]
            .as_array()
            .and_then(|o| o.iter().find(|o| o["kind"] == kind))
            .and_then(|o| o["optionId"].as_str())
            .map(str::to_string)
    };
    let call = &params["toolCall"];
    Permission {
        id: id.clone(),
        title: call["title"].as_str().or(call["name"].as_str()).unwrap_or_default().to_string(),
        allow: option("allow_once"),
        reject: option("reject_once"),
    }
}

fn failure(error: &Value) -> Failure {
    let mut message = error["message"].as_str().unwrap_or("Unknown error").to_string();
    if let Some(details) = error["data"]["details"].as_str().filter(|d| !message.contains(d)) {
        message = format!("{message}: {details}");
    }
    Failure { message, auth: error["code"].as_i64() == Some(AUTH_REQUIRED) }
}

/// 本地路径转 `file://` 链接
fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    // `C:/a` → `file:///C:/a`，`/a` → `file:///a`，`//server/share` → `file://server/share`
    let mut out = String::from(if text.starts_with("//") {
        "file:"
    } else if text.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, PipeWriter};

    use futures::StreamExt as _;
    use futures::executor::block_on;

    use super::*;

    fn launch() -> Launch {
        Launch { adapter: "adapter".into(), claude: "claude".into(), plume: "C:/Plume.exe".into(), cwd: "C:/notes".into() }
    }

    /// 扮演适配器的一端
    struct Agent {
        rx: BufReader<PipeReader>,
        tx: PipeWriter,
    }

    impl Agent {
        fn read(&mut self) -> Value {
            let mut line = String::new();
            self.rx.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn send(&mut self, msg: &Value) {
            writeln!(self.tx, "{msg}").unwrap();
        }

        fn handshake(&mut self) {
            let init = self.read();
            assert_eq!(init["method"], "initialize");
            self.send(&json!({"jsonrpc": "2.0", "id": init["id"], "result": {"protocolVersion": 1}}));
            let new = self.read();
            assert_eq!(new["method"], "session/new");
            assert_eq!(new["params"]["mcpServers"][0]["args"], json!(["mcp"]));
            self.send(&json!({"jsonrpc": "2.0", "id": new["id"], "result": {"sessionId": "s1", "modes": {"currentModeId": "auto"}}}));
            let mode = self.read();
            assert_eq!(mode["params"], json!({"sessionId": "s1", "modeId": "default"}));
            self.send(&json!({"jsonrpc": "2.0", "id": mode["id"], "result": {}}));
        }
    }

    fn pair() -> (Session, UnboundedReceiver<Event>, Agent) {
        let (agent_rx, out) = std::io::pipe().unwrap();
        let (input, agent_tx) = std::io::pipe().unwrap();
        let (session, events) = Session::over(input, out, &launch(), Arc::default()).unwrap();
        (session, events, Agent { rx: BufReader::new(agent_rx), tx: agent_tx })
    }

    #[test]
    fn a_turn_with_a_permission_request() {
        let (session, mut events, mut agent) = pair();
        agent.handshake();
        assert_eq!(block_on(events.next()), Some(Event::Ready));

        session.prompt("hi", Some(Path::new(r"C:\notes\周 报.md")));
        let prompt = agent.read();
        assert_eq!(prompt["params"]["sessionId"], "s1");
        assert_eq!(prompt["params"]["prompt"][1]["uri"], "file:///C:/notes/%E5%91%A8%20%E6%8A%A5.md");

        writeln!(agent.tx, "warning: not json").unwrap();
        let update = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "ok"}});
        agent.send(&json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": update}}));
        assert_eq!(block_on(events.next()), Some(Event::Update(update)));

        agent.send(&json!({"jsonrpc": "2.0", "id": 0, "method": "session/request_permission", "params": {
            "toolCall": {"toolCallId": "t", "title": "Fetch https://example.com"},
            "options": [
                {"optionId": "once", "kind": "allow_once"}, {"optionId": "ever", "kind": "allow_always"}, {"optionId": "no", "kind": "reject_once"},
            ],
        }}));
        let Some(Event::Permission(p)) = block_on(events.next()) else { panic!("expected a permission request") };
        assert_eq!((p.allow.as_deref(), p.reject.as_deref()), (Some("once"), Some("no")));
        session.answer(&p.id, p.allow.as_deref());
        assert_eq!(agent.read(), json!({"jsonrpc": "2.0", "id": 0, "result": {"outcome": {"outcome": "selected", "optionId": "once"}}}));

        // 没声明支持的请求要回错误，不能让对方干等
        agent.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "fs/write_text_file", "params": {}}));
        assert_eq!(agent.read()["error"]["code"], METHOD_NOT_FOUND);

        session.cancel();
        assert_eq!(agent.read()["method"], "session/cancel");
        agent.send(&json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "cancelled"}}));
        assert_eq!(block_on(events.next()), Some(Event::TurnEnded { stop: "cancelled".into(), error: None }));

        // 销毁会话就关掉对方的标准输入
        drop(session);
        let mut rest = String::new();
        agent.rx.read_to_string(&mut rest).unwrap();
        assert!(rest.is_empty());
    }

    #[test]
    fn a_missing_login_is_reported_as_such() {
        let (_session, mut events, mut agent) = pair();
        let init = agent.read();
        agent.send(&json!({"jsonrpc": "2.0", "id": init["id"], "result": {"protocolVersion": 1}}));
        let new = agent.read();
        agent.send(&json!({"jsonrpc": "2.0", "id": new["id"], "error": {"code": -32000, "message": "Authentication required"}}));
        assert_eq!(block_on(events.next()), Some(Event::Closed(Failure { message: "Authentication required".into(), auth: true })));
        assert_eq!(block_on(events.next()), None);
    }

    #[test]
    fn an_adapter_that_exits_closes_the_session() {
        let (_session, mut events, agent) = pair();
        drop(agent);
        assert!(matches!(block_on(events.next()), Some(Event::Closed(Failure { auth: false, .. }))));
        assert_eq!(block_on(events.next()), None);
    }

    /// 命令行和读写文件的工具一旦放进来，AI 就绕过了 Plume 的访问范围和审阅
    #[test]
    fn sessions_cannot_touch_files_around_plume() {
        let params = new_session_params(&launch());
        let options = &params["_meta"]["claudeCode"]["options"];
        for tool in ["Bash", "PowerShell", "Read", "Glob", "Grep", "Write", "Edit", "NotebookEdit", "Task", "Agent"] {
            assert!(!options["tools"].as_array().unwrap().contains(&json!(tool)), "{tool}");
        }
        assert_eq!(options["allowedTools"], json!(["mcp__plume"]));
        // 文件夹里的设置可以带钩子命令，用户另配的 MCP 服务可以写文件
        assert_eq!(options["settingSources"], json!(["user"]));
        assert_eq!(options["strictMcpConfig"], json!(true));
    }

    #[test]
    fn file_uris() {
        assert_eq!(file_uri(Path::new(r"\\?\C:\a b.md")), "file:///C:/a%20b.md");
        assert_eq!(file_uri(Path::new(r"\\server\share\a.md")), "file://server/share/a.md");
        assert_eq!(file_uri(Path::new("/home/a.md")), "file:///home/a.md");
    }

    /// 真适配器、真 Claude Code（手动触发，要登录过，会用掉一点额度）：
    /// `PLUME_ACP_ADAPTER=… PLUME_ACP_CLAUDE=… PLUME_ACP_MCP=… PLUME_ACP_CWD=… cargo test acp::session::tests::real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_adapter_edits_through_plume() {
        let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("set {name}")));
        let launch = Launch { adapter: var("PLUME_ACP_ADAPTER"), claude: var("PLUME_ACP_CLAUDE"), plume: var("PLUME_ACP_MCP"), cwd: var("PLUME_ACP_CWD") };
        let (session, mut events) = Session::start(&launch).unwrap();
        let mut chat = crate::agent::acp::transcript::Transcript::default();
        let ask = "Append the line `- done` to the end of todo.md, then reply with one short sentence.";
        block_on(async {
            while let Some(event) = events.next().await {
                match event {
                    Event::Ready => session.prompt(ask, None),
                    Event::Update(u) => chat.apply(&u),
                    Event::Permission(p) => session.answer(&p.id, p.allow.as_deref()),
                    Event::PermissionWithdrawn(_) => {}
                    Event::TurnEnded { stop, error } => {
                        assert_eq!((stop.as_str(), error), ("end_turn", None));
                        return;
                    }
                    Event::Closed(f) => panic!("{f:?}"),
                }
            }
        });
        println!("{:#?}", chat.entries);
    }
}
