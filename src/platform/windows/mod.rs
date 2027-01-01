//! Windows 平台适配。仅使用 Windows Server 2016 / 1607 均存在的 API。
//! 包含原生 WinHTTP 客户端（自动跟随系统代理、兼容 TLS 1.2/1.3 与自动解压）以及原生双格式（PNG + CF_DIB）剪贴板图片写入。

pub mod audio;
mod clipboard;
pub mod credentials;
mod http;
pub mod media_decode;
pub mod word_break;
mod memory;
mod shell;
pub mod spell;
mod sync_http;

use std::ffi::c_void;
use std::sync::OnceLock;

use gpui_kit::{Window, WindowBackgroundAppearance};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, HWND, LPARAM, LocalFree, WPARAM};
use windows::Win32::Globalization::{
    GetUserDefaultLocaleName, LCMAP_SORTKEY, LCMapStringEx, LINGUISTIC_IGNORECASE, NORM_IGNOREWIDTH,
    SORT_DIGITSASNUMBERS,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, OSVERSIONINFOW};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, PROCESS_PER_MONITOR_DPI_AWARE, SetProcessDpiAwareness,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateIconIndirect, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetSystemMetrics, HICON, ICON_BIG, ICON_SMALL, ICONINFO,
    IsIconic, PostMessageW, SM_CXICON, SM_CXSMICON, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindow,
    USER_DEFAULT_SCREEN_DPI, WM_SETICON, WM_USER,
};
use windows::core::{BOOL, HSTRING, PWSTR, w};

use crate::ui::icon;

pub use clipboard::write_image_to_clipboard;
pub use http::{
    DOWNLOAD_CANCELLED_ERR, WinHttpClient, download_url_bytes_cancellable,
    download_url_to_file_cancellable, download_url_bytes_with_progress, fetch_url_bytes,
    fetch_url_bytes_with_headers,
};
pub use sync_http::SyncTransport;
pub use memory::{
    collect_allocator_light, compact_process_heap, detect_window_uma_gpu, is_low_memory_or_uma,
    suspend_window_gpu_for_minimize, trim_process_working_set, trim_window_gpu_memory,
};
#[allow(unused_imports)]
pub use memory::process_memory_mb;
pub use shell::{
    is_dangerous_local_target, move_to_recycle_bin, open_folder_in_explorer, open_local_path,
    reveal_in_explorer,
};

pub const UI_FONT: &str = "Microsoft YaHei UI";
pub const MONO_FONT: &str = "Consolas";

/// GPUI 不设置 DPI 感知；使用 SetProcessDpiAwareness 以兼容 Windows Server 2016 (1607)。
pub fn enable_dpi_awareness() {
    let _ = unsafe { SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE) };
}

const WM_GPUI_UI_SCALE_CHANGED: u32 = WM_USER + 12;

/// 写入全局原子缩放编码（线程安全，启动与运行期均无 `std::env::set_var` UB）。
pub fn set_initial_ui_scale_spec(code: u32) {
    gpui_platform_windows::set_ui_scale_spec(code);
}

/// 仅授予当前用户完全控制权限的受保护安全描述符（析构时自动 `LocalFree`），供所有命名管道复用。
pub struct UserOnlySecurity(PSECURITY_DESCRIPTOR);

unsafe impl Send for UserOnlySecurity {}
unsafe impl Sync for UserOnlySecurity {}

impl UserOnlySecurity {
    pub fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for UserOnlySecurity {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

fn current_user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let got = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len);
        let _ = CloseHandle(token);
        got.ok()?;
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        out
    }
}

/// 构造 `D:P(A;;GA;;;<当前用户 SID>)` 受保护 DACL，阻止同机其他用户访问命名管道。
pub fn user_only_security() -> Option<UserOnlySecurity> {
    let sid = current_user_sid()?;
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None) }.ok()?;
    Some(UserOnlySecurity(sd))
}

