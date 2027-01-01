//! 列出工作区里参与同步的文件。和侧栏、搜索用的扫描分开：那两个有数量上限、读不了就跳过，
//! 而这里少列一个文件就会被当成用户删掉了，所以读不全必须报错。

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use super::conflicts::{self, ConflictCopy};
use super::placeholder;
use crate::storage::fs_watch::is_temp_file_name;

/// 太大的文件不传：上传下载都要整个放进内存
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// 不进去看的文件夹：点开头的（`.git`、`.obsidian`）、依赖目录、系统目录
pub fn is_ignored_dir(name: &str) -> bool {
    name.starts_with('.') || ["node_modules", "$recycle.bin", "system volume information"].contains(&name.to_lowercase().as_str())
}

/// 不同步的文件：点开头的、临时文件、系统和 Office 留下的
pub fn is_ignored_file(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with("~$")
        || is_temp_file_name(name)
        || ["desktop.ini", "thumbs.db", "ehthumbs.db"].contains(&name.to_lowercase().as_str())
}

/// 整个相对路径要不要忽略（云端列出来的用它）
pub fn is_ignored_path(path: &str) -> bool {
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", path));
    is_ignored_file(name) || dirs.split('/').any(|d| !d.is_empty() && is_ignored_dir(d))
}

/// 比较路径用的键：Windows 上大小写不同是同一个文件
pub fn key(path: &str) -> String {
    path.to_lowercase()
}

/// 这个相对路径能不能安全地写到本机：不能跑出工作区，也不能用 Windows 不允许的名字
pub fn is_safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
            let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
                || (stem.chars().count() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.ends_with(|c: char| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³')));
            !part.is_empty()
                && !reserved
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| c.is_control() || r#"<>:"\|?*"#.contains(c))
        })
}

/// 相对路径在本机的位置
pub fn local_path(root: &Path, path: &str) -> PathBuf {
    path.split('/').fold(root.to_path_buf(), |p, part| p.join(part))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// 内容还在同步盘的云端
    OnlineOnly,
    TooLarge,
    /// 名字在 Windows 上不能用，或者和别的文件只有大小写不同
    BadName,
    /// 旁边有冲突副本还没处理
    PendingConflict,
    /// 编辑器里有没保存的修改
    Unsaved,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: String,
    pub reason: SkipReason,
}

/// 文件的大小和修改时间（1970 年以来的纳秒）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: u64,
}

impl Stamp {
    pub fn of(meta: &std::fs::Metadata) -> Self {
        let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        Self { size: meta.len(), modified }
    }

    /// 文件现在的样子；不存在时为 `None`
    pub fn read(path: &Path) -> Option<Self> {
        std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| Self::of(&m))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalFile {
    /// 相对工作区，`/` 分隔
    pub path: String,
    pub stamp: Stamp,
}

#[derive(Debug, Default)]
pub struct LocalScan {
    /// 按 [`key`] 排好
    pub files: BTreeMap<String, LocalFile>,
    pub skipped: Vec<Skipped>,
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// 走一遍工作区，每个没忽略的文件调用一次 `found`。不跟随符号链接和目录联接
fn walk(root: &Path, cancel: &AtomicBool, found: &mut dyn FnMut(String, &std::fs::DirEntry) -> io::Result<()>) -> io::Result<()> {
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let at = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));
        for entry in std::fs::read_dir(&dir).map_err(at)? {
            let entry = entry.map_err(at)?;
            let kind = entry.file_type().map_err(at)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = format!("{prefix}{name}");
            if kind.is_dir() {
                // cargo 之类的构建目录里有这个标记，成千上万个文件，没有同步的意义
                if !is_ignored_dir(&name) && !entry.path().join("CACHEDIR.TAG").exists() {
                    stack.push((entry.path(), format!("{path}/")));
                }
            } else if kind.is_file() && !is_ignored_file(&name) {
                found(path, &entry)?;
            }
        }
    }
    Ok(())
}

