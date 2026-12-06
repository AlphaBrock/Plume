//! 方案 A：状态无损无缝热切换（Live Handoff Hot-Update）核心引擎。
//!
//! 工作流：
//! 1. 解析 GitHub Releases 最新版本及可热更新的独立 `Plume.exe` / `.sha256` 资产；
//! 2. 后台流式下载新二进制并执行 PE 头部与纯 Rust SHA-256 完整性校验；
//! 3. 将当前所有打开标签页（含未保存正文、光标、滚动、窗口几何与界面状态）写入临时 `HotHandoffSnapshot`；
//! 4. 利用 NTFS 允许重命名运行中 exe 的特性执行原子换壳（`Plume.exe` → `Plume.exe.old`，写入新 `Plume.exe`）；
//! 5. 拉起新版本 `Plume.exe --hot-handoff <snapshot> --handoff-token <token>` 并监听一次性命名管道等待 `READY`；
//! 6. 收到 `READY` 后旧进程静默退出；若超时或启动失败，`SwapGuard` 自动将 `.old` 原子回滚，旧进程毫发无损继续运行。

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::storage;

pub const GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/AlphaBrock/Plume/releases/latest";
pub const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/AlphaBrock/Plume/releases";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseUpdateInfo {
    pub version: String,
    pub html_url: String,
    pub exe_asset_url: Option<String>,
    pub exe_asset_name: Option<String>,
    pub sha256_asset_url: Option<String>,
    pub expected_size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseCheckOutcome {
    UpToDate,
    Available(ReleaseUpdateInfo),
    Failed(String),
}

/// 单个打开标签页的完整内存态快照（含尚未保存的编辑内容）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HandoffTabSnapshot {
    pub file_path: Option<String>,
    pub content: String,
    pub dirty: bool,
    pub bom: bool,
    pub crlf: bool,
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

/// 比较三段语义化版本号（允许带 `v` / `V` 前缀及 `-beta` 等后缀，主版本段按数值比较）。
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_semver(a)?.cmp(&parse_semver(b)?))
}

#[derive(Deserialize)]
struct GitHubAssetPayload {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAssetPayload>,
}

fn is_hot_updatable_exe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".exe") {
        return false;
    }
    if lower.contains("setup") || lower.contains("installer") || lower.contains("uninstall") {
        return false;
    }
    lower == "plume.exe" || lower.starts_with("plume")
}

fn is_exact_sha256_asset_name(name: &str, exe_name: Option<&str>) -> bool {
    let Some(exe) = exe_name else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let exe_lower = exe.to_ascii_lowercase();
    lower == format!("{exe_lower}.sha256") || lower == format!("{exe_lower}.sha256.txt")
}

fn is_manifest_sha256_asset_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "sha256sums" | "sha256sums.txt" | "checksums.txt" | "sha256.txt"
    )
}

/// 解析 GitHub Releases API 响应，自动识别是否有支持一键热更新的独立 `Plume.exe` 及 `.sha256` 校验资产。
pub fn parse_github_release(
    status: u16,
    body: &[u8],
    current_version: &str,
) -> ReleaseCheckOutcome {
    if status == 404 {
        return ReleaseCheckOutcome::UpToDate;
    }
    if !(200..300).contains(&status) {
        return ReleaseCheckOutcome::Failed(format!("HTTP {status}"));
    }
    let payload: GitHubReleasePayload = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => return ReleaseCheckOutcome::Failed(e.to_string()),
    };
    let remote = payload.tag_name.trim().trim_start_matches(['v', 'V']);
    match compare_semver(remote, current_version) {
        Some(Ordering::Greater) => {
            let exe_asset = payload
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("Plume.exe"))
                .or_else(|| {
                    payload
                        .assets
                        .iter()
                        .find(|a| is_hot_updatable_exe_name(&a.name))
                });
            let exe_name = exe_asset.map(|a| a.name.clone());
            // 优先精确匹配 `<exe>.sha256`（避免字母序靠前的 `Plume-Setup-*.exe.sha256` 抢占），再回退到通用清单文件
            let sha256_asset = payload
                .assets
                .iter()
                .find(|a| is_exact_sha256_asset_name(&a.name, exe_name.as_deref()))
                .or_else(|| {
                    payload
                        .assets
                        .iter()
                        .find(|a| is_manifest_sha256_asset_name(&a.name))
                });

            ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
                version: remote.to_string(),
                html_url: payload
                    .html_url
                    .filter(|u| !u.trim().is_empty())
                    .unwrap_or_else(|| GITHUB_RELEASES_PAGE_URL.to_string()),
                exe_asset_url: exe_asset.map(|a| a.browser_download_url.clone()),
                exe_asset_name: exe_name,
                sha256_asset_url: sha256_asset.map(|a| a.browser_download_url.clone()),
                expected_size: exe_asset.and_then(|a| a.size),
            })
        }
        Some(Ordering::Equal | Ordering::Less) => ReleaseCheckOutcome::UpToDate,
        None => ReleaseCheckOutcome::Failed("invalid release tag".into()),
    }
}

