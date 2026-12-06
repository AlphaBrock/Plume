//! 视频元数据 / 封面帧提取缓存 与 基于 Windows WebView2 的行内嵌入式 HTML5 视频播放器。
//! - 封面与时长缓存存放在 `%APPDATA%/Plume/video-cache/`
//! - 行内播放通过 `ICoreWebView2_3::SetVirtualHostNameToFolderMapping` 映射本地视频所在目录，
//!   实现原生硬件加速解码、HTTP Range 拖动进度条、音频输出、倍速与全屏播放（零外部播放依赖）。

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::media::image_cache::{self, CachedImage, fnv1a_64, is_remote_uri, normalize_uri, resolve_local_image_path};
use crate::storage;

const MAX_MEMORY_METAS: usize = 64;
/// 视频元数据与封面帧提取固定后台线程池大小，避免多视频文档同时并发启动大量 `ffprobe`/`ffmpeg` 子进程。
const MAX_VIDEO_META_WORKERS: usize = 2;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DiskVideoMeta {
    duration_secs: Option<f32>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Clone, Default)]
pub struct VideoMeta {
    pub poster: Option<Arc<CachedImage>>,
    pub duration_secs: Option<f32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone)]
enum MetaEntry {
    Loading,
    Ready(Arc<VideoMeta>),
}

fn meta_store() -> &'static Mutex<HashMap<String, MetaEntry>> {
    static STORE: OnceLock<Mutex<HashMap<String, MetaEntry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn video_cache_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = storage::data_dir()?.join("video-cache");
        let _ = std::fs::create_dir_all(&dir);
        Some(dir)
    })
    .clone()
}

/// 纯字符串构造缓存键：热路径命中时不触发任何文件系统 `is_file()` 系统调用。
fn cache_key(raw_uri: &str, base_dir: Option<&Path>) -> String {
    let norm = normalize_uri(raw_uri);
    if norm.is_empty() || is_remote_uri(&norm) {
        norm
    } else if let Some(dir) = base_dir {
        format!("rel:{}|{}", dir.to_string_lossy().to_lowercase(), norm)
    } else {
        format!("raw:{}", norm.to_lowercase())
    }
}

/// 解析视频源为本地绝对路径（远程 HTTP/HTTPS 返回 `None`）。
pub fn resolve_local_video_path(raw_uri: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    resolve_local_image_path(raw_uri, base_dir)
}

/// 格式化视频时长为 `mm:ss` 或 `h:mm:ss`。
pub fn format_duration(secs: f32) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return String::new();
    }
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 清空视频封面图内存缓存并登记释放 GPU 纹理（关闭最后文档回主页时调用）。
pub fn clear_memory_cache() {
    if let Ok(mut map) = meta_store().lock() {
        for (_, prev) in map.drain() {
            if let MetaEntry::Ready(meta) = prev {
                if let Some(poster) = &meta.poster {
                    image_cache::queue_drop_image(poster.render_image.clone());
                }
            }
        }
        map.shrink_to_fit();
    }
}

struct VideoMetaTask {
    raw_uri: String,
    base_dir: Option<PathBuf>,
    key: String,
}

struct VideoMetaPool {
    queue: Mutex<VecDeque<VideoMetaTask>>,
    cv: Condvar,
}

