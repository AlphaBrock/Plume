//! 设置页“一键接入”：把 Plume 写进各 AI 客户端的 MCP 配置（设计文档第 10 节）。
//!
//! 只合并 `plume` 这一项，其余配置原样保留；改文件前先备份成 `<文件名>.plume-backup`。
//! 配置位置按 2026-12 各家文档核对：
//! - Claude Code：`claude mcp add --scope user plume -- <exe> mcp`（配置在 `~/.claude.json`）；
//! - Codex：`~/.codex/config.toml` 的 `[mcp_servers.plume]`；
//! - Antigravity：`~/.gemini/config/mcp_config.json`（旧版 IDE 用 `~/.gemini/antigravity/mcp_config.json`，已有旧文件且没有新文件时写旧的）；
//! - Claude Desktop：MSIX 安装版读 `%LOCALAPPDATA%\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming\Claude\`，否则 `%APPDATA%\Claude\`。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

/// 支持一键接入的客户端
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Client {
    ClaudeCode,
    Codex,
    Antigravity,
    ClaudeDesktop,
}

impl Client {
    pub(crate) const ALL: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::Antigravity, Self::ClaudeDesktop];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::ClaudeDesktop => "Claude Desktop",
        }
    }
}

/// 一个客户端现在的状态
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// 没检测到这个客户端
    NotFound,
    /// 装了，还没接入
    NotConfigured,
    /// 接入了，指向的就是当前这个 Plume.exe
    Configured,
    /// 接入了，但指向别的 Plume.exe（比如旧的安装位置）
    OtherExe(String),
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// 客户端的配置文件（Claude Code 是它自己的 `~/.claude.json`，只读来判断状态）
pub(crate) fn config_path(client: Client) -> Option<PathBuf> {
    match client {
        Client::ClaudeCode => home().map(|h| h.join(".claude.json")),
        Client::Codex => home().map(|h| h.join(".codex").join("config.toml")),
        Client::Antigravity => {
            let gemini = home()?.join(".gemini");
            let current = gemini.join("config").join("mcp_config.json");
            let legacy = gemini.join("antigravity").join("mcp_config.json");
            Some(if !current.exists() && legacy.exists() { legacy } else { current })
        }
        Client::ClaudeDesktop => {
            let msix = env_dir("LOCALAPPDATA")
                .map(|d| d.join("Packages").join("Claude_pzs8sxrjxfjjc").join("LocalCache").join("Roaming").join("Claude"));
            match msix.filter(|d| d.is_dir()) {
                Some(dir) => Some(dir.join("claude_desktop_config.json")),
                None => env_dir("APPDATA").map(|d| d.join("Claude").join("claude_desktop_config.json")),
            }
        }
    }
}

/// 找 `claude` 命令：PATH 里的 claude.exe / claude.cmd，或官方安装脚本放的 `~/.local/bin/claude.exe`
pub(crate) fn claude_cli() -> Option<PathBuf> {
    let from_path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).flat_map(|dir| {
        ["claude.exe", "claude.cmd"].into_iter().map(move |name| dir.join(name))
    });
    from_path
        .chain(home().map(|h| h.join(".local").join("bin").join("claude.exe")))
        .find(|p| p.is_file())
}

/// 客户端装没装（看它的配置目录或命令在不在）
fn installed(client: Client) -> bool {
    match client {
        Client::ClaudeCode => claude_cli().is_some(),
        Client::Codex => home().is_some_and(|h| h.join(".codex").is_dir()),
        Client::Antigravity => home().is_some_and(|h| h.join(".gemini").is_dir()),
        Client::ClaudeDesktop => config_path(client).and_then(|p| p.parent().map(Path::is_dir)).unwrap_or(false),
    }
}

pub(crate) fn status(client: Client, exe: &Path) -> Status {
    let configured = config_path(client)
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|text| match client {
            Client::Codex => codex_command(&text),
            _ => json_command(&text),
        });
    match configured {
        Some(cmd) if same_exe(&cmd, exe) => Status::Configured,
        Some(cmd) => Status::OtherExe(cmd),
        None if installed(client) => Status::NotConfigured,
        None => Status::NotFound,
    }
}

fn same_exe(cmd: &str, exe: &Path) -> bool {
    let cmd = Path::new(cmd.trim());
    crate::storage::sidebar::same_path(cmd, exe)
        || fs::canonicalize(cmd).ok().zip(fs::canonicalize(exe).ok()).is_some_and(|(a, b)| a == b)
}

