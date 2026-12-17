//! 桥接进程这一侧的实例发现与路由（设计文档 8.1 / 8.2）：有 Plume 窗口在运行时，工具调用转给它执行，
//! 修改直接进编辑器、可撤销；一个窗口都没有时返回 `None`，由调用方走无界面模式。
//!
//! 每次调用都重新看一遍发现目录，Plume 在会话中途启动或退出对 AI 透明；连接保持复用。

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::discovery::{self, Instance};
use super::pipe::{self, PROTOCOL, STATUS_TOOL};
use super::tools::ToolError;

struct Conn {
    reader: BufReader<File>,
    writer: File,
}

/// 窗口在 `__status` 里报告的状态
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Status {
    pub(crate) workspace_root: Option<PathBuf>,
    pub(crate) open_files: Vec<PathBuf>,
    pub(crate) active: bool,
    pub(crate) last_active_ms: u64,
}

impl Status {
    fn from_json(v: &Value) -> Self {
        Self {
            workspace_root: v["workspace_root"].as_str().map(PathBuf::from),
            open_files: v["open_files"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(PathBuf::from).collect())
                .unwrap_or_default(),
            active: v["active"].as_bool().unwrap_or(false),
            last_active_ms: v["last_active_ms"].as_u64().unwrap_or(0),
        }
    }
}

enum ConnectError {
    /// 进程不在了或管道不存在：删掉登记
    Gone,
    /// 协议版本不一致（窗口被热更新成了别的版本）
    Mismatch(String),
    Other,
}

pub(crate) struct LiveRouter {
    dir: PathBuf,
    client: Option<String>,
    conns: HashMap<u32, Conn>,
    next_id: u64,
}

impl LiveRouter {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self { dir: discovery::instances_dir(data_dir), client: None, conns: HashMap::new(), next_id: 1 }
    }

    pub(crate) fn set_client(&mut self, client: Option<&str>) {
        if self.client.as_deref() != client {
            self.client = client.map(str::to_string);
            // 新名字要在 hello 里重新报一次
            self.conns.clear();
        }
    }

    /// 把工具调用交给合适的窗口执行。没有窗口时返回 `None`。
    pub(crate) fn route(&mut self, tool: &str, args: &Value) -> Option<Result<Value, ToolError>> {
        let instances = discovery::list(&self.dir);
        if instances.is_empty() {
            self.conns.clear();
            return None;
        }
        let mut mismatch: Option<String> = None;
        let mut candidates: Vec<(u32, Status)> = Vec::new();
        for inst in &instances {
            if inst.protocol != PROTOCOL {
                if discovery::pid_alive(inst.pid) {
                    mismatch = Some(inst.version.clone());
                } else {
                    discovery::remove(&self.dir, inst.pid);
                }
                continue;
            }
            if !self.conns.contains_key(&inst.pid) {
                match connect(inst, self.client.as_deref()) {
                    Ok(conn) => {
                        self.conns.insert(inst.pid, conn);
                    }
                    Err(ConnectError::Gone) => {
                        if !discovery::pid_alive(inst.pid) {
                            discovery::remove(&self.dir, inst.pid);
                        }
                        continue;
                    }
                    Err(ConnectError::Mismatch(version)) => {
                        mismatch = Some(version);
                        continue;
                    }
                    Err(ConnectError::Other) => continue,
                }
            }
            match self.call_on(inst.pid, STATUS_TOOL, &json!({})) {
                Ok(Ok(status)) => candidates.push((inst.pid, Status::from_json(&status))),
                _ => {
                    self.conns.remove(&inst.pid);
                }
            }
        }
        // 已经不在列表里的连接丢掉
        self.conns.retain(|pid, _| instances.iter().any(|i| i.pid == *pid));
        if candidates.is_empty() {
            return mismatch.map(|version| {
                Err(ToolError::new(
                    "protocol_mismatch",
                    format!(
                        "Plume was updated to {version} while this MCP server kept running. Restart the Plume MCP server in your AI tool (for example `/mcp` in Claude Code) and try again."
                    ),
                ))
            });
        }
        let pid = choose(&candidates, target_path(tool, args).as_deref());
        Some(match self.call_on(pid, tool, args) {
            Ok(result) => result,
            Err(_) => {
                self.conns.remove(&pid);
                Err(ToolError::new(
                    "unavailable",
                    "The connection to the Plume window was lost during the call; it may or may not have been applied. Read the document again before retrying.",
                ))
            }
        })
    }

    fn call_on(&mut self, pid: u32, tool: &str, args: &Value) -> std::io::Result<Result<Value, ToolError>> {
        let conn = self
            .conns
            .get_mut(&pid)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?;
        let id = self.next_id;
        self.next_id += 1;
        pipe::write_message(&mut conn.writer, &json!({ "type": "call", "id": id, "tool": tool, "args": args }))?;
        loop {
            let Some(msg) = pipe::read_message(&mut conn.reader)? else {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            };
            if msg["type"] == "result" && msg["id"] == id {
                return Ok(pipe::parse_result(&msg));
            }
        }
    }
}

