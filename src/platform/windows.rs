//! Windows 平台适配。仅使用 Windows Server 2016 / 1607 均存在的 API。
//! 包含原生 WinHTTP 客户端（自动跟随系统代理、兼容 TLS 1.2/1.3 与自动解压）以及原生双格式（PNG + CF_DIB）剪贴板图片写入。

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, bail};
use bytes::Bytes;
use futures::{AsyncReadExt, FutureExt};
use futures::future::BoxFuture;
use gpui_kit::{Window, WindowBackgroundAppearance};
use gpui_kit::http_client::{
    AsyncBody, HttpClient, Response, Url,
    http::{HeaderValue, Request, StatusCode},
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, HWND, LPARAM, LocalFree, WPARAM};
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_TIMEOUT,
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
    WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
    WINHTTP_INTERNET_SCHEME_HTTP, WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_DECOMPRESSION, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GetProcessHeap, GetProcessHeaps, GlobalAlloc, GlobalLock, GlobalUnlock,
    HeapCompact,
};
use windows::Win32::System::Ole::{CF_DIB, OleInitialize, OleUninitialize};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, SetProcessWorkingSetSize,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, PROCESS_PER_MONITOR_DPI_AWARE, SetProcessDpiAwareness,
};
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateIconIndirect, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetSystemMetrics, HICON, ICON_BIG, ICON_SMALL, ICONINFO,
    IsIconic, PostMessageW, SM_CXICON, SM_CXSMICON, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindow,
    USER_DEFAULT_SCREEN_DPI, WM_SETICON, WM_USER,
};
use windows::core::{BOOL, HSTRING, Owned, PCWSTR, PWSTR, w};

use crate::ui::icon;

pub const UI_FONT: &str = "Microsoft YaHei UI";
pub const MONO_FONT: &str = "Consolas";

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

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
fn build_number() -> u32 {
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

// ============================================================================
// 原生 Windows 双格式图片剪贴板写入（同时写入 PNG 与 CF_DIB，兼容微信/QQ/Word/画图/浏览器）
// ============================================================================

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> anyhow::Result<Self> {
        unsafe { OpenClipboard(None) }.context("OpenClipboard failed")?;
        Ok(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn set_clipboard_bytes(data: &[u8], format: u32) -> anyhow::Result<()> {
    unsafe {
        let global = Owned::new(GlobalAlloc(GMEM_MOVEABLE, data.len())?);
        let ptr = GlobalLock(*global);
        if ptr.is_null() {
            bail!("GlobalLock returned null");
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        let _ = GlobalUnlock(*global);
        SetClipboardData(format, Some(HANDLE(global.0)))?;
        // SetClipboardData 成功后由系统接管内存所有权
        std::mem::forget(global);
    }
    Ok(())
}

fn png_clipboard_format() -> u32 {
    static FMT: OnceLock<u32> = OnceLock::new();
    *FMT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("PNG")) })
}

/// 将图片同时以 `PNG` 与标准 `CF_DIB`（32 位自底向上，透明区域合成白底）写入 Windows 剪贴板。
pub fn write_image_to_clipboard(
    png_bytes: &[u8],
    rgba: &[u8],
    width: u32,
    height: u32,
) -> anyhow::Result<()> {
    if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
        bail!("invalid image dimensions for clipboard");
    }

    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: height as i32, // 正值 = 自底向上，CF_DIB 通用兼容性最佳
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: width.saturating_mul(height).saturating_mul(4),
        ..Default::default()
    };
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const BITMAPINFOHEADER).cast::<u8>(),
            size_of::<BITMAPINFOHEADER>(),
        )
    };

    let row_bytes = (width as usize) * 4;
    let mut dib = Vec::with_capacity(header_bytes.len() + row_bytes * (height as usize));
    dib.extend_from_slice(header_bytes);
    for y in (0..height as usize).rev() {
        let row_start = y * row_bytes;
        let row = &rgba[row_start..row_start + row_bytes];
        for px in row.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let inv = 255 - a;
            // 透明像素与白底混合，避免画图/微信/Word 等忽略 Alpha 时出现黑底
            let r = ((u16::from(px[0]) * a + 255 * inv) / 255) as u8;
            let g = ((u16::from(px[1]) * a + 255 * inv) / 255) as u8;
            let b = ((u16::from(px[2]) * a + 255 * inv) / 255) as u8;
            dib.extend_from_slice(&[b, g, r, 255]);
        }
    }

    let _guard = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    let png_fmt = png_clipboard_format();
    if png_fmt != 0 && !png_bytes.is_empty() {
        let _ = set_clipboard_bytes(png_bytes, png_fmt);
    }
    set_clipboard_bytes(&dib, CF_DIB.0 as u32)?;
    Ok(())
}

