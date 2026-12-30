//! 图片缓存读写、远程拉取、本地异步加载与 GPUI `ImageSource` 解析。

use std::path::Path;
use std::sync::Arc;

use gpui_kit::{ImageSource, SharedUri};

use crate::media::image_cache::anim::{AnimSource, is_animated};
use crate::media::image_cache::decode::{
    DecodePermit, data_uri_bytes, decode_data_uri, decode_data_uri_max, decode_image_bytes_max,
    decode_image_bytes_viewer, decode_raster_rgba_for_copy, error_placeholder_image,
    loading_placeholder_image, looks_like_svg_uri, needs_browser_svg_raster,
};
use crate::media::image_cache::{
    CacheEntry, CachedImage, MAX_DECODE_WIDTH, SYNC_DATA_URI_MAX_BYTES, cache_key_for,
    disk_cache_path, display_decode_width, is_remote_uri, normalize_uri, notify_ui_refresh,
    queue_browser_svg_upgrade, read_svg_browser_cache, resolve_local_image_path,
    ImageLane, run_bounded_image_job, store, write_disk_cache,
};
use crate::media::vector_view::VectorView;
#[cfg(windows)]
use crate::platform;

/// 预写入缓存（例如粘贴剪贴板图片后立即可见，零闪烁）。
pub fn seed_cached_image(raw_uri: &str, base_dir: Option<&Path>, img: CachedImage) {
    let norm = normalize_uri(raw_uri);
    let img = match resolve_local_image_path(&norm, base_dir) {
        Some(path) => img.animated_from(AnimSource::File(path)),
        None => img,
    };
    let key = cache_key_for(&norm, base_dir);
    if let Ok(mut s) = store().lock() {
        s.insert(key, CacheEntry::Ready(Arc::new(img)));
    }
}

/// 图片换了地址、内容没变（刚传到图床）：新地址直接用已解码的画面。
/// 连同登记的显示宽度一起带过去，否则缩小显示的图会马上按新地址重新下载。
pub fn reuse_cached_image(old_uri: &str, base_dir: Option<&Path>, new_uri: &str) {
    let old_key = cache_key_for(&normalize_uri(old_uri), base_dir);
    let new_key = cache_key_for(&normalize_uri(new_uri), base_dir);
    let Ok(mut s) = store().lock() else {
        return;
    };
    let Some(img) = s.entries.get(&old_key).and_then(|stored| stored.entry.image().cloned()) else {
        return;
    };
    if let Some(&width) = s.fit_widths.get(&old_key) {
        s.fit_widths.insert(new_key.clone(), width);
    }
    // 传完可能会删掉本地副本，动图改从新地址的磁盘缓存接着读
    if let (Some(animation), Some(path)) = (&img.animation, disk_cache_path(&normalize_uri(new_uri))) {
        animation.add_source(AnimSource::File(path));
    }
    s.insert(new_key, CacheEntry::Ready(img));
}

/// 获取已解码的图片（供 `Ctrl+C` 与“复制图片”直接写入系统剪贴板）。
pub fn get_cached_image(raw_uri: &str, base_dir: Option<&Path>) -> Option<Arc<CachedImage>> {
    let norm = normalize_uri(raw_uri);
    let key = cache_key_for(&norm, base_dir);
    if let Ok(s) = store().lock()
        && let Some(stored) = s.entries.get(&key)
        && let CacheEntry::Ready(img) | CacheEntry::Reloading(img) = &stored.entry
    {
        return Some(img.clone());
    }
    None
}

/// 判断已解码缓存图是否为内嵌了 Excalidraw 白板场景数据的 SVG（按内容检测，PicGo 重命名后依然有效）。
pub fn cached_image_has_embedded_scene(raw_uri: &str, base_dir: Option<&Path>) -> bool {
    get_cached_image(raw_uri, base_dir).is_some_and(|img| img.has_embedded_scene)
}

/// 判断图片当前是否正处于首次加载或重新加载中（供工具条按钮显示加载状态并防止重复触发）。
pub fn is_image_loading_or_reloading(raw_uri: &str, base_dir: Option<&Path>) -> bool {
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() {
        return false;
    }
    let key = cache_key_for(&norm, base_dir);
    is_entry_pending(&key)
}

/// 清除单张图片的磁盘缓存并在后台重新加载，返回完成通知通道：
/// - 若图片已在加载/重载中，直接返回 `None` 避免重复请求浪费网络与解码资源；
/// - 若图片当前已解码，则在后台重载完成前保留旧图尺寸与画面（`CacheEntry::Reloading`），
///   避免回退为占位图导致总文档高度骤减、滚动条莫名向上跳动；
/// - 若此前加载失败或尚未入库，立即置为 `Loading` 并启动后台加载，完成后通过 oneshot 通知结果。
pub fn reload_image(
    raw_uri: &str,
    base_dir: Option<&Path>,
) -> Option<futures::channel::oneshot::Receiver<Result<(), String>>> {
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() {
        return None;
    }
    let key = cache_key_for(&norm, base_dir);
    if let Ok(mut s) = store().lock() {
        match s.entries.get(&key).map(|st| st.entry.clone()) {
            Some(CacheEntry::Loading | CacheEntry::Reloading(_)) => return None,
            Some(CacheEntry::Ready(img)) => {
                s.insert(key.clone(), CacheEntry::Reloading(img));
            }
            _ => {
                s.insert(key.clone(), CacheEntry::Loading);
            }
        }
    } else {
        return None;
    }

    if is_remote_uri(&norm)
        && let Some(path) = disk_cache_path(&norm)
    {
        let _ = std::fs::remove_file(path);
    }

    notify_ui_refresh();

    let (tx, rx) = futures::channel::oneshot::channel();
    spawn_reload_with_notify(key, norm, base_dir.map(Path::to_path_buf), Some(tx));
    Some(rx)
}

/// 清除单张图片的磁盘缓存并在后台重新加载（单元测试兼容入口）。
#[cfg(test)]
fn invalidate_image(raw_uri: &str, base_dir: Option<&Path>) {
    let _ = reload_image(raw_uri, base_dir);
}

/// 后台重新加载一张图片：按当前显示解码宽度重解，完成后无缝替换并通过可选通道汇报结果。
fn spawn_reload(key_owned: String, norm_owned: String, base_owned: Option<std::path::PathBuf>) {
    spawn_reload_with_notify(key_owned, norm_owned, base_owned, None);
}

