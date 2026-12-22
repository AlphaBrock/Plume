//! 原子换壳：备份运行中的 exe、换上新的，失败时回滚，启动后清理旧文件。

use std::fs;
use std::path::{Path, PathBuf};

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
