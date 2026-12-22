//! 方案 A：状态无损无缝热切换（Live Handoff Hot-Update）核心引擎。
//!
//! 工作流：
//! 1. 解析 GitHub Releases 最新版本及可热更新资产（优先 `Plume-<ver>-windows-<arch>.zip`，兼容旧版裸 `Plume.exe`）与 `.sha256` 校验资产；
//! 2. 后台流式下载更新包，执行纯 Rust SHA-256 校验，zip 包解压出 `Plume.exe` 并核对 CRC-32 与 PE 头部；
//! 3. 将当前所有打开标签页（含未保存正文、光标、滚动、窗口几何与界面状态）写入临时 `HotHandoffSnapshot`；
//! 4. 利用 NTFS 允许重命名运行中 exe 的特性执行原子换壳（`Plume.exe` → `Plume.exe.old.<时间戳>.<pid>`，写入新 `Plume.exe`）；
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
pub const GITHUB_LATEST_RELEASE_WEB_URL: &str =
    "https://github.com/AlphaBrock/Plume/releases/latest";
const GITHUB_RELEASE_TAG_WEB_BASE_URL: &str =
    "https://github.com/AlphaBrock/Plume/releases/tag";
const GITHUB_EXPANDED_ASSETS_BASE_URL: &str =
    "https://github.com/AlphaBrock/Plume/releases/expanded_assets";
const GITHUB_RELEASE_TAG_API_BASE_URL: &str =
    "https://api.github.com/repos/AlphaBrock/Plume/releases/tags";
const GITHUB_DOWNLOAD_HREF_PREFIX: &str = "/AlphaBrock/Plume/releases/download/";
const GITHUB_TAG_HREF_PREFIX: &str = "/AlphaBrock/Plume/releases/tag/";

const GITHUB_API_HEADERS: &[(&str, &str)] = &[
    ("Accept", "application/vnd.github+json"),
    ("X-GitHub-Api-Version", "2022-11-28"),
];
const GITHUB_WEB_JSON_HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];
const GITHUB_WEB_HTML_HEADERS: &[(&str, &str)] = &[("Accept", "text/html")];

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

/// 发版工作流上传的压缩热更新包（`Plume-<ver>-windows-<arch>.zip`，内含 `Plume.exe`）。
fn is_hot_update_zip_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".zip")
        && lower.starts_with("plume")
        && !lower.contains("setup")
        && !lower.contains("installer")
}

/// 可用于一键热更新的资产：压缩包优先，兼容旧版本 Release 只有裸 `Plume.exe` 的情况。
fn is_hot_update_asset_name(name: &str) -> bool {
    is_hot_update_zip_name(name) || is_hot_updatable_exe_name(name)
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

#[derive(Deserialize)]
struct GitHubErrorPayload {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct GitHubWebLatestPayload {
    #[serde(default)]
    tag_name: Option<String>,
}

fn format_http_error(status: u16, body: &[u8]) -> String {
    if let Ok(err) = serde_json::from_slice::<GitHubErrorPayload>(body)
        && let Some(msg) = err.message.as_deref().map(str::trim).filter(|m| !m.is_empty())
    {
        let first_sentence = msg.split(". ").next().unwrap_or(msg).trim_end_matches('.');
        let short: String = first_sentence.chars().take(96).collect();
        return format!("HTTP {status} ({short})");
    }
    format!("HTTP {status}")
}

const GITHUB_RELEASE_PAGE_PREFIX: &str = "https://github.com/AlphaBrock/Plume/releases";
const GITHUB_RELEASE_ASSET_PREFIX: &str = "https://github.com/AlphaBrock/Plume/releases/download/";

/// 校验发布页链接是否指向官方仓库的 HTTPS Releases 页面（拒绝任意域名或 `javascript:` 等协议）。
pub fn is_trusted_release_page_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    trimmed == GITHUB_RELEASE_PAGE_PREFIX
        || trimmed.starts_with(&format!("{GITHUB_RELEASE_PAGE_PREFIX}/"))
}

/// 校验热更新资产下载地址是否指向官方仓库的 HTTPS Releases 资产路径。
pub fn is_trusted_release_asset_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    trimmed.starts_with(GITHUB_RELEASE_ASSET_PREFIX)
}