/// 派发一次图片加载：要联网下载的排到下载那一队，本地文件和已落盘的远程图不用等它们
fn run_image_load(norm: String, job: impl FnOnce() + Send + 'static) {
    run_bounded_image_job(ImageLane::Local, move || {
        let download = is_remote_uri(&norm) && disk_cache_path(&norm).is_none_or(|path| !path.is_file());
        if download {
            run_bounded_image_job(ImageLane::Network, job);
        } else {
            job();
        }
    });
}

fn spawn_reload_with_notify(
    key_owned: String,
    norm_owned: String,
    base_owned: Option<std::path::PathBuf>,
    done_tx: Option<futures::channel::oneshot::Sender<Result<(), String>>>,
) {
    run_image_load(norm_owned.clone(), move || {
        if !is_entry_pending(&key_owned) {
            return;
        }
        let res = load_for_display(&key_owned, &norm_owned, base_owned.as_deref());
        let outcome = match &res {
            Ok(_) => Ok(()),
            Err(err) => Err(err.clone()),
        };
        finish_display_load(key_owned, res);
        if let Some(tx) = done_tx {
            let _ = tx.send(outcome);
        }
    });
}

/// 这张图该解到多宽：登记过实际显示宽度（[`fit_display_width`]）就按它，否则按当前正文列最大宽。
fn decode_width_for(key: &str) -> u32 {
    store()
        .lock()
        .ok()
        .and_then(|s| s.fit_widths.get(key).map(|&(_, w)| w))
        .unwrap_or_else(display_decode_width)
}

/// 按显示解码宽度加载任意来源的图片（data: / 远程 / 本地）。
fn load_for_display(
    key: &str,
    norm: &str,
    base_dir: Option<&Path>,
) -> Result<(CachedImage, Option<Vec<u8>>), String> {
    let max_w = decode_width_for(key);
    if norm.starts_with("data:") {
        decode_data_uri_max(norm, max_w).map(|img| (img, None))
    } else if is_remote_uri(norm) {
        fetch_and_decode_remote(norm, max_w)
    } else if let Some(path) = resolve_local_image_path(norm, base_dir) {
        std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| decode_bytes_with_svg_upgrade(&bytes, path.to_str(), max_w))
            .map(|(img, svg)| (img.animated_from(AnimSource::File(path)), svg))
    } else {
        Err("image not found".to_string())
    }
}

/// 后台加载结束：回填缓存（文档已关则丢弃）、登记复杂 SVG 升级、唤醒重绘。
fn finish_display_load(key: String, res: Result<(CachedImage, Option<Vec<u8>>), String>) {
    if let Ok((img, _)) = &res
        && img.animation.is_some()
    {
        let old = store().lock().ok().and_then(|s| s.entries.get(&key)?.entry.image().cloned());
        if let Some(old) = old {
            img.continue_from(&old);
        }
    }
    let mut pending_svg = None;
    let mut inserted = false;
    if let Ok(mut s) = store().lock() {
        match res {
            Ok((img, svg_up)) => {
                inserted = s.insert_completed(key.clone(), CacheEntry::Ready(Arc::new(img)));
                if inserted {
                    pending_svg = svg_up;
                }
            }
            Err(_) => {
                inserted = s.insert_completed(key.clone(), CacheEntry::Failed);
            }
        }
    }
    if let Some(svg_bytes) = pending_svg {
        queue_browser_svg_upgrade(key, svg_bytes);
    }
    if inserted {
        notify_ui_refresh();
    }
}

/// 供后台同步拉取并解码（例如在用户复制尚未加载完成的图片时使用）。
pub fn load_image_blocking(raw_uri: &str, base_dir: Option<&Path>) -> Result<Arc<CachedImage>, String> {
    if let Some(hit) = get_cached_image(raw_uri, base_dir) {
        return Ok(hit);
    }
    let norm = normalize_uri(raw_uri);
    let key = cache_key_for(&norm, base_dir);
    let (decoded, pending_svg) = load_full_resolution(&norm, base_dir)
        .map_err(|e| if e == "image not found" { format!("image not found: {raw_uri}") } else { e })?;
    let arc = Arc::new(decoded);
    if let Ok(mut s) = store().lock() {
        s.insert(key.clone(), CacheEntry::Ready(arc.clone()));
    }
    if let Some(svg_bytes) = pending_svg {
        queue_browser_svg_upgrade(key, svg_bytes);
    }
    notify_ui_refresh();
    Ok(arc)
}

/// 加载 1600px 上限的清晰原图（复制到剪贴板、导出 Word 用）。
fn load_full_resolution(
    norm: &str,
    base_dir: Option<&Path>,
) -> Result<(CachedImage, Option<Vec<u8>>), String> {
    if norm.starts_with("data:") {
        decode_data_uri(norm).map(|img| (img, None))
    } else if is_remote_uri(norm) {
        fetch_and_decode_remote(norm, MAX_DECODE_WIDTH)
    } else if let Some(path) = resolve_local_image_path(norm, base_dir) {
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let (img, svg) = decode_bytes_with_svg_upgrade(&bytes, path.to_str(), MAX_DECODE_WIDTH)?;
        Ok((img.animated_from(AnimSource::File(path)), svg))
    } else {
        Err("image not found".to_string())
    }
}

/// 取清晰原图：缓存里那张若是按屏幕少解了像素，就从源图（远程走磁盘缓存）重解一张，不写回缓存。
/// 复制图片、导出 Word 用，避免拿到只够屏幕显示的缩小图。可能读盘或联网，请在后台线程调用。
pub fn load_image_full(raw_uri: &str, base_dir: Option<&Path>) -> Result<Arc<CachedImage>, String> {
    if let Some(hit) = get_cached_image(raw_uri, base_dir) {
        if !hit.is_display_reduced() {
            return Ok(hit);
        }
        let norm = normalize_uri(raw_uri);
        return load_full_resolution(&norm, base_dir).map(|(img, _)| Arc::new(img));
    }
    load_image_blocking(raw_uri, base_dir)
}

