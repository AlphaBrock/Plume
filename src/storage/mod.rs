//! Plume 本地存储、文件 IO、工作区监听与文档摘要扫描。
//! 配置与异常退出恢复数据存放在 `%APPDATA%/Plume/`（非 Windows 为 `~/.plume/`），绝不写入安装目录。

pub mod fileio;
pub mod fs_watch;
pub mod history;
pub mod home;
pub mod media_library;
pub mod prefs;
pub mod recovery;
pub mod sidebar;

pub use media_library::{
    MediaKind, copy_media_file_to, markdown_abs_path, media_library_dated_dir, media_library_root,
    relocate_cached_media, write_media_bytes_to,
};
pub use prefs::{
    AgentConfirmLevel, DefaultLineEnding, ImageInsertAction, ImageUploaderKind, MotionPreference, PageWidth,
    ThemePreference, UiScalePreference, WorkspacePrefs, flush_prefs, load_prefs, save_prefs,
};
pub use recovery::{
    RecoveryData, clear_recovery_for, latest_recovery_matching, load_recovery_for, move_recovery,
    relocate_recovery, reserve_recovery_write, save_recovery, save_recovery_reserved,
    untitled_recoveries,
};

use std::fs;
use std::path::PathBuf;

const APP_DATA_DIR_NAME: &str = "Plume";

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub fn data_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = if let Some(appdata) = std::env::var_os("APPDATA") {
            PathBuf::from(appdata).join(APP_DATA_DIR_NAME)
        } else {
            let home = home_dir()?;
            #[cfg(windows)]
            {
                home.join("AppData").join("Roaming").join(APP_DATA_DIR_NAME)
            }
            #[cfg(not(windows))]
            {
                home.join(".plume")
            }
        };
        let _ = fs::create_dir_all(&dir);
        Some(dir)
    })
    .clone()
}