fn build_release_outcome(
    tag_name: &str,
    html_url: Option<String>,
    assets: &[GitHubAssetPayload],
    current_version: &str,
) -> ReleaseCheckOutcome {
    let remote = tag_name.trim().trim_start_matches(['v', 'V']);
    match compare_semver(remote, current_version) {
        Some(Ordering::Greater) => {
            let exe_asset = assets
                .iter()
                .filter(|a| is_trusted_release_asset_url(&a.browser_download_url))
                .find(|a| is_hot_update_zip_name(&a.name))
                .or_else(|| {
                    assets
                        .iter()
                        .filter(|a| is_trusted_release_asset_url(&a.browser_download_url))
                        .find(|a| a.name.eq_ignore_ascii_case("Plume.exe"))
                })
                .or_else(|| {
                    assets
                        .iter()
                        .filter(|a| is_trusted_release_asset_url(&a.browser_download_url))
                        .find(|a| is_hot_updatable_exe_name(&a.name))
                });
            let exe_name = exe_asset.map(|a| a.name.clone());
            // 优先精确匹配 `<exe>.sha256`（避免字母序靠前的 `Plume-Setup-*.exe.sha256` 抢占），再回退到通用清单文件
            let sha256_asset = assets
                .iter()
                .filter(|a| is_trusted_release_asset_url(&a.browser_download_url))
                .find(|a| is_exact_sha256_asset_name(&a.name, exe_name.as_deref()))
                .or_else(|| {
                    assets
                        .iter()
                        .filter(|a| is_trusted_release_asset_url(&a.browser_download_url))
                        .find(|a| is_manifest_sha256_asset_name(&a.name))
                });

            ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
                version: remote.to_string(),
                html_url: html_url
                    .filter(|u| is_trusted_release_page_url(u))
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
        return ReleaseCheckOutcome::Failed(format_http_error(status, body));
    }
    let payload: GitHubReleasePayload = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(e) => return ReleaseCheckOutcome::Failed(e.to_string()),
    };
    build_release_outcome(&payload.tag_name, payload.html_url, &payload.assets, current_version)
}

/// 从 `github.com/AlphaBrock/Plume/releases/latest` 响应（优先 JSON，兼容 HTML 回退）中提取最新 Release 标签。
/// `github.com` 网页通道不受 `api.github.com` 未认证 60 次/小时 IP 限流（HTTP 403）影响。
fn parse_github_web_latest_tag(body: &[u8]) -> Option<String> {
    if let Ok(payload) = serde_json::from_slice::<GitHubWebLatestPayload>(body)
        && let Some(tag) = payload.tag_name.map(|t| t.trim().to_string())
        && !tag.is_empty()
    {
        return Some(tag);
    }
    let text = std::str::from_utf8(body).ok()?;
    let mut rest = text;
    while let Some(idx) = rest.find(GITHUB_TAG_HREF_PREFIX) {
        let after = &rest[idx + GITHUB_TAG_HREF_PREFIX.len()..];
        let end = after
            .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | '_' | '+'))
            .unwrap_or(after.len());
        let candidate = &after[..end];
        if !candidate.is_empty() && parse_semver(candidate).is_some() {
            return Some(candidate.to_string());
        }
        rest = after;
    }
    None
}

/// 从 `github.com/AlphaBrock/Plume/releases/expanded_assets/<tag>` HTML 片段中提取同仓库官方发布资产列表。
fn parse_github_expanded_assets(tag: &str, html: &str) -> Vec<GitHubAssetPayload> {
    let expected_prefix = format!("{GITHUB_DOWNLOAD_HREF_PREFIX}{tag}/");
    let mut assets = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut rest = html;
    while let Some(idx) = rest.find("href=\"") {
        let after = &rest[idx + 6..];
        let Some(end) = after.find('"') else {
            break;
        };
        let href = &after[..end];
        rest = &after[end + 1..];
        let clean = href
            .split(['?', '#'])
            .next()
            .unwrap_or(href);
        let Some(name) = clean.strip_prefix(&expected_prefix) else {
            continue;
        };
        if name.is_empty() || name.contains('/') || name.contains("..") {
            continue;
        }
        if seen.insert(name.to_string()) {
            assets.push(GitHubAssetPayload {
                name: name.to_string(),
                browser_download_url: format!("https://github.com{clean}"),
                size: None,
            });
        }
    }
    assets
}