/// 一键接入。成功时返回改了哪个文件（Claude Code 返回 `None`）
pub(crate) fn install(client: Client, exe: &Path) -> Result<Option<PathBuf>, String> {
    let exe_str = exe.to_string_lossy().into_owned();
    match client {
        Client::ClaudeCode => {
            let cli = claude_cli().ok_or("The `claude` command was not found")?;
            // 先删掉旧的 plume 项（可能指向别的位置），没有也不要紧
            let _ = run_hidden(&cli, &["mcp", "remove", "--scope", "user", "plume"]);
            run_hidden(&cli, &["mcp", "add", "--scope", "user", "plume", "--", &exe_str, "mcp"])?;
            Ok(None)
        }
        Client::Codex => {
            let path = config_path(client).ok_or("The home folder was not found")?;
            let old = read_or_empty(&path)?;
            write_with_backup(&path, &old, &merge_codex_toml(&old, &exe_str))?;
            Ok(Some(path))
        }
        Client::Antigravity | Client::ClaudeDesktop => {
            let path = config_path(client).ok_or("The configuration folder was not found")?;
            let old = read_or_empty(&path)?;
            write_with_backup(&path, &old, &merge_mcp_json(&old, &exe_str)?)?;
            Ok(Some(path))
        }
    }
}

/// 通用的配置片段（给其他客户端手动粘贴）
pub(crate) fn snippet(exe: &Path) -> String {
    let value = json!({ "mcpServers": { "plume": { "command": exe.to_string_lossy(), "args": ["mcp"] } } });
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

fn read_or_empty(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("Cannot read {}: {e}", path.display())),
    }
}

fn write_with_backup(path: &Path, old: &str, new: &str) -> Result<(), String> {
    if old == new {
        return Ok(());
    }
    if path.exists() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".plume-backup");
        fs::copy(path, PathBuf::from(backup)).map_err(|e| format!("Cannot back up {}: {e}", path.display()))?;
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    }
    crate::storage::fileio::write_atomic(path, new.as_bytes()).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

#[cfg(windows)]
fn run_hidden(program: &Path, args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // claude.cmd 要经 cmd 启动
    let mut cmd = if program.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd")) {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg(program);
        c
    } else {
        std::process::Command::new(program)
    };
    let out = cmd
        .args(args)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Cannot run {}: {e}", program.display()))?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr);
        let msg = if msg.trim().is_empty() { String::from_utf8_lossy(&out.stdout) } else { msg };
        Err(msg.trim().to_string())
    }
}

#[cfg(not(windows))]
fn run_hidden(_program: &Path, _args: &[&str]) -> Result<(), String> {
    Err("Only supported on Windows".into())
}

// ---------- JSON 配置（Antigravity、Claude Desktop，以及读 Claude Code 的 ~/.claude.json） ----------

/// 合并 `mcpServers.plume`；文件为空时新建。不是合法 JSON 时报错、不动文件
pub(crate) fn merge_mcp_json(existing: &str, exe: &str) -> Result<String, String> {
    let mut root = if existing.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str::<Value>(existing).map_err(|e| format!("The configuration file is not valid JSON ({e}); it was not changed"))?
    };
    let obj = root.as_object_mut().ok_or("The configuration file is not a JSON object; it was not changed")?;
    let servers = obj.entry("mcpServers").or_insert_with(|| Value::Object(Map::new()));
    let servers = servers.as_object_mut().ok_or("`mcpServers` is not an object; the file was not changed")?;
    servers.insert("plume".into(), json!({ "command": exe, "args": ["mcp"] }));
    let mut text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    text.push('\n');
    Ok(text)
}

/// 配置里 plume 项的命令
pub(crate) fn json_command(text: &str) -> Option<String> {
    let root: Value = serde_json::from_str(text).ok()?;
    root["mcpServers"]["plume"]["command"].as_str().map(str::to_string)
}

// ---------- Codex 的 config.toml（没有 TOML 库，按行处理，只动 [mcp_servers.plume] 这一节） ----------

fn is_plume_header(line: &str) -> bool {
    let t = line.trim();
    t == "[mcp_servers.plume]" || t == "[mcp_servers.\"plume\"]"
}

