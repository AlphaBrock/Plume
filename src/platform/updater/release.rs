//! 检查 GitHub Releases：版本比较、挑选可热更新的资产、解析接口和网页返回的内容。

use std::cmp::Ordering;

use serde::Deserialize;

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
pub(super) fn is_hot_update_zip_name(name: &str) -> bool {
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
