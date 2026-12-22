//! 新旧进程交接：把标签页和窗口状态写成快照，通过一次性命名管道等待新进程就绪。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::storage;

/// 单个打开标签页的完整内存态快照（含尚未保存的编辑内容）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HandoffTabSnapshot {
    pub file_path: Option<String>,
    pub content: String,
    pub dirty: bool,
    pub bom: bool,
    pub crlf: bool,
    /// 原文件的编码（旧版本的快照没有这项，按 UTF-8）
    #[serde(default)]
    pub encoding: crate::storage::fileio::TextEncoding,
    pub cursor_block: usize,
    pub cursor_offset: usize,
    pub scroll_y: f32,
    pub source_mode: bool,
    /// 未命名标签的恢复槽位 ID：新进程沿用它，之后保存或放弃时才能删掉旧进程写下的那份恢复文件
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untitled_id: Option<String>,
}

/// 窗口外框与最大化状态快照，保证热切换后新窗口原地无缝衔接。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HandoffWindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

/// 进程热切换交接快照（写入 `%APPDATA%/Plume/hot-handoff-<pid>.json`，新进程读完立即删除）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HotHandoffSnapshot {
    pub schema_version: u32,
    pub from_version: String,
    pub to_version: String,
    pub tabs: Vec<HandoffTabSnapshot>,
    pub active_tab: usize,
    pub show_home: bool,
    pub home_settings_open: bool,
    pub settings_page: String,
    pub sidebar_open: bool,
    pub sidebar_files_tab: bool,
    pub folder_root: Option<String>,
    pub window: Option<HandoffWindowGeometry>,
}

impl HotHandoffSnapshot {
    pub const CURRENT_SCHEMA: u32 = 1;
}

/// 写入一次性热交接快照文件（`%APPDATA%/Plume/hot-handoff-<pid>.json`）。
pub fn save_handoff_snapshot(snapshot: &HotHandoffSnapshot) -> Result<PathBuf, String> {
    let dir = storage::data_dir().ok_or_else(|| "cannot resolve Plume data directory".to_string())?;
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!("hot-handoff-{}.json", std::process::id()));
    let tmp = dir.join(format!("hot-handoff-{}.tmp", std::process::id()));
    let json = serde_json::to_vec(snapshot).map_err(|e| e.to_string())?;
    fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// 读取热交接快照并立即删除临时文件，防止残留敏感草稿。
/// 仅允许读取并删除位于 Plume 数据目录内且名为 `hot-handoff-*.json` 的真实文件，防止借 `--hot-handoff` 删除任意文件。
pub fn load_and_remove_handoff_snapshot(path: &Path) -> Option<HotHandoffSnapshot> {
    let allowed_dir = storage::data_dir()?;
    load_and_remove_handoff_snapshot_in_dir(path, &allowed_dir)
}

fn load_and_remove_handoff_snapshot_in_dir(path: &Path, allowed_dir: &Path) -> Option<HotHandoffSnapshot> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let canon_dir = fs::canonicalize(allowed_dir).ok()?;
    let canon_file = fs::canonicalize(path).ok()?;
    if canon_file.parent() != Some(canon_dir.as_path()) {
        return None;
    }
    let name = canon_file.file_name()?.to_str()?;
    if !name.starts_with("hot-handoff-") || !name.ends_with(".json") {
        return None;
    }
    let bytes = fs::read(&canon_file).ok()?;
    let snap: HotHandoffSnapshot = serde_json::from_slice(&bytes).ok()?;
    let _ = fs::remove_file(&canon_file);
    (snap.schema_version == HotHandoffSnapshot::CURRENT_SCHEMA).then_some(snap)
}