fn is_plume_subtable(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("[mcp_servers.plume.") || t.starts_with("[mcp_servers.\"plume\".")
}

fn is_header(line: &str) -> bool {
    line.trim_start().starts_with('[')
}

fn toml_string(s: &str) -> String {
    if s.contains('\'') || s.contains('\n') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        // 字面量字符串：Windows 路径里的反斜杠不用转义
        format!("'{s}'")
    }
}

pub(crate) fn merge_codex_toml(existing: &str, exe: &str) -> String {
    let block = format!("[mcp_servers.plume]\ncommand = {}\nargs = [\"mcp\"]\n", toml_string(exe));
    let lines: Vec<&str> = existing.lines().collect();
    let Some(start) = lines.iter().position(|l| is_plume_header(l)) else {
        let mut out = existing.to_string();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
        }
        out.push_str(&block);
        return out;
    };
    // 这一节（连同它的子表，如 [mcp_servers.plume.env]）到下一个别的表头为止
    let mut end = start + 1;
    while end < lines.len() && !(is_header(lines[end]) && !is_plume_subtable(lines[end])) {
        end += 1;
    }
    // 节尾的空行留给下一节
    let mut body_end = end;
    while body_end > start + 1 && lines[body_end - 1].trim().is_empty() {
        body_end -= 1;
    }
    let mut out: Vec<String> = lines[..start].iter().map(|l| (*l).to_string()).collect();
    out.extend(block.lines().map(str::to_string));
    out.extend(lines[body_end..].iter().map(|l| (*l).to_string()));
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// `[mcp_servers.plume]` 里的 command
pub(crate) fn codex_command(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| is_plume_header(l))?;
    lines[start + 1..].iter().take_while(|l| !is_header(l)).find_map(|l| {
        let (key, value) = l.split_once('=')?;
        if key.trim() != "command" {
            return None;
        }
        let v = value.trim();
        if let Some(inner) = v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
            Some(inner.to_string())
        } else {
            let inner = v.strip_prefix('"')?.strip_suffix('"')?;
            Some(inner.replace("\\\\", "\\").replace("\\\"", "\""))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Program Files\Plume\Plume.exe";

    #[test]
    fn json_merge_keeps_other_servers_and_order() {
        let old = r#"{"theme": "dark", "mcpServers": {"git": {"command": "git-mcp"}, "plume": {"command": "old.exe"}}}"#;
        let new = merge_mcp_json(old, EXE).unwrap();
        let v: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["git"]["command"], "git-mcp");
        assert_eq!(json_command(&new).as_deref(), Some(EXE));
        assert!(new.find("theme").unwrap() < new.find("mcpServers").unwrap(), "key order is kept");
        assert_eq!(json_command(&merge_mcp_json("", EXE).unwrap()).as_deref(), Some(EXE));
        assert!(merge_mcp_json("{oops", EXE).is_err());
        assert!(merge_mcp_json("[1]", EXE).is_err());
    }

    #[test]
    fn toml_merge_appends_or_replaces_only_the_plume_table() {
        let old = "model = \"gpt-5\"\n\n[mcp_servers.git]\ncommand = \"git-mcp\"\n";
        let added = merge_codex_toml(old, EXE);
        assert!(added.starts_with(old));
        assert_eq!(codex_command(&added).as_deref(), Some(EXE));
        assert!(added.contains("command = 'C:\\Program Files\\Plume\\Plume.exe'"));

        let with_old = "[mcp_servers.plume]\ncommand = \"D:\\\\old\\\\Plume.exe\"\nargs = [\"mcp\"]\n\n[mcp_servers.plume.env]\nX = \"1\"\n\n[other]\nk = 1\n";
        assert_eq!(codex_command(with_old).as_deref(), Some(r"D:\old\Plume.exe"));
        let replaced = merge_codex_toml(with_old, EXE);
        assert_eq!(codex_command(&replaced).as_deref(), Some(EXE));
        assert!(!replaced.contains("old"));
        assert!(!replaced.contains("X = "));
        assert!(replaced.contains("\n\n[other]\nk = 1\n"));
        assert_eq!(merge_codex_toml(&replaced, EXE), replaced, "running it again changes nothing");
        assert_eq!(codex_command(&merge_codex_toml("", "C:\\it's\\Plume.exe")).as_deref(), Some("C:\\it's\\Plume.exe"));
    }
}