/// 纯 Rust FIPS 180-4 SHA-256（零额外依赖），返回 64 位小写十六进制摘要。
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// 从 `sha256sum` 文本或裸 64 位十六进制串中提取目标文件的期望 SHA-256 摘要。
pub fn parse_sha256_text(text: &str, filename: Option<&str>) -> Option<String> {
    let is_hex64 = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut bare_fallback = None;
    let mut any_named_line = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        if !is_hex64(hash) {
            continue;
        }
        let hash_lower = hash.to_ascii_lowercase();
        if let Some(rest) = parts.next() {
            any_named_line = true;
            if let Some(target) = filename {
                let clean_name = rest.trim_start_matches('*');
                let base = Path::new(clean_name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(clean_name);
                if base.eq_ignore_ascii_case(target) {
                    return Some(hash_lower);
                }
            } else if bare_fallback.is_none() {
                bare_fallback = Some(hash_lower);
            }
        } else if bare_fallback.is_none() {
            bare_fallback = Some(hash_lower);
        }
    }
    // 若清单里列了文件名但未命中目标文件名，绝不误用其他文件的哈希
    if filename.is_some() && any_named_line {
        None
    } else {
        bare_fallback
    }
}

/// 校验下载到的 Windows PE 二进制头部（`MZ`）及可选的 SHA-256 摘要。
pub fn verify_downloaded_binary(
    bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    if bytes.len() < 1024 || &bytes[..2] != b"MZ" {
        return Err("downloaded file is not a valid Windows executable".into());
    }
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(bytes);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!("SHA-256 mismatch (expected {expected}, got {actual})"));
        }
    }
    Ok(())
}

/// 启动时自动清理上一次热更新遗留的 `Plume.exe.old` 备份文件。
pub fn cleanup_stale_old_binary() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = backup_path_for(&exe);
    if old.exists() {
        let _ = fs::remove_file(&old);
    }
}