impl VideoMetaPool {
    fn global() -> &'static Self {
        static POOL: OnceLock<VideoMetaPool> = OnceLock::new();
        POOL.get_or_init(|| {
            let pool = VideoMetaPool {
                queue: Mutex::new(VecDeque::new()),
                cv: Condvar::new(),
            };
            // 先把结构体初始化进静态槽位后再启动工作线程，下面改为 OnceLock 启动
            pool
        })
    }

    fn spawn(&self, task: VideoMetaTask) {
        static WORKERS_STARTED: OnceLock<()> = OnceLock::new();
        WORKERS_STARTED.get_or_init(|| {
            for idx in 0..MAX_VIDEO_META_WORKERS {
                let _ = std::thread::Builder::new()
                    .name(format!("plume-video-meta-{idx}"))
                    .spawn(|| {
                        let pool = VideoMetaPool::global();
                        loop {
                            let task = {
                                let mut q = pool
                                    .queue
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                while q.is_empty() {
                                    q = pool
                                        .cv
                                        .wait(q)
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                }
                                q.pop_front()
                            };
                            let Some(task) = task else { continue };
                            let local_path =
                                resolve_local_video_path(&task.raw_uri, task.base_dir.as_deref());
                            let meta = Arc::new(load_or_extract_meta(
                                &task.key,
                                local_path.as_deref(),
                            ));
                            let mut accepted = false;
                            if let Ok(mut map) = meta_store().lock() {
                                if map.contains_key(&task.key) {
                                    accepted = true;
                                    if let Some(MetaEntry::Ready(prev)) =
                                        map.insert(task.key, MetaEntry::Ready(meta.clone()))
                                    {
                                        if let Some(poster) = &prev.poster {
                                            image_cache::queue_drop_image(
                                                poster.render_image.clone(),
                                            );
                                        }
                                    }
                                }
                            }
                            if !accepted {
                                if let Some(poster) = &meta.poster {
                                    image_cache::queue_drop_image(poster.render_image.clone());
                                }
                            } else {
                                image_cache::notify_ui_refresh();
                            }
                        }
                    });
            }
        });
        let mut q = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.push_back(task);
        self.cv.notify_one();
    }
}

/// 获取指定视频的封面图与元信息；若尚未加载则在受限后台线程池异步提取并唤醒 UI 重绘。
pub fn get_video_meta(raw_uri: &str, base_dir: Option<&Path>) -> Option<Arc<VideoMeta>> {
    let key = cache_key(raw_uri, base_dir);
    if key.is_empty() {
        return None;
    }
    {
        let mut map = meta_store().lock().ok()?;
        if let Some(entry) = map.get(&key) {
            return match entry {
                MetaEntry::Ready(meta) => Some(meta.clone()),
                MetaEntry::Loading => None,
            };
        }
        if map.len() >= MAX_MEMORY_METAS {
            for (_, prev) in map.drain() {
                if let MetaEntry::Ready(meta) = prev {
                    if let Some(poster) = &meta.poster {
                        image_cache::queue_drop_image(poster.render_image.clone());
                    }
                }
            }
        }
        map.insert(key.clone(), MetaEntry::Loading);
    }

    VideoMetaPool::global().spawn(VideoMetaTask {
        raw_uri: raw_uri.to_string(),
        base_dir: base_dir.map(Path::to_path_buf),
        key,
    });
    None
}

fn disk_cache_paths(key: &str, mtime_tag: u64) -> Option<(PathBuf, PathBuf)> {
    let dir = video_cache_dir()?;
    let hash = fnv1a_64(&[key.as_bytes(), &mtime_tag.to_le_bytes()]);
    Some((
        dir.join(format!("{hash:016x}.json")),
        dir.join(format!("{hash:016x}.png")),
    ))
}

fn file_mtime_tag(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| {
            let len = m.len();
            let secs = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            Some(secs ^ len.rotate_left(17))
        })
        .unwrap_or(0)
}

fn load_or_extract_meta(key: &str, local_path: Option<&Path>) -> VideoMeta {
    let mtime_tag = local_path.map_or(0, file_mtime_tag);
    let paths = disk_cache_paths(key, mtime_tag);

    // 1. 优先命中磁盘封面与元数据缓存
    if let Some((json_path, png_path)) = &paths {
        if let Ok(raw_json) = std::fs::read_to_string(json_path) {
            if let Ok(disk) = serde_json::from_str::<DiskVideoMeta>(&raw_json) {
                let poster = std::fs::read(png_path)
                    .ok()
                    .and_then(|b| image_cache::decode_image_bytes(&b, Some("poster.png")).ok())
                    .map(Arc::new);
                if poster.is_some() || disk.duration_secs.is_some() {
                    return VideoMeta {
                        poster,
                        duration_secs: disk.duration_secs,
                        width: disk.width,
                        height: disk.height,
                    };
                }
            }
        }
    }

    // 2. 对本地视频尝试用 ffprobe / ffmpeg 提取精确时长、分辨率与首帧封面（零窗口闪烁，无则安静跳过）
    let Some(path) = local_path.filter(|p| p.is_file()) else {
        return VideoMeta::default();
    };
    let mut disk = probe_with_ffprobe(path).unwrap_or_default();
    let png_bytes = extract_poster_with_ffmpeg(path, disk.duration_secs);
    let poster = png_bytes
        .as_deref()
        .and_then(|b| image_cache::decode_image_bytes(b, Some("poster.png")).ok())
        .map(Arc::new);

    if let Some(p) = &poster {
        if disk.width.is_none() {
            disk.width = Some(p.width);
        }
        if disk.height.is_none() {
            disk.height = Some(p.height);
        }
    }

    if let Some((json_path, png_path)) = &paths {
        if let Some(bytes) = &png_bytes {
            let _ = std::fs::write(png_path, bytes);
        }
        if poster.is_some() || disk.duration_secs.is_some() {
            if let Ok(s) = serde_json::to_string(&disk) {
                let _ = std::fs::write(json_path, s);
            }
        }
    }

    VideoMeta {
        poster,
        duration_secs: disk.duration_secs,
        width: disk.width,
        height: disk.height,
    }
}

