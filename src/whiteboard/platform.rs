//! 白板平台适配层：
//! - 手写字体外置按需加载（`%APPDATA%/Plume/fonts/Xiaolai-Regular.ttf` 或 `<exe>/assets/fonts/Xiaolai-Regular.ttf`），
//!   使用 Windows `AddFontResourceExW(..., FR_PRIVATE)` 系统只读共享映射，不打进 exe，未安装时优雅回退系统字体；
//! - 线程局部复用单个 GDI 内存 `HDC` + 小容量 `HFONT` 池，避免高频 `CreateCompatibleDC` / `CreateFontW`；
//! - `GWLP_WNDPROC` 子类化：触屏手势由 `WHITEBOARD_ACTIVE` 原子门控，关闭白板编辑会话时不拦截；
//!   工具光标只看有没有设（`TOOL_CURSOR`），白板和演示模式的画笔、激光笔、橡皮擦共用。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::channel::mpsc::UnboundedReceiver;
use gpui_kit::Window;
use tiny_skia::Pixmap;

use super::codec::export::encode_png;
use super::core::model::Font;
use super::error::WbError;
use super::interaction::touch::TouchGesture;
use super::render::TextMask;
use super::render::cursor::ToolCursor;

pub const UI_FONT: &str = crate::platform::UI_FONT;
pub const HAND_FONT: &str = "Xiaolai";
pub const HAND_FONT_FILENAME: &str = "Xiaolai-Regular.ttf";
/// 未安装小赖手写体时的系统字体回退（Windows 预装楷体，缺字由 GDI 自动回退微软雅黑）
pub const HAND_FONT_FALLBACK: &str = "KaiTi";
pub const TEXT_FONT: &str = "Microsoft YaHei";

/// 小赖手写体官方固定版本 Release 下载源（OFL 1.1），配对 SHA-256 完整性校验
pub const HAND_FONT_DOWNLOAD_URL: &str =
    "https://github.com/lxgw/kose-font/releases/download/v3.126/Xiaolai-Regular.ttf";
pub const HAND_FONT_SHA256: &str =
    "e2f68daf0e72777a8cf58bc83de1b98634b251e537ddbfca24b0ae50d1802da2";
pub const HAND_FONT_MAX_BYTES: usize = 32 * 1024 * 1024;

/// 字体加载状态版本号：安装/移除手写体后递增，自动淘汰线程局部 `HFONT` 缓存与白板预览缓存
static HAND_FONT_EPOCH: AtomicU64 = AtomicU64::new(1);
/// 手写字体安装状态原子缓存：安装、移除、导入时刷新，彻底消除每帧文件系统 `stat`
static HAND_FONT_CACHE_INIT: AtomicBool = AtomicBool::new(false);
static HAND_FONT_INSTALLED: AtomicBool = AtomicBool::new(false);
static HAND_FONT_PATH_CACHE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
/// 白板编辑器是否处于活跃状态：为 false 时 WndProc 直接透传，普通 Markdown 编辑零拦截开销
static WHITEBOARD_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn set_whiteboard_active(active: bool) {
    WHITEBOARD_ACTIVE.store(active, Ordering::Relaxed);
    if !active {
        #[cfg(windows)]
        win::clear_tool_cursor_flag();
    }
}

pub fn hand_font_epoch() -> u64 {
    HAND_FONT_EPOCH.load(Ordering::Relaxed)
}

/// 用户数据目录下的手写字体存放目录：`%APPDATA%/Plume/fonts/`
pub fn hand_font_dir() -> Option<PathBuf> {
    Some(crate::storage::data_dir()?.join("fonts"))
}

/// 主安装路径：`%APPDATA%/Plume/fonts/Xiaolai-Regular.ttf`
pub fn hand_font_primary_path() -> Option<PathBuf> {
    Some(hand_font_dir()?.join(HAND_FONT_FILENAME))
}

fn probe_hand_font_path_from_disk() -> Option<PathBuf> {
    if let Some(primary) = hand_font_primary_path()
        && primary.is_file()
    {
        return Some(primary);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let bundled = dir.join("assets").join("fonts").join(HAND_FONT_FILENAME);
        if bundled.is_file() {
            return Some(bundled);
        }
    }
    None
}

fn hand_font_path_cache() -> &'static Mutex<Option<PathBuf>> {
    HAND_FONT_PATH_CACHE.get_or_init(|| Mutex::new(None))
}