/// 使用 Windows CSPRNG（`BCryptGenRandom`）生成指定字节数的十六进制随机令牌。
pub fn random_token_hex(byte_len: usize) -> Option<String> {
    let mut bytes = vec![0u8; byte_len];
    let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    status
        .is_ok()
        .then(|| bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 异步通知运行中的窗口实时切换 UI 缩放度（使用 PostMessageW 避免与 GPUI 上下文重入）。
pub fn apply_window_ui_scale(window: &Window, code: u32) {
    let Some(hwnd) = hwnd(window) else { return };
    let _ = unsafe { PostMessageW(Some(hwnd), WM_GPUI_UI_SCALE_CHANGED, WPARAM(code as usize), LPARAM(0)) };
}

/// 读取当前窗口所在显示器的原生操作系统缩放倍率（例如 1.0 / 1.25 / 1.5 / 2.0）。
pub fn window_os_scale_factor(window: &Window) -> f32 {
    let Some(hwnd) = hwnd(window) else {
        return window.scale_factor();
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32;
    if dpi > 0.0 {
        dpi / USER_DEFAULT_SCREEN_DPI as f32
    } else {
        window.scale_factor()
    }
}

pub fn window_hwnd(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

fn hwnd(window: &Window) -> Option<HWND> {
    window_hwnd(window)
}

/// 鼠标指针此刻是否落在窗口客户区最上面 `height`（逻辑像素）那一条里，且那里没有被别的窗口挡住。
/// 直接问系统，不依赖窗口收没收到鼠标事件：Windows 在客户区和标题栏这类非客户区之间切换时会误发「鼠标离开」。
pub fn cursor_in_top_strip(window: &Window, height: f32) -> bool {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetClientRect, GetCursorPos, WindowFromPoint};

    let Some(hwnd) = hwnd(window) else {
        return false;
    };
    let mut screen = POINT::default();
    let mut rect = RECT::default();
    unsafe {
        if GetCursorPos(&mut screen).is_err() || GetAncestor(WindowFromPoint(screen), GA_ROOT) != hwnd {
            return false;
        }
        let mut client = screen;
        if !ScreenToClient(hwnd, &mut client).as_bool() || GetClientRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let strip = height * window.scale_factor();
        client.x >= rect.left && client.x < rect.right && client.y >= rect.top && (client.y as f32) < strip
    }
}

/// 系统内部版本号；RtlGetVersion 不受程序清单影响，读到的是真实版本。
pub(super) fn build_number() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        if unsafe { RtlGetVersion(&mut version) }.is_ok() {
            version.dwBuildNumber
        } else {
            0
        }
    })
}

/// Windows 11 22H2（build ≥ 22621）启用 MicaAlt 毛玻璃；旧系统（Win10 / Server 2016/2019）返回 None 使用纯色。
pub fn backdrop() -> Option<WindowBackgroundAppearance> {
    (build_number() >= 22621).then_some(WindowBackgroundAppearance::MicaAltBackdrop)
}

/// Mica 深浅跟随窗口的深色标记。当应用主题与系统主题不一致时，主动重设 `DWMWA_USE_IMMERSIVE_DARK_MODE`
/// 并通知 DWM 刷新非客户区框架与 MicaAlt 表面，确保手动切深色/浅色时标题栏与侧栏实时生效。
pub fn set_dark_frame(window: &Window, dark: bool) {
    let Some(hwnd) = hwnd(window) else {
        return;
    };
    let value = BOOL::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        if build_number() >= 22621 {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_FRAME);
            let _ = DwmFlush();
        }
    }
}

/// 暂不使用：当前强调色固定 #006CCA，保留以便后续需要。
#[allow(dead_code)]
pub fn accent_color(dark: bool) -> Option<u32> {
    let kind = if dark {
        UIColorType::AccentLight2
    } else {
        UIColorType::AccentDark1
    };
    let color = UISettings::new().ok()?.GetColorValue(kind).ok()?;
    Some(u32::from_be_bytes([0, color.R, color.G, color.B]))
}