fn new_hidden_command(program: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn probe_with_ffprobe(path: &Path) -> Option<DiskVideoMeta> {
    let output = new_hidden_command("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let duration_secs = val
        .pointer("/format/duration")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|d| d.is_finite() && *d > 0.0);
    let mut width = None;
    let mut height = None;
    if let Some(streams) = val.get("streams").and_then(|v| v.as_array()) {
        for s in streams {
            if s.get("codec_type").and_then(|v| v.as_str()) == Some("video") {
                width = s.get("width").and_then(|v| v.as_u64()).map(|n| n as u32);
                height = s.get("height").and_then(|v| v.as_u64()).map(|n| n as u32);
                break;
            }
        }
    }
    Some(DiskVideoMeta {
        duration_secs,
        width,
        height,
    })
}

fn extract_poster_with_ffmpeg(path: &Path, duration_secs: Option<f32>) -> Option<Vec<u8>> {
    let seek = duration_secs
        .map(|d| (d * 0.1).clamp(0.0, 1.5))
        .unwrap_or(0.3);
    for ts in [seek, 0.0] {
        let out = new_hidden_command("ffmpeg")
            .args([
                "-v",
                "error",
                "-ss",
                &format!("{ts:.2}"),
                "-i",
            ])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                "scale='min(960,iw)':-2",
                "-f",
                "image2pipe",
                "-vcodec",
                "png",
                "pipe:1",
            ])
            .output()
            .ok()?;
        if out.status.success() && out.stdout.len() > 64 {
            return Some(out.stdout);
        }
        if ts == 0.0 {
            break;
        }
    }
    None
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

// ============================================================================
// Windows 嵌入式 WebView2 行内 HTML5 视频播放器
// ============================================================================

#[cfg(target_os = "windows")]
mod inline_wv2;

#[cfg(target_os = "windows")]
pub fn open_or_sync_inline_video(
    raw_src: String,
    base_dir: Option<PathBuf>,
    rect: (i32, i32, i32, i32),
    visible: bool,
    window: &gpui_kit::Window,
    cx: &mut gpui_kit::App,
) {
    inline_wv2::open_or_sync(raw_src, base_dir, rect, visible, window, cx);
}

#[cfg(not(target_os = "windows"))]
pub fn open_or_sync_inline_video(
    _raw_src: String,
    _base_dir: Option<PathBuf>,
    _rect: (i32, i32, i32, i32),
    _visible: bool,
    _window: &gpui_kit::Window,
    _cx: &mut gpui_kit::App,
) {
}

#[cfg(target_os = "windows")]
pub fn hide_inline_video() {
    inline_wv2::hide();
}

#[cfg(not(target_os = "windows"))]
pub fn hide_inline_video() {}

#[cfg(target_os = "windows")]
pub fn close_inline_video() {
    inline_wv2::close();
}

#[cfg(not(target_os = "windows"))]
pub fn close_inline_video() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_formatting_handles_minutes_and_hours() {
        assert_eq!(format_duration(0.0), "");
        assert_eq!(format_duration(5.2), "0:05");
        assert_eq!(format_duration(83.4), "1:23");
        assert_eq!(format_duration(3725.0), "1:02:05");
    }

    #[test]
    fn percent_encode_preserves_ascii_and_encodes_spaces_and_cjk() {
        assert_eq!(
            percent_encode_component("演示 clip 1.mp4"),
            "%E6%BC%94%E7%A4%BA%20clip%201.mp4"
        );
    }
}