/// 看图弹窗用的原图：光栅图按原像素尺寸重新解码（超大图收在 4096px / 1200 万像素内），不写回缓存，
/// 用完由调用方释放；和缓存里那张一样大时直接共用缓存的那张。
/// SVG 另外带上矢量图，放大后能重画清楚；要靠浏览器才画得对的 SVG 只有 [`load_image_full`] 那一张位图。
/// 可能读盘或联网，请在后台线程调用。
pub fn load_image_original(raw_uri: &str, base_dir: Option<&Path>) -> Result<(Arc<CachedImage>, Option<VectorView>), String> {
    let norm = normalize_uri(raw_uri);
    let (bytes, hint, file) = if norm.starts_with("data:") {
        let (bytes, mime) = data_uri_bytes(&norm)?;
        (bytes, Some(mime), None)
    } else if is_remote_uri(&norm) {
        (read_remote_bytes(&norm)?, Some(norm.clone()), disk_cache_path(&norm))
    } else if let Some(path) = resolve_local_image_path(&norm, base_dir) {
        (std::fs::read(&path).map_err(|e| e.to_string())?, path.to_str().map(str::to_string), Some(path))
    } else {
        return Err("image not found".to_string());
    };
    let decoded = {
        let _permit = DecodePermit::acquire();
        decode_image_bytes_viewer(&bytes, hint.as_deref())
    };
    let Some(decoded) = decoded else {
        if !needs_browser_svg_raster(&bytes, hint.as_deref())
            && let Ok(vector) = VectorView::svg(&bytes, super::is_dark_mode())
        {
            return Ok((Arc::new(vector.overview()?), Some(vector)));
        }
        let shown = get_cached_image(raw_uri, base_dir).map_or_else(|| load_image_full(raw_uri, base_dir), Ok)?;
        return Ok((shown, None));
    };
    let img = decoded?;
    let hit = get_cached_image(raw_uri, base_dir);
    if let Some(hit) = &hit
        && hit.width == img.width
        && hit.height == img.height
    {
        return Ok((hit.clone(), None));
    }
    let img = match file {
        Some(path) => img.animated_from(AnimSource::File(path)),
        None if is_animated(&bytes) => img.animated_from(AnimSource::Bytes(bytes.into())),
        None => img,
    };
    if let Some(hit) = &hit {
        img.continue_from(hit);
    }
    Ok((Arc::new(img), None))
}

/// 图片原始字节：本地文件直接读，远程图先读磁盘缓存、没有再下载（并写盘）。
/// 有 IO，只在后台线程调用。
pub fn read_source_bytes(raw_uri: &str, base_dir: Option<&Path>) -> Result<Vec<u8>, String> {
    let norm = normalize_uri(raw_uri);
    if is_remote_uri(&norm) {
        read_remote_bytes(&norm)
    } else {
        let path = resolve_local_image_path(&norm, base_dir).ok_or_else(|| "image not found".to_string())?;
        std::fs::read(path).map_err(|e| e.to_string())
    }
}

/// 已经下载过的远程图片；没下载过就返回 `None`，不联网
pub fn cached_remote_bytes(url: &str) -> Option<Vec<u8>> {
    std::fs::read(disk_cache_path(url)?).ok()
}

/// 远程图片字节：先读磁盘缓存，没有再下载并写盘
fn read_remote_bytes(url: &str) -> Result<Vec<u8>, String> {
    if let Some(bytes) = cached_remote_bytes(url) {
        return Ok(bytes);
    }
    #[cfg(windows)]
    {
        let (status, _, bytes) = platform::fetch_url_bytes(url, "GET").map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status} for {url}"));
        }
        write_disk_cache(url, &bytes);
        Ok(bytes)
    }
    #[cfg(not(windows))]
    Err("remote image fetch requires Windows WinHTTP".to_string())
}

/// 复制图片到剪贴板用的高清 RGBA 位图：
/// - 缓存里已是原尺寸的非 SVG 光栅图：直接从内存取像素，零磁盘/网络 IO；
/// - 普通 SVG（不依赖浏览器特性）：按矢量原尺寸高倍光栅化，不受编辑区 760px 宽限制；
/// - 依赖浏览器的复杂 SVG：沿用已缓存或加载好的高保真位图；
/// - 大尺寸或缩小解码的光栅图：从原图按看图上限重解（不创建 GPU 纹理），原图不可读时回退内存缓存。
/// 可能读盘或联网，请在后台线程调用。
pub fn load_image_for_copy(raw_uri: &str, base_dir: Option<&Path>) -> Result<(Vec<u8>, u32, u32), String> {
    let norm = normalize_uri(raw_uri);
    let cached = get_cached_image(raw_uri, base_dir);
    if let Some(hit) = &cached
        && !hit.is_vector
        && !looks_like_svg_uri(&norm)
        && hit.is_original_size()
    {
        return Ok((hit.to_rgba()?, hit.width, hit.height));
    }

    let source = if norm.starts_with("data:") {
        data_uri_bytes(&norm).map(|(bytes, mime)| (bytes, Some(mime)))
    } else if is_remote_uri(&norm) {
        read_remote_bytes(&norm).map(|bytes| (bytes, Some(norm.clone())))
    } else if let Some(path) = resolve_local_image_path(&norm, base_dir) {
        std::fs::read(&path)
            .map_err(|e| e.to_string())
            .map(|bytes| (bytes, path.to_str().map(str::to_string)))
    } else {
        Err("image not found".to_string())
    };

    let (bytes, hint) = match source {
        Ok(src) => src,
        Err(err) => {
            if let Some(hit) = cached {
                return Ok((hit.to_rgba()?, hit.width, hit.height));
            }
            return Err(err);
        }
    };

    let decoded = {
        let _permit = DecodePermit::acquire();
        decode_raster_rgba_for_copy(&bytes, hint.as_deref())
    };
    if let Some(res) = decoded {
        return res;
    }

    if !needs_browser_svg_raster(&bytes, hint.as_deref())
        && let Ok(vector) = VectorView::svg(&bytes, super::is_dark_mode())
    {
        return vector.render_for_copy();
    }
    let fallback = cached.map_or_else(|| load_image_full(raw_uri, base_dir), Ok)?;
    Ok((fallback.to_rgba()?, fallback.width, fallback.height))
}

/// 解码图片字节流；若为含 `@font-face` / `<feDisplacementMap>` / `<foreignObject>` 等复杂 SVG：
/// 1. 优先秒读已落盘的 WebView2 高保真光栅缓存；
/// 2. 未命中时先用 `resvg` 立即产出初版预览，返回原始 SVG 字节供调用方在入库**之后**再登记 WebView2 升级队列（避免升级先完成被回填覆盖）。
fn decode_bytes_with_svg_upgrade(
    bytes: &[u8],
    hint: Option<&str>,
    max_width: u32,
) -> Result<(CachedImage, Option<Vec<u8>>), String> {
    // 只在后台线程调用（工作线程池、复制/导出的后台任务）：限制同时解码数，下载与读盘不受限
    let _permit = DecodePermit::acquire();
    if needs_browser_svg_raster(bytes, hint) {
        if let Some(hit) = read_svg_browser_cache(bytes) {
            return Ok((hit, None));
        }
        let fallback = decode_image_bytes_max(bytes, hint, max_width)?;
        return Ok((fallback, Some(bytes.to_vec())));
    }
    Ok((decode_image_bytes_max(bytes, hint, max_width)?, None))
}