// ============================================================================
// 原生 WinHTTP 客户端（用于加载远程 HTTP/HTTPS 图片资源，兼容代理与 TLS 1.2/1.3）
// ============================================================================

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// 将 URL 路径与查询中的空格及非 ASCII UTF-8 字符安全编码，保留已编码的 `%XX` 与标准保留字符。
pub fn sanitize_url_for_winhttp(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len() + 16);
    for b in trimmed.bytes() {
        if b > 0x20 && b < 0x7F && !matches!(b, b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'\\' | b'^' | b'`') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn crack_url(url: &str) -> anyhow::Result<(bool, String, u16, String)> {
    let sanitized = sanitize_url_for_winhttp(url);
    if sanitized.is_empty() {
        bail!("empty URL");
    }
    let url_wide: Vec<u16> = sanitized.encode_utf16().collect();
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 4096];
    let mut extra_buf = vec![0u16; 4096];
    let mut comps = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszExtraInfo: PWSTR(extra_buf.as_mut_ptr()),
        dwExtraInfoLength: extra_buf.len() as u32,
        ..Default::default()
    };

    unsafe { WinHttpCrackUrl(&url_wide, 0, &mut comps) }
        .with_context(|| format!("WinHttpCrackUrl failed for {url}"))?;

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let mut path_and_query = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    if comps.dwExtraInfoLength > 0 {
        let extra = String::from_utf16_lossy(&extra_buf[..comps.dwExtraInfoLength as usize]);
        // RFC 9110: HTTP 请求行不得包含 `#fragment`，WinHttpCrackUrl 会把 `#...` 放进 lpszExtraInfo，需在此截断
        let query_only = extra.split_once('#').map_or(extra.as_str(), |(q, _)| q);
        path_and_query.push_str(query_only);
    }
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    let is_https = match comps.nScheme {
        WINHTTP_INTERNET_SCHEME_HTTPS => true,
        WINHTTP_INTERNET_SCHEME_HTTP => false,
        _ => bail!("unsupported URL scheme for {url}"),
    };
    if host.is_empty() {
        bail!("empty host in URL: {url}");
    }
    let port = comps.nPort;
    Ok((is_https, host, port, path_and_query))
}