/// 检查 GitHub 最新正式版本：
/// 1. 优先走 `github.com/.../releases/latest`（`Accept: application/json`，428 B 轻量响应、无 60 次/小时 API 限流）；
///    已是最新版时 1 次请求即结束，完全不触发 `api.github.com`；
/// 2. 发现新版本时，优先解析 `github.com/.../releases/expanded_assets/<tag>` 获取热更新资产链接（同样免 API 限流），
///    未命中再回退 `api.github.com/.../releases/tags/<tag>`（携带标准 `Accept: application/vnd.github+json`）；
/// 3. 若网页通道不可用，最后回退 `api.github.com/.../releases/latest` 并在报错时附带 GitHub 具体原因。
pub fn check_github_release_update<F>(current_version: &str, mut fetch: F) -> ReleaseCheckOutcome
where
    F: FnMut(&str, &[(&str, &str)]) -> Result<(u16, Vec<u8>), String>,
{
    let mut primary_err: Option<String> = None;

    match fetch(GITHUB_LATEST_RELEASE_WEB_URL, GITHUB_WEB_JSON_HEADERS) {
        Ok((404, _)) => return ReleaseCheckOutcome::UpToDate,
        Ok((status, body)) if (200..300).contains(&status) => {
            if let Some(tag) = parse_github_web_latest_tag(&body) {
                let remote = tag.trim().trim_start_matches(['v', 'V']);
                match compare_semver(remote, current_version) {
                    Some(Ordering::Equal | Ordering::Less) => return ReleaseCheckOutcome::UpToDate,
                    Some(Ordering::Greater) => {
                        let html_url = format!("{GITHUB_RELEASE_TAG_WEB_BASE_URL}/{tag}");
                        let expanded_url = format!("{GITHUB_EXPANDED_ASSETS_BASE_URL}/{tag}");
                        if let Ok((st, html_bytes)) = fetch(&expanded_url, GITHUB_WEB_HTML_HEADERS)
                            && (200..300).contains(&st)
                        {
                            let html = String::from_utf8_lossy(&html_bytes);
                            let assets = parse_github_expanded_assets(&tag, &html);
                            if assets.iter().any(|a| is_hot_update_asset_name(&a.name)) {
                                return build_release_outcome(
                                    &tag,
                                    Some(html_url),
                                    &assets,
                                    current_version,
                                );
                            }
                        }
                        // 网页资产列表未命中时再补查单标签 API（可拿精确字节大小），即便 API 403 限流也保留网页下载入口
                        let tag_api_url = format!("{GITHUB_RELEASE_TAG_API_BASE_URL}/{tag}");
                        if let Ok((st, api_body)) = fetch(&tag_api_url, GITHUB_API_HEADERS) {
                            let api_res = parse_github_release(st, &api_body, current_version);
                            if matches!(api_res, ReleaseCheckOutcome::Available(_)) {
                                return api_res;
                            }
                        }
                        return build_release_outcome(&tag, Some(html_url), &[], current_version);
                    }
                    None => {}
                }
            }
        }
        Ok((status, body)) => {
            primary_err = Some(format_http_error(status, &body));
        }
        Err(err) => {
            primary_err = Some(err);
        }
    }

    match fetch(GITHUB_RELEASES_API_URL, GITHUB_API_HEADERS) {
        Ok((status, body)) => parse_github_release(status, &body, current_version),
        Err(api_err) => ReleaseCheckOutcome::Failed(primary_err.unwrap_or(api_err)),
    }
}