fn fetch_and_decode_remote(url: &str, max_width: u32) -> Result<(CachedImage, Option<Vec<u8>>), String> {
    let disk_path = disk_cache_path(url);
    // 动图播放时从磁盘缓存里逐帧读
    let animated = |(img, svg): (CachedImage, _)| match &disk_path {
        Some(path) => (img.animated_from(AnimSource::File(path.clone())), svg),
        None => (img, svg),
    };
    // 1. 先检查磁盘缓存
    if let Some(disk_path) = &disk_path
        && let Ok(cached_bytes) = std::fs::read(disk_path)
    {
        if let Ok(decoded) = decode_bytes_with_svg_upgrade(&cached_bytes, Some(url), max_width) {
            return Ok(animated(decoded));
        }
        let _ = std::fs::remove_file(disk_path);
    }
    download_and_decode(url, max_width).map(animated)
}

/// 不看磁盘缓存，真的去下载一次：原生 WinHTTP（自动代理 + TLS 1.2/1.3 回退 + 自动解压）
fn download_and_decode(url: &str, max_width: u32) -> Result<(CachedImage, Option<Vec<u8>>), String> {
    #[cfg(windows)]
    let (status, content_type, bytes) =
        platform::fetch_url_bytes(url, "GET").map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let (status, content_type, bytes): (u16, Option<String>, Vec<u8>) =
        return Err("remote image fetch requires Windows WinHTTP".to_string());

    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status} for {url}"));
    }
    let hint = content_type.as_deref().or(Some(url));
    let decoded = decode_bytes_with_svg_upgrade(&bytes, hint, max_width)?;
    // 下载缓冲在写盘后立即释放，不随解码结果驻留
    write_disk_cache(url, &bytes);
    Ok(decoded)
}

/// 图床地址现在能否真的下载并解码出图（删粘贴图的本地副本之前用）：
/// 不看磁盘缓存，以前看过同一个地址不代表现在还打得开。不能在界面线程调用
pub fn remote_image_opens(url: &str) -> bool {
    let norm = normalize_uri(url);
    is_remote_uri(&norm) && download_and_decode(&norm, 64).is_ok()
}

/// 图片缓存查询结果（供 HTML 块等自定义渲染路径精准获取逻辑宽高并区分加载态/失败态）。
#[derive(Clone)]
pub enum ImageLookup {
    Ready(Arc<CachedImage>),
    Loading,
    Failed,
}

/// 查询或触发后台加载图片，并返回精确缓存状态（命中时同步刷新当前帧 LRU 钉住标记）。
pub fn lookup_image_or_load(raw_uri: &str, base_dir: Option<&Path>) -> ImageLookup {
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() {
        return ImageLookup::Failed;
    }

    let key = cache_key_for(&norm, base_dir);
    let sync_data_uri = norm.starts_with("data:") && norm.len() <= SYNC_DATA_URI_MAX_BYTES;
    if let Ok(mut s) = store().lock() {
        let hit = s.entries.get(&key).map(|st| match &st.entry {
            CacheEntry::Ready(img) | CacheEntry::Reloading(img) => ImageLookup::Ready(img.clone()),
            CacheEntry::Loading => ImageLookup::Loading,
            CacheEntry::Failed => ImageLookup::Failed,
        });
        if let Some(status) = hit {
            s.touch_entry(&key);
            // 窗口移到更高缩放的屏幕或切到宽版后，按屏幕少解了像素的图在后台按新宽度重解（期间照常显示旧图）
            // 已按实际显示宽度解码的图由 `fit_display_width` 负责，这里不再按最大列宽把它拉大
            if let ImageLookup::Ready(img) = &status
                && !s.fit_widths.contains_key(&key)
            {
                let needed = display_decode_width();
                if img.is_display_reduced() && needed > img.width + 16 {
                    let img = img.clone();
                    s.insert(key.clone(), CacheEntry::Reloading(img));
                    drop(s);
                    spawn_reload(key, norm, base_dir.map(Path::to_path_buf));
                }
            }
            return status;
        }
        if !sync_data_uri {
            // 在同一把锁内写入 Loading，消除并发查询的 TOCTOU 重复下载窗口
            s.insert(key.clone(), CacheEntry::Loading);
        }
    }

    // 1. 内联 data: URI（极小图直接解码，大图移至后台线程避免阻塞滚动帧）
    if norm.starts_with("data:") {
        if sync_data_uri {
            return match decode_data_uri(&norm) {
                Ok(img) => {
                    let arc = Arc::new(img);
                    if let Ok(mut s) = store().lock() {
                        s.insert(key, CacheEntry::Ready(arc.clone()));
                    }
                    ImageLookup::Ready(arc)
                }
                Err(_) => {
                    if let Ok(mut s) = store().lock() {
                        s.insert(key, CacheEntry::Failed);
                    }
                    ImageLookup::Failed
                }
            };
        }
        let uri_owned = norm;
        run_bounded_image_job(ImageLane::Local, move || {
            if !is_entry_pending(&key) {
                return;
            }
            let res = {
                let _permit = DecodePermit::acquire();
                decode_data_uri_max(&uri_owned, decode_width_for(&key))
            };
            let mut inserted = false;
            if let Ok(mut s) = store().lock() {
                inserted = match res {
                    Ok(img) => s.insert_completed(key, CacheEntry::Ready(Arc::new(img))),
                    Err(_) => s.insert_completed(key, CacheEntry::Failed),
                };
            }
            if inserted {
                notify_ui_refresh();
            }
        });
        return ImageLookup::Loading;
    }

    // 2. 本地文件：路径探测、磁盘读取与图片/SVG 解码全部移至后台线程，确保滚动热路径零 I/O 阻塞
    if !is_remote_uri(&norm) {
        let norm_owned = norm;
        let base_owned = base_dir.map(Path::to_path_buf);
        run_bounded_image_job(ImageLane::Local, move || {
            if !is_entry_pending(&key) {
                return;
            }
            let res = load_for_display(&key, &norm_owned, base_owned.as_deref());
            finish_display_load(key, res);
        });
        return ImageLookup::Loading;
    }

    // 3. 远程 HTTP/HTTPS 图片：标记 Loading 并在后台线程拉取 + 落盘缓存 + 解码
    let url_owned = norm;
    run_image_load(url_owned.clone(), move || {
        if !is_entry_pending(&key) {
            return;
        }
        let res = fetch_and_decode_remote(&url_owned, decode_width_for(&key));
        finish_display_load(key, res);
    });
    ImageLookup::Loading
}

