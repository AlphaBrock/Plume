//! Claude Code 的 ACP 适配器程序：第一次用时从官方发布包下载，固定版本、校验 SHA-256。
//!
//! 发布包（254 MB）里有适配器和一份 Claude Code。用户已经装了 Claude Code，那一份用不上；
//! 适配器是包里的第一个文件，所以只下载开头 84 MB。

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::atomic::AtomicBool;

use anyhow::{Context as _, bail};

/// 换版本时这几项要一起改：下载整包，第一个文件的数据结束处就是 `PREFIX_LEN`
const VERSION: &str = "0.120.1";
const PREFIX_LEN: usize = 84_336_821;
const EXE_LEN: u64 = 166_387_200;
const EXE_SHA256: &str = "01b2d02f598c04a458b0e7fec4cfb696c1bc73265415ac0e69400b57ce3de56c";
const ENTRY: &str = "claude-agent-acp.exe";

/// 下载大小，界面上提示用
pub(crate) const DOWNLOAD_MB: usize = PREFIX_LEN / 1_000_000;

#[cfg(windows)]
fn url() -> String {
    format!("https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v{VERSION}/claude-agent-acp-windows-x64.zip")
}

/// 放在 LocalAppData：不进 Windows 漫游配置
fn dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|d| PathBuf::from(d).join("Plume").join("agents"))
}

fn exe_name() -> String {
    format!("claude-agent-acp-{VERSION}.exe")
}

/// 已经装好的适配器
pub(crate) fn installed() -> Option<PathBuf> {
    let path = dir()?.join(exe_name());
    fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == EXE_LEN).then_some(path)
}

/// 下载、校验并安装；`on_progress` 收到 0–100
#[cfg(windows)]
pub(crate) fn install(cancel: &AtomicBool, mut on_progress: impl FnMut(u8)) -> anyhow::Result<PathBuf> {
    let dir = dir().context("The local application data folder was not found")?;
    fs::create_dir_all(&dir)?;
    let part = dir.join(format!("{}.{}.part", exe_name(), std::process::id()));
    let result = (|| {
        let status = crate::platform::download_url_prefix_to_file_cancellable(&url(), &part, PREFIX_LEN, Some(cancel), |done, _| {
            // 解压和校验还要一小会儿，下载完先停在 99
            on_progress((done * 99 / PREFIX_LEN as u64).min(99) as u8);
        })?;
        if !(200..300).contains(&status) {
            bail!("HTTP {status}");
        }
        let exe = first_entry(&fs::read(&part)?, EXE_LEN as usize)?;
        if crate::platform::updater::sha256_hex(&exe) != EXE_SHA256 {
            bail!("The downloaded file failed its checksum");
        }
        let target = dir.join(exe_name());
        crate::storage::fileio::write_atomic(&target, &exe)?;
        Ok(target)
    })();
    let _ = fs::remove_file(&part);
    if result.is_ok() {
        remove_others(&dir);
    }
    result
}

/// 删掉别的版本和没下载完的残留（正在用的删不掉，下次再说）
fn remove_others(dir: &Path) {
    let keep = exe_name();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("claude-agent-acp-") && name != keep {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 取出 zip 里的第一个文件。没有中央目录（后面没下载），所以按本地文件头来；内容对不对由校验和把关
fn first_entry(zip: &[u8], max_len: usize) -> anyhow::Result<Vec<u8>> {
    const LOCAL_HEADER: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];
    const DEFLATE: usize = 8;
    let u16_at = |at: usize| zip.get(at..at + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    if zip.get(..4) != Some(&LOCAL_HEADER[..]) || u16_at(8) != Some(DEFLATE) {
        bail!("The downloaded file is not the expected archive");
    }
    let (Some(name_len), Some(extra_len)) = (u16_at(26), u16_at(28)) else {
        bail!("The downloaded file is incomplete");
    };
    if zip.get(30..30 + name_len) != Some(ENTRY.as_bytes()) {
        bail!("The archive does not start with {ENTRY}");
    }
    let data = zip.get(30 + name_len + extra_len..).unwrap_or_default();
    miniz_oxide::inflate::decompress_to_vec_with_limit(data, max_len).map_err(|e| anyhow::anyhow!("Cannot unpack the download: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(name: &str, content: &[u8]) -> Vec<u8> {
        let mut zip = vec![0x50, 0x4b, 3, 4, 20, 0, 0, 0, 8, 0];
        zip.resize(26, 0);
        zip.extend((name.len() as u16).to_le_bytes());
        zip.extend(2u16.to_le_bytes());
        zip.extend(name.as_bytes());
        zip.extend([0, 0]);
        zip.extend(miniz_oxide::deflate::compress_to_vec(content, 6));
        zip
    }

    #[test]
    fn only_the_expected_first_entry_is_unpacked() {
        let zip = archive(ENTRY, b"MZ hello");
        assert_eq!(first_entry(&zip, 100).unwrap(), b"MZ hello");
        assert!(first_entry(&zip, 3).is_err(), "larger than expected");
        assert!(first_entry(&zip[..zip.len() - 4], 100).is_err(), "cut short");
        assert!(first_entry(&archive("claude.exe", b"MZ"), 100).is_err());
        assert!(first_entry(b"<html>", 100).is_err());
        assert!(first_entry(b"", 100).is_err());
    }

    /// 真发布包（手动触发）：`PLUME_ACP_ZIP=<claude-agent-acp-windows-x64.zip> cargo test acp::adapter -- --ignored`
    #[test]
    #[ignore]
    fn the_pinned_release_matches() {
        let zip = fs::read(std::env::var("PLUME_ACP_ZIP").expect("set PLUME_ACP_ZIP")).unwrap();
        let exe = first_entry(&zip[..PREFIX_LEN], EXE_LEN as usize).unwrap();
        assert_eq!(exe.len() as u64, EXE_LEN);
        assert_eq!(crate::platform::updater::sha256_hex(&exe), EXE_SHA256);
    }
}