pub fn generate_handoff_token() -> String {
    #[cfg(windows)]
    if let Some(rand_hex) = crate::platform::random_token_hex(16) {
        return format!("{}-{rand_hex}", std::process::id());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{}-{:x}", std::process::id(), nanos)
}

pub fn spawn_hot_handoff_process(
    exe: &Path,
    snapshot_path: &Path,
    token: &str,
) -> Result<std::process::Child, String> {
    std::process::Command::new(exe)
        .arg("--hot-handoff")
        .arg(snapshot_path)
        .arg("--handoff-token")
        .arg(token)
        .spawn()
        .map_err(|e| format!("failed to launch updated Plume: {e}"))
}

#[cfg(windows)]
fn handoff_pipe_name(token: &str) -> String {
    let raw_user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let safe_user: String = raw_user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let safe_token: String = token
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    format!(r"\\.\pipe\Plume.HotHandoff.{safe_user}.{safe_token}")
}

/// 一次性命名管道握手监听器：`start` 确认管道创建完毕后才返回（无需盲等 sleep），
/// 析构时若未收到就绪信号则自动唤醒并回收监听线程。
#[cfg(windows)]
pub struct HandoffListener {
    pipe_name: String,
    ready_rx: Option<std::sync::mpsc::Receiver<bool>>,
    finished: bool,
}

#[cfg(windows)]
impl HandoffListener {
    pub fn start(token: &str) -> Result<Self, String> {
        use std::sync::mpsc;
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE,
        };
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, ReadFile,
        };
        use windows::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
        };
        use windows::core::HSTRING;

        let name_str = handoff_pipe_name(token);
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let (created_tx, created_rx) = mpsc::channel::<bool>();
        let name_for_thread = name_str.clone();

        std::thread::spawn(move || {
            let Some(security) = crate::platform::user_only_security() else {
                let _ = created_tx.send(false);
                let _ = ready_tx.send(false);
                return;
            };
            let attrs = security.security_attributes();
            let name = HSTRING::from(name_for_thread);
            let pipe = unsafe {
                CreateNamedPipeW(
                    &name,
                    PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    256,
                    256,
                    0,
                    Some(&attrs),
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                let _ = created_tx.send(false);
                let _ = ready_tx.send(false);
                return;
            }
            let _ = created_tx.send(true);
            let connected = unsafe { ConnectNamedPipe(pipe, None) }.is_ok()
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            let mut ok = false;
            if connected {
                let mut buf = [0u8; 32];
                let mut read = 0u32;
                if unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut read), None) }.is_ok() {
                    ok = &buf[..read as usize] == b"READY";
                }
                let _ = unsafe { DisconnectNamedPipe(pipe) };
            }
            unsafe {
                let _ = CloseHandle(pipe);
            }
            let _ = ready_tx.send(ok);
        });

        if created_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            return Err("failed to create hot-handoff named pipe".into());
        }
        Ok(Self {
            pipe_name: name_str,
            ready_rx: Some(ready_rx),
            finished: false,
        })
    }

    pub fn wait(mut self, timeout: Duration) -> bool {
        let ok = self
            .ready_rx
            .take()
            .and_then(|rx| rx.recv_timeout(timeout).ok())
            .unwrap_or(false);
        self.finished = ok;
        if !ok {
            let _ = send_handoff_message(&self.pipe_name, b"ABORT");
            self.finished = true;
        }
        ok
    }

    pub fn abort(mut self) {
        if !self.finished {
            let _ = send_handoff_message(&self.pipe_name, b"ABORT");
            self.finished = true;
        }
    }
}

#[cfg(windows)]
impl Drop for HandoffListener {
    fn drop(&mut self) {
        if !self.finished {
            let _ = send_handoff_message(&self.pipe_name, b"ABORT");
            self.finished = true;
        }
    }
}

#[cfg(windows)]
fn send_handoff_message(pipe_name: &str, payload: &[u8]) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY, GetLastError, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
        FlushFileBuffers, OPEN_EXISTING, WriteFile,
    };
    use windows::Win32::System::Pipes::WaitNamedPipeW;
    use windows::core::HSTRING;

    let name = HSTRING::from(pipe_name);
    for attempt in 0..8 {
        let handle = unsafe {
            CreateFileW(
                &name,
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match handle {
            Ok(h) if h != INVALID_HANDLE_VALUE => {
                let mut written = 0u32;
                let ok = unsafe { WriteFile(h, Some(payload), Some(&mut written), None) }.is_ok();
                let _ = unsafe { FlushFileBuffers(h) };
                unsafe {
                    let _ = CloseHandle(h);
                }
                return ok;
            }
            _ => {
                if attempt < 7 && unsafe { GetLastError() } == ERROR_PIPE_BUSY {
                    let _ = unsafe { WaitNamedPipeW(&name, 250) };
                } else {
                    std::thread::sleep(Duration::from_millis(60));
                }
            }
        }
    }
    false
}

/// 由热更新启动的新版本实例调用：窗口创建并完成状态恢复后，通知旧进程可以安全退出。
#[cfg(windows)]
pub fn signal_handoff_ready(token: &str) -> bool {
    send_handoff_message(&handoff_pipe_name(token), b"READY")
}

#[cfg(not(windows))]
pub struct HandoffListener;

#[cfg(not(windows))]
impl HandoffListener {
    pub fn start(_token: &str) -> Result<Self, String> {
        Err("hot handoff is only supported on Windows".into())
    }

    pub fn wait(self, _timeout: Duration) -> bool {
        false
    }

    pub fn abort(self) {}
}

#[cfg(not(windows))]
pub fn signal_handoff_ready(_token: &str) -> bool {
    false
}
