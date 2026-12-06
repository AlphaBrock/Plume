//! 混合式高保真 Mermaid 图表渲染引擎：
//! - 主引擎（Windows 含 WebView2 运行时）：离屏隐藏 WebView2 加载随插件内嵌的官方 Mermaid v11.17.2（MIT，零网络请求）
//! - 瞬时首帧与无 WebView2 环境回退（兼容 Windows Server 2016）：纯 Rust `mermaid-svg 0.7`（支持 23 类 Mermaid 图表）
//! - SVG 结果持久化到 `%APPDATA%/Plume/mermaid-cache/`，2× DPI `resvg` 光栅化，
//!   并同步保留 PNG / RGBA 像素供“复制图片”按钮一键写入系统剪贴板。
//! - 同一个离屏页面里还内嵌了 MathJax 3.2.2（Apache-2.0）给公式出 SVG：公式和图表共用一个 WebView2 进程，
//!   公式按批渲染，SVG 和尺寸缓存在 `math-cache/`，光栅图按字号、颜色、缩放另缓存。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};


use crate::media::image_cache::{self, CachedImage};
use crate::storage;

const MERMAID_BUNDLE_ZLIB: &[u8] = include_bytes!("../../../assets/mermaid.min.js.zlib");
const MERMAID_VERSION: &str = "11.17.2-v1";
const MATHJAX_BUNDLE_ZLIB: &[u8] = include_bytes!("../../../assets/mathjax-tex-svg-full.js.zlib");
const MATHJAX_VERSION: &str = "3.2.2-v1";
/// 一次交给 MathJax 的公式数
const MATH_BATCH: usize = 64;
const MAX_MEMORY_FORMULAS: usize = 4000;
const MAX_DISK_FORMULAS: usize = 3000;
const MAX_MATH_RASTERS: usize = 1500;
/// 公式相对正文字号的放大倍数：MathJax 的 x 高度比正文字体矮，浏览器里 MathJax 也会按 x 高度放大约 1.13 倍
const MATH_SCALE: f32 = 1.12;
const MAX_MEMORY_DIAGRAMS: usize = 96;
const MAX_DISK_DIAGRAMS: usize = 300;
const MAX_DIAGRAM_WIDTH: f32 = 760.0;

#[derive(Clone)]
pub struct MermaidDiagram {
    pub cached: Arc<CachedImage>,
    pub width: f32,
    pub height: f32,
}

pub enum MermaidStatus {
    Ready(MermaidDiagram),
    /// WebView2 正在首次启动或渲染官方 v11 图表；若纯 Rust 引擎可先出图，则附带即时预览。
    Rendering { preview: Option<MermaidDiagram> },
    Error(String),
}

mod math;
mod mermaid;
mod worker;

pub use math::{math_svg_for_export, render_math};
pub use mermaid::{get_cached_mermaid_image, mermaid_svg_for_export, render_mermaid};
pub use worker::{drain_svg_raster_queue, preload_for_docx};

/// 清空 Mermaid 与公式光栅内存缓存并登记释放 GPU 纹理（关闭所有文档回主页时调用）。
pub fn clear_memory_caches() {
    ENGINE.with(|s| {
        let mut st = s.borrow_mut();
        for (_, entry) in st.done.drain() {
            if let OfficialEntry::Ready(diag) = entry {
                image_cache::queue_drop_image(diag.cached.render_image.clone());
            }
        }
        st.order.clear();
        st.order.shrink_to_fit();
        for (_, img) in st.math_rasters.drain() {
            image_cache::queue_drop_image(img.cached.render_image.clone());
        }
        st.math_rasters.shrink_to_fit();
    });
    if let Ok(mut fb) = mermaid::fallback_cache().lock() {
        for (_, entry) in fb.drain() {
            if let Ok(diag) = entry {
                image_cache::queue_drop_image(diag.cached.render_image.clone());
            }
        }
        fb.shrink_to_fit();
    }
}
#[cfg(test)]
pub use mermaid::render_mermaid_fallback_sync;
#[cfg(test)]
pub use worker::build_mermaid_driver_html;

#[derive(Clone)]
enum OfficialEntry {
    Ready(MermaidDiagram),
    /// 官方引擎无法用纯 SVG 绘制（如需要 foreignObject 或语法错误）
    Failed(String),
}

enum JobKind {
    Mermaid { source: String, dark: bool },
    Math { tex: String, display: bool },
    SvgRaster { cache_key: String, svg_bytes: Vec<u8> },
    DocxPreload {
        formulas: Vec<(String, bool)>,
        diagrams: Vec<String>,
        reply: futures::channel::oneshot::Sender<crate::export::docx::DocxPreloaded>,
    },
}