fn fetch_with_winhttp_once(
    url: &str,
    method: &str,
    access_type: WINHTTP_ACCESS_TYPE,
    force_legacy_tls12: bool,
    extra_headers: &[(&str, &str)],
    request_body: Option<&[u8]>,
) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    let (is_https, host, port, path_and_query) = crack_url(url)?;

    let custom_ua = extra_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("User-Agent"))
        .map(|(_, v)| *v);
    let agent = if let Some(ua) = custom_ua {
        HSTRING::from(ua)
    } else if !extra_headers.is_empty() {
        HSTRING::from(concat!(
            "Plume/",
            env!("CARGO_PKG_VERSION"),
            " (Windows NT; Win64; x64)"
        ))
    } else {
        HSTRING::from(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
    };
    let mut session_raw = unsafe {
        WinHttpOpen(&agent, access_type, PCWSTR::null(), PCWSTR::null(), 0)
    };
    if session_raw.is_null() && access_type == WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY {
        session_raw = unsafe {
            WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
    }
    if session_raw.is_null() {
        bail!("WinHttpOpen failed");
    }
    let session = WinHttpHandle(session_raw);
    let _ = unsafe { WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 25_000) };

    // 优先使用系统默认安全协议（Win10/11 自动协商 TLS 1.3 + TLS 1.2）；
    // 仅在旧版 Windows Server 2016 握手失败重试时显式启用 TLS 1.2（绝不降级至已废弃的 TLS 1.0/1.1）。
    if force_legacy_tls12 {
        let tls_protocols: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
        let _ = unsafe {
            WinHttpSetOption(
                Some(session.0),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls_protocols.to_le_bytes()),
            )
        };
    }

    // 启用 gzip/deflate 自动解压
    let decomp: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
    let _ = unsafe {
        WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_DECOMPRESSION,
            Some(&decomp.to_le_bytes()),
        )
    };

    let host_h = HSTRING::from(host);
    let conn_raw = unsafe { WinHttpConnect(session.0, &host_h, port, 0) };
    if conn_raw.is_null() {
        bail!("WinHttpConnect failed for {url}");
    }
    let conn = WinHttpHandle(conn_raw);

    let verb_h = HSTRING::from(method);
    let path_h = HSTRING::from(path_and_query);
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn.0,
            &verb_h,
            &path_h,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        bail!("WinHttpOpenRequest failed for {url}");
    }
    let req = WinHttpHandle(req_raw);

    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    let _ = unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_le_bytes()),
        )
    };

    if extra_headers.is_empty() {
        let accept_header: Vec<u16> =
            "Accept: image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.9,*/*;q=0.8\r\n"
                .encode_utf16()
                .collect();
        let _ = unsafe {
            WinHttpAddRequestHeaders(
                req.0,
                &accept_header,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
        };
    } else {
        for &(name, value) in extra_headers {
            if name.eq_ignore_ascii_case("User-Agent")
                || name.is_empty()
                || name.contains(['\r', '\n', ':'])
                || value.contains(['\r', '\n'])
            {
                continue;
            }
            let header_line: Vec<u16> = format!("{name}: {value}\r\n").encode_utf16().collect();
            let _ = unsafe {
                WinHttpAddRequestHeaders(
                    req.0,
                    &header_line,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                )
            };
        }
    }

    let (body_ptr, body_len) = match request_body {
        Some(bytes) if !bytes.is_empty() => {
            let len = u32::try_from(bytes.len()).context("request body exceeds 4 GiB")?;
            (Some(bytes.as_ptr().cast::<c_void>()), len)
        }
        _ => (None, 0u32),
    };
    unsafe { WinHttpSendRequest(req.0, None, body_ptr, body_len, body_len, 0) }
        .with_context(|| format!("WinHttpSendRequest failed for {url}"))?;

    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .with_context(|| format!("WinHttpReceiveResponse failed for {url}"))?;

    let mut status_code: u32 = 200;
    let mut status_len = size_of::<u32>() as u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
    };

    let mut ct_buf = [0u16; 256];
    let mut ct_len = (ct_buf.len() * size_of::<u16>()) as u32;
    let content_type = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_TYPE,
            PCWSTR::null(),
            Some(ct_buf.as_mut_ptr().cast()),
            &mut ct_len,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .map(|_| {
        let units = (ct_len as usize) / 2;
        String::from_utf16_lossy(&ct_buf[..units.min(ct_buf.len())])
            .trim_end_matches('\0')
            .to_string()
    });

    let mut body = Vec::new();
    loop {
        let mut available: u32 = 0;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut available) }
            .with_context(|| format!("WinHttpQueryDataAvailable failed for {url}"))?;
        if available == 0 {
            break;
        }
        let chunk_len = (available as usize).min(64 * 1024);
        if body.len() + chunk_len > MAX_RESPONSE_BYTES {
            bail!("response exceeds 32 MB limit for {url}");
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                body[start..].as_mut_ptr().cast(),
                chunk_len as u32,
                &mut read,
            )
        }
        .with_context(|| format!("WinHttpReadData failed for {url}"))?;
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    Ok((status_code as u16, content_type, body))
}

fn is_timeout(err: &anyhow::Error) -> bool {
    let timeout = windows::core::HRESULT::from_win32(ERROR_WINHTTP_TIMEOUT);
    err.chain().any(|e| e.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code() == timeout))
}

/// 发起 HTTP/HTTPS 请求（支持自定义请求头与可选请求体），自动处理系统代理回退与 TLS 1.3 / 1.2 兼容回退。
pub fn fetch_url_bytes_with_headers_and_body(
    url: &str,
    method: &str,
    extra_headers: &[(&str, &str)],
    request_body: Option<&[u8]>,
) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    let first = fetch_with_winhttp_once(
        url,
        method,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        false,
        extra_headers,
        request_body,
    );
    if first.is_ok() {
        return first;
    }
    if let Err(err) = &first
        && (err.to_string().contains("exceeds ")
            || err.to_string().contains("empty URL")
            || err.to_string().contains("unsupported URL scheme"))
    {
        return first;
    }
    // 若系统自动代理/PAC 失败，回退直连重试
    let direct = fetch_with_winhttp_once(
        url,
        method,
        WINHTTP_ACCESS_TYPE_NO_PROXY,
        false,
        extra_headers,
        request_body,
    );
    if direct.is_ok() {
        return direct;
    }
    // 直连也是等到超时：对方根本不响应，换 TLS 版本只会再白等两轮
    if direct.as_ref().is_err_and(is_timeout) {
        return first;
    }
    // 若是 HTTPS 且在老旧 Windows Server 2016 上默认未开 TLS 1.2，显式启用 TLS 1.2 重试
    let is_https = url
        .trim()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_https {
        if let Ok(ok) = fetch_with_winhttp_once(
            url,
            method,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            true,
            extra_headers,
            request_body,
        ) {
            return Ok(ok);
        }
        if let Ok(ok) = fetch_with_winhttp_once(
            url,
            method,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            true,
            extra_headers,
            request_body,
        ) {
            return Ok(ok);
        }
    }
    first
}

