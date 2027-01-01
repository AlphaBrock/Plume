//! 进程堆、工作集与窗口显存的回收，以及低内存 / 共享显存的判断。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::Window;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Memory::{GetProcessHeap, GetProcessHeaps, HeapCompact};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

/// 当前进程的 `(PrivateUsage MB, WorkingSetSize MB)`，供内存回落验收与诊断使用。
#[allow(dead_code)]
pub fn process_memory_mb() -> (f64, f64) {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            pmc.cb,
        )
        .is_ok()
        {
            const MB: f64 = 1024.0 * 1024.0;
            (pmc.PrivateUsage as f64 / MB, pmc.WorkingSetSize as f64 / MB)
        } else {
            (0.0, 0.0)
        }
    }
}

use super::hwnd;

/// 轻量压缩进程默认 NT 堆（微秒级开销，适合滚动停稳等静默窗口）。
pub fn collect_allocator_light() {
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, Default::default());
        }
    }
}

/// 压缩进程全部 NT 堆（默认堆 + DirectWrite/D3D11/WinHTTP 等私有堆），加速归还空闲提交页。
/// 仅应在静默窗口（关文档/切页/空闲/最小化）调用，避免阻塞 120fps+ 动画帧。
/// （不替换 Windows 原生堆为 `mimalloc`：实测多后台解码线程跨线程释放大图时 `mimalloc` 会将百 MB 段滞留在休眠工作线程堆内，
/// 而 Windows 原生堆对 ≥512KB 大块直接同步 `VirtualFree`，峰值与空闲 `Commit` 均低 130–150 MB。）
pub fn compact_process_heap() {
    unsafe {
        let count = GetProcessHeaps(&mut []);
        if count > 0 {
            let mut heaps = vec![HANDLE::default(); count as usize];
            let filled = GetProcessHeaps(&mut heaps) as usize;
            for &heap in heaps.iter().take(filled.min(heaps.len())) {
                if !heap.is_invalid() {
                    let _ = HeapCompact(heap, Default::default());
                }
            }
        } else if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, Default::default());
        }
    }
}

/// 通知 Windows 内存管理器裁剪当前进程常驻工作集（等价于 `EmptyWorkingSet`）。
/// 严禁在动画、滚动或活跃编辑期调用；仅用于空主页静默、失焦久置与最小化态。
pub fn trim_process_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// 在 UI 线程安全窗口内收缩指定窗口的 D3D11/DXGI 共享显存：
/// 解绑管线 SRV、可选按阈值回收膨胀的字形图集、结构化缓冲与空闲深度缓冲，并执行 `Flush` + `IDXGIDevice3::Trim()`。
/// 返回 `true` 表示本次清理了字形图集（渲染器已自动武装下次绘制的强制重绘，不会出现缺字）。
pub fn trim_window_gpu_memory(
    window: &Window,
    clear_glyph_min_bytes: Option<usize>,
    shrink_buffers: bool,
    drop_depth: bool,
) -> bool {
    let Some(h) = hwnd(window) else {
        return false;
    };
    gpui_platform_windows::trim_window_gpu_memory(
        h.0 as isize,
        clear_glyph_min_bytes,
        shrink_buffers,
        drop_depth,
    )
}

/// 窗口最小化挂起 GPU 资源：若窗口确为最小化（`IsIconic`），将三缓冲交换链与深度缓冲缩至 1×1、
/// 清空字形图集与膨胀缓冲并调用 `IDXGIDevice3::Trim()`；恢复时由 `gpui_platform_windows`（vendor 补丁）自动重建并强制重绘。
/// 可见状态下始终保留 `BUFFER_COUNT = 3`，不损害 120fps+ 动画与高刷同步。
pub fn suspend_window_gpu_for_minimize(window: &Window) -> bool {
    let Some(h) = hwnd(window) else {
        return false;
    };
    gpui_platform_windows::suspend_window_gpu_for_minimize(h.0 as isize)
}

/// 系统总物理内存（MB），进程内只查询一次。
pub fn total_system_memory_mb() -> u64 {
    static TOTAL_MB: OnceLock<u64> = OnceLock::new();
    *TOTAL_MB.get_or_init(|| unsafe {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut status).is_ok() && status.ullTotalPhys > 0 {
            status.ullTotalPhys / (1024 * 1024)
        } else {
            16_384
        }
    })
}

static UMA_GPU_DETECTED: AtomicBool = AtomicBool::new(false);

/// 根据 GPUI 报告的显卡名称识别集成核显 / 共享内存架构（Intel UHD/Iris/Arc 核显、AMD 核显、ARM Adreno、软件光栅）。
pub fn is_uma_gpu_name(device_name: &str, is_software_emulated: bool) -> bool {
    if is_software_emulated {
        return true;
    }
    let lower = device_name.to_ascii_lowercase();
    if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("quadro") {
        return false;
    }
    if lower.contains("radeon rx")
        || lower.contains(" rx ")
        || lower.contains("radeon pro")
        || lower.contains("radeon vii")
    {
        return false;
    }
    if lower.contains("intel")
        && !lower.contains("arc a")
        && !lower.contains("arc b")
        && !lower.contains("arc(tm) a")
        && !lower.contains("arc(tm) b")
    {
        return true;
    }
    lower.contains("iris")
        || lower.contains("uhd graphics")
        || lower.contains("hd graphics")
        || lower.contains("radeon(tm)")
        || lower.contains("radeon graphics")
        || lower.contains("vega")
        || lower.contains("adreno")
        || lower.contains("mali")
        || lower.contains("basic render")
}

/// 窗口初始化后登记当前 GPU 是否为共享内存核显（UMA），供缓存预算自适应收紧。
pub fn detect_window_uma_gpu(window: &Window) -> bool {
    let uma = window
        .gpu_specs()
        .is_some_and(|specs| is_uma_gpu_name(&specs.device_name, specs.is_software_emulated));
    if uma {
        UMA_GPU_DETECTED.store(true, Ordering::Relaxed);
    }
    uma
}

/// 当前设备是否为低内存（≤ 16 GB 物理内存）或共享显存核显设备。
pub fn is_low_memory_or_uma() -> bool {
    total_system_memory_mb() <= 16_384 || UMA_GPU_DETECTED.load(Ordering::Relaxed)
}