fn create_icon(size: i32) -> Option<HICON> {
    let mut pixmap = icon::render(size as u32)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let target = std::slice::from_raw_parts_mut(bits.cast::<u8>(), pixmap.data().len());
        for (target, pixel) in target.as_chunks_mut::<4>().0.iter_mut().zip(pixmap.pixels_mut()) {
            let c = pixel.demultiply();
            target.copy_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
        }
        let mask = CreateBitmap(size, size, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: BOOL::from(true),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon.ok()
    }
}

fn window_icons() -> (isize, isize) {
    static ICONS: OnceLock<(isize, isize)> = OnceLock::new();
    *ICONS.get_or_init(|| {
        let load = |metric| {
            create_icon(unsafe { GetSystemMetrics(metric) }).map_or(0, |icon| icon.0 as isize)
        };
        (load(SM_CXSMICON), load(SM_CXICON))
    })
}

pub fn set_window_icon(window: &Window) {
    let Some(hwnd) = hwnd(window) else {
        return;
    };
    let (small, big) = window_icons();
    for (kind, icon) in [(ICON_SMALL, small), (ICON_BIG, big)] {
        if icon != 0 {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_SETICON, WPARAM(kind as usize), LPARAM(icon)) };
        }
    }
}

pub fn local_ymd() -> (u16, u16, u16) {
    let time = unsafe { GetLocalTime() };
    (time.wYear, time.wMonth, time.wDay)
}

/// 本地时间精确到分钟：`2026-11-12 14:02`（白板评论的时间戳格式）。
pub fn local_minute_stamp() -> String {
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute
    )
}

/// Unix 毫秒换成本地时间，格式同 [`local_minute_stamp`]；换算失败时返回空串
pub fn local_minute_stamp_at(unix_ms: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME 从 1601-01-01 起，单位 100 纳秒
    let ticks = unix_ms.saturating_mul(10_000).saturating_add(116_444_736_000_000_000);
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc).is_ok() && SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_ok()
    };
    if !ok {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

pub fn system_locale() -> crate::ui::i18n::Locale {
    let mut buf = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if len > 0 {
        let name = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]);
        return crate::ui::i18n::Locale::from_host(&name);
    }
    crate::ui::i18n::Locale::Chinese
}

