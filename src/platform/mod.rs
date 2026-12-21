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

/// 超时后结束子进程，最多再等多久让它真正退出。
const KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// 结束子进程并在 `KILL_GRACE` 内等它退出，等不到就放手。
/// 不能用 `child.wait()`：Windows 上 `kill()` 成功只表示进程已被标记终止，若它还有线程卡在驱动未完成的 I/O 里，
/// 进程句柄就一直不触发，`wait()` 会永远等下去。这种进程只能由系统收尾，这里再等也没有用。
pub fn kill_with_grace(child: &mut std::process::Child) {
    let _ = child.kill();
    let started = std::time::Instant::now();
    while matches!(child.try_wait(), Ok(None)) && started.elapsed() < KILL_GRACE {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