/// 纯 Rust FIPS 180-4 SHA-256（零额外依赖），返回原始 32 字节摘要。
pub(crate) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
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
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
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

    let mut out = [0u8; 32];
    for (i, word) in h.into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_bytes(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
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

/// 热更新包解压后可执行文件的大小上限（当前 Release 版约 55 MB，留足余量）。
pub const MAX_UPDATE_EXE_BYTES: usize = 256 * 1024 * 1024;

/// 校验并展开下载到的热更新资产，返回待换壳的 `Plume.exe` 字节：
/// 1. 有校验摘要时先对下载到的原始文件（zip 或裸 exe）做 SHA-256 校验；
/// 2. zip 资产从中心目录取出 `Plume.exe` 解压并核对 CRC-32；
/// 3. 最终产物必须是合法 PE（`MZ`）。
pub fn unpack_downloaded_update(
    bytes: Vec<u8>,
    asset_name: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<Vec<u8>, String> {
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!("SHA-256 mismatch (expected {expected}, got {actual})"));
        }
    }
    let exe = if asset_name.is_some_and(is_hot_update_zip_name) {
        extract_exe_from_zip(&bytes, MAX_UPDATE_EXE_BYTES)?
    } else {
        bytes
    };
    verify_downloaded_binary(&exe, None)?;
    Ok(exe)
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// 从 zip 中取出 `Plume.exe`（不区分大小写，允许位于子目录）。
/// 以中心目录记录的大小与偏移为准（兼容带数据描述符的归档），仅支持 STORE / DEFLATE，拒绝 zip64 与加密条目。
pub fn extract_exe_from_zip(zip: &[u8], max_len: usize) -> Result<Vec<u8>, String> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const CEN_SIG: u32 = 0x0201_4b50;
    const LOC_SIG: u32 = 0x0403_4b50;
    let bad = |what: &str| format!("invalid update package: {what}");

    // 末尾目录记录（EOCD）最短 22 字节，其后最多跟 65535 字节注释
    if zip.len() < 22 {
        return Err(bad("too small"));
    }
    let search_from = zip.len().saturating_sub(22 + 0xFFFF);
    let eocd = (search_from..=zip.len() - 22)
        .rev()
        .find(|&i| le_u32(zip, i) == Some(EOCD_SIG))
        .ok_or_else(|| bad("end of central directory not found"))?;
    let entries = le_u16(zip, eocd + 10).ok_or_else(|| bad("truncated EOCD"))?;
    let cd_size = le_u32(zip, eocd + 12).ok_or_else(|| bad("truncated EOCD"))?;
    let cd_offset = le_u32(zip, eocd + 16).ok_or_else(|| bad("truncated EOCD"))?;
    if entries == 0xFFFF || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err(bad("zip64 archives are not supported"));
    }

    let mut pos = cd_offset as usize;
    for _ in 0..entries {
        if le_u32(zip, pos) != Some(CEN_SIG) {
            return Err(bad("corrupt central directory"));
        }
        let field = |off: usize| le_u16(zip, pos + off).ok_or_else(|| bad("truncated entry"));
        let field32 = |off: usize| le_u32(zip, pos + off).ok_or_else(|| bad("truncated entry"));
        let flags = field(8)?;
        let method = field(10)?;
        let crc = field32(16)?;
        let comp_len = field32(20)?;
        let raw_len = field32(24)?;
        let name_len = field(28)? as usize;
        let extra_len = field(30)? as usize;
        let comment_len = field(32)? as usize;
        let local_offset = field32(42)?;
        let name_bytes = zip
            .get(pos + 46..pos + 46 + name_len)
            .ok_or_else(|| bad("truncated entry name"))?;
        pos += 46 + name_len + extra_len + comment_len;

        let name = String::from_utf8_lossy(name_bytes);
        let base = name.rsplit(['/', '\\']).next().unwrap_or(&name);
        if !base.eq_ignore_ascii_case("Plume.exe") {
            continue;
        }
        if flags & 1 != 0 {
            return Err(bad("encrypted entry"));
        }
        if comp_len == u32::MAX || raw_len == u32::MAX || local_offset == u32::MAX {
            return Err(bad("zip64 archives are not supported"));
        }
        if raw_len as usize > max_len {
            return Err(bad("executable is too large"));
        }

        let loc = local_offset as usize;
        if le_u32(zip, loc) != Some(LOC_SIG) {
            return Err(bad("corrupt local header"));
        }
        let loc_name = le_u16(zip, loc + 26).ok_or_else(|| bad("truncated local header"))? as usize;
        let loc_extra = le_u16(zip, loc + 28).ok_or_else(|| bad("truncated local header"))? as usize;
        let data_start = loc + 30 + loc_name + loc_extra;
        let data = zip
            .get(data_start..data_start + comp_len as usize)
            .ok_or_else(|| bad("truncated entry data"))?;

        let out = match method {
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, max_len)
                .map_err(|e| bad(&format!("inflate failed ({:?})", e.status)))?,
            m => return Err(bad(&format!("unsupported compression method {m}"))),
        };
        if out.len() != raw_len as usize {
            return Err(bad("size mismatch"));
        }
        if crate::export::docx::zip_writer::crc32(&out) != crc {
            return Err(bad("CRC-32 mismatch"));
        }
        return Ok(out);
    }
    Err(bad("Plume.exe not found in archive"))
}

/// 启动时自动清理之前热更新遗留的 `Plume.exe.old*` 备份文件。
pub fn cleanup_stale_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        cleanup_old_binaries_for(&exe);
    }
}

