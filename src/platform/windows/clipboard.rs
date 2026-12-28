//! 剪贴板图片写入（PNG + CF_DIB 双格式）。

use std::sync::OnceLock;

use anyhow::{Context as _, bail};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_DIB;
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