pub fn scan(root: &Path, cancel: &AtomicBool) -> io::Result<LocalScan> {
    let mut out = LocalScan::default();
    walk(root, cancel, &mut |path, entry| {
        let mut skip = |path: String, reason| out.skipped.push(Skipped { path, reason });
        if conflicts::is_pending_own_copy(&entry.path()) {
            // 副本本身不传，它的原文件也先不动，等用户处理完
            let original = entry.path().file_name().and_then(|n| n.to_str()).and_then(conflicts::parse_copy_name).map(|(n, _)| n);
            let dir = path.rfind('/').map_or("", |i| &path[..=i]);
            if let Some(name) = original {
                skip(format!("{dir}{name}"), SkipReason::PendingConflict);
            }
            return Ok(());
        }
        if !is_safe_path(&path) || path.contains('\u{fffd}') {
            skip(path, SkipReason::BadName);
            return Ok(());
        }
        // 刚列出来就被删掉的，当它不存在
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io::Error::new(e.kind(), format!("{path}: {e}"))),
        };
        if placeholder::is_online_only(&meta) {
            skip(path, SkipReason::OnlineOnly);
        } else if meta.len() > MAX_FILE_BYTES {
            skip(path, SkipReason::TooLarge);
        } else {
            let clash = out.files.insert(key(&path), LocalFile { path, stamp: Stamp::of(&meta) });
            // 只在区分大小写的文件夹里才会有
            if let Some(other) = clash {
                out.skipped.push(Skipped { path: other.path, reason: SkipReason::BadName });
            }
        }
        Ok(())
    })?;
    out.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    out.skipped.dedup();
    Ok(out)
}

/// 找出工作区里的冲突副本（不只是 Markdown，图片也算）。只看文件名，不读内容
pub fn find_conflict_copies(root: &Path, cancel: &AtomicBool) -> io::Result<Vec<ConflictCopy>> {
    let mut files = Vec::new();
    walk(root, cancel, &mut |_, entry| {
        files.push(entry.path());
        Ok(())
    })?;
    Ok(conflicts::find_copies(files.iter().map(PathBuf::as_path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::test_util::temp_dir;

    #[test]
    fn names_that_cannot_live_on_windows_or_escape_the_folder() {
        for ok in ["a.md", "笔记/图 片.png", "a/b/c", "com10.md", "console.md", "...a"] {
            assert!(is_safe_path(ok), "{ok}");
        }
        for bad in ["", "/a", "a//b", "../a", "a/../b", "./a", "a\\b", "C:/a", "a:b", "nul", "NUL.md", "com1.txt", "LPT³", "a.", "a ", "b /c", "a\u{1}", "what?.md"] {
            assert!(!is_safe_path(bad), "{bad}");
        }
    }

    #[test]
    fn lists_what_should_be_synced() {
        let root = temp_dir("scan");
        for f in [
            "a.md", "sub/b.png", "target/c.md", ".git/config", ".hidden.md", "node_modules/x/y.js", "d.md.tmp", "~$e.docx",
            "Thumbs.db", "note.md", "note (conflict copy 2026-01-01 093012).md", "build/CACHEDIR.TAG", "build/big.o",
        ] {
            let p = local_path(&root, f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        let run = AtomicBool::new(false);
        let found = scan(&root, &run).unwrap();
        let paths: Vec<&str> = found.files.values().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.md", "note.md", "sub/b.png", "target/c.md"]);
        assert_eq!(found.skipped, [Skipped { path: "note.md".into(), reason: SkipReason::PendingConflict }]);
        for p in &paths {
            assert!(!is_ignored_path(p));
        }
        assert!(is_ignored_path(".git/config") && is_ignored_path("a/.b/c.md") && is_ignored_path("a/x.tmp"));
        let copies = find_conflict_copies(&root, &run).unwrap();
        assert_eq!(copies.len(), 1);
        // 文件夹没了要报错，不能当成空的
        std::fs::remove_dir_all(&root).unwrap();
        assert!(scan(&root, &run).is_err());
    }
}
