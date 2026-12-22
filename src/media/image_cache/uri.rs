//! 图片地址：规范化、判断远程或本地、把相对路径换成实际文件，以及缓存键。

use std::path::{Path, PathBuf};

/// 完整 UTF-8 百分号解码（兼容中文文件名 `%E6%88%AA%E5%9B%BE.png` 与 `%20` 空格）。
pub fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn normalize_uri(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    }
}

pub fn is_remote_uri(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://")
}

/// 不分大小写去掉 ASCII 前缀。按字节下标直接切（`s[..7]`）会在中文路径上切到字符中间而 panic
fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// 拦截 UNC 网络路径（`\\server\share`、`//server/share`，两种斜杠混写也算）、Windows 设备/扩展路径
/// （`\\?\`、`\\.\`）以及指向远端主机的 `file://<host>/...`，避免渲染 Markdown 图片/音视频时触发零点击 SMB/NTLM 外连。
/// 只检查文档里写的地址：文档自己就在网络共享上时，拼好的完整路径当然以 `\\` 开头，不能拿来检查。
pub(super) fn is_blocked_local_image_ref(clean: &str) -> bool {
    let trimmed = clean.trim();
    if trimmed.starts_with(['/', '\\']) && trimmed[1..].starts_with(['/', '\\']) {
        return true;
    }
    if let Some(after) = strip_ascii_prefix(trimmed, "file://") {
        if let Some(rest) = after.strip_prefix('/') {
            // `file:///...`：剥离一个 `/` 后若仍是 UNC/设备路径（如 `file://///host/share` 或 `file:///\\host\share`）同样拦截
            return rest.starts_with('/') || rest.starts_with('\\');
        }
        if let Some(rest) = strip_ascii_prefix(after, "localhost/") {
            return rest.starts_with('/') || rest.starts_with('\\');
        }
        // 兼容历史写法 `file://C:/...` 或 `file://C:\...`（盘符紧跟冒号与分隔符）
        let bytes = after.as_bytes();
        let is_drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\');
        return !is_drive;
    }
    false
}

/// 解析本地图片路径：支持 `file:///C:/...`、`file://C:/...`、UTF-8 `%XX` 编码、绝对路径以及相对当前文档目录的路径。
pub fn resolve_local_image_path(raw_uri: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() || is_remote_uri(&norm) || norm.starts_with("data:") {
        return None;
    }

    // 先在百分号解码之前剥离 URL 的 `#fragment` 与 `?query`，避免 `C%23/a.png` 解码出 `#` 后被误截断；
    // 同时对带字面量 `#` 的未编码本地路径保留回退检测。
    let stripped_raw = norm.split_once('#').map_or(norm.as_str(), |(p, _)| p);
    let stripped_raw = stripped_raw.split_once('?').map_or(stripped_raw, |(p, _)| p);
    let primary = percent_decode_utf8(stripped_raw);
    let fallback = percent_decode_utf8(&norm);

    let try_resolve = |clean: &str| -> Option<PathBuf> {
        if is_blocked_local_image_ref(clean) {
            return None;
        }
        let stripped_file = strip_ascii_prefix(clean, "file:///")
            .or_else(|| strip_ascii_prefix(clean, "file://localhost/"))
            .or_else(|| strip_ascii_prefix(clean, "file://"));

        if let Some(file_part) = stripped_file {
            if is_blocked_local_image_ref(file_part) {
                return None;
            }
            let candidate = PathBuf::from(file_part);
            if candidate.is_file() {
                return Some(candidate);
            }
            if let Some(win_path) = file_part.strip_prefix('/') {
                if is_blocked_local_image_ref(win_path) {
                    return None;
                }
                let c2 = PathBuf::from(win_path);
                if c2.is_file() {
                    return Some(c2);
                }
            }
            return None;
        }

        let candidate = PathBuf::from(clean);
        if candidate.is_absolute() && candidate.is_file() {
            return Some(candidate);
        }

        if let Some(dir) = base_dir {
            let joined = dir.join(clean);
            if joined.is_file() {
                return Some(joined);
            }
            let native = clean.replace('/', std::path::MAIN_SEPARATOR_STR);
            let joined_native = dir.join(native);
            if joined_native.is_file() {
                return Some(joined_native);
            }
        }
        None
    };

    try_resolve(&primary).or_else(|| (fallback != primary).then(|| try_resolve(&fallback)).flatten())
}

/// 纯字符串缓存键：渲染热路径命中时不触发 `Path::is_file()` 系统调用。
pub(super) fn cache_key_for(norm_uri: &str, base_dir: Option<&Path>) -> String {
    if is_remote_uri(norm_uri) || norm_uri.starts_with("data:") {
        norm_uri.to_string()
    } else if let Some(dir) = base_dir {
        format!("rel:{}|{}", dir.to_string_lossy().to_lowercase(), norm_uri)
    } else {
        format!("raw:{}", norm_uri.to_lowercase())
    }
}
