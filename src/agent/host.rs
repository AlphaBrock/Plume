//! Plume 窗口进程里的命名管道服务端：`Plume.exe mcp` 桥接进程连上来，把工具调用转进窗口执行（设计文档 8.1 / 8.4 / 9.1）。
//!
//! - 管道 `\\.\pipe\Plume.Agent.<user>.<pid>` 用显式安全描述符，只允许当前用户 SID 访问，并拒绝远程客户端；
//! - 每个进程启动时生成 32 字节随机 token，只写在内存和本用户的发现文件里，连接时先校验；
//! - 每个连接一个线程，读到调用就通过通道交给 UI 线程（见 `workspace::open`），等结果写回。

use std::fs::File;
use std::io::BufReader;
use std::os::windows::io::FromRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::channel::mpsc;
use serde_json::{Value, json};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PWSTR};

use super::discovery::{self, Instance};
use super::pipe::{self, PROTOCOL};
use super::tools::ToolError;

const PIPE_BUFFER: u32 = 64 * 1024;

/// 一次工具调用：在 UI 线程执行完后把结果发回 `reply`
pub struct AgentRequest {
    pub tool: String,
    pub args: Value,
    /// 客户端名字（`clientInfo.name`），显示在顶栏状态里
    pub client: Option<String>,
    /// 会话编号（桥接进程的 pid），活动页按它分组
    pub session: Option<u32>,
    pub reply: std::sync::mpsc::Sender<Result<Value, ToolError>>,
}

/// 服务端句柄：销毁时删掉发现文件（进程被强杀留下的由桥接进程和下次启动清理）
pub struct AgentHost {
    discovery_file: PathBuf,
}

impl Drop for AgentHost {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.discovery_file);
    }
}

/// 本进程登记的发现文件。退出时异步任务不一定来得及析构 [`AgentHost`]，由 [`shutdown`] 直接删
static REGISTERED: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 进程退出前调用：删掉发现文件，桥接进程不再连过来
pub fn shutdown() {
    if let Some(path) = REGISTERED.lock().ok().and_then(|mut g| g.take()) {
        let _ = std::fs::remove_file(path);
    }
}

struct SendHandle(HANDLE);
// 管道句柄只是一个内核对象编号，可以交给别的线程使用
unsafe impl Send for SendHandle {}

/// 进程生命周期内一直有效的安全描述符（只给当前用户授权）
struct Security(PSECURITY_DESCRIPTOR);
unsafe impl Send for Security {}
unsafe impl Sync for Security {}

/// 启动服务端。窗口和工作区实体就绪之后调用（设计文档 8.4 第 3 条）。失败时返回 `None`，AI 工具照样走无界面模式。
pub fn start(data_dir: &Path) -> Option<(AgentHost, mpsc::UnboundedReceiver<AgentRequest>)> {
    let pid = std::process::id();
    let name = pipe_name(pid);
    let token = random_token()?;
    let security = Arc::new(user_only_security()?);
    let first = create_instance(&name, &security, true)?;

    let dir = discovery::instances_dir(data_dir);
    discovery::prune(&dir);
    let instance = Instance {
        pid,
        pipe: name.clone(),
        token: token.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol: PROTOCOL,
        started_ms: super::activity::now_ms(),
    };
    let discovery_file = match discovery::register(&dir, &instance) {
        Ok(path) => path,
        Err(_) => {
            unsafe {
                let _ = CloseHandle(first);
            }
            return None;
        }
    };

    if let Ok(mut g) = REGISTERED.lock() {
        *g = Some(discovery_file.clone());
    }
    let (tx, rx) = mpsc::unbounded();
    let first = SendHandle(first);
    std::thread::Builder::new()
        .name("plume-agent-host".into())
        .spawn(move || listen(first, &name, &security, &token, &tx))
        .ok()?;
    Some((AgentHost { discovery_file }, rx))
}

fn pipe_name(pid: u32) -> String {
    let user: String = std::env::var("USERNAME")
        .unwrap_or_else(|_| "user".into())
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!(r"\\.\pipe\Plume.Agent.{user}.{pid}")
}

