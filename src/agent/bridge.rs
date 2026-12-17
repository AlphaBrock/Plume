//! `Plume.exe mcp`：MCP 客户端（Codex、Claude Code、Antigravity…）通过标准输入输出启动的桥接进程。
//!
//! 不创建窗口、不初始化 GPUI、不注册单实例监听、不清理热更新留下的 `.old`（见设计文档 3.3 / 8.3）。
//! 现阶段（M0）只有无界面模式：直接读磁盘。标准输出只写 JSON-RPC 消息，诊断信息写标准错误。

use std::io::{BufRead, Write};
use std::path::PathBuf;

use super::paths;
use super::protocol::Server;
use crate::storage;

/// 允许访问的工作区：用户在 Plume 里登记过的工作区（主页侧栏的工作区列表）
fn registered_workspaces() -> Vec<PathBuf> {
    let prefs = storage::load_prefs();
    paths::canonical_roots(prefs.workspaces.iter())
}

/// 跑到标准输入关闭为止，返回进程退出码
pub fn run_stdio(_args: &[String]) -> i32 {
    let mut server = Server::new(Box::new(registered_workspaces));
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match input.read_until(b'\n', &mut buf) {
            Ok(0) => return 0,
            Ok(_) => {}
            Err(err) => {
                eprintln!("plume mcp: failed to read stdin: {err}");
                return 1;
            }
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(line) {
            // 回复里的换行都已经被 JSON 转义，一条消息正好一行
            if writeln!(output, "{reply}").and_then(|()| output.flush()).is_err() {
                return 1;
            }
        }
    }
}