fn connect(inst: &Instance, client: Option<&str>) -> Result<Conn, ConnectError> {
    let mut attempts = 0;
    let file = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&inst.pipe) {
            Ok(f) => break f,
            // ERROR_PIPE_BUSY：服务端正在准备下一个实例
            Err(e) if e.raw_os_error() == Some(231) && attempts < 40 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(ConnectError::Gone),
            Err(_) => return Err(ConnectError::Other),
        }
    };
    let mut writer = file.try_clone().map_err(|_| ConnectError::Other)?;
    let mut reader = BufReader::new(file);
    pipe::write_message(
        &mut writer,
        &json!({ "type": "hello", "token": inst.token, "protocol": PROTOCOL, "client": client, "session": std::process::id() }),
    )
    .map_err(|_| ConnectError::Other)?;
    match pipe::read_message(&mut reader) {
        Ok(Some(msg)) if msg["type"] == "welcome" => Ok(Conn { reader, writer }),
        Ok(Some(msg)) if msg["code"] == "protocol_mismatch" => Err(ConnectError::Mismatch(inst.version.clone())),
        _ => Err(ConnectError::Other),
    }
}

/// 工具调用针对哪个文件（用来选实例）
fn target_path(tool: &str, args: &Value) -> Option<String> {
    match tool {
        "get_context" | "list_files" | "search" => None,
        _ => args["path"].as_str().map(str::to_string),
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn starts_with_ci(path: &Path, root: &Path) -> bool {
    let p = path.to_string_lossy().to_lowercase();
    let r = root.to_string_lossy().to_lowercase();
    let r = r.trim_end_matches(['\\', '/']);
    p == r || p.strip_prefix(r).is_some_and(|rest| rest.starts_with(['\\', '/']))
}

/// 选实例（设计文档 8.2）：打开了这个文件的 → 工作区包含它的（最深的）→ 最近获得焦点的
pub(crate) fn choose(candidates: &[(u32, Status)], path: Option<&str>) -> u32 {
    if let Some(arg) = path {
        let given = Path::new(arg);
        let full_for = |status: &Status| -> Option<PathBuf> {
            if given.is_absolute() {
                Some(std::fs::canonicalize(given).map_or_else(|_| given.to_path_buf(), |p| PathBuf::from(super::paths::display(&p))))
            } else {
                status.workspace_root.as_ref().map(|r| r.join(given))
            }
        };
        if let Some((pid, _)) = candidates.iter().find(|(_, s)| {
            full_for(s).is_some_and(|full| s.open_files.iter().any(|f| same(f, &full)))
                || (!given.is_absolute() && s.open_files.iter().any(|f| f.ends_with(given)))
        }) {
            return *pid;
        }
        let deepest = candidates
            .iter()
            .filter_map(|(pid, s)| {
                let root = s.workspace_root.as_ref()?;
                let full = full_for(s)?;
                let inside = starts_with_ci(&full, root) && (given.is_absolute() || full.exists());
                inside.then(|| (root.components().count(), *pid))
            })
            .max();
        if let Some((_, pid)) = deepest {
            return pid;
        }
    }
    candidates
        .iter()
        .max_by_key(|(_, s)| (s.active, s.last_active_ms))
        .map_or(candidates[0].0, |(pid, _)| *pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(root: &str, open: &[&str], active: bool, last: u64) -> Status {
        Status {
            workspace_root: (!root.is_empty()).then(|| PathBuf::from(root)),
            open_files: open.iter().map(PathBuf::from).collect(),
            active,
            last_active_ms: last,
        }
    }

    #[test]
    fn routing_prefers_open_file_then_deepest_root_then_focus() {
        let c = vec![
            (1, status(r"C:\notes", &[], false, 50)),
            (2, status(r"C:\notes\work", &[r"C:\other\x.md"], false, 10)),
            (3, status("", &[], true, 5)),
        ];
        assert_eq!(choose(&c, Some(r"C:\other\x.md")), 2, "the instance with the file open");
        assert_eq!(choose(&c, Some(r"C:\Other\X.md")), 2, "case-insensitive");
        assert_eq!(choose(&c, Some(r"C:\notes\work\new.md")), 2, "deepest workspace");
        assert_eq!(choose(&c, Some(r"C:\notes\a.md")), 1);
        assert_eq!(choose(&c, Some(r"D:\elsewhere.md")), 3, "otherwise the focused window");
        assert_eq!(choose(&c, None), 3);
        let c = vec![(1, status("", &[], false, 50)), (2, status("", &[], false, 90))];
        assert_eq!(choose(&c, None), 2, "most recently focused");
    }

    #[test]
    fn prefix_match_respects_path_boundaries() {
        assert!(starts_with_ci(Path::new(r"C:\Notes\a.md"), Path::new(r"c:\notes")));
        assert!(!starts_with_ci(Path::new(r"C:\notes2\a.md"), Path::new(r"C:\notes")));
    }
}
