//! 设置环境变量 `PLUME_BENCH_LOG=<文件路径>` 后，把启动/加载里程碑追加写进该文件，供 `scripts/benchmark.ps1` 计算加载耗时。
//! 每行格式：`<距进程创建的毫秒数> <事件> [附加信息]`；未设置该变量时 [`enabled`] 返回 false，调用方应据此跳过注册回调，
//! 其余函数也都直接返回，正常使用零开销。

use std::cell::Cell;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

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

/// 日志文件只打开一次、不缓冲：逐帧记录时每行只是一次 WriteFile（几微秒），进程被强制结束也不丢尾巴
fn log_file() -> Option<&'static Mutex<std::fs::File>> {
    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = log_path()?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(Mutex::new)
    })
    .as_ref()
}

fn write_line(ms: f64, event: &str, detail: &str) {
    if let Some(file) = log_file()
        && let Ok(mut f) = file.lock()
    {
        let _ = writeln!(f, "{ms:.1} {event} {detail}");
    }
}

pub fn mark(event: &str, detail: &str) {
    if log_path().is_none() {
        return;
    }
    write_line(ms_since_process_start(), event, detail);
}

thread_local! {
    static FRAME_START: Cell<Option<Instant>> = const { Cell::new(None) };
    static PENDING_INPUT: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// 工作区开始构建这一帧（`render` 开头调用）
pub fn frame_begin() {
    if log_path().is_some() {
        FRAME_START.with(|c| c.set(Some(Instant::now())));
    }
}

/// 工作区这一帧画完（元素树最后一个元素的 paint 里调用）：记 `frame <render 开始到 paint 结束的毫秒数>`；
/// 之前有 [`input`] 记过的输入时，再记一条 `input_paint <种类>`，表示这次输入的结果已经画进这一帧
pub fn frame_end() {
    if log_path().is_none() {
        return;
    }
    let now = ms_since_process_start();
    if let Some(start) = FRAME_START.with(Cell::take) {
        write_line(now, "frame", &format!("{:.2}", start.elapsed().as_secs_f64() * 1000.0));
    }
    if let Some(kind) = PENDING_INPUT.with(Cell::take) {
        write_line(now, "input_paint", kind);
    }
}

/// 收到一次要测延迟的输入（打字、切换标签）
pub fn input(kind: &'static str) {
    if log_path().is_some() {
        write_line(ms_since_process_start(), "input", kind);
        PENDING_INPUT.with(|c| c.set(Some(kind)));
    }
}