/// 渲染时报告这张图实际画多宽（逻辑像素）：光栅图按这个宽度 × 窗口缩放重新解码，让 GPU 一个纹素对一个屏幕像素地画。
///
/// 以前统一按「正文列最大宽 × 缩放」解码，视口比最大列窄、HTML 卡片有内边距、表格或写了 `width` 的图，
/// 纹理都比实际显示宽，再由 GPU 双线性缩小，细字会发虚、起锯齿。按实际宽度解码既更清晰，也只存屏幕上用得到的像素。
///
/// - 同一帧里同一张图画在几处时取最大宽度；
/// - 不超过原图（1600px 上限下的逻辑宽）：原图本来就小的不放大重解；
/// - SVG（按 2× 光栅）与内嵌白板场景的图不处理；
/// - 正在加载或重解时不重复派发，后台解完后照常显示旧图，不闪占位。
pub fn fit_display_width(raw_uri: &str, base_dir: Option<&Path>, logical_width: f32) {
    if !logical_width.is_finite() || logical_width < 1.0 {
        return;
    }
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() {
        return;
    }
    let key = cache_key_for(&norm, base_dir);
    let want = super::device_px(logical_width);
    let Ok(mut s) = store().lock() else {
        return;
    };
    let Some(CacheEntry::Ready(img)) = s.entries.get(&key).map(|st| &st.entry) else {
        return;
    };
    let img = img.clone();
    // 像素比逻辑尺寸多的是 2× 光栅的 SVG，与内嵌白板场景的图一样不按显示宽重解
    if img.has_embedded_scene || img.width as f32 > img.logical_width + 0.5 {
        return;
    }
    let source_w = (img.logical_width.round() as u32).clamp(1, MAX_DECODE_WIDTH);
    let mut target = want.clamp(1, source_w);
    let frame = s.render_gen;
    if let Some(&(prev_gen, prev_w)) = s.fit_widths.get(&key)
        && prev_gen == frame
    {
        target = target.max(prev_w);
    }
    s.fit_widths.insert(key.clone(), (frame, target));
    // 差一两个像素看不出来，也免得窗口缩放时反复重解
    if img.width.abs_diff(target) <= 2 {
        return;
    }
    s.insert(key.clone(), CacheEntry::Reloading(img));
    drop(s);
    spawn_reload(key, norm, base_dir.map(Path::to_path_buf));
}

fn is_entry_pending(key: &str) -> bool {
    store()
        .lock()
        .map(|s| {
            matches!(
                s.entries.get(key).map(|st| &st.entry),
                Some(CacheEntry::Loading | CacheEntry::Reloading(_))
            )
        })
        .unwrap_or(false)
}