/// 主动刷新手写字体安装状态缓存（安装、导入、移除后调用）。
pub fn refresh_hand_font_cache() -> Option<PathBuf> {
    let probed = probe_hand_font_path_from_disk();
    HAND_FONT_INSTALLED.store(probed.is_some(), Ordering::Release);
    if let Ok(mut slot) = hand_font_path_cache().lock() {
        *slot = probed.clone();
    }
    HAND_FONT_CACHE_INIT.store(true, Ordering::Release);
    probed
}

/// 探测已存在的手写字体路径（读取内存缓存，首次调用时查盘一次）。
pub fn hand_font_installed_path() -> Option<PathBuf> {
    if !HAND_FONT_CACHE_INIT.load(Ordering::Acquire) {
        return refresh_hand_font_cache();
    }
    hand_font_path_cache()
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
}

/// O(1) 原子读取手写字体是否已安装，零文件系统 `stat` 开销。
pub fn is_hand_font_installed() -> bool {
    if !HAND_FONT_CACHE_INIT.load(Ordering::Acquire) {
        refresh_hand_font_cache();
    }
    HAND_FONT_INSTALLED.load(Ordering::Acquire)
}

fn cleanup_font_part_files() {
    let Some(dir) = hand_font_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().ends_with(".part") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn hand_font_file_size() -> Option<u64> {
    std::fs::metadata(hand_font_installed_path()?).ok().map(|m| m.len())
}

fn install_hand_font_inner(bytes: &[u8], verify_sha256: bool) -> Result<PathBuf, WbError> {
    if bytes.len() < 1024 || bytes.len() > HAND_FONT_MAX_BYTES {
        return Err(WbError::FontSizeInvalid);
    }
    // 检查 TrueType / OpenType 魔数（00 01 00 00, OTTO, true, ttcf）
    let magic = &bytes[..4];
    let valid_magic =
        magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO" || magic == b"true" || magic == b"ttcf";
    if !valid_magic {
        return Err(WbError::FontFormatInvalid);
    }
    if verify_sha256 {
        let actual = crate::platform::updater::sha256_hex(bytes);
        if !actual.eq_ignore_ascii_case(HAND_FONT_SHA256) {
            return Err(WbError::FontChecksumMismatch);
        }
    }
    let dir = hand_font_dir().ok_or(WbError::DataDirUnavailable)?;
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(HAND_FONT_FILENAME);
    let tmp = dir.join(format!("{HAND_FONT_FILENAME}.{}.part", std::process::id()));
    if let Err(err) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(WbError::Io(err.to_string()));
    }
    // 替换前先从当前进程卸载旧映射，避免 Windows 拒绝覆盖正在映射的字体文件
    unload_hand_font_in_process();
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(WbError::Io(err.to_string()));
    }
    refresh_hand_font_cache();
    let _ = ensure_hand_font_loaded();
    HAND_FONT_EPOCH.fetch_add(1, Ordering::Relaxed);
    Ok(target)
}

/// 校验 SHA-256 并安装下载的手写字体字节流到 `%APPDATA%/Plume/fonts/Xiaolai-Regular.ttf`。
pub fn install_hand_font_from_bytes(bytes: &[u8]) -> Result<PathBuf, WbError> {
    install_hand_font_inner(bytes, true)
}

/// 校验格式并导入用户手动选择的本地字体文件。
pub fn install_hand_font_from_path(src: &Path) -> Result<PathBuf, WbError> {
    let bytes = std::fs::read(src)?;
    install_hand_font_inner(&bytes, false)
}

