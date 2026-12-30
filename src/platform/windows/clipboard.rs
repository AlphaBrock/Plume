//! 剪贴板写入：图片（PNG + CF_DIB 双格式）、HTML（带纯文本）。

use std::sync::OnceLock;

use anyhow::{Context as _, bail};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::core::{Owned, w};

// ============================================================================
// 原生 Windows 双格式图片剪贴板写入（同时写入 PNG 与 CF_DIB，兼容微信/QQ/Word/画图/浏览器）
// ============================================================================

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> anyhow::Result<Self> {
        // 剪贴板历史或其它程序可能短暂占用剪贴板，做几次短退避重试避免偶发失败
        let mut last_err = None;
        for attempt in 0..8 {
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(err) => {
                    last_err = Some(err);
                    if attempt + 1 < 8 {
                        std::thread::sleep(std::time::Duration::from_millis(15));
                    }
                }
            }
        }
        Err(last_err.unwrap()).context("OpenClipboard failed")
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

/// 把 CF_HTML 数据和纯文本一起写进剪贴板，两样都写成功才算成功
pub(in crate::platform) fn write_cf_html_to_clipboard(cf_html: &[u8], plain: &str) -> anyhow::Result<()> {
    let html_format = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
    if html_format == 0 {
        bail!("RegisterClipboardFormatW failed");
    }
    // Windows 的纯文本约定用 CRLF 换行、以 NUL 结尾
    let plain = plain.replace("\r\n", "\n").replace('\n', "\r\n");
    let wide: Vec<u8> = plain.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();

    let _guard = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    set_clipboard_bytes(cf_html, html_format)?;
    set_clipboard_bytes(&wide, u32::from(CF_UNICODETEXT.0))
}

/// 直接在 `HGLOBAL` 锁定缓冲中写入 32 位自底向上 `CF_DIB`（透明像素与白底混合），
/// 省去一份与整图等大的中间 `Vec<u8>` 分配与拷贝（超大图可降低约 100 MB 峰值内存）。
fn alloc_dib_global(rgba: &[u8], width: u32, height: u32) -> anyhow::Result<Owned<HGLOBAL>> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("image row size overflow"))?;
    let pixel_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| anyhow::anyhow!("image buffer size overflow"))?;
    if width == 0 || height == 0 || rgba.len() < pixel_bytes {
        bail!("invalid image dimensions for clipboard");
    }
    let bi_width = i32::try_from(width).context("image width exceeds DIB limit")?;
    let bi_height = i32::try_from(height).context("image height exceeds DIB limit")?;
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: bi_width,
        biHeight: bi_height, // 正值 = 自底向上，CF_DIB 通用兼容性最佳
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: u32::try_from(pixel_bytes).unwrap_or(u32::MAX),
        ..Default::default()
    };
    let header_len = size_of::<BITMAPINFOHEADER>();
    let total_len = header_len
        .checked_add(pixel_bytes)
        .ok_or_else(|| anyhow::anyhow!("DIB size overflow"))?;

    unsafe {
        let global = Owned::new(GlobalAlloc(GMEM_MOVEABLE, total_len)?);
        let ptr = GlobalLock(*global);
        if ptr.is_null() {
            bail!("GlobalLock returned null");
        }
        let dst = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), total_len);
        let header_bytes = std::slice::from_raw_parts(
            (&header as *const BITMAPINFOHEADER).cast::<u8>(),
            header_len,
        );
        dst[..header_len].copy_from_slice(header_bytes);
        let mut out_offset = header_len;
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
                dst[out_offset] = b;
                dst[out_offset + 1] = g;
                dst[out_offset + 2] = r;
                dst[out_offset + 3] = 255;
                out_offset += 4;
            }
        }
        let _ = GlobalUnlock(*global);
        Ok(global)
    }
}

/// 将图片同时以 `PNG` 与标准 `CF_DIB`（32 位自底向上，透明区域合成白底）写入 Windows 剪贴板。
pub fn write_image_to_clipboard(
    png_bytes: &[u8],
    rgba: &[u8],
    width: u32,
    height: u32,
) -> anyhow::Result<()> {
    let dib_global = alloc_dib_global(rgba, width, height)?;

    let _guard = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    let png_fmt = png_clipboard_format();
    if png_fmt != 0 && !png_bytes.is_empty() {
        let _ = set_clipboard_bytes(png_bytes, png_fmt);
    }
    unsafe {
        SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(dib_global.0)))?;
        // SetClipboardData 成功后由系统接管内存所有权
        std::mem::forget(dib_global);
    }
    Ok(())
}