/// 发起 HTTP/HTTPS 请求（支持自定义请求头），自动处理系统代理回退与 TLS 1.3 / 1.2 兼容回退。
pub fn fetch_url_bytes_with_headers(
    url: &str,
    method: &str,
    extra_headers: &[(&str, &str)],
) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    fetch_url_bytes_with_headers_and_body(url, method, extra_headers, None)
}

/// 发起 HTTP/HTTPS 请求，自动处理系统代理回退与 TLS 1.3 / 1.2 兼容回退。
pub fn fetch_url_bytes(url: &str, method: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
    fetch_url_bytes_with_headers(url, method, &[])
}

pub const DOWNLOAD_CANCELLED_ERR: &str = "download cancelled";

fn download_with_winhttp_once(
    url: &str,
    access_type: WINHTTP_ACCESS_TYPE,
    force_legacy_tls12: bool,
    max_bytes: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> anyhow::Result<(u16, Vec<u8>)> {
    if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
        bail!("{DOWNLOAD_CANCELLED_ERR}");
    }
    let (is_https, host, port, path_and_query) = crack_url(url)?;
    let ua = HSTRING::from(concat!(
        "Plume/",
        env!("CARGO_PKG_VERSION"),
        " (Windows NT; Win64; x64)"
    ));
    let session_raw = unsafe {
        WinHttpOpen(
            &ua,
            access_type,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    let session_raw = if session_raw.is_null() && access_type == WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    {
        unsafe {
            WinHttpOpen(
                &ua,
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        }
    } else {
        session_raw
    };
    if session_raw.is_null() {
        bail!("WinHttpOpen failed for {url}");
    }
    let session = WinHttpHandle(session_raw);
    let _ = unsafe { WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000) };

    if force_legacy_tls12 {
        let tls_protocols: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
        let _ = unsafe {
            WinHttpSetOption(
                Some(session.0),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls_protocols.to_le_bytes()),
            )
        };
    }

    let host_h = HSTRING::from(host);
    let conn_raw = unsafe { WinHttpConnect(session.0, &host_h, port, 0) };
    if conn_raw.is_null() {
        bail!("WinHttpConnect failed for {url}");
    }
    let conn = WinHttpHandle(conn_raw);

    let verb_h = HSTRING::from("GET");
    let path_h = HSTRING::from(path_and_query);
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req_raw = unsafe {
        WinHttpOpenRequest(
            conn.0,
            &verb_h,
            &path_h,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req_raw.is_null() {
        bail!("WinHttpOpenRequest failed for {url}");
    }
    let req = WinHttpHandle(req_raw);

    let redirect_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    let _ = unsafe {
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy.to_le_bytes()),
        )
    };

    unsafe { WinHttpSendRequest(req.0, None, None, 0, 0, 0) }
        .with_context(|| format!("WinHttpSendRequest failed for {url}"))?;
    unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) }
        .with_context(|| format!("WinHttpReceiveResponse failed for {url}"))?;

    let mut status_code: u32 = 200;
    let mut status_len = size_of::<u32>() as u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
    };

    let mut cl_buf = [0u16; 64];
    let mut cl_len = (cl_buf.len() * size_of::<u16>()) as u32;
    let total_len: Option<u64> = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(cl_buf.as_mut_ptr().cast()),
            &mut cl_len,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .and_then(|_| {
        let units = (cl_len as usize) / 2;
        String::from_utf16_lossy(&cl_buf[..units.min(cl_buf.len())])
            .trim_end_matches('\0')
            .trim()
            .parse::<u64>()
            .ok()
    });

    let mut body = Vec::with_capacity(
        total_len
            .map(|n| (n as usize).min(max_bytes))
            .unwrap_or(256 * 1024),
    );
    on_progress(0, total_len);
    loop {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            bail!("{DOWNLOAD_CANCELLED_ERR}");
        }
        let mut available: u32 = 0;
        unsafe { WinHttpQueryDataAvailable(req.0, &mut available) }
            .with_context(|| format!("WinHttpQueryDataAvailable failed for {url}"))?;
        if available == 0 {
            break;
        }
        let chunk_len = (available as usize).min(128 * 1024);
        if body.len() + chunk_len > max_bytes {
            bail!("download exceeds {} MB limit for {url}", max_bytes / (1024 * 1024));
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(
                req.0,
                body[start..].as_mut_ptr().cast(),
                chunk_len as u32,
                &mut read,
            )
        }
        .with_context(|| format!("WinHttpReadData failed for {url}"))?;
        body.truncate(start + read as usize);
        on_progress(body.len() as u64, total_len);
        if read == 0 {
            break;
        }
    }

    Ok((status_code as u16, body))
}