/// 移除已安装的手写字体文件以释放磁盘与映射。
pub fn remove_hand_font() -> Result<(), WbError> {
    unload_hand_font_in_process();
    if let Some(primary) = hand_font_primary_path()
        && primary.is_file()
    {
        std::fs::remove_file(&primary)?;
    }
    refresh_hand_font_cache();
    HAND_FONT_EPOCH.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// 从官方 GitHub Release 流式下载手写字体并执行 SHA-256 校验，支持取消并在取消/失败时清理 `.part` 临时文件。
pub fn download_hand_font_with_progress(
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, WbError> {
    #[cfg(windows)]
    {
        let res = match crate::platform::download_url_bytes_cancellable(
            HAND_FONT_DOWNLOAD_URL,
            HAND_FONT_MAX_BYTES,
            Some(&cancel),
            &mut on_progress,
        ) {
            Ok((status, bytes)) if (200..300).contains(&status) => {
                if cancel.load(Ordering::Relaxed) {
                    Err(WbError::FontDownloadCancelled)
                } else {
                    install_hand_font_from_bytes(&bytes)
                }
            }
            Ok((status, _)) => Err(WbError::HttpStatus(status)),
            Err(err) => {
                if cancel.load(Ordering::Relaxed)
                    || err
                        .to_string()
                        .contains(crate::platform::DOWNLOAD_CANCELLED_ERR)
                {
                    Err(WbError::FontDownloadCancelled)
                } else {
                    Err(WbError::FontDownloadFailed(err.to_string()))
                }
            }
        };
        if res.is_err() {
            cleanup_font_part_files();
        }
        res
    }
    #[cfg(not(windows))]
    {
        let _ = (cancel, on_progress);
        Err(WbError::UnsupportedPlatform)
    }
}

pub fn ensure_hand_font_loaded() -> bool {
    #[cfg(windows)]
    {
        win::ensure_hand_font_loaded()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn unload_hand_font_in_process() {
    #[cfg(windows)]
    win::unload_hand_font_in_process();
}

pub fn measure_text(text: &str, size: i32, font: Font) -> (i32, i32) {
    #[cfg(windows)]
    {
        win::measure_text(text, size, font)
    }
    #[cfg(not(windows))]
    {
        let width = (text.chars().count() as f32 * size as f32 * 0.6).round() as i32;
        (width, size.max(1))
    }
}

pub fn render_text(text: &str, size: i32, font: Font) -> TextMask {
    #[cfg(windows)]
    {
        win::render_text(text, size, font)
    }
    #[cfg(not(windows))]
    {
        let _ = (text, size, font);
        TextMask::default()
    }
}

pub fn caret_blink() -> Option<Duration> {
    #[cfg(windows)]
    {
        win::caret_blink()
    }
    #[cfg(not(windows))]
    {
        Some(Duration::from_millis(530))
    }
}

pub fn today() -> String {
    let (y, m, d) = crate::platform::local_ymd();
    format!("{y:04}-{m:02}-{d:02}")
}

/// 评论用的本地时间：`2026-11-12 14:02`。
pub fn now() -> String {
    crate::platform::local_minute_stamp()
}

pub fn timestamp() -> String {
    crate::platform::timestamp_slug()
}

pub fn copy_png(pixmap: &Pixmap) -> Result<(), WbError> {
    let png = encode_png(pixmap).map_err(|e| WbError::ClipboardFailed(e.to_string()))?;
    let mut rgba = Vec::with_capacity(pixmap.data().len());
    for px in pixmap.pixels() {
        let c = px.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    #[cfg(windows)]
    {
        crate::platform::write_image_to_clipboard(&png, &rgba, pixmap.width(), pixmap.height())
            .map_err(|e| WbError::ClipboardFailed(e.to_string()))
    }
    #[cfg(not(windows))]
    {
        let _ = (png, rgba);
        Err(WbError::UnsupportedPlatform)
    }
}

pub fn set_tool_cursor(window: &Window, tool: Option<ToolCursor>) {
    #[cfg(windows)]
    win::set_tool_cursor(window, tool);
    #[cfg(not(windows))]
    let _ = (window, tool);
}

pub fn touch_gestures(window: &Window) -> Option<UnboundedReceiver<TouchGesture>> {
    #[cfg(windows)]
    {
        win::touch_gestures(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::time::Duration;

    use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
    use gpui_kit::Window;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, AddFontResourceExW, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
        CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
        DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_TOP, DeleteDC,
        DeleteObject, DrawTextW, ETO_CLIPPED, ExtTextOutW, FF_DONTCARE, FR_PRIVATE, FW_MEDIUM, FW_NORMAL,
        GdiFlush, GetTextExtentPoint32W, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, RemoveFontResourceExW, ScreenToClient, SelectObject,
        SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Input::Pointer::GetPointerType;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, CreateIconIndirect, DefWindowProcW, GWLP_WNDPROC, GetCaretBlinkTime,
        GetCursor, GetSystemMetrics, GetWindowLongPtrW, HCURSOR, HTCLIENT, ICONINFO, IDC_CROSS,
        IMAGE_CURSOR, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, POINTER_INPUT_TYPE, PT_TOUCH,
        PostMessageW, SM_CXCURSOR, SetCursor, SetWindowLongPtrW, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_NCDESTROY, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN, WM_POINTERUP,
        WM_POINTERUPDATE, WM_SETCURSOR, WNDPROC,
    };
    use windows::core::{BOOL, HSTRING, PCWSTR, Result};

    use super::{
        HAND_FONT, HAND_FONT_FALLBACK, TEXT_FONT, WHITEBOARD_ACTIVE, hand_font_epoch,
        hand_font_installed_path,
    };
    use crate::whiteboard::render::cursor::{self, ToolCursor};
    use crate::whiteboard::core::model::Font;
    use crate::whiteboard::render::TextMask;
    use crate::whiteboard::interaction::touch::{Phase, TouchGesture, Touches};

    static LOADED_HAND_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

    /// 按需注册外置手写字体（仅在当前进程私有生效，OS 只读 mmap，不占私有堆）。
    pub fn ensure_hand_font_loaded() -> bool {
        let Ok(mut guard) = LOADED_HAND_PATH.lock() else {
            return false;
        };
        if let Some(existing) = guard.as_ref()
            && existing.is_file()
        {
            return true;
        }
        let Some(path) = hand_font_installed_path() else {
            *guard = None;
            return false;
        };
        let wide = HSTRING::from(path.as_os_str());
        let added = unsafe { AddFontResourceExW(&wide, FR_PRIVATE, None) };
        if added > 0 {
            *guard = Some(path);
            true
        } else {
            *guard = None;
            false
        }
    }

    pub fn unload_hand_font_in_process() {
        let Ok(mut guard) = LOADED_HAND_PATH.lock() else {
            return;
        };
        if let Some(path) = guard.take() {
            let wide = HSTRING::from(path.as_os_str());
            unsafe {
                let _ = RemoveFontResourceExW(&wide, FR_PRIVATE.0, None);
            }
        }
    }

    fn face(font: Font) -> (&'static str, i32) {
        match font {
            Font::Normal => (TEXT_FONT, FW_MEDIUM.0 as i32),
            Font::Hand => {
                if ensure_hand_font_loaded() {
                    (HAND_FONT, FW_NORMAL.0 as i32)
                } else {
                    (HAND_FONT_FALLBACK, FW_NORMAL.0 as i32)
                }
            }
        }
    }

    const HFONT_CACHE_LIMIT: usize = 24;

    /// 每线程复用的 GDI 测量上下文与小型 HFONT 池，线程退出自动 Drop 释放全部 GDI 对象。
    struct ThreadGdi {
        dc: HDC,
        epoch: u64,
        fonts: Vec<((Font, i32), HFONT)>,
        /// 画普通长短的字用的画布，用完擦干净，下一行接着用
        canvas: Option<Canvas>,
    }

    impl ThreadGdi {
        fn new() -> Self {
            Self {
                dc: unsafe { CreateCompatibleDC(None) },
                epoch: hand_font_epoch(),
                fonts: Vec::new(),
                canvas: None,
            }
        }

        fn clear_fonts(&mut self) {
            for (_, hfont) in self.fonts.drain(..) {
                unsafe {
                    let _ = DeleteObject(hfont.into());
                }
            }
        }

        fn get_or_create_font(&mut self, font: Font, size: i32) -> HFONT {
            let cur_epoch = hand_font_epoch();
            if self.epoch != cur_epoch {
                self.clear_fonts();
                self.epoch = cur_epoch;
            }
            if let Some(pos) = self.fonts.iter().position(|(k, _)| *k == (font, size)) {
                let entry = self.fonts.remove(pos);
                self.fonts.push(entry);
                return entry.1;
            }
            let (family, weight) = face(font);
            let hfont = unsafe {
                CreateFontW(
                    -size,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    FF_DONTCARE.0 as u32,
                    &HSTRING::from(family),
                )
            };
            if self.fonts.len() >= HFONT_CACHE_LIMIT {
                let (_, evicted) = self.fonts.remove(0);
                unsafe {
                    let _ = DeleteObject(evicted.into());
                }
            }
            self.fonts.push(((font, size), hfont));
            hfont
        }
    }

    impl Drop for ThreadGdi {
        fn drop(&mut self) {
            self.clear_fonts();
            if !self.dc.is_invalid() {
                unsafe {
                    let _ = DeleteDC(self.dc);
                }
            }
        }
    }

    thread_local! {
        static GDI: RefCell<ThreadGdi> = RefCell::new(ThreadGdi::new());
    }

    struct Canvas {
        dc: HDC,
        bitmap: HGDIOBJ,
        previous: HGDIOBJ,
        bits: *mut u8,
        width: i32,
        height: i32,
    }

    impl Canvas {
        fn new(width: i32, height: i32) -> Result<Self> {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe {
                let dc = CreateCompatibleDC(None);
                let mut bits = std::ptr::null_mut();
                let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                    Ok(bitmap) => bitmap,
                    Err(error) => {
                        let _ = DeleteDC(dc);
                        return Err(error);
                    }
                };
                let previous = SelectObject(dc, bitmap.into());
                Ok(Self {
                    dc,
                    bitmap: bitmap.into(),
                    previous,
                    bits: bits.cast(),
                    width,
                    height,
                })
            }
        }

        fn pixels_mut(&mut self) -> &mut [u8] {
            let length = self.width as usize * self.height as usize * 4;
            unsafe { std::slice::from_raw_parts_mut(self.bits, length) }
        }
    }

    impl Drop for Canvas {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.dc, self.previous);
                let _ = DeleteObject(self.bitmap);
                let _ = DeleteDC(self.dc);
            }
        }
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// 单行的西文和中日文字：不用换行、不用重排字形，可以走更快的接口，结果和 `DrawTextW` 一样。
    fn is_plain(text: &[u16]) -> bool {
        text.iter().all(|unit| {
            matches!(unit, 0x20..=0x7e | 0xa0..=0xac | 0xae..=0x24f | 0x2010..=0x2027 | 0x3000..=0x3029 | 0x3041..=0x3096 | 0x30a1..=0x30fe | 0x4e00..=0x9fff | 0xff01..=0xff5e)
        })
    }

    fn measure_in(dc: HDC, text: &[u16]) -> (i32, i32) {
        if is_plain(text) {
            let mut size = SIZE::default();
            if unsafe { GetTextExtentPoint32W(dc, text, &mut size) }.as_bool() {
                return (size.cx, size.cy);
            }
        }
        let mut area = RECT::default();
        let mut text = text.to_vec();
        unsafe {
            DrawTextW(
                dc,
                &mut text,
                &mut area,
                DT_CALCRECT | DT_LEFT | DT_TOP | DT_NOPREFIX,
            );
        }
        (area.right, area.bottom)
    }

    pub fn measure_text(text: &str, size: i32, font: Font) -> (i32, i32) {
        if text.is_empty() {
            return (0, 0);
        }
        let wide = utf16(text);
        GDI.with(|cell| {
            let mut gdi = cell.borrow_mut();
            let hfont = gdi.get_or_create_font(font, size);
            unsafe {
                let prev = SelectObject(gdi.dc, hfont.into());
                let res = measure_in(gdi.dc, &wide);
                SelectObject(gdi.dc, prev);
                res
            }
        })
    }

    /// 一直留着的画布有多大（像素），放不下的字另建一块
    const SHARED_CANVAS: (i32, i32) = (1024, 64);

    pub fn render_text(text: &str, size: i32, font: Font) -> TextMask {
        if text.is_empty() {
            return TextMask::default();
        }
        let mut wide = utf16(text);
        GDI.with(|cell| {
            let mut gdi = cell.borrow_mut();
            let hfont = gdi.get_or_create_font(font, size);
            let (width, height) = unsafe {
                let previous = SelectObject(gdi.dc, hfont.into());
                let measured = measure_in(gdi.dc, &wide);
                SelectObject(gdi.dc, previous);
                measured
            };
            if width <= 0 || height <= 0 {
                return TextMask::default();
            }
            let shared = width <= SHARED_CANVAS.0 && height <= SHARED_CANVAS.1;
            let kept = if shared { gdi.canvas.take() } else { None };
            let (canvas_width, canvas_height) = if shared { SHARED_CANVAS } else { (width, height) };
            let Some(mut canvas) = kept.or_else(|| Canvas::new(canvas_width, canvas_height).ok()) else {
                return TextMask::default();
            };
            let mut area = RECT { left: 0, top: 0, right: width, bottom: height };
            unsafe {
                let previous = SelectObject(canvas.dc, hfont.into());
                SetBkMode(canvas.dc, TRANSPARENT);
                SetTextColor(canvas.dc, COLORREF(0x00ff_ffff));
                let drawn = is_plain(&wide)
                    && ExtTextOutW(canvas.dc, 0, 0, ETO_CLIPPED, Some(&area), PCWSTR(wide.as_ptr()), wide.len() as u32, None).as_bool();
                if !drawn {
                    DrawTextW(canvas.dc, &mut wide, &mut area, DT_LEFT | DT_TOP | DT_NOPREFIX);
                }
                SelectObject(canvas.dc, previous);
                // 系统可能攒着还没画，读像素之前要画完
                let _ = GdiFlush();
            }
            let mut coverage = Vec::with_capacity((width as usize) * (height as usize));
            let stride = canvas.width as usize * 4;
            for row in canvas.pixels_mut().chunks_exact_mut(stride).take(height as usize) {
                let row = &mut row[..width as usize * 4];
                coverage.extend(row.as_chunks::<4>().0.iter().map(|pixel| pixel[0].max(pixel[1]).max(pixel[2])));
                row.fill(0);
            }
            if shared {
                gdi.canvas = Some(canvas);
            }
            TextMask { width: width as u32, height: height as u32, coverage }
        })
    }

    pub fn caret_blink() -> Option<Duration> {
        match unsafe { GetCaretBlinkTime() } {
            0 | u32::MAX => None,
            ms => Some(Duration::from_millis(ms as u64)),
        }
    }

    /// 不走快捷接口、每次新建画布的画法，用来核对结果
    #[cfg(test)]
    pub fn render_text_slowly(text: &str, size: i32, font: Font) -> TextMask {
        let mut wide = utf16(text);
        GDI.with(|cell| {
            let mut gdi = cell.borrow_mut();
            let hfont = gdi.get_or_create_font(font, size);
            let mut area = RECT::default();
            unsafe {
                let previous = SelectObject(gdi.dc, hfont.into());
                DrawTextW(gdi.dc, &mut wide, &mut area, DT_CALCRECT | DT_LEFT | DT_TOP | DT_NOPREFIX);
                SelectObject(gdi.dc, previous);
                let mut canvas = Canvas::new(area.right, area.bottom).unwrap();
                SelectObject(canvas.dc, hfont.into());
                SetBkMode(canvas.dc, TRANSPARENT);
                SetTextColor(canvas.dc, COLORREF(0x00ff_ffff));
                DrawTextW(canvas.dc, &mut wide, &mut area, DT_LEFT | DT_TOP | DT_NOPREFIX);
                let _ = GdiFlush();
                let coverage = canvas.pixels_mut().as_chunks::<4>().0.iter().map(|pixel| pixel[0].max(pixel[1]).max(pixel[2])).collect();
                TextMask { width: area.right as u32, height: area.bottom as u32, coverage }
            }
        })
    }

    // ---- 工具光标与触屏双指手势（由 WHITEBOARD_ACTIVE 门控） ----

    static TOOL_CURSOR: AtomicIsize = AtomicIsize::new(0);
    static SUBCLASSED: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());
    static CURSORS: Mutex<Vec<(ToolCursor, i32, isize)>> = Mutex::new(Vec::new());
    static TOUCH_SENDER: Mutex<Option<UnboundedSender<TouchGesture>>> = Mutex::new(None);

    thread_local! {
        static TOUCHES: RefCell<Touches> = RefCell::new(Touches::default());
        static BUTTON_DOWN: RefCell<bool> = const { RefCell::new(false) };
    }

    pub fn clear_tool_cursor_flag() {
        TOOL_CURSOR.store(0, Ordering::Relaxed);
        if let Ok(mut sender) = TOUCH_SENDER.lock() {
            *sender = None;
        }
    }

    fn cross_cursor() -> isize {
        unsafe {
            LoadImageW(None, IDC_CROSS, IMAGE_CURSOR, 0, 0, LR_DEFAULTSIZE | LR_SHARED)
                .map_or(0, |handle| handle.0 as isize)
        }
    }

    fn cursor_size(hwnd: HWND) -> i32 {
        let dpi = match unsafe { GetDpiForWindow(hwnd) } {
            0 => return unsafe { GetSystemMetrics(SM_CXCURSOR) }.max(32),
            dpi => dpi,
        };
        match unsafe { GetSystemMetricsForDpi(SM_CXCURSOR, dpi) } {
            size if size > 0 => size,
            _ => (32 * dpi / 96) as i32,
        }
    }

    fn create_cursor(tool: ToolCursor, size: i32) -> Option<HCURSOR> {
        let (mut pixmap, (x, y)) = cursor::render(tool, size as u32)?;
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
                let color = pixel.demultiply();
                target.copy_from_slice(&[color.blue(), color.green(), color.red(), color.alpha()]);
            }
            let mask = CreateBitmap(size, size, 1, 1, None);
            let created = CreateIconIndirect(&ICONINFO {
                fIcon: BOOL::from(false),
                xHotspot: x,
                yHotspot: y,
                hbmMask: mask,
                hbmColor: color,
            });
            let _ = DeleteObject(color.into());
            let _ = DeleteObject(mask.into());
            created.ok().map(|icon| HCURSOR(icon.0))
        }
    }

    fn tool_cursor(tool: ToolCursor, size: i32) -> isize {
        let Ok(mut cursors) = CURSORS.lock() else {
            return 0;
        };
        if let Some((_, _, handle)) = cursors
            .iter()
            .find(|(cached, cached_size, _)| *cached == tool && *cached_size == size)
        {
            return *handle;
        }
        let handle = create_cursor(tool, size).map_or(0, |cursor| cursor.0 as isize);
        if handle != 0 {
            cursors.push((tool, size, handle));
        }
        handle
    }

    fn swap_cross() {
        let custom = TOOL_CURSOR.load(Ordering::Relaxed);
        if custom != 0 && unsafe { GetCursor() }.0 as isize == cross_cursor() {
            unsafe { SetCursor(Some(HCURSOR(custom as *mut c_void))) };
        }
    }

    fn send_gesture(gesture: TouchGesture) {
        if let Ok(sender) = TOUCH_SENDER.lock()
            && let Some(sender) = sender.as_ref()
        {
            let _ = sender.unbounded_send(gesture);
        }
    }

    fn window_scale(hwnd: HWND) -> f32 {
        match unsafe { GetDpiForWindow(hwnd) } {
            0 => 1.,
            dpi => dpi as f32 / 96.,
        }
    }

    fn finish_gesture(hwnd: HWND, at: Option<POINT>) {
        if !BUTTON_DOWN.with_borrow(|down| *down) {
            return;
        }
        let at = at.unwrap_or_default();
        let position = ((at.y as u16 as isize) << 16) | (at.x as u16 as isize);
        let _ = unsafe { PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(position)) };
    }

    fn touch_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if message == WM_POINTERCAPTURECHANGED {
            if let Some(gesture) = TOUCHES.with_borrow_mut(Touches::reset) {
                finish_gesture(hwnd, None);
                send_gesture(gesture);
            }
            return None;
        }
        let id = (wparam.0 & 0xffff) as u32;
        let mut kind = POINTER_INPUT_TYPE::default();
        let touch = unsafe { GetPointerType(id, &mut kind) }.map_or(true, |_| kind == PT_TOUCH);
        if !touch {
            return None;
        }
        let mut point = POINT {
            x: (lparam.0 & 0xffff) as i16 as i32,
            y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
        };
        let _ = unsafe { ScreenToClient(hwnd, &mut point) };
        let scale = window_scale(hwnd);
        let at = crate::whiteboard::core::model::vec2(point.x as f32 / scale, point.y as f32 / scale);
        let phase = match message {
            WM_POINTERDOWN => Phase::Down,
            WM_POINTERUP => Phase::Up,
            _ => Phase::Move,
        };
        let (swallow, gesture) = TOUCHES.with_borrow_mut(|touches| touches.handle(phase, id, at));
        if let Some(gesture) = gesture {
            if gesture == TouchGesture::End {
                finish_gesture(hwnd, Some(point));
            }
            send_gesture(gesture);
        }
        swallow.then_some(LRESULT(0))
    }

    unsafe extern "system" fn whiteboard_window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let active = WHITEBOARD_ACTIVE.load(Ordering::Relaxed);
        if active
            && matches!(
                message,
                WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED
            )
            && let Some(result) = touch_message(hwnd, message, wparam, lparam)
        {
            return result;
        }
        if active {
            match message {
                WM_LBUTTONDOWN => BUTTON_DOWN.with_borrow_mut(|down| *down = true),
                WM_LBUTTONUP => BUTTON_DOWN.with_borrow_mut(|down| *down = false),
                _ => {}
            }
        }
        let key = hwnd.0 as isize;
        let original = SUBCLASSED
            .lock()
            .ok()
            .and_then(|list| list.iter().find(|(w, _)| *w == key).map(|(_, orig)| *orig));
        let result = match original {
            Some(orig) => unsafe {
                CallWindowProcW(
                    std::mem::transmute::<isize, WNDPROC>(orig),
                    hwnd,
                    message,
                    wparam,
                    lparam,
                )
            },
            None => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        };
        // 工具光标不看白板开没开：演示模式的画笔等也用它，没设时 swap_cross 只读一个原子量
        {
            match message {
                WM_SETCURSOR if (lparam.0 & 0xffff) as u32 == HTCLIENT => swap_cross(),
                WM_MOUSEMOVE => swap_cross(),
                _ => {}
            }
        }
        if message == WM_NCDESTROY
            && let Ok(mut list) = SUBCLASSED.lock()
        {
            list.retain(|(w, _)| *w != key);
        }
        result
    }

    fn subclass(hwnd: HWND) {
        let key = hwnd.0 as isize;
        let Ok(mut list) = SUBCLASSED.lock() else {
            return;
        };
        if list.iter().any(|(w, _)| *w == key) {
            return;
        }
        let original = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
        if original == 0 {
            return;
        }
        list.push((key, original));
        drop(list);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, whiteboard_window_proc as *const () as isize);
        }
    }

    pub fn touch_gestures(window: &Window) -> Option<UnboundedReceiver<TouchGesture>> {
        let hwnd = crate::platform::window_hwnd(window)?;
        subclass(hwnd);
        let (sender, receiver) = unbounded();
        *TOUCH_SENDER.lock().ok()? = Some(sender);
        Some(receiver)
    }

    pub fn set_tool_cursor(window: &Window, tool: Option<ToolCursor>) {
        let Some(hwnd) = crate::platform::window_hwnd(window) else {
            return;
        };
        if tool.is_none() && TOOL_CURSOR.load(Ordering::Relaxed) == 0 {
            return;
        }
        subclass(hwnd);
        let handle = tool.map_or(0, |tool| tool_cursor(tool, cursor_size(hwnd)));
        let previous = TOOL_CURSOR.swap(handle, Ordering::Relaxed);
        if handle != 0 && previous != handle {
            let shown = unsafe { GetCursor() }.0 as isize;
            if shown == cross_cursor() || (previous != 0 && shown == previous) {
                unsafe { SetCursor(Some(HCURSOR(handle as *mut c_void))) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn fast_text_drawing_matches_the_plain_way() {
        let texts = [
            "步骤 12 step", "fjäß Ångström “引号”…——", "AV To. Wa, f)", "テスト（カナ）、。", "a&b && c", " 前后空格 ", "第一行\nsecond\t列", "👍🏽 é नमस्ते שלום",
            "很长的一行字".repeat(40).as_str(), "W",
        ]
        .map(String::from);
        for font in [Font::Hand, Font::Normal] {
            for size in [1, 4, 9, 13, 20, 33, 90] {
                for text in &texts {
                    let (fast, slow) = (render_text(text, size, font), win::render_text_slowly(text, size, font));
                    assert_eq!((fast.width, fast.height), (slow.width, slow.height), "{text} {size}");
                    assert_eq!(measure_text(text, size, font), (slow.width as i32, slow.height as i32));
                    assert!(fast.coverage == slow.coverage, "{text} {size} {font:?}");
                }
            }
        }
    }

    #[test]
    fn install_hand_font_from_bytes_rejects_sha256_mismatch() {
        // 构造带合法 TrueType 魔数且长度足够的假字体，必须因 SHA-256 不匹配被拒绝
        let mut fake_ttf = vec![0u8; 4096];
        fake_ttf[..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(
            install_hand_font_from_bytes(&fake_ttf),
            Err(WbError::FontChecksumMismatch)
        );
    }
}