/// 供 `editor_host::RenderContext` 与 `TextView::image_source` 统一调用的图片解析入口：
/// 始终返回立即可测量的 `ImageSource::Render(...)`，加载完成后自动唤醒界面刷新。
pub fn resolve_image_source(
    uri: &SharedUri,
    base_dir: Option<&Path>,
    dark: bool,
    is_zh: bool,
) -> ImageSource {
    match lookup_image_or_load(uri.as_ref(), base_dir) {
        ImageLookup::Ready(img) => {
            super::round_when_drawn(&img.render_image);
            ImageSource::Render(img.render_image.clone())
        }
        ImageLookup::Loading => ImageSource::Render(loading_placeholder_image(dark, is_zh)),
        ImageLookup::Failed => ImageSource::Render(error_placeholder_image(dark, is_zh)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::media::image_cache::decode::{
        decode_image_bytes, encode_rgba_to_png, rasterize_path_svg_bytes, rasterize_svg_bytes,
    };
    use crate::media::image_cache::{ImageStore, percent_decode_utf8, set_display_column};

    #[test]
    fn percent_decode_handles_utf8_chinese_and_spaces() {
        assert_eq!(
            percent_decode_utf8("assets/%E6%88%AA%E5%9B%BE%201.png"),
            "assets/截图 1.png"
        );
        assert_eq!(percent_decode_utf8("plain_100%_name.png"), "plain_100%_name.png");
    }

    #[test]
    fn normalize_uri_handles_protocol_relative_and_angle_brackets() {
        assert_eq!(
            normalize_uri(" <//cdn.example.com/a.png> "),
            "https://cdn.example.com/a.png"
        );
    }

    #[test]
    fn rasterize_svg_produces_valid_png_and_render_image() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#;
        let (cached, w, h) = rasterize_svg_bytes(svg, 760.0, 2.0).unwrap();
        assert_eq!((w as u32, h as u32), (40, 20));
        assert_eq!((cached.width, cached.height), (80, 40));
        assert_eq!((cached.logical_width as u32, cached.logical_height as u32), (40, 20));
        assert!(cached.to_png().unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(cached.to_rgba().unwrap().len(), 80 * 40 * 4);
    }

    #[test]
    fn browser_svg_raster_detection_targets_only_complex_browser_svgs() {
        let simple_badge = br##"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="20"><rect width="90" height="20" fill="#2f6feb"/></svg>"##;
        assert!(!needs_browser_svg_raster(simple_badge, Some("image/svg+xml")));

        let star_history = br#"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="533"><defs><style>@font-face{font-family:"xkcd";}</style></defs><filter id="xkcdify"><feTurbulence/><feDisplacementMap/></filter></svg>"#;
        assert!(needs_browser_svg_raster(star_history, None));

        let foreign = br#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject width="100" height="50"></foreignObject></svg>"#;
        assert!(needs_browser_svg_raster(foreign, None));
    }

    /// 图床先正常、后来 404：第二次不能因为磁盘上有缓存就当作打得开
    #[cfg(windows)]
    #[test]
    fn remote_image_opens_only_when_the_host_really_serves_a_picture() {
        use std::io::{Read, Write};
        let png = encode_rgba_to_png(&[200u8; 4 * 4 * 4], 4, 4).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/plume-opens-{}.png", server.local_addr().unwrap(), std::process::id());
        let replies = [("200 OK", png), ("404 Not Found", Vec::new()), ("200 OK", b"<html>login</html>".to_vec())];
        let host = std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = server.accept().unwrap();
                let _ = stream.read(&mut [0u8; 4096]);
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let opened = [(); 3].map(|_| remote_image_opens(&url));
        if let Some(path) = disk_cache_path(&url) {
            let _ = std::fs::remove_file(path);
        }
        assert_eq!(opened, [true, false, false]);
        host.join().unwrap();
        assert!(!remote_image_opens(&url), "图床连不上");
    }

    #[test]
    fn rounded_document_images_keep_their_corner_pixels() {
        use crate::media::image_cache::corner_radius;
        assert_eq!(corner_radius(219.0, 400.0), 0.0);
        assert_eq!(corner_radius(400.0, 119.0), 0.0);
        assert!(corner_radius(220.0, 120.0) > 0.0);

        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="200"><rect width="300" height="200" fill="red"/></svg>"#;
        let (cached, _, _) = rasterize_svg_bytes(svg, 760.0, 1.0).unwrap();
        let path = "C:/plume-rounded-test/a.png";
        seed_cached_image(path, None, cached);
        let ImageSource::Render(drawn) = resolve_image_source(&path.into(), None, false, true) else {
            panic!("the image is ready");
        };
        let ImageLookup::Ready(cached) = lookup_image_or_load(path, None) else {
            panic!("the image is ready");
        };
        assert_eq!(drawn.id, cached.render_image.id);
        let rgba = cached.to_rgba().unwrap();
        assert_eq!((&rgba[..4], &rgba[rgba.len() - 4..]), (&[255, 0, 0, 255][..], &[255, 0, 0, 255][..]));
    }

    #[test]
    fn uploaded_image_keeps_its_picture_without_downloading_again() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><rect width="120" height="80" fill="blue"/></svg>"#;
        let (mut cached, _, _) = rasterize_svg_bytes(svg, 760.0, 1.0).unwrap();
        // 按表格列宽少解了像素的图：没带上登记的宽度，查一次就会去下载大图
        (cached.logical_width, cached.logical_height) = (480.0, 320.0);
        let (local, remote) = ("C:/plume-reuse-test/a.png", "https://img.example.invalid/reuse-test.png");
        seed_cached_image(local, None, cached);
        fit_display_width(local, None, 120.0);
        reuse_cached_image(local, None, remote);
        assert!(matches!(lookup_image_or_load(remote, None), ImageLookup::Ready(_)));
        assert!(!is_image_loading_or_reloading(remote, None));
    }

    #[test]
    fn invalidate_ready_image_keeps_existing_image_while_reloading() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><rect width="120" height="80" fill="blue"/></svg>"#;
        let (cached, _, _) = rasterize_svg_bytes(svg, 760.0, 1.0).unwrap();
        let data_uri = format!(
            "data:image/png;base64,{}",
            base64_encode(&cached.to_png().unwrap())
        );
        let expected_size = (cached.width, cached.height);
        seed_cached_image(&data_uri, None, cached);

        invalidate_image(&data_uri, None);

        // 刚触发重载时必须立即仍能命中旧图尺寸，且重复触发重载应被去重拦截
        let immediate = get_cached_image(&data_uri, None).expect("cached image preserved during reload");
        assert_eq!((immediate.width, immediate.height), expected_size);
        assert!(
            reload_image(&data_uri, None).is_none() || !is_image_loading_or_reloading(&data_uri, None),
            "in-flight reload must deduplicate duplicate triggers"
        );

        // 等待后台解码完成，仍保持正确尺寸并转为 Ready
        for _ in 0..50 {
            if let Ok(s) = store().lock() {
                let key = cache_key_for(&normalize_uri(&data_uri), None);
                if matches!(s.entries.get(&key).map(|st| &st.entry), Some(CacheEntry::Ready(_))) {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reloaded = get_cached_image(&data_uri, None).expect("reloaded image ready");
        assert_eq!((reloaded.width, reloaded.height), expected_size);
    }

    fn make_dummy_cached(w: u32, h: u32) -> Arc<CachedImage> {
        // 复用 1×1 RenderImage，但声明真实像素宽高以零开销模拟大图字节预算。
        let render_image = super::super::decode::rgba_to_render_image(&[0, 0, 0, 255], 1, 1)
            .expect("1x1 dummy render image");
        Arc::new(CachedImage {
            render_image,
            width: w,
            height: h,
            logical_width: w as f32,
            logical_height: h as f32,
            has_embedded_scene: false,
            is_vector: false,
            animation: None,
        })
    }

    #[test]
    fn active_frame_images_never_thrash_and_offscreen_images_evict_cleanly() {
        // 复现图片很多的长文档场景：20 张大图合计 200MB，超过 128MB 字节预算。
        // 在同一渲染帧内的活跃工作集必须被钉住（零淘汰、零重载死循环）；
        // 滚离视野 2 帧后，旧图必须按真 LRU 正常淘汰回收到预算内。
        let budget_bytes = 64 * 1024 * 1024; // 64 MB
        let mut s = ImageStore::default();
        s.begin_render_frame(); // frame 1

        // 模拟一帧内有 10 张 10MB 大图（总计 100MB > 64MB）先后加载完成
        for i in 0..10 {
            let key = format!("https://example.com/img-{i}.png");
            s.insert_with_budget(key.clone(), CacheEntry::Loading, false, 96, budget_bytes);
            // 1600×1600×4 = 10.24MB
            let img = make_dummy_cached(1600, 1600);
            s.insert_with_budget(key, CacheEntry::Ready(img), true, 96, budget_bytes);
        }
        // 全部 10 张都在 frame 1 内活跃，必须全部保留，不得互相淘汰触发无限上下跳动
        assert_eq!(s.entries.len(), 10);

        // 下一帧再次渲染这 10 张图，全部命中缓存并更新 LRU，零缺失
        s.begin_render_frame(); // frame 2
        for i in 0..10 {
            let key = format!("https://example.com/img-{i}.png");
            assert!(
                matches!(s.entries.get(&key).map(|st| &st.entry), Some(CacheEntry::Ready(_))),
                "active image {i} must stay cached across frames"
            );
            s.touch_entry(&key);
        }

        // 用户滚动到文档下方（接下来的 2 帧不再访问 img-0..img-7，只保留 img-8..img-9）
        s.begin_render_frame(); // frame 3
        s.touch_entry("https://example.com/img-8.png");
        s.touch_entry("https://example.com/img-9.png");
        s.begin_render_frame(); // frame 4
        s.touch_entry("https://example.com/img-8.png");
        s.touch_entry("https://example.com/img-9.png");

        // 新进入视口的 img-10 加载完成时，离屏旧图 img-0..img-4 必须被回收至 <= 64MB，
        // 而仍活跃的 img-8、img-9、img-10 必须保留
        let new_img = make_dummy_cached(1600, 1600);
        s.insert_with_budget(
            "https://example.com/img-10.png".to_string(),
            CacheEntry::Ready(new_img),
            false,
            96,
            budget_bytes,
        );
        assert!(s.total_bytes <= budget_bytes);
        assert!(s.entries.contains_key("https://example.com/img-8.png"));
        assert!(s.entries.contains_key("https://example.com/img-9.png"));
        assert!(s.entries.contains_key("https://example.com/img-10.png"));
        assert!(!s.entries.contains_key("https://example.com/img-0.png"));
    }

    #[test]
    fn byte_eviction_never_drops_loading_or_failed_entries() {
        let budget_bytes = 12 * 1024 * 1024;
        let mut s = ImageStore::default();
        s.begin_render_frame(); // frame 1
        s.insert_with_budget("loading".to_string(), CacheEntry::Loading, false, 96, budget_bytes);
        s.insert_with_budget("failed".to_string(), CacheEntry::Failed, false, 96, budget_bytes);
        s.insert_with_budget(
            "old-big".to_string(),
            CacheEntry::Ready(make_dummy_cached(1600, 1600)),
            false,
            96,
            budget_bytes,
        );
        // 推进 2 帧使 old-big 过期
        s.begin_render_frame();
        s.begin_render_frame();
        // 插入新大图超过预算：应淘汰 old-big，而 0 字节的 Loading 与 Failed 不得被淘汰
        s.insert_with_budget(
            "new-big".to_string(),
            CacheEntry::Ready(make_dummy_cached(1600, 1600)),
            false,
            96,
            budget_bytes,
        );
        assert!(!s.entries.contains_key("old-big"));
        assert!(s.entries.contains_key("new-big"));
        assert!(s.entries.contains_key("loading"));
        assert!(s.entries.contains_key("failed"));
    }

    #[test]
    fn scaled_decode_dims_reduces_large_screenshots_and_preserves_small_images() {
        assert_eq!(super::super::decode::scaled_decode_dims(2400, 1425), Some((1600, 950)));
        assert_eq!(super::super::decode::scaled_decode_dims(2560, 1229), Some((1600, 768)));
        assert_eq!(super::super::decode::scaled_decode_dims(1130, 270), None);
        assert_eq!(super::super::decode::scaled_decode_dims(800, 600), None);
    }

    #[test]
    fn clear_and_prune_reclaim_memory_and_block_zombie_completions() {
        let mut s = ImageStore::default();
        s.begin_render_frame();
        s.insert("doc1-ready".to_string(), CacheEntry::Ready(make_dummy_cached(1600, 1000)));
        s.insert("doc1-loading".to_string(), CacheEntry::Loading);
        s.insert("doc2-ready".to_string(), CacheEntry::Ready(make_dummy_cached(800, 600)));

        // 关闭 doc1，只保留 doc2：doc1 的已解码与加载中条目都应立即回收
        let mut keep = HashSet::new();
        keep.insert("doc2-ready".to_string());
        s.prune_keeping(&keep);
        assert!(!s.entries.contains_key("doc1-ready"));
        assert!(!s.entries.contains_key("doc1-loading"));
        assert!(s.entries.contains_key("doc2-ready"));
        assert_eq!(s.total_bytes, 800 * 600 * 4);

        // doc1 在途后台线程晚到回填，必须被拒绝，不得重新灌回内存
        assert!(!s.insert_completed(
            "doc1-loading".to_string(),
            CacheEntry::Ready(make_dummy_cached(1600, 1000)),
        ));
        assert!(!s.entries.contains_key("doc1-loading"));

        // 关闭最后一个文档：全量清空至 0 字节
        s.clear_all();
        assert!(s.entries.is_empty());
        assert_eq!(s.total_bytes, 0);
    }

    #[test]
    fn offscreen_gpu_textures_release_and_retouch_cancels() {
        let mut s = ImageStore::default();
        s.begin_render_frame(); // gen 1
        s.insert("a".to_string(), CacheEntry::Ready(make_dummy_cached(800, 600)));
        s.insert("b".to_string(), CacheEntry::Ready(make_dummy_cached(800, 600)));
        s.insert("loading".to_string(), CacheEntry::Loading);

        // 一直在屏上的 a 每帧被引用；b 离屏
        for _ in 0..4 {
            s.begin_render_frame();
            s.touch_entry("a");
        }
        let released = s.take_gpu_releases();
        assert_eq!(released.len(), 1, "only offscreen b is released; a stays, Loading has no texture");
        assert!(s.entries.contains_key("b"), "CPU pixels kept so layout and re-upload need no reload");
        assert_eq!(s.total_bytes, 2 * 800 * 600 * 4);

        // b 再次离屏后登记释放，但在主线程执行释放前又被渲染引用：撤销释放
        s.touch_entry("b");
        for _ in 0..4 {
            s.begin_render_frame();
            s.touch_entry("a");
        }
        s.touch_entry("b");
        assert!(s.take_gpu_releases().is_empty(), "retouched texture must not be dropped");
    }

    #[test]
    fn display_width_decode_keeps_logical_size_and_flags_reduction() {
        let rgba = vec![200u8; 2400 * 100 * 4];
        let png = encode_rgba_to_png(&rgba, 2400, 100).unwrap();

        let screen = super::super::decode::decode_image_bytes_max(&png, None, 820).unwrap();
        assert_eq!((screen.width, screen.height), (820, 34));
        // 逻辑尺寸与旧版 1600px 上限一致，HTML 卡片与 Word 导出算出的显示尺寸不变
        assert_eq!((screen.logical_width, screen.logical_height), (1600.0, 67.0));
        assert!(screen.is_display_reduced());

        let full = decode_image_bytes(&png, None).unwrap();
        assert_eq!((full.width, full.height), (1600, 67));
        assert!(!full.is_display_reduced());

        // 小于目标宽度的图原样解码
        let small = encode_rgba_to_png(&vec![1u8; 300 * 20 * 4], 300, 20).unwrap();
        let small = super::super::decode::decode_image_bytes_max(&small, None, 820).unwrap();
        assert_eq!(small.width, 300);
        assert!(!small.is_display_reduced());
    }

    #[test]
    fn display_column_width_is_clamped_between_column_and_cap() {
        set_display_column(820.0, 1.0);
        assert_eq!(display_decode_width(), 820);
        set_display_column(820.0, 1.5);
        assert_eq!(display_decode_width(), 1230);
        set_display_column(1100.0, 2.0);
        assert_eq!(display_decode_width(), MAX_DECODE_WIDTH);
        set_display_column(820.0, 0.5);
        assert_eq!(display_decode_width(), 820, "never below the column width");
        set_display_column(1100.0, 1.0);
        // 宽版纸面 + 高倍缩放（col > MAX_DECODE_WIDTH）及非有限值不得因 clamp(min > max) 崩溃
        set_display_column(2200.0, 1.5);
        assert_eq!(display_decode_width(), MAX_DECODE_WIDTH);
        set_display_column(f32::NAN, 1.5);
        assert_eq!(display_decode_width(), 2);
        set_display_column(MAX_DECODE_WIDTH as f32, 1.0);
    }

    #[test]
    fn looks_like_svg_and_local_path_and_aspect_ratio_fixes() {
        let png = encode_rgba_to_png(&[255, 0, 0, 255], 1, 1).unwrap();
        assert!(
            !super::super::decode::looks_like_svg(&png, Some("https://cdn.example.com/svg-preview/pic.png")),
            "real PNG must not be misclassified as SVG just because URL contains 'svg'"
        );
        assert!(super::super::decode::looks_like_svg(b"<svg></svg>", None));

        // 含 %23 与 #fragment 的本地图片应准确解析
        let dir = std::env::temp_dir().join(format!("plume-img-hash-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("C#.png");
        std::fs::write(&file, &png).unwrap();
        let resolved = resolve_local_image_path("C%23.png#dark?v=1", Some(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(resolved, Some(file));

        // 极端高窄 SVG 等比限幅至 3200px，不拉伸宽高比
        let tall_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="4000"><rect width="400" height="4000" fill="green"/></svg>"#;
        let (cached, _, _) = rasterize_svg_bytes(tall_svg, 760.0, 2.0).unwrap();
        assert_eq!(cached.height, 3200);
        assert_eq!(cached.width, 320);

        // 纯路径 SVG 不需要加载系统字体库；含 <text> 的 SVG 才需要
        assert!(!super::super::decode::svg_needs_fonts(tall_svg));
        assert!(super::super::decode::svg_needs_fonts(
            br#"<svg xmlns="http://www.w3.org/2000/svg"><TEXT x="0" y="10">hi</TEXT></svg>"#
        ));
        let path_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><path d="M0 0 L40 20" stroke="#000"/></svg>"##;
        let (path_img, lw, lh) = rasterize_path_svg_bytes(path_svg, 760.0, 2.0).unwrap();
        assert_eq!((path_img.width, path_img.height), (80, 40));
        assert_eq!((lw, lh), (40.0, 20.0));
    }

    #[test]
    fn release_all_gpu_textures_drops_resident_entries_once_and_keeps_cpu_cache() {
        let mut s = ImageStore::default();
        s.begin_render_frame();
        s.insert("a".to_string(), CacheEntry::Ready(make_dummy_cached(400, 300)));
        s.insert("b".to_string(), CacheEntry::Ready(make_dummy_cached(400, 300)));
        s.insert("loading".to_string(), CacheEntry::Loading);

        s.release_all_gpu_textures();
        let released = s.take_gpu_releases();
        assert_eq!(released.len(), 2, "both ready textures released on Home/Source transition");
        assert_eq!(s.entries.len(), 3, "CPU cache preserved for instant return");

        // 再次调用应为 O(1) 无操作
        s.release_all_gpu_textures();
        assert!(s.take_gpu_releases().is_empty());

        // 切回所见即所得后重新触摸：再次标记为常驻 GPU，下次离开还能释放
        s.touch_entry("a");
        s.release_all_gpu_textures();
        assert_eq!(s.take_gpu_releases().len(), 1);
    }

    #[test]
    fn load_image_for_copy_renders_wide_svg_at_high_res_even_when_cached_at_760px() {
        let dir = std::env::temp_dir().join(format!("plume-svg-copy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let svg_file = dir.join("diagram.svg");
        let wide_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="600"><rect width="2000" height="600" fill="teal"/></svg>"#;
        std::fs::write(&svg_file, wide_svg).unwrap();

        // 模拟编辑区先按 760px 上限缓存了这张 SVG（1520×456）
        let (display_img, _, _) = rasterize_svg_bytes(wide_svg, 760.0, 2.0).unwrap();
        assert_eq!((display_img.width, display_img.height), (1520, 456));
        seed_cached_image("diagram.svg", Some(&dir), display_img);

        let (rgba, w, h) = load_image_for_copy("diagram.svg", Some(&dir)).unwrap();
        assert_eq!((w, h), (6000, 1800));
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);

        // 大于 1600px 的普通光栅图复制时也保留原图分辨率
        let png_file = dir.join("wide.png");
        let png = encode_rgba_to_png(&vec![180u8; 2400 * 100 * 4], 2400, 100).unwrap();
        std::fs::write(&png_file, &png).unwrap();
        let display_png = super::super::decode::decode_image_bytes_max(&png, None, 820).unwrap();
        seed_cached_image("wide.png", Some(&dir), display_png);

        let (rgba, w, h) = load_image_for_copy("wide.png", Some(&dir)).unwrap();
        assert_eq!((w, h), (2400, 100));
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);

        // 无 `.svg` 后缀且以 1× 缓存（width == logical_width）的本地矢量文件也必须走 3× 高清矢量通道
        let no_ext_path = dir.join("diagram_no_ext");
        let small_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#06c"/></svg>"##;
        std::fs::write(&no_ext_path, small_svg).unwrap();
        let (cached_1x, _, _) = rasterize_svg_bytes(small_svg.as_bytes(), 760.0, 1.0).unwrap();
        assert_eq!(cached_1x.width, 200);
        assert!(cached_1x.is_vector);
        seed_cached_image("diagram_no_ext", Some(&dir), cached_1x);
        let (_, nw, nh) = load_image_for_copy("diagram_no_ext", Some(&dir)).unwrap();
        assert_eq!((nw, nh), (600, 300), "1x cached extensionless SVG must still copy at 3x");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn base64_encode(input: &[u8]) -> String {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
            out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
        }
        out
    }
}