pub fn bring_window_to_front(window: &Window) {
    let Some(hwnd) = hwnd(window) else {
        return;
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 不抢焦点地提醒用户：窗口在后台时让任务栏按钮闪烁，直到用户切回来
pub fn flash_taskbar(window: &Window) {
    let Some(hwnd) = hwnd(window) else {
        return;
    };
    let info = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd,
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

pub fn now_string() -> String {
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

pub fn timestamp_slug() -> String {
    let time = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

/// 进程号为 `pid` 的另一个 Plume 进程是否还在运行（不含本进程）。用来认出别的 Plume 窗口正在用的未命名恢复槽位。
/// 进程号会被系统复用，所以还要核对可执行文件名和本进程一样，别把占了旧号的无关进程当成 Plume。
pub fn other_plume_is_running(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    let Some(own_name) = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    else {
        return false;
    };
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let same_exe = alive
            && QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
            && std::path::Path::new(&String::from_utf16_lossy(&buf[..len as usize]))
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&own_name));
        let _ = CloseHandle(handle);
        same_exe
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::http::{crack_url, sanitize_url_for_winhttp};
    use super::memory::is_uma_gpu_name;

    #[test]
    fn winhttp_crack_url_parses_https_and_query() {
        let (https, host, port, path) =
            crack_url("https://img.example.com/img/windows/2026/09/shot.png?v=1").unwrap();
        assert!(https);
        assert_eq!(host, "img.example.com");
        assert_eq!(port, 443);
        assert_eq!(path, "/img/windows/2026/09/shot.png?v=1");
    }

    #[test]
    fn sanitize_url_encodes_spaces_and_cjk_preserving_existing_escapes() {
        let out = sanitize_url_for_winhttp("https://example.com/my shot/截图%201.png?a=1&b=2");
        assert_eq!(
            out,
            "https://example.com/my%20shot/%E6%88%AA%E5%9B%BE%201.png?a=1&b=2"
        );
    }

    #[test]
    fn crack_url_rejects_empty_and_strips_fragment() {
        assert!(crack_url("").is_err());
        let (https, host, port, path) =
            crack_url("https://example.com/a/b?x=1#section").expect("valid URL");
        assert!(https);
        assert_eq!(host, "example.com");
        assert_eq!(port, 443);
        assert_eq!(path, "/a/b?x=1");
    }

    #[test]
    fn dangerous_local_targets_block_executables_and_unc() {
        use std::path::Path;
        assert!(is_dangerous_local_target(Path::new(r"C:\tmp\run.exe")));
        assert!(is_dangerous_local_target(Path::new(r"C:\tmp\script.PS1")));
        assert!(is_dangerous_local_target(Path::new(r"C:\tmp\shortcut.lnk")));
        assert!(is_dangerous_local_target(Path::new(r"\\evil-server\share\doc.pdf")));
        assert!(!is_dangerous_local_target(Path::new(r"C:\docs\manual.pdf")));
        assert!(!is_dangerous_local_target(Path::new(r"C:\docs\photo.png")));
    }

    #[test]
    fn uma_gpu_detection_identifies_integrated_and_discrete_gpus() {
        assert!(is_uma_gpu_name("Intel(R) Iris(R) Xe Graphics", false));
        assert!(is_uma_gpu_name("Intel(R) UHD Graphics 620", false));
        assert!(is_uma_gpu_name("Intel(R) Graphics", false));
        assert!(is_uma_gpu_name("AMD Radeon(TM) Graphics", false));
        assert!(is_uma_gpu_name("AMD Radeon(TM) 780M Graphics", false));
        assert!(is_uma_gpu_name("Qualcomm(R) Adreno(TM) X1-85 GPU", false));
        assert!(is_uma_gpu_name("Microsoft Basic Render Driver", true));
        assert!(!is_uma_gpu_name("NVIDIA GeForce RTX 4060 Laptop GPU", false));
        assert!(!is_uma_gpu_name("AMD Radeon RX 7800 XT", false));
        assert!(!is_uma_gpu_name("Intel(R) Arc(TM) A770 Graphics", false));
    }
}

/// 文字的排序键，按字节比较就是给人看的顺序：汉字按拼音，不分大小写和全角半角，连着的数字按大小（`2` 在 `10` 前）。
pub fn text_sort_key(text: &str) -> Vec<u8> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return Vec::new();
    }
    let flags = LCMAP_SORTKEY | LINGUISTIC_IGNORECASE.0 | NORM_IGNOREWIDTH.0 | SORT_DIGITSASNUMBERS.0;
    // 带 LCMAP_SORTKEY 时返回的长度按字节算
    let len = unsafe { LCMapStringEx(w!("zh-CN"), flags, &wide, None, None, None, LPARAM(0)) };
    let fallback = || text.to_lowercase().into_bytes();
    let Ok(len) = usize::try_from(len) else {
        return fallback();
    };
    // 缓冲区大小这个参数也按字节算，而这里只能传 u16 的个数：按字节数要这么多个 u16，一定装得下
    let mut buf = vec![0u16; len];
    let written = unsafe { LCMapStringEx(w!("zh-CN"), flags, &wide, Some(&mut buf), None, None, LPARAM(0)) };
    if written <= 0 {
        return fallback();
    }
    buf.iter().flat_map(|unit| unit.to_le_bytes()).take(written as usize).collect()
}

#[cfg(test)]
mod sort_key_tests {
    use super::text_sort_key;

    #[test]
    fn text_sorts_by_pinyin_and_reads_digits_as_numbers() {
        let mut list = vec!["赵", "item 10", "李", "Item 2", "安", "apple", "Banana", "王"];
        list.sort_by_key(|t| text_sort_key(t));
        assert_eq!(list, ["apple", "Banana", "Item 2", "item 10", "安", "李", "王", "赵"]);
        assert_eq!(text_sort_key("ABC"), text_sort_key("abc"));
        assert!(text_sort_key("").is_empty());
    }
}
