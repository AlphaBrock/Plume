//! Windows 单实例命名管道 IPC：
//! 当 Plume 已经在运行时，用户在资源管理器双击 `.md` 或通过右键菜单「使用 Plume 打开」另一篇文档，
//! 新进程会把待打开的路径通过每用户命名管道发给已有实例（在新标签页打开并置前窗口），随后安静退出。

use std::path::PathBuf;
use std::thread;

use futures::channel::mpsc;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE,
    FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::core::HSTRING;

const PIPE_BUFFER: u32 = 16 * 1024;
const MAX_PAYLOAD: usize = 256 * 1024;

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn pipe_name() -> String {
    let raw_user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    pipe_name_for(&raw_user)
}

/// 用户名里的特殊字符和非 ASCII 字符写成编码，同一台电脑上不同用户的管道才不会重名
fn pipe_name_for(user: &str) -> String {
    let mut name = String::from(r"\\.\pipe\Plume.SingleInstance.");
    for c in user.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else {
            name.push_str(&format!("_{:x}", c as u32));
        }
    }
    name
}

/// 尝试将待打开路径（可为空，仅唤醒窗口）发送给正在运行的 Plume 实例。
/// 返回 `true` 表示已有实例接收成功，调用方可以直接退出。
pub fn try_forward_to_existing(paths: &[PathBuf]) -> bool {
    let name = HSTRING::from(pipe_name());
    let payload = serde_json::to_vec(
        &paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| b"[]".to_vec());

    for attempt in 0..2 {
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
                let guard = HandleGuard(h);
                let mut written = 0u32;
                let ok = unsafe { WriteFile(guard.0, Some(&payload), Some(&mut written), None) }
                    .is_ok();
                let _ = unsafe { FlushFileBuffers(guard.0) };
                return ok;
            }
            _ => {
                if attempt == 0 && unsafe { GetLastError() } == ERROR_PIPE_BUSY {
                    let _ = unsafe { WaitNamedPipeW(&name, 800) };
                    continue;
                }
                return false;
            }
        }
    }
    false
}

/// 启动后台命名管道监听线程，接收来自后续实例的打开路径请求。
pub fn spawn_listener() -> mpsc::UnboundedReceiver<Vec<PathBuf>> {
    let (tx, rx) = mpsc::unbounded();
    let name_str = pipe_name();
    thread::spawn(move || {
        let name = HSTRING::from(name_str);
        let Some(security) = super::user_only_security() else {
            return;
        };
        let attrs = security.security_attributes();
        // 在循环外创建并持续复用命名管道实例，消除每次连接后销毁/重建之间的空窗期（避免并发打开误报 FILE_NOT_FOUND）；
        // 附加仅当前用户 DACL、`FILE_FLAG_FIRST_PIPE_INSTANCE` 与 `PIPE_REJECT_REMOTE_CLIENTS` 防止同机/远端劫持
        let pipe = unsafe {
            CreateNamedPipeW(
                &name,
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                8,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                Some(&attrs),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return;
        }
        let guard = HandleGuard(pipe);
        loop {
            let connected = unsafe { ConnectNamedPipe(guard.0, None) }.is_ok()
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            if !connected {
                let _ = unsafe { DisconnectNamedPipe(guard.0) };
                continue;
            }

            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let mut read = 0u32;
                let res = unsafe { ReadFile(guard.0, Some(&mut chunk), Some(&mut read), None) };
                if res.is_ok() && read > 0 {
                    let take = (read as usize).min(MAX_PAYLOAD.saturating_sub(buf.len()));
                    buf.extend_from_slice(&chunk[..take]);
                    if buf.len() >= MAX_PAYLOAD {
                        break;
                    }
                } else {
                    if unsafe { GetLastError() } != ERROR_BROKEN_PIPE {
                        break;
                    }
                    break;
                }
            }
            let _ = unsafe { DisconnectNamedPipe(guard.0) };

            if let Ok(strings) = serde_json::from_slice::<Vec<String>>(&buf) {
                let paths: Vec<PathBuf> = strings.into_iter().map(PathBuf::from).collect();
                if tx.unbounded_send(paths).is_err() {
                    break;
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_do_not_share_a_pipe() {
        assert_eq!(pipe_name_for("Jack"), r"\\.\pipe\Plume.SingleInstance.Jack");
        assert_ne!(pipe_name_for("张三"), pipe_name_for("李四"));
        assert!(pipe_name_for("张 三").is_ascii());
    }
}