struct RenderJob {
    key: u64,
    kind: JobKind,
}

/// MathJax 出的一条公式：SVG（颜色用 currentColor，按 16px 字号的尺寸）和以 em 计的宽、高、基线下深度。
pub struct MathSvg {
    svg: String,
    pub width_em: f32,
    pub height_em: f32,
    pub depth_em: f32,
}

/// 按字号、颜色、缩放画好的公式图。尺寸都是逻辑像素；baseline 是从图顶到基线的距离。
pub struct MathImage {
    pub cached: Arc<CachedImage>,
    pub width: f32,
    pub height: f32,
    pub baseline: f32,
}

pub enum MathStatus {
    Ready(Arc<MathImage>),
    /// 排队中或 WebView2 正在启动
    Pending,
    /// TeX 写错了等，附 MathJax 的错误信息
    Failed(String),
    /// 没有 WebView2（或非 Windows），只能显示源码
    Unavailable,
}

#[derive(Default)]
struct EngineState {
    done: HashMap<u64, OfficialEntry>,
    order: VecDeque<u64>,
    queue: VecDeque<RenderJob>,
    queue_tx: Option<futures::channel::mpsc::UnboundedSender<()>>,
    drawing: Vec<u64>,
    mermaid_bg_loading: HashSet<u64>,
    worker_running: bool,
    webview2_unavailable: bool,
    disk_pruned: bool,
    math_done: HashMap<u64, Result<Arc<MathSvg>, String>>,
    math_order: VecDeque<u64>,
    math_rasters: HashMap<(u64, u32, u32, u32), Arc<MathImage>>,
    math_disk_loading: HashSet<u64>,
    math_rasterizing: HashSet<(u64, u32, u32, u32)>,
    math_disk_pruned: bool,
}

impl EngineState {
    fn enqueue(&mut self, job: RenderJob) -> bool {
        self.queue.push_back(job);
        if let Some(tx) = &self.queue_tx {
            let _ = tx.unbounded_send(());
        }
        if self.worker_running {
            false
        } else {
            self.worker_running = true;
            true
        }
    }

    fn insert_math(&mut self, key: u64, entry: Result<Arc<MathSvg>, String>) {
        if self.math_done.insert(key, entry).is_none() {
            self.math_order.push_back(key);
        }
        while self.math_order.len() > MAX_MEMORY_FORMULAS {
            if let Some(old) = self.math_order.pop_front() {
                self.math_done.remove(&old);
            }
        }
    }

    fn insert(&mut self, key: u64, entry: OfficialEntry) {
        let new_ptr = match &entry {
            OfficialEntry::Ready(d) => Some(&d.cached.render_image),
            OfficialEntry::Failed(_) => None,
        };
        if matches!(entry, OfficialEntry::Ready(_)) {
            if let Ok(mut fb) = mermaid::fallback_cache().lock() {
                if let Some(Ok(old_fb)) = fb.remove(&key) {
                    if new_ptr.is_none_or(|p| !Arc::ptr_eq(p, &old_fb.cached.render_image)) {
                        image_cache::queue_drop_image(old_fb.cached.render_image.clone());
                    }
                }
            }
        }
        if let Some(prev) = self.done.insert(key, entry) {
            if let OfficialEntry::Ready(old_diag) = prev {
                let same = self
                    .done
                    .get(&key)
                    .and_then(|cur| match cur {
                        OfficialEntry::Ready(d) => Some(&d.cached.render_image),
                        OfficialEntry::Failed(_) => None,
                    })
                    .is_some_and(|p| Arc::ptr_eq(p, &old_diag.cached.render_image));
                if !same {
                    image_cache::queue_drop_image(old_diag.cached.render_image.clone());
                }
            }
        } else {
            self.order.push_back(key);
        }
        while self.order.len() > MAX_MEMORY_DIAGRAMS {
            if let Some(old) = self.order.pop_front() {
                if let Some(OfficialEntry::Ready(old_diag)) = self.done.remove(&old) {
                    image_cache::queue_drop_image(old_diag.cached.render_image.clone());
                }
            }
        }
    }
}

thread_local! {
    static ENGINE: RefCell<EngineState> = RefCell::default();
    static INBOX: RefCell<VecDeque<String>> = RefCell::default();
    static INBOX_WAKE: RefCell<Option<futures::channel::mpsc::UnboundedSender<()>>> = RefCell::default();
}

fn cache_dir_named(name: &str) -> Option<PathBuf> {
    let dir = storage::data_dir()?.join(name);
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

fn cache_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| cache_dir_named("mermaid-cache")).clone()
}

