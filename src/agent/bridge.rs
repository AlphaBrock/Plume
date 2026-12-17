//! `Plume.exe mcp`：MCP 客户端（Codex、Claude Code、Antigravity…）通过标准输入输出启动的桥接进程。
//!
//! 不创建窗口、不初始化 GPUI、不注册单实例监听、不清理热更新留下的 `.old`（见设计文档 3.3 / 8.3）。
//! 有 Plume 窗口时通过命名管道转给窗口执行（[`super::live`]），没有时走无界面模式（[`super::headless`]）直接读写磁盘。标准输出只写 JSON-RPC 消息，诊断信息写标准错误。

use std::io::{BufRead, Write};

use super::headless::HeadlessEnv;
use super::live::LiveRouter;
use super::protocol::Server;
use super::{activity, paths};
use crate::storage;

/// 允许访问的工作区是用户在 Plume 里登记过的工作区（主页侧栏的工作区列表）
fn headless_env() -> HeadlessEnv {
    let prefs = storage::load_prefs();
    HeadlessEnv {
        roots: paths::canonical_roots(prefs.workspaces.iter()),
        new_file_crlf: prefs.default_line_ending == storage::DefaultLineEnding::Crlf,
        enabled: prefs.agent_enabled,
        confirm: prefs.agent_confirm,
    }
}

/// 跑到标准输入关闭为止，返回进程退出码
pub fn run_stdio(_args: &[String]) -> i32 {
    let mut server = Server::new(Box::new(headless_env), activity::default_dir());
    // 有 Plume 窗口在运行时转给它执行（写进已打开的标签、可撤销），没有时走无界面模式
    if let Some(data_dir) = storage::data_dir() {
        let mut router = LiveRouter::new(&data_dir);
        server = server.with_router(Box::new(move |tool, args, client| {
            router.set_client(client);
            router.route(tool, args)
        }));
    }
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