/// 流式下载远程二进制资产（支持大文件上限、取消标记与实时进度回调）。
pub fn download_url_bytes_cancellable(
    url: &str,
    max_bytes: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<(u16, Vec<u8>)> {
    let is_cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    let first = download_with_winhttp_once(
        url,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        false,
        max_bytes,
        cancel,
        &mut on_progress,
    );
    if first.is_ok() || is_cancelled() {
        return first;
    }
    if let Err(err) = &first
        && (err.to_string().contains("exceeds ")
            || err.to_string().contains("empty URL")
            || err.to_string().contains(DOWNLOAD_CANCELLED_ERR))
    {
        return first;
    }
    if let Ok(ok) = download_with_winhttp_once(
        url,
        WINHTTP_ACCESS_TYPE_NO_PROXY,
        false,
        max_bytes,
        cancel,
        &mut on_progress,
    ) {
        return Ok(ok);
    }
    if is_cancelled() {
        bail!("{DOWNLOAD_CANCELLED_ERR}");
    }
    let is_https = url
        .trim()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if is_https {
        if let Ok(ok) = download_with_winhttp_once(
            url,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            true,
            max_bytes,
            cancel,
            &mut on_progress,
        ) {
            return Ok(ok);
        }
        if is_cancelled() {
            bail!("{DOWNLOAD_CANCELLED_ERR}");
        }
        if let Ok(ok) = download_with_winhttp_once(
            url,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            true,
            max_bytes,
            cancel,
            &mut on_progress,
        ) {
            return Ok(ok);
        }
    }
    first
}

/// 流式下载远程二进制资产（支持大文件上限与实时进度回调，用于方案 A 热更新）。
pub fn download_url_bytes_with_progress(
    url: &str,
    max_bytes: usize,
    on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<(u16, Vec<u8>)> {
    download_url_bytes_cancellable(url, max_bytes, None, on_progress)
}

type WinHttpJob = Box<dyn FnOnce() + Send + 'static>;

fn winhttp_pool() -> &'static Arc<(Mutex<VecDeque<WinHttpJob>>, Condvar)> {
    const WORKER_COUNT: usize = 8;
    static POOL: OnceLock<Arc<(Mutex<VecDeque<WinHttpJob>>, Condvar)>> = OnceLock::new();
    POOL.get_or_init(|| {
        let queue = Arc::new((Mutex::new(VecDeque::<WinHttpJob>::new()), Condvar::new()));
        for idx in 0..WORKER_COUNT {
            let q = Arc::clone(&queue);
            let _ = std::thread::Builder::new()
                .name(format!("plume-winhttp-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut guard = match lock.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            while guard.is_empty() {
                                guard = match cv.wait(guard) {
                                    Ok(g) => g,
                                    Err(e) => e.into_inner(),
                                };
                            }
                            guard.pop_front()
                        };
                        if let Some(job) = job {
                            job();
                        }
                    }
                });
        }
        queue
    })
}

pub struct WinHttpClient {
    user_agent: HeaderValue,
}

impl WinHttpClient {
    pub fn new() -> Self {
        Self {
            user_agent: HeaderValue::from_static(concat!("Plume/", env!("CARGO_PKG_VERSION"))),
        }
    }
}