pub fn backup_path_for(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

pub fn staging_path_for(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(format!(".new.{}", std::process::id()));
    PathBuf::from(os)
}

/// 原子二进制替换守护：若新进程启动或管道握手失败，Drop/rollback 自动将 `.old` 还原为原可执行文件。
pub struct SwapGuard {
    current_exe: PathBuf,
    backup_exe: PathBuf,
    committed: bool,
}

impl SwapGuard {
    /// 将正在运行的 `current_exe` 重命名为 `current_exe.old`，并把已校验好的 `staged_new_exe` 原子就位。
    pub fn swap(current_exe: &Path, staged_new_exe: &Path) -> Result<Self, String> {
        let backup_exe = backup_path_for(current_exe);
        if backup_exe.exists() {
            let _ = fs::remove_file(&backup_exe);
        }
        fs::rename(current_exe, &backup_exe)
            .map_err(|e| format!("failed to move current binary aside (permission denied?): {e}"))?;
        if let Err(err) = fs::rename(staged_new_exe, current_exe) {
            // 就位失败立即回滚
            let _ = fs::rename(&backup_exe, current_exe);
            return Err(format!("failed to place updated binary: {err}"));
        }
        Ok(Self {
            current_exe: current_exe.to_path_buf(),
            backup_exe,
            committed: false,
        })
    }

    pub fn commit(&mut self) {
        self.committed = true;
    }

    pub fn rollback(&mut self) {
        if self.committed {
            return;
        }
        self.committed = true;
        if self.backup_exe.exists() {
            // Windows 上正在运行的新 exe 无法直接 remove_file，但 NTFS 允许重命名挪走后再还原旧版
            if fs::remove_file(&self.current_exe).is_err() && self.current_exe.exists() {
                let mut broken = self.current_exe.as_os_str().to_os_string();
                broken.push(format!(".failed.{}", std::process::id()));
                let broken_path = PathBuf::from(broken);
                let _ = fs::remove_file(&broken_path);
                let _ = fs::rename(&self.current_exe, &broken_path);
            }
            let _ = fs::rename(&self.backup_exe, &self.current_exe);
        }
    }
}

impl Drop for SwapGuard {
    fn drop(&mut self) {
        if !self.committed {
            self.rollback();
        }
    }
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
pub fn load_and_remove_handoff_snapshot(path: &Path) -> Option<HotHandoffSnapshot> {
    let bytes = fs::read(path).ok()?;
    let _ = fs::remove_file(path);
    let snap: HotHandoffSnapshot = serde_json::from_slice(&bytes).ok()?;
    (snap.schema_version == HotHandoffSnapshot::CURRENT_SCHEMA).then_some(snap)
}

pub fn generate_handoff_token() -> String {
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

/// 启动一次性命名管道握手监听（在后台线程阻塞等待新版本窗口就绪信号 `READY`，带硬超时保护）。
#[cfg(windows)]
pub fn wait_for_handoff_ready(token: &str, timeout: Duration) -> bool {
    use std::sync::mpsc;
    use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_INBOUND, ReadFile};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::core::HSTRING;

    let name_str = handoff_pipe_name(token);
    let (ready_tx, ready_rx) = mpsc::channel::<bool>();
    let (created_tx, created_rx) = mpsc::channel::<bool>();
    let name_for_thread = name_str.clone();

    std::thread::spawn(move || {
        let name = HSTRING::from(name_for_thread);
        let pipe = unsafe {
            CreateNamedPipeW(
                &name,
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                256,
                256,
                0,
                None,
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
        return false;
    }
    match ready_rx.recv_timeout(timeout) {
        Ok(true) => true,
        _ => {
            // 唤醒卡在 ConnectNamedPipe 的监听线程，使其干净退出释放管道句柄
            let _ = send_handoff_message(&name_str, b"ABORT");
            false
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
pub fn wait_for_handoff_ready(_token: &str, _timeout: Duration) -> bool {
    false
}

#[cfg(not(windows))]
pub fn signal_handoff_ready(_token: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn parse_sha256_extracts_matching_asset_or_bare_digest() {
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let other = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let multi = format!("{other}  Plume-Setup-v0.4.0.exe\n{digest}  *Plume.exe\n");
        assert_eq!(
            parse_sha256_text(&multi, Some("Plume.exe")).as_deref(),
            Some(digest)
        );
        assert_eq!(
            parse_sha256_text(&digest.to_ascii_uppercase(), Some("Plume.exe")).as_deref(),
            Some(digest)
        );
    }

    #[test]
    fn release_parser_selects_direct_exe_and_sha256_assets_over_installer() {
        let json = br#"{
          "tag_name": "v0.4.0",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0",
          "assets": [
            {"name": "Plume-Setup-v0.4.0-x64.exe", "browser_download_url": "https://example.com/setup.exe", "size": 9000000},
            {"name": "Plume.exe", "browser_download_url": "https://example.com/Plume.exe", "size": 8500000},
            {"name": "Plume.exe.sha256", "browser_download_url": "https://example.com/Plume.exe.sha256", "size": 76}
          ]
        }"#;
        let out = parse_github_release(200, json, "0.3.1");
        assert_eq!(
            out,
            ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
                version: "0.4.0".into(),
                html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0".into(),
                exe_asset_url: Some("https://example.com/Plume.exe".into()),
                exe_asset_name: Some("Plume.exe".into()),
                sha256_asset_url: Some("https://example.com/Plume.exe.sha256".into()),
                expected_size: Some(8500000),
            })
        );

        // 若某版本仅发布了 Setup 安装器，不误识别为直接热更新 exe，平滑退化为下载页
        let setup_only = br#"{
          "tag_name": "v0.4.0",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0",
          "assets": [
            {"name": "Plume-Setup-v0.4.0-x64.exe", "browser_download_url": "https://example.com/setup.exe"}
          ]
        }"#;
        let out2 = parse_github_release(200, setup_only, "0.3.1");
        match out2 {
            ReleaseCheckOutcome::Available(info) => {
                assert!(info.exe_asset_url.is_none());
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn atomic_swap_guard_swaps_and_rolls_back_cleanly() {
        let dir = std::env::temp_dir().join(format!("plume-swap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("Plume.exe");
        let staged = dir.join("Plume.exe.new");
        fs::write(&cur, b"MZ-old-binary").unwrap();
        fs::write(&staged, b"MZ-new-binary").unwrap();

        {
            let guard = SwapGuard::swap(&cur, &staged).unwrap();
            assert_eq!(fs::read(&cur).unwrap(), b"MZ-new-binary");
            assert_eq!(fs::read(backup_path_for(&cur)).unwrap(), b"MZ-old-binary");
            // 未 commit 离开作用域 → 自动回滚
            drop(guard);
        }
        assert_eq!(fs::read(&cur).unwrap(), b"MZ-old-binary");
        assert!(!backup_path_for(&cur).exists());

        // commit 后保留新二进制
        fs::write(&staged, b"MZ-v2-binary").unwrap();
        {
            let mut guard = SwapGuard::swap(&cur, &staged).unwrap();
            guard.commit();
        }
        assert_eq!(fs::read(&cur).unwrap(), b"MZ-v2-binary");
        assert_eq!(fs::read(backup_path_for(&cur)).unwrap(), b"MZ-old-binary");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_snapshot_roundtrips_unsaved_tabs_and_removes_file() {
        let snap = HotHandoffSnapshot {
            schema_version: HotHandoffSnapshot::CURRENT_SCHEMA,
            from_version: "0.3.1".into(),
            to_version: "0.4.0".into(),
            tabs: vec![
                HandoffTabSnapshot {
                    file_path: Some("C:/notes/a.md".into()),
                    content: "# Unsaved draft\n\nhello[^1]\n\n[^1]: note".into(),
                    dirty: true,
                    bom: false,
                    crlf: true,
                    cursor_block: 1,
                    cursor_offset: 5,
                    scroll_y: -120.5,
                    source_mode: false,
                    untitled_id: None,
                },
                HandoffTabSnapshot {
                    file_path: None,
                    content: "Scratch pad".into(),
                    dirty: true,
                    bom: false,
                    crlf: false,
                    cursor_block: 0,
                    cursor_offset: 4,
                    scroll_y: 0.0,
                    source_mode: true,
                    untitled_id: None,
                },
            ],
            active_tab: 0,
            show_home: false,
            home_settings_open: false,
            settings_page: "about".into(),
            sidebar_open: true,
            sidebar_files_tab: true,
            folder_root: Some("C:/notes".into()),
            window: Some(HandoffWindowGeometry {
                x: 100.0,
                y: 80.0,
                width: 1360.0,
                height: 880.0,
                maximized: false,
            }),
        };
        let path = save_handoff_snapshot(&snap).expect("save snapshot");
        assert!(path.exists());
        let loaded = load_and_remove_handoff_snapshot(&path).expect("load snapshot");
        assert_eq!(loaded, snap);
        assert!(!path.exists(), "snapshot must be removed immediately after load");
    }

    #[test]
    fn sha256_asset_selection_prefers_exact_exe_hash_and_rejects_mismatched_file() {
        let body = serde_json::json!({
            "tag_name": "v1.0.0",
            "html_url": "https://example.com/releases/v1.0.0",
            "body": "notes",
            "assets": [
                {
                    "name": "Plume-Setup-v1.0.0.exe",
                    "browser_download_url": "https://example.com/Plume-Setup-v1.0.0.exe",
                    "size": 1000
                },
                {
                    "name": "Plume-Setup-v1.0.0.exe.sha256",
                    "browser_download_url": "https://example.com/Plume-Setup-v1.0.0.exe.sha256",
                    "size": 80
                },
                {
                    "name": "Plume.exe",
                    "browser_download_url": "https://example.com/Plume.exe",
                    "size": 900
                },
                {
                    "name": "Plume.exe.sha256",
                    "browser_download_url": "https://example.com/Plume.exe.sha256",
                    "size": 80
                }
            ]
        })
        .to_string();
        let ReleaseCheckOutcome::Available(info) =
            parse_github_release(200, body.as_bytes(), "0.4.1")
        else {
            panic!("expected Available");
        };
        assert_eq!(info.exe_asset_name.as_deref(), Some("Plume.exe"));
        assert_eq!(
            info.sha256_asset_url.as_deref(),
            Some("https://example.com/Plume.exe.sha256"),
            "must never select installer's .sha256 for portable Plume.exe"
        );

        let other_only = format!("{}  Plume-Setup-v1.0.0.exe\n", "a".repeat(64));
        assert_eq!(
            parse_sha256_text(&other_only, Some("Plume.exe")),
            None,
            "must not fall back to another file's hash"
        );
        let bare_hash = format!("{}\n", "b".repeat(64));
        assert_eq!(parse_sha256_text(&bare_hash, Some("Plume.exe")), Some("b".repeat(64)));
    }
}