fn read_disk_svg(key: u64) -> Option<Vec<u8>> {
    std::fs::read(cache_dir()?.join(format!("{key:016x}.svg"))).ok()
}

fn take_disk_prune_flag() -> bool {
    ENGINE.with(|e| !std::mem::replace(&mut e.borrow_mut().disk_pruned, true))
}

fn write_disk_svg_with_prune(key: u64, svg: &[u8], prune: bool) {
    let Some(dir) = cache_dir() else {
        return;
    };
    write_disk_file(&dir, key, svg, prune.then_some(MAX_DISK_DIAGRAMS));
}

/// 原子写入缓存文件；`prune` 给了上限时顺便把最旧的文件删到上限的 3/4。
fn write_disk_file(dir: &std::path::Path, key: u64, svg: &[u8], prune: Option<usize>) {
    let tmp = dir.join(format!("{key:016x}.{}.part", std::process::id()));
    if std::fs::write(&tmp, svg).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(format!("{key:016x}.svg")));
    }
    if let Some(cap) = prune {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let mut files: Vec<_> = entries
                .flatten()
                .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                .collect();
            if files.len() > cap {
                files.sort();
                let drop_n = files.len() - cap * 3 / 4;
                for (_, p) in &files[..drop_n] {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
}

/// 非 Windows 没有 WebView2；设了 PLUME_NO_WEBVIEW2 时也当作没有（模拟 Server 2016 等环境测回退）。
fn webview2_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        !cfg!(target_os = "windows")
            || std::env::var_os("PLUME_NO_WEBVIEW2").is_some_and(|v| !v.is_empty())
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::math::{parse_math_batch, rasterize_math};
    use super::worker::parse_answer;

    #[test]
    fn bundled_mermaid_v11_inflates_cleanly() {
        let html = build_mermaid_driver_html().expect("bundled mermaid.min.js.zlib inflates");
        assert!(html.len() > 2_500_000);
        assert!(html.contains("plumeRenderMermaid"));
        assert!(html.contains("plumeRenderMath"));
        // MathJax 先配置再加载，配置脚本必须在前
        assert!(html.find("startup: { typeset: false }") < html.find("MathJax.tex2svg"));
    }

    #[test]
    fn math_batch_answers_keep_order_and_errors() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" data-plume-w="1" data-plume-h="1" data-plume-d="0.25" viewBox="0 -750 1000 1000"><path fill="currentColor" d="M0 0L500 -500L1000 0Z"/></svg>"#;
        let json = serde_json::to_string(&serde_json::json!([{ "svg": svg }, { "err": "Missing close brace" }])).unwrap();
        let out = parse_math_batch(&json, 3);
        let first = out[0].as_ref().expect("first formula parsed");
        assert_eq!((first.width_em, first.height_em, first.depth_em), (1.0, 1.0, 0.25));
        assert_eq!(out[1].as_ref().err().map(String::as_str), Some("Missing close brace"));
        assert!(out[2].is_err());
        // 按字号缩放、换颜色画出来，基线在图顶往下 (1 - 0.25) em
        let img = rasterize_math(first, 20.0 / MATH_SCALE, gpui_kit::black(), 2.0).expect("rasterizes");
        let round = |v: f32| (v * 100.0).round() / 100.0;
        assert_eq!((round(img.width), round(img.height), round(img.baseline)), (20.0, 20.0, 15.0));
    }

    #[test]
    fn fallback_mermaid_svg_renders_flowchart_and_sequence() {
        let flow = render_mermaid_fallback_sync(
            "flowchart LR\n  A[开始] --> B{检查}\n  B -->|通过| C[发布]",
            false,
        )
        .expect("flowchart renders");
        assert!(flow.width > 20.0 && flow.height > 20.0);
        assert!(flow.cached.to_png().unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));

        let seq = render_mermaid_fallback_sync(
            "sequenceDiagram\n  User->>Server: Request\n  Server-->>User: Response",
            true,
        )
        .expect("sequence renders");
        assert!(seq.width > 20.0 && seq.height > 20.0);
    }

    #[test]
    fn parse_answer_matches_exact_request_id() {
        assert_eq!(parse_answer("ok:7:<svg/>", 7), Some(Ok("<svg/>".into())));
        assert_eq!(parse_answer("ok:7:<svg/>", 8), None);
        assert_eq!(parse_answer("ok:17:<svg/>", 1), None);
        assert_eq!(
            parse_answer("err:3:Parse error", 3),
            Some(Err("Parse error".into()))
        );
    }
}