fn random_token() -> Option<String> {
    let mut bytes = [0u8; 32];
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    status.is_ok().then(|| bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 当前用户的 SID 字符串
fn current_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // u64 对齐，TOKEN_USER 里有指针
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let got = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len);
        let _ = CloseHandle(token);
        got.ok()?;
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        out
    }
}

/// `D:P(A;;GA;;;<当前用户>)`：受保护的 DACL，只有当前用户有完全访问权限
fn user_only_security() -> Option<Security> {
    let sid = current_user_sid()?;
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None) }.ok()?;
    Some(Security(sd))
}

fn create_instance(name: &str, security: &Security, first: bool) -> Option<HANDLE> {
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0.0,
        bInheritHandle: false.into(),
    };
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        // 防止别的进程抢先用同名管道冒充 Plume
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let handle = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(name),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER,
            PIPE_BUFFER,
            0,
            Some(&attrs),
        )
    };
    (handle != INVALID_HANDLE_VALUE && !handle.is_invalid()).then_some(handle)
}

fn listen(first: SendHandle, name: &str, security: &Security, token: &str, tx: &mpsc::UnboundedSender<AgentRequest>) {
    let mut handle = first.0;
    loop {
        let connected = unsafe { ConnectNamedPipe(handle, None) }.is_ok()
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if connected {
            let conn = SendHandle(handle);
            let token = token.to_string();
            let tx = tx.clone();
            let _ = std::thread::Builder::new()
                .name("plume-agent-conn".into())
                .spawn(move || {
                    let conn = conn;
                    // 交给 File 管理：线程结束时关闭句柄
                    let file = unsafe { File::from_raw_handle(conn.0.0) };
                    serve(file, &token, &tx);
                });
        } else {
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
        if tx.is_closed() {
            return;
        }
        // 下一个实例；建不出来（资源紧张）就稍后再试
        handle = loop {
            if let Some(h) = create_instance(name, security, false) {
                break h;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            if tx.is_closed() {
                return;
            }
        };
    }
}

fn serve(file: File, token: &str, tx: &mpsc::UnboundedSender<AgentRequest>) {
    let Ok(read_half) = file.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut writer = file;
    let Ok(Some(hello)) = pipe::read_message(&mut reader) else {
        return;
    };
    let reject = |writer: &mut File, code: &str, message: &str| {
        let _ = pipe::write_message(writer, &json!({ "type": "error", "code": code, "message": message }));
    };
    if hello["type"] != "hello" || hello["token"].as_str() != Some(token) {
        reject(&mut writer, "denied", "invalid token");
        return;
    }
    if hello["protocol"].as_u64() != Some(PROTOCOL) {
        reject(
            &mut writer,
            "protocol_mismatch",
            &format!("Plume {} speaks protocol {PROTOCOL}", env!("CARGO_PKG_VERSION")),
        );
        return;
    }
    let client = hello["client"].as_str().map(str::to_string);
    let session = hello["session"].as_u64().and_then(|s| u32::try_from(s).ok());
    if pipe::write_message(
        &mut writer,
        &json!({ "type": "welcome", "version": env!("CARGO_PKG_VERSION"), "protocol": PROTOCOL }),
    )
    .is_err()
    {
        return;
    }
    while let Ok(Some(msg)) = pipe::read_message(&mut reader) {
        if msg["type"] != "call" {
            continue;
        }
        let id = msg["id"].clone();
        let tool = msg["tool"].as_str().unwrap_or_default().to_string();
        let args = msg.get("args").cloned().unwrap_or_else(|| json!({}));
        let (reply, result_rx) = std::sync::mpsc::channel();
        let request = AgentRequest { tool, args, client: client.clone(), session, reply };
        let result = if tx.unbounded_send(request).is_ok() {
            result_rx
                .recv()
                .unwrap_or_else(|_| Err(ToolError::new("unavailable", "The Plume window closed while handling the call")))
        } else {
            Err(ToolError::new("unavailable", "The Plume window is closing"))
        };
        if pipe::write_message(&mut writer, &pipe::result_message(&id, &result)).is_err() {
            break;
        }
    }
    // 连接断开：告诉窗口这个会话结束了（活动页把“进行中”改成“已结束”）
    let (reply, _) = std::sync::mpsc::channel();
    let _ = tx.unbounded_send(AgentRequest {
        tool: pipe::SESSION_END_TOOL.into(),
        args: json!({}),
        client,
        session,
        reply,
    });
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use futures::StreamExt as _;
    use serde_json::json;

    use super::*;
    use crate::agent::live::LiveRouter;

    fn raw_hello(pipe_path: &str, hello: Value) -> Value {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(pipe_path).unwrap();
        let mut writer = file.try_clone().unwrap();
        let mut reader = BufReader::new(file);
        pipe::write_message(&mut writer, &hello).unwrap();
        pipe::read_message(&mut reader).unwrap().unwrap()
    }

    /// 真管道、真发现文件：桥接一侧的路由经由服务端把调用交给“UI 线程”（这里是测试线程）
    #[test]
    fn bridge_routes_calls_through_the_pipe() {
        let data = std::env::temp_dir().join(format!("plume-host-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let (host, mut rx) = start(&data).expect("pipe server starts");
        let ui = std::thread::spawn(move || {
            futures::executor::block_on(async {
                while let Some(req) = rx.next().await {
                    let res = match req.tool.as_str() {
                        pipe::STATUS_TOOL => Ok(json!({"workspace_root": null, "open_files": [], "active": true, "last_active_ms": 1})),
                        "echo" => Ok(json!({"args": req.args, "client": req.client})),
                        "big" => Ok(json!({"s": "x".repeat(3 * 1024 * 1024)})),
                        _ => Err(ToolError::new("stale_ref", "changed")),
                    };
                    let _ = req.reply.send(res);
                }
            });
        });

        let mut router = LiveRouter::new(&data);
        router.set_client(Some("tester"));
        let out = router.route("echo", &json!({"x": 1})).expect("a window is running").unwrap();
        assert_eq!(out, json!({"args": {"x": 1}, "client": "tester"}));
        assert_eq!(router.route("edit_doc", &json!({"path": "a.md"})).unwrap().unwrap_err().code, "stale_ref");
        let big = router.route("big", &json!({})).unwrap().unwrap();
        assert_eq!(big["s"].as_str().unwrap().len(), 3 * 1024 * 1024);
        // 换了客户端名会重新连接
        router.set_client(Some("other"));
        assert_eq!(router.route("echo", &json!({})).unwrap().unwrap()["client"], "other");

        let inst = discovery::list(&discovery::instances_dir(&data)).remove(0);
        let denied = raw_hello(&inst.pipe, json!({"type": "hello", "token": "wrong", "protocol": PROTOCOL}));
        assert_eq!(denied["code"], "denied");
        let old = raw_hello(&inst.pipe, json!({"type": "hello", "token": inst.token, "protocol": PROTOCOL + 1}));
        assert_eq!(old["code"], "protocol_mismatch");

        // 发现文件里的协议号对不上（被热更新成别的版本）：明确报错，不悄悄改走无界面模式
        let dir = discovery::instances_dir(&data);
        discovery::register(&dir, &Instance { protocol: PROTOCOL + 1, version: "9.9.9".into(), ..inst.clone() }).unwrap();
        let mut fresh = LiveRouter::new(&data);
        let err = fresh.route("echo", &json!({})).unwrap().unwrap_err();
        assert_eq!(err.code, "protocol_mismatch");
        assert!(err.message.contains("9.9.9"));
        discovery::register(&dir, &inst).unwrap();

        // 窗口退出：发现文件删除，桥接改走无界面模式
        drop(host);
        assert!(discovery::list(&dir).is_empty());
        assert!(router.route("echo", &json!({})).is_none());
        drop(router);
        drop(fresh);
        let _ = ui;
        let _ = std::fs::remove_dir_all(&data);
    }
}
