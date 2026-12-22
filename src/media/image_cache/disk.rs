//! 磁盘缓存（`%APPDATA%/Plume/image-cache/`）的读写，以及浏览器渲染的 SVG 结果。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::storage;

use crate::media::image_cache::decode::decode_png_with_logical_size;

use super::{CacheEntry, CachedImage, fnv1a_64, notify_ui_refresh, store};

const MAX_DISK_CACHE_FILES: usize = 200;

fn disk_cache_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = storage::data_dir()?.join("image-cache");
        let _ = std::fs::create_dir_all(&dir);
        Some(dir)
    })
    .clone()
}

pub(super) fn disk_cache_path(url: &str) -> Option<PathBuf> {
    let hash = fnv1a_64(&[b"img-v1", url.as_bytes()]);
    Some(disk_cache_dir()?.join(format!("{hash:016x}.bin")))
}

fn next_cache_tmp_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn write_disk_cache(url: &str, bytes: &[u8]) {
    let Some(path) = disk_cache_path(url) else {
        return;
    };
    let tmp = path.with_extension(format!("{}.{}.part", std::process::id(), next_cache_tmp_seq()));
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    let should_prune = store()
        .lock()
        .map(|mut s| !std::mem::replace(&mut s.disk_pruned, true))
        .unwrap_or(false);
    if should_prune
        && let Some(dir) = disk_cache_dir()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        let mut files: Vec<_> = entries
            .flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if files.len() > MAX_DISK_CACHE_FILES {
            files.sort();
            let drop_n = files.len() - MAX_DISK_CACHE_FILES * 3 / 4;
            for (_, p) in &files[..drop_n] {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}


fn svg_browser_cache_path(svg_bytes: &[u8]) -> Option<PathBuf> {
    let hash = fnv1a_64(&[b"svgr-v1", svg_bytes]);
    Some(disk_cache_dir()?.join(format!("svgr-v1-{hash:016x}.bin")))
}

pub(in crate::media) fn read_svg_browser_cache(svg_bytes: &[u8]) -> Option<CachedImage> {
    let path = svg_browser_cache_path(svg_bytes)?;
    let raw = std::fs::read(&path).ok()?;
    if raw.len() <= 8 {
        return None;
    }
    let lw = f32::from_le_bytes(raw[0..4].try_into().ok()?);
    let lh = f32::from_le_bytes(raw[4..8].try_into().ok()?);
    if !(lw.is_finite() && lh.is_finite() && lw > 0.0 && lh > 0.0) {
        return None;
    }
    match decode_png_with_logical_size(&raw[8..], lw, lh) {
        Ok(mut img) => {
            img.has_embedded_scene = crate::whiteboard::codec::svg_embed::has_embedded_scene(svg_bytes);
            Some(img)
        }
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            None
        }
    }
}

pub(in crate::media) fn write_svg_browser_cache(svg_bytes: &[u8], png_bytes: &[u8], logical_w: f32, logical_h: f32) {
    let Some(path) = svg_browser_cache_path(svg_bytes) else {
        return;
    };
    let mut buf = Vec::with_capacity(8 + png_bytes.len());
    buf.extend_from_slice(&logical_w.to_le_bytes());
    buf.extend_from_slice(&logical_h.to_le_bytes());
    buf.extend_from_slice(png_bytes);
    let tmp = path.with_extension(format!("{}.{}.part", std::process::id(), next_cache_tmp_seq()));
    if std::fs::write(&tmp, &buf).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// 待由离屏 WebView2 升级光栅化的复杂 SVG 队列（含缓存键与原始 SVG 字节）。
pub(super) fn pending_browser_svgs() -> &'static Mutex<Vec<(String, Vec<u8>)>> {
    type SvgQueue = Mutex<Vec<(String, Vec<u8>)>>;
    static Q: OnceLock<SvgQueue> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

pub(in crate::media) fn queue_browser_svg_upgrade(cache_key: String, svg_bytes: Vec<u8>) {
    if let Ok(mut q) = pending_browser_svgs().lock()
        && !q.iter().any(|(k, _)| k == &cache_key)
    {
        q.push((cache_key, svg_bytes));
    }
}

pub fn take_browser_svg_upgrades() -> Vec<(String, Vec<u8>)> {
    match pending_browser_svgs().lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => Vec::new(),
    }
}

/// 离屏 WebView2 完成复杂 SVG 高保真渲染后调用：写盘缓存并无缝替换内存中的 `resvg` 初版预览。
pub fn upgrade_browser_svg(
    cache_key: &str,
    svg_bytes: &[u8],
    png_bytes: &[u8],
    logical_w: f32,
    logical_h: f32,
) -> Result<(), String> {
    let mut img = decode_png_with_logical_size(png_bytes, logical_w, logical_h)?;
    img.has_embedded_scene = crate::whiteboard::codec::svg_embed::has_embedded_scene(svg_bytes);
    write_svg_browser_cache(svg_bytes, png_bytes, logical_w, logical_h);
    if let Ok(mut s) = store().lock()
        && s.insert_completed(cache_key.to_string(), CacheEntry::Ready(Arc::new(img)))
    {
        notify_ui_refresh();
    }
    Ok(())
}