/// 删除 `exe` 旁边所有 `<exe 文件名>.old`、`<exe 文件名>.old.*` 和 `<exe 文件名>.failed.*`（回滚残留）。
/// 还在运行的（例如 AI 客户端常驻的 `Plume.exe mcp` 桥接进程）删不掉，留到下次再清。
pub fn cleanup_old_binaries_for(exe: &Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let legacy = format!("{name}.old");
    let old_prefix = format!("{name}.old.");
    let failed_prefix = format!("{name}.failed.");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let removable = file_name.eq_ignore_ascii_case(&legacy)
            || file_name
                .get(..old_prefix.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(&old_prefix))
            || file_name
                .get(..failed_prefix.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(&failed_prefix));
        if removable && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 换壳时旧版本的备份名，每次都不一样：上一次的备份可能还被桥接进程占用（设计文档 AGENT_MCP_DESIGN 8.3），
/// 固定名字会让这次重命名失败、热更新失败。
pub fn backup_path_for(exe: &Path) -> PathBuf {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut os = exe.as_os_str().to_os_string();
    os.push(format!(".old.{millis}.{}", std::process::id()));
    let mut path = PathBuf::from(os);
    // 同一毫秒内再换一次壳（测试里会）时加序号
    let mut seq = 1;
    while path.exists() {
        let mut os = exe.as_os_str().to_os_string();
        os.push(format!(".old.{millis}.{}.{seq}", std::process::id()));
        path = PathBuf::from(os);
        seq += 1;
    }
    path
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
    /// 将正在运行的 `current_exe` 重命名为唯一的 `current_exe.old.*`，并把已校验好的 `staged_new_exe` 原子就位。
    pub fn swap(current_exe: &Path, staged_new_exe: &Path) -> Result<Self, String> {
        let backup_exe = backup_path_for(current_exe);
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

    /// 旧版本备份到了哪里
    #[cfg(test)]
    pub fn backup_path(&self) -> &Path {
        &self.backup_exe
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
    if let Some(rand_hex) = super::random_token_hex(16) {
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
            let Some(security) = super::user_only_security() else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn handoff_listener_receives_ready_signal_over_user_only_pipe() {
        let token = generate_handoff_token();
        assert!(token.len() > 20, "token should carry cryptographic randomness: {token}");
        let listener = HandoffListener::start(&token).expect("create secured handoff pipe");
        let tok_send = token.clone();
        let sender = std::thread::spawn(move || signal_handoff_ready(&tok_send));
        assert!(listener.wait(Duration::from_secs(3)));
        assert!(sender.join().unwrap());
    }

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
            {"name": "Plume-Setup-v0.4.0-x64.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/setup.exe", "size": 9000000},
            {"name": "Plume.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe", "size": 8500000},
            {"name": "Plume.exe.sha256", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe.sha256", "size": 76}
          ]
        }"#;
        let out = parse_github_release(200, json, "0.3.1");
        assert_eq!(
            out,
            ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
                version: "0.4.0".into(),
                html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0".into(),
                exe_asset_url: Some("https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe".into()),
                exe_asset_name: Some("Plume.exe".into()),
                sha256_asset_url: Some("https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/Plume.exe.sha256".into()),
                expected_size: Some(8500000),
            })
        );

        // 非官方域名或危险协议必须被拒绝，html_url 回退至官方发布页
        let evil = br#"{
          "tag_name": "v0.4.0",
          "html_url": "javascript:alert(1)",
          "assets": [
            {"name": "Plume.exe", "browser_download_url": "https://evil.example/Plume.exe", "size": 8500000},
            {"name": "Plume.exe.sha256", "browser_download_url": "https://evil.example/Plume.exe.sha256", "size": 76}
          ]
        }"#;
        match parse_github_release(200, evil, "0.3.1") {
            ReleaseCheckOutcome::Available(info) => {
                assert_eq!(info.html_url, GITHUB_RELEASES_PAGE_URL);
                assert!(info.exe_asset_url.is_none());
                assert!(info.sha256_asset_url.is_none());
            }
            other => panic!("expected Available fallback, got {other:?}"),
        }

        // 若某版本仅发布了 Setup 安装器，不误识别为直接热更新 exe，平滑退化为下载页
        let setup_only = br#"{
          "tag_name": "v0.4.0",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0",
          "assets": [
            {"name": "Plume-Setup-v0.4.0-x64.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.4.0/setup.exe"}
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

        let backup = {
            let guard = SwapGuard::swap(&cur, &staged).unwrap();
            assert_eq!(fs::read(&cur).unwrap(), b"MZ-new-binary");
            assert_eq!(fs::read(guard.backup_path()).unwrap(), b"MZ-old-binary");
            // 未 commit 离开作用域 → 自动回滚
            guard.backup_path().to_path_buf()
        };
        assert_eq!(fs::read(&cur).unwrap(), b"MZ-old-binary");
        assert!(!backup.exists());

        // commit 后保留新二进制
        fs::write(&staged, b"MZ-v2-binary").unwrap();
        let backup = {
            let mut guard = SwapGuard::swap(&cur, &staged).unwrap();
            guard.commit();
            guard.backup_path().to_path_buf()
        };
        assert_eq!(fs::read(&cur).unwrap(), b"MZ-v2-binary");
        assert_eq!(fs::read(&backup).unwrap(), b"MZ-old-binary");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 上一次的备份还被常驻的 `Plume.exe mcp` 占着（不能删、不能覆盖）时，热更新照样成功；
    /// 启动清理删掉能删的，删不掉的留着。
    #[cfg(windows)]
    #[test]
    fn swap_succeeds_while_an_old_backup_is_still_in_use() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        let dir = std::env::temp_dir().join(format!("plume-swap-busy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("Plume.exe");
        let staged = dir.join("Plume.exe.new");
        let legacy = dir.join("Plume.exe.old");
        let stale = dir.join("Plume.exe.old.1.2");
        fs::write(&cur, b"MZ-v1").unwrap();
        fs::write(&legacy, b"MZ-v0").unwrap();
        fs::write(&stale, b"MZ-v0b").unwrap();
        let failed = dir.join("Plume.exe.failed.42");
        fs::write(&failed, b"MZ-broken").unwrap();
        fs::write(dir.join("Plume.exe.new.9"), b"staging").unwrap();
        // 模拟运行中的旧 exe：不允许删除
        let busy = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&legacy).unwrap();
        assert!(fs::remove_file(&legacy).is_err());

        fs::write(&staged, b"MZ-v2").unwrap();
        let backup = {
            let mut guard = SwapGuard::swap(&cur, &staged).expect("swap must not depend on the old backup");
            guard.commit();
            guard.backup_path().to_path_buf()
        };
        assert_eq!(fs::read(&cur).unwrap(), b"MZ-v2");
        assert_eq!(fs::read(&backup).unwrap(), b"MZ-v1");

        cleanup_old_binaries_for(&cur);
        assert!(legacy.exists(), "a backup still in use stays");
        assert!(!stale.exists());
        assert!(!failed.exists(), "stale rollback .failed.* binary must be cleaned up");
        assert!(!backup.exists());
        assert!(cur.exists());
        assert!(dir.join("Plume.exe.new.9").exists(), "other files are left alone");
        drop(busy);
        cleanup_old_binaries_for(&cur);
        assert!(!legacy.exists());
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
                    encoding: Default::default(),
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
                    encoding: Default::default(),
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

        // 数据目录外或非 hot-handoff-*.json 的文件绝不能被读取或删除
        let outside = std::env::temp_dir().join(format!("plume-unrelated-handoff-{}.json", std::process::id()));
        fs::write(&outside, b"important user file").unwrap();
        assert!(load_and_remove_handoff_snapshot(&outside).is_none());
        assert!(outside.exists(), "must never delete files outside Plume data_dir");
        let _ = fs::remove_file(&outside);
    }

    #[test]
    fn sha256_asset_selection_prefers_exact_exe_hash_and_rejects_mismatched_file() {
        let body = serde_json::json!({
            "tag_name": "v1.0.0",
            "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v1.0.0",
            "body": "notes",
            "assets": [
                {
                    "name": "Plume-Setup-v1.0.0.exe",
                    "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume-Setup-v1.0.0.exe",
                    "size": 1000
                },
                {
                    "name": "Plume-Setup-v1.0.0.exe.sha256",
                    "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume-Setup-v1.0.0.exe.sha256",
                    "size": 80
                },
                {
                    "name": "Plume.exe",
                    "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume.exe",
                    "size": 900
                },
                {
                    "name": "Plume.exe.sha256",
                    "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume.exe.sha256",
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
            Some("https://github.com/AlphaBrock/Plume/releases/download/v1.0.0/Plume.exe.sha256"),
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

    #[test]
    fn update_check_bypasses_github_api_403_rate_limit_via_web_endpoints() {
        let mut requested_urls = Vec::new();
        let outcome = check_github_release_update("0.4.1", |url, headers| {
            requested_urls.push(url.to_string());
            if url == GITHUB_LATEST_RELEASE_WEB_URL {
                assert!(headers.contains(&("Accept", "application/json")));
                return Ok((
                    200,
                    br#"{"id":471106528,"tag_name":"v0.4.2","update_url":"/AlphaBrock/Plume/releases/tag/v0.4.2"}"#
                        .to_vec(),
                ));
            }
            if url == "https://github.com/AlphaBrock/Plume/releases/expanded_assets/v0.4.2" {
                let html = r#"
                    <li><a href="/AlphaBrock/Plume/releases/download/v0.4.2/Plume-Setup-0.4.2-x64.exe">Setup</a></li>
                    <li><a href="/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe">Plume.exe</a></li>
                    <li><a href="/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe.sha256">sha</a></li>
                    <li><a href="https://evil.example.com/Plume.exe">ignore external</a></li>
                "#;
                return Ok((200, html.as_bytes().to_vec()));
            }
            // 模拟 api.github.com 彻底返回 403 限流
            Ok((
                403,
                br#"{"message":"API rate limit exceeded for 1.2.3.4."}"#.to_vec(),
            ))
        });

        assert_eq!(
            outcome,
            ReleaseCheckOutcome::Available(ReleaseUpdateInfo {
                version: "0.4.2".into(),
                html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.2".into(),
                exe_asset_url: Some(
                    "https://github.com/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe".into()
                ),
                exe_asset_name: Some("Plume.exe".into()),
                sha256_asset_url: Some(
                    "https://github.com/AlphaBrock/Plume/releases/download/v0.4.2/Plume.exe.sha256"
                        .into()
                ),
                expected_size: None,
            })
        );
        assert!(
            requested_urls.iter().all(|u| !u.contains("api.github.com")),
            "web channel must succeed without ever touching rate-limited api.github.com: {requested_urls:?}"
        );
    }

    #[test]
    fn update_check_up_to_date_uses_single_web_request_and_falls_back_cleanly() {
        // 1. 已是最新版本：仅 1 次网页 JSON 请求即返回 UpToDate，零 API 消耗
        let mut calls = 0usize;
        let up_to_date = check_github_release_update("0.4.2", |url, _| {
            calls += 1;
            assert_eq!(url, GITHUB_LATEST_RELEASE_WEB_URL);
            Ok((200, br#"{"tag_name":"v0.4.2"}"#.to_vec()))
        });
        assert_eq!(up_to_date, ReleaseCheckOutcome::UpToDate);
        assert_eq!(calls, 1);

        // 2. 网页通道异常时回退 api.github.com 并携带标准 GitHub API 请求头
        let fallback_ok = check_github_release_update("0.4.1", |url, headers| {
            if url == GITHUB_LATEST_RELEASE_WEB_URL {
                return Err("web temporarily unreachable".into());
            }
            assert_eq!(url, GITHUB_RELEASES_API_URL);
            assert!(headers.contains(&("Accept", "application/vnd.github+json")));
            Ok((
                200,
                br#"{"tag_name":"v0.4.2","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.4.2","assets":[]}"#
                    .to_vec(),
            ))
        });
        assert!(matches!(
            fallback_ok,
            ReleaseCheckOutcome::Available(ReleaseUpdateInfo { version, .. }) if version == "0.4.2"
        ));

        // 3. 两侧均遭遇 403 限流时，透出具体原因而非裸 HTTP 403
        let both_403 = check_github_release_update("0.4.1", |_, _| {
            Ok((
                403,
                br#"{"message":"API rate limit exceeded for 203.0.113.1. (But here's the good news...)"}"#
                    .to_vec(),
            ))
        });
        assert_eq!(
            both_403,
            ReleaseCheckOutcome::Failed("HTTP 403 (API rate limit exceeded for 203.0.113.1)".into())
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires live internet access to github.com"]
    fn live_winhttp_update_check_detects_release_without_api() {
        let mut urls = Vec::new();
        let res = check_github_release_update("0.0.1", |url, headers| {
            urls.push(url.to_string());
            crate::platform::fetch_url_bytes_with_headers(url, "GET", headers)
                .map(|(status, _, body)| (status, body))
                .map_err(|e| e.to_string())
        });
        println!("live check urls={urls:?} res={res:?}");
        let ReleaseCheckOutcome::Available(info) = res else {
            panic!("expected Available from live github.com, got {res:?}");
        };
        assert!(compare_semver(&info.version, "0.4.0") == Some(Ordering::Greater));
        assert_eq!(info.exe_asset_name.as_deref(), Some("Plume.exe"));
        assert!(
            info.exe_asset_url
                .as_deref()
                .is_some_and(|u| u.starts_with("https://github.com/AlphaBrock/Plume/releases/download/") && u.ends_with("/Plume.exe")),
            "unexpected exe_asset_url: {:?}",
            info.exe_asset_url
        );
        assert!(
            info.sha256_asset_url
                .as_deref()
                .is_some_and(|u| u.ends_with("/Plume.exe.sha256")),
            "unexpected sha256_asset_url: {:?}",
            info.sha256_asset_url
        );
        assert!(
            urls.iter().all(|u| !u.contains("api.github.com")),
            "live WinHTTP check must succeed via github.com without touching api.github.com: {urls:?}"
        );
    }

    fn fake_exe(len: usize) -> Vec<u8> {
        let mut exe = b"MZ".to_vec();
        exe.extend((0..len).map(|i| (i * 31 % 251) as u8));
        exe
    }

    #[test]
    fn zip_extraction_finds_plume_exe_in_stored_and_deflated_entries() {
        use crate::export::docx::zip_writer::ZipWriter;
        let exe = fake_exe(200_000);

        let mut deflated = ZipWriter::new();
        deflated.add_deflated("README.txt", b"hello");
        deflated.add_deflated("Plume-0.5.1/Plume.exe", &exe);
        assert_eq!(extract_exe_from_zip(&deflated.finish(), MAX_UPDATE_EXE_BYTES).unwrap(), exe);

        let mut stored = ZipWriter::new();
        stored.add_stored("plume.EXE", &exe);
        assert_eq!(extract_exe_from_zip(&stored.finish(), MAX_UPDATE_EXE_BYTES).unwrap(), exe);
    }

    #[test]
    fn zip_extraction_rejects_missing_oversized_and_corrupt_archives() {
        use crate::export::docx::zip_writer::ZipWriter;
        let exe = fake_exe(4096);

        let mut other = ZipWriter::new();
        other.add_deflated("Other.exe", &exe);
        assert!(extract_exe_from_zip(&other.finish(), MAX_UPDATE_EXE_BYTES).is_err());

        let mut ok = ZipWriter::new();
        ok.add_stored("Plume.exe", &exe);
        let bytes = ok.finish();
        assert!(extract_exe_from_zip(&bytes, 1024).is_err());

        // 改坏一个数据字节：CRC-32 必须拦下
        let mut corrupt = bytes.clone();
        let data_at = 30 + "Plume.exe".len() + 100;
        corrupt[data_at] ^= 0xFF;
        assert!(extract_exe_from_zip(&corrupt, MAX_UPDATE_EXE_BYTES).is_err());

        assert!(extract_exe_from_zip(b"not a zip at all, definitely not", MAX_UPDATE_EXE_BYTES).is_err());
    }

    #[test]
    fn unpack_checks_zip_digest_then_extracted_pe() {
        use crate::export::docx::zip_writer::ZipWriter;
        let exe = fake_exe(4096);
        let mut w = ZipWriter::new();
        w.add_deflated("Plume.exe", &exe);
        let zip = w.finish();
        let digest = sha256_hex(&zip);
        let name = Some("Plume-0.5.1-windows-x64.zip");

        assert_eq!(unpack_downloaded_update(zip.clone(), name, Some(&digest)).unwrap(), exe);
        assert!(unpack_downloaded_update(zip.clone(), name, Some(&sha256_hex(&exe))).is_err());

        let mut not_pe = ZipWriter::new();
        not_pe.add_deflated("Plume.exe", &[0u8; 4096]);
        assert!(unpack_downloaded_update(not_pe.finish(), name, None).is_err());

        // 旧版 Release 的裸 exe 资产照常通过
        assert_eq!(unpack_downloaded_update(exe.clone(), Some("Plume.exe"), None).unwrap(), exe);
    }

    #[test]
    fn release_parser_prefers_zip_package_and_its_checksum_line() {
        let json = br#"{
          "tag_name": "v0.5.1",
          "html_url": "https://github.com/AlphaBrock/Plume/releases/tag/v0.5.1",
          "assets": [
            {"name": "Plume-Setup-0.5.1-x64.exe", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/setup.exe", "size": 15000000},
            {"name": "Plume-0.5.1-windows-x64.zip", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/p.zip", "size": 19000000},
            {"name": "Plume-0.5.1-windows-x64.zip.sha256", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/p.zip.sha256", "size": 96},
            {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/SHA256SUMS.txt", "size": 300}
          ]
        }"#;
        match parse_github_release(200, json, "0.5.0") {
            ReleaseCheckOutcome::Available(info) => {
                assert_eq!(info.exe_asset_name.as_deref(), Some("Plume-0.5.1-windows-x64.zip"));
                assert_eq!(
                    info.sha256_asset_url.as_deref(),
                    Some("https://github.com/AlphaBrock/Plume/releases/download/v0.5.1/p.zip.sha256")
                );
                assert_eq!(info.expected_size, Some(19000000));
            }
            other => panic!("expected Available, got {other:?}"),
        }

        let zip_digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let exe_digest = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let sums = format!(
            "{exe_digest}  Plume-Setup-0.5.1-x64.exe\n{zip_digest}  Plume-0.5.1-windows-x64.zip\n{exe_digest}  Plume.exe\n"
        );
        assert_eq!(
            parse_sha256_text(&sums, Some("Plume-0.5.1-windows-x64.zip")).as_deref(),
            Some(zip_digest)
        );
    }

    #[test]
    fn web_channel_picks_zip_only_release_without_touching_api() {
        let mut requested_urls = Vec::new();
        let outcome = check_github_release_update("0.5.0", |url, _| {
            requested_urls.push(url.to_string());
            if url == GITHUB_LATEST_RELEASE_WEB_URL {
                return Ok((200, br#"{"tag_name":"v0.5.1"}"#.to_vec()));
            }
            if url == "https://github.com/AlphaBrock/Plume/releases/expanded_assets/v0.5.1" {
                let html = r#"
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/Plume-Setup-0.5.1-x64.exe">Setup</a>
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/Plume-0.5.1-windows-x64.zip">zip</a>
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/Plume-0.5.1-windows-x64.zip.sha256">sha</a>
                    <a href="/AlphaBrock/Plume/releases/download/v0.5.1/SHA256SUMS.txt">sums</a>
                "#;
                return Ok((200, html.as_bytes().to_vec()));
            }
            Ok((403, br#"{"message":"API rate limit exceeded"}"#.to_vec()))
        });
        let base = "https://github.com/AlphaBrock/Plume/releases/download/v0.5.1";
        match outcome {
            ReleaseCheckOutcome::Available(info) => {
                assert_eq!(
                    info.exe_asset_url.as_deref(),
                    Some(format!("{base}/Plume-0.5.1-windows-x64.zip").as_str())
                );
                assert_eq!(
                    info.sha256_asset_url.as_deref(),
                    Some(format!("{base}/Plume-0.5.1-windows-x64.zip.sha256").as_str())
                );
            }
            other => panic!("expected Available, got {other:?}"),
        }
        assert!(requested_urls.iter().all(|u| !u.contains("api.github.com")), "{requested_urls:?}");
    }

    /// 手动校验发版工作流真实产出的 zip：`PLUME_UPDATE_ZIP=<path> cargo test -- --ignored real_release_zip`
    #[test]
    #[ignore]
    fn real_release_zip_extracts() {
        let path = std::env::var("PLUME_UPDATE_ZIP").expect("set PLUME_UPDATE_ZIP");
        let zip = std::fs::read(&path).unwrap();
        let exe = unpack_downloaded_update(zip, Some("Plume-0.0.0-windows-x64.zip"), None).unwrap();
        if let Ok(expect) = std::env::var("PLUME_UPDATE_EXE") {
            assert_eq!(exe, std::fs::read(expect).unwrap());
        }
    }
}
