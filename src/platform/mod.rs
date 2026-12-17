//! 依赖操作系统的能力：DPI 感知、窗口图标、系统语言/日期、单实例 IPC 与 Windows 右键菜单/文件关联。

pub mod bench_log;
pub mod clipboard_html;
#[cfg(windows)]
pub mod shell_integration;
#[cfg(windows)]
pub mod single_instance;
pub mod updater;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use self::windows::*;