impl HttpClient for WinHttpClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let (parts, mut body_stream) = req.into_parts();
        let url = parts.uri.to_string();
        let method = parts.method.as_str().to_string();
        let headers: Vec<(String, String)> = parts
            .headers
            .iter()
            .filter_map(|(k, v)| {
                let val = v.to_str().ok()?;
                Some((k.as_str().to_string(), val.to_string()))
            })
            .collect();
        async move {
            let mut req_body = Vec::new();
            body_stream.read_to_end(&mut req_body).await?;
            let (tx, rx) = futures::channel::oneshot::channel();
            let pool = winhttp_pool();
            let job: WinHttpJob = Box::new(move || {
                let header_refs: Vec<(&str, &str)> = headers
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let body_opt = (!req_body.is_empty()).then_some(req_body.as_slice());
                let result = fetch_url_bytes_with_headers_and_body(&url, &method, &header_refs, body_opt)
                    .and_then(|(status, ct, bytes)| {
                        let mut builder = Response::builder()
                            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK));
                        if let Some(ct) = ct
                            && let Ok(hv) = HeaderValue::from_str(&ct)
                        {
                            builder = builder.header("content-type", hv);
                        }
                        builder
                            .body(AsyncBody::from_bytes(Bytes::from(bytes)))
                            .map_err(anyhow::Error::from)
                    });
                let _ = tx.send(result);
            });
            {
                let (lock, cv) = &**pool;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                guard.push_back(job);
                cv.notify_one();
            }
            rx.await.map_err(|_| anyhow::anyhow!("HTTP worker dropped"))?
        }
        .boxed()
    }
}

/// 把文件或文件夹移到回收站（可以从回收站恢复），不弹系统确认框和进度框。
pub fn move_to_recycle_bin(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
        SHFILEOPSTRUCTW, SHFileOperationW,
    };
    // pFrom 是以两个 NUL 结尾的路径列表
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        // 放不进回收站（网络盘、部分移动盘）时系统会先问是否永久删除，不会悄悄删掉
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0 | FOF_WANTNUKEWARNING.0)
            as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(std::io::Error::other(format!("SHFileOperation failed: {code:#x}")));
    }
    Ok(())
}

/// 在资源管理器里打开所在文件夹并选中它。
/// 优先使用 `SHOpenFolderAndSelectItems`（支持含逗号/引号/Unicode 的文件名且复用已有窗口），失败再回退 `explorer.exe`。
pub fn reveal_in_explorer(path: &std::path::Path) {
    let path = path.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("plume-reveal-explorer".into())
        .spawn(move || {
            let ok = unsafe {
                let com_ok = OleInitialize(None).is_ok();
                let target = HSTRING::from(path.as_os_str());
                let pidl = ILCreateFromPathW(&target);
                let res = if !pidl.is_null() {
                    let hr = SHOpenFolderAndSelectItems(pidl, None, 0);
                    ILFree(Some(pidl));
                    hr.is_ok()
                } else {
                    false
                };
                if com_ok {
                    OleUninitialize();
                }
                res
            };
            if !ok {
                use std::os::windows::process::CommandExt as _;
                let _ = std::process::Command::new("explorer.exe")
                    .raw_arg(format!("/select,\"{}\"", path.display()))
                    .spawn();
            }
        });
}

/// 在资源管理器中直接打开指定目录（目录尚不存在时自动创建）。
pub fn open_folder_in_explorer(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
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

/// 判断本地路径是否属于可直接触发程序执行或 NTLM 凭据泄漏的危险目标（可执行脚本/二进制或 UNC 网络路径）。
pub fn is_dangerous_local_target(path: &std::path::Path) -> bool {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\") || raw.starts_with("//") {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe"
            | "bat"
            | "cmd"
            | "com"
            | "msi"
            | "msp"
            | "ps1"
            | "psm1"
            | "vbs"
            | "vbe"
            | "js"
            | "jse"
            | "wsf"
            | "wsh"
            | "scr"
            | "pif"
            | "lnk"
            | "hta"
            | "reg"
            | "msc"
            | "cpl"
            | "jar"
            | "dll"
            | "ocx"
            | "inf"
            | "scf"
            | "url"
    )
}

/// 使用 Windows 默认关联程序打开本地文件或目录（无黑框闪烁，支持空格与中文路径）。
pub fn open_local_path(path: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (res.0 as usize) > 32
}

#[cfg(test)]
mod tests {
    use super::*;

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
