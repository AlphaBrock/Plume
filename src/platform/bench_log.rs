//! 设置环境变量 `PLUME_BENCH_LOG=<文件路径>` 后，把启动/加载里程碑追加写进该文件，供 `scripts/benchmark.ps1` 计算加载耗时。
//! 每行格式：`<距进程创建的毫秒数> <事件> [附加信息]`；未设置该变量时 [`enabled`] 返回 false，调用方应据此跳过注册回调。

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;

fn log_path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        std::env::var_os("PLUME_BENCH_LOG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
    .as_ref()
}

pub fn enabled() -> bool {
    log_path().is_some()
}

/// 距进程创建时刻的毫秒数（含加载器与 main 之前的耗时）
#[cfg(windows)]
fn ms_since_process_start() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let ticks = |ft: FILETIME| (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    let (mut creation, mut exit, mut kernel, mut user) = Default::default();
    // SAFETY: 当前进程伪句柄始终有效，输出参数均为栈上的 FILETIME
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok.is_err() {
        return 0.0;
    }
    // SAFETY: 无前置条件
    let now = unsafe { GetSystemTimePreciseAsFileTime() };
    // FILETIME 单位为 100 纳秒
    ticks(now).saturating_sub(ticks(creation)) as f64 / 10_000.0
}

#[cfg(not(windows))]
fn ms_since_process_start() -> f64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
}

pub fn mark(event: &str, detail: &str) {
    let Some(path) = log_path() else {
        return;
    };
    let ms = ms_since_process_start();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{ms:.1} {event} {detail}");
    }
}

