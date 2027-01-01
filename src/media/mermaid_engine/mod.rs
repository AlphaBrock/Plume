//! 图表与公式渲染引擎：
//! - Mermaid：纯 Rust `mermaid-svg 0.8`（支持 23 类图表）出 SVG，`resvg` 按窗口缩放倍率光栅化，只留内存缓存，
//!   不启动 WebView2（见 `mermaid.rs`）。
//! - 公式：纯 Rust `mathra`（STIX Two Math）排成 SVG 路径，后台线程光栅化，按字号、颜色、缩放缓存（见 `math.rs`）。
//! - 只有复杂 SVG 图片（`@font-face`、`foreignObject` 等）的浏览器级光栅化还走离屏 WebView2，空闲 8 秒或关文档时立即释放。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};

use crate::media::image_cache::{self, CachedImage};
use crate::storage;

/// Mermaid 渲染结果的缓存键版本（换渲染库或主题时改它）。
const MERMAID_ENGINE_VERSION: &str = "mermaid-svg-0.8-v1";
/// 公式排版结果的缓存键版本（换排版库或字体时改它）。
const MATH_ENGINE_VERSION: &str = "mathra-1.12-v1";
/// 排好的公式 SVG（换字号、颜色时重画用）；现排只要约 0.1ms，不必多留
const MAX_MEMORY_FORMULAS: usize = 256;
/// 公式光栅缓存上限：同时约束条数与像素总字节（按 BGRA 计），LRU 渐进淘汰而非整批清空。
const MAX_MATH_RASTERS: usize = 256;
const MAX_MATH_RASTER_BYTES: usize = 8 * 1024 * 1024;
/// 公式相对正文字号的放大倍数，让公式的 x 高度与正文字体接近（STIX Two Math 的 x 高度约 0.47em）。
const MATH_SCALE: f32 = 1.10;
const MAX_DIAGRAM_WIDTH: f32 = 760.0;

#[derive(Clone)]
pub struct MermaidDiagram {
    pub cached: Arc<CachedImage>,
    pub width: f32,
    pub height: f32,
    /// SVG 原始宽度（未缩放）
    pub natural_width: f32,
    /// 编辑区原生绘制的文字（坐标已换算成显示尺寸）；空则文字已画在位图里（复制、导出或不支持的图）
    pub labels: Arc<[DiagramLabel]>,
    /// 能逐步播放（见 [`Playback`]）
    pub playable: bool,
}

pub enum MermaidStatus {
    Ready(MermaidDiagram),
    /// 后台线程正在解析和光栅化
    Rendering,
    Error(String),
}

mod labels;
mod math;
mod mermaid;
mod playback;
mod step_layers;
mod worker;

pub use labels::{DiagramLabel, LabelAnchor};

pub use math::{math_cache_key, math_mathml_for_export, math_svg_for_export, render_math};
pub use mermaid::{
    diagram_width, mermaid_for_viewer, mermaid_source_key, mermaid_svg_for_export,
    mermaid_svg_with_steps, render_mermaid, render_mermaid_for_copy,
};
#[cfg(test)]
pub use mermaid::render_mermaid_sync;
#[cfg(test)]
mod layout_tests;
pub use playback::{Playback, Selection, data_at, plays_in_slides, set_plays_in_slides};
pub use step_layers::{Area, HotColors, StepLayers, Tint};
pub use worker::drain_svg_raster_queue;

/// 清空 Mermaid 与公式光栅内存缓存并登记释放 GPU 纹理（关闭所有文档回主页时调用）。
pub fn clear_memory_caches() {
    ENGINE.with(|s| {
        let mut st = s.borrow_mut();
        for (_, img) in st.math_rasters.drain() {
            image_cache::queue_drop_image(img.cached.render_image.clone());
        }
        st.math_rasters.shrink_to_fit();
        st.math_raster_order.clear();
        st.math_raster_order.shrink_to_fit();
        st.math_raster_bytes = 0;
        st.math_done = HashMap::new();
        st.math_order = VecDeque::new();
        st.queue.clear();
        if st.worker_running {
            st.close_requested = true;
            if let Some(tx) = &st.queue_tx {
                let _ = tx.unbounded_send(());
            }
        }
    });
    if let Ok(mut cache) = mermaid::diagram_cache().lock() {
        cache.clear();
    }
}

/// 按当前仍引用的 Mermaid 源码键精确裁剪图表缓存（避免保留任一含图表的文档就锁死全部已关闭图表）。
pub fn prune_mermaid_keeping(keep_source_keys: &HashSet<u64>) {
    if let Ok(mut cache) = mermaid::diagram_cache().lock() {
        if keep_source_keys.is_empty() {
            cache.clear();
        } else {
            cache.prune_keeping(keep_source_keys);
        }
    }
}

/// 按当前仍引用的公式缓存键精确裁剪公式 SVG 与光栅缓存。
pub fn prune_math_keeping(keep_math_keys: &HashSet<u64>) {
    ENGINE.with(|s| {
        let mut st = s.borrow_mut();
        if keep_math_keys.is_empty() {
            for (_, img) in st.math_rasters.drain() {
                image_cache::queue_drop_image(img.cached.render_image.clone());
            }
            st.math_rasters.shrink_to_fit();
            st.math_raster_order.clear();
            st.math_raster_order.shrink_to_fit();
            st.math_raster_bytes = 0;
            st.math_done = HashMap::new();
            st.math_order = VecDeque::new();
            return;
        }
        let drop_rasters: Vec<RasterKey> = st
            .math_rasters
            .keys()
            .copied()
            .filter(|(mk, _, _, _)| !keep_math_keys.contains(mk))
            .collect();
        for key in drop_rasters {
            if let Some(img) = st.math_rasters.remove(&key) {
                st.math_raster_bytes = st
                    .math_raster_bytes
                    .saturating_sub(img.cached.byte_size());
                image_cache::queue_drop_image(img.cached.render_image.clone());
            }
        }
        st.math_raster_order
            .retain(|(mk, _, _, _)| keep_math_keys.contains(mk));
        st.math_done.retain(|mk, _| keep_math_keys.contains(mk));
        st.math_order.retain(|mk| keep_math_keys.contains(mk));
        if st.math_rasters.capacity() > st.math_rasters.len().max(16) * 4 {
            st.math_rasters.shrink_to_fit();
            st.math_raster_order.shrink_to_fit();
        }
    });
}
/// 交给离屏 WebView2 做浏览器级光栅化的复杂 SVG。
struct RenderJob {
    cache_key: String,
    svg_bytes: Vec<u8>,
}

/// 排好的一条公式：SVG（颜色用 currentColor，按 16px 字号的尺寸）和以 em 计的宽、高、基线下深度。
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
    /// 后台线程正在排版、光栅化
    Pending,
    /// TeX 写错了等，附排版器的错误信息
    Failed(String),
}

/// 公式光栅图缓存键：(公式键, 字号, RGBA, 缩放)
type RasterKey = (u64, u32, u32, u32);

#[derive(Default)]
struct EngineState {
    queue: VecDeque<RenderJob>,
    queue_tx: Option<futures::channel::mpsc::UnboundedSender<()>>,
    worker_running: bool,
    close_requested: bool,
    /// WebView2 启动失败后，过了这个时间才再试
    webview2_retry_at: Option<std::time::Instant>,
    math_done: HashMap<u64, Result<Arc<MathSvg>, String>>,
    math_order: VecDeque<u64>,
    math_rasters: HashMap<RasterKey, Arc<MathImage>>,
    math_raster_order: VecDeque<RasterKey>,
    math_raster_bytes: usize,
    math_rasterizing: HashSet<RasterKey>,
}

impl EngineState {
    fn touch_math_raster(&mut self, key: RasterKey) {
        if let Some(pos) = self.math_raster_order.iter().position(|k| *k == key)
            && pos + 1 < self.math_raster_order.len()
            && let Some(k) = self.math_raster_order.remove(pos)
        {
            self.math_raster_order.push_back(k);
        }
    }

    fn insert_math_raster_with_budget(
        &mut self,
        raster_key: RasterKey,
        img: MathImage,
        max_entries: usize,
        max_bytes: usize,
    ) {
        let new_bytes = img.cached.byte_size();
        if let Some(prev) = self.math_rasters.insert(raster_key, Arc::new(img)) {
            self.math_raster_bytes = self
                .math_raster_bytes
                .saturating_sub(prev.cached.byte_size());
            image_cache::queue_drop_image(prev.cached.render_image.clone());
            self.touch_math_raster(raster_key);
        } else {
            self.math_raster_order.push_back(raster_key);
        }
        self.math_raster_bytes = self.math_raster_bytes.saturating_add(new_bytes);
        while self.math_rasters.len() > max_entries || self.math_raster_bytes > max_bytes {
            let Some(pos) = self
                .math_raster_order
                .iter()
                .position(|k| *k != raster_key)
            else {
                break;
            };
            if let Some(old_key) = self.math_raster_order.remove(pos)
                && let Some(old_img) = self.math_rasters.remove(&old_key)
            {
                self.math_raster_bytes = self
                    .math_raster_bytes
                    .saturating_sub(old_img.cached.byte_size());
                image_cache::queue_drop_image(old_img.cached.render_image.clone());
            }
        }
    }
    fn enqueue(&mut self, job: RenderJob) -> bool {
        self.close_requested = false;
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
}

thread_local! {
    static ENGINE: RefCell<EngineState> = RefCell::default();
    static INBOX: RefCell<VecDeque<String>> = RefCell::default();
    static INBOX_WAKE: RefCell<Option<futures::channel::mpsc::UnboundedSender<()>>> = RefCell::default();
}

/// 旧版本留下的磁盘缓存（MathJax 公式 SVG、官方 Mermaid SVG），新引擎不再读写；后台删掉一次。
pub fn remove_legacy_disk_caches() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let Some(dir) = storage::data_dir() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("plume-legacy-cache-cleanup".into())
            .spawn(move || {
                for name in ["math-cache", "mermaid-cache"] {
                    let _ = std::fs::remove_dir_all(dir.join(name));
                }
            });
    });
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
    use super::math::{math_svg_from, rasterize_math, render_math_svg};
    use super::worker::parse_answer;

    #[test]
    fn svg_driver_page_has_no_math_engine() {
        let html = worker::build_svg_driver_html();
        assert!(html.contains("plumeRasterSvg"));
        assert!(!html.contains("MathJax") && !html.contains("plumeRenderMermaid"));
    }

    #[test]
    fn math_svg_metrics_come_from_view_box() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 -750 1000 1000" width="1em" height="1em" style="vertical-align: -0.25em"><title id="t">x</title><metadata><m>tree</m></metadata><style>svg:root{color:#111}</style><path fill="currentColor" d="M0 0L500 -500L1000 0Z"/></svg>"#;
        let first = math_svg_from(svg).expect("parsed");
        assert_eq!((first.width_em, first.height_em, first.depth_em), (1.0, 1.0, 0.25));
        assert!(!first.svg.contains("<metadata") && !first.svg.contains("<title") && !first.svg.contains("<style"));
        assert!(first.svg.contains("width=\"16\" height=\"16\""));
        // 按字号缩放、换颜色画出来，基线在图顶往下 (1 - 0.25) em
        let img = rasterize_math(&first, 20.0 / MATH_SCALE, gpui_kit::black(), 2.0).expect("rasterizes");
        let round = |v: f32| (v * 100.0).round() / 100.0;
        assert_eq!((round(img.width), round(img.height), round(img.baseline)), (20.0, 20.0, 15.0));
    }

    #[test]
    fn native_math_renders_and_reports_errors() {
        let frac = render_math_svg(r"\sum_{i=1}^{n} i = \frac{n(n+1)}{2}", true).expect("renders");
        assert!(frac.width_em > 4.0 && frac.height_em > 2.0 && frac.depth_em > 0.5);
        let matrix = render_math_svg(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true).expect("matrix");
        assert!(matrix.height_em > 2.0, "two rows: {}", matrix.height_em);
        assert!(render_math_svg(r"\ce{H2O}", false).is_ok(), "mhchem works");
        // 写错的 TeX 报错显示源码；只是不支持的命令则像 MathJax 一样照排、命令画成红字
        assert!(render_math_svg(r"\frac{1}{", false).is_err());
        assert!(render_math_svg(r"x^", false).is_err());
        assert!(render_math_svg(r"\unknowncmd{x}", false).is_ok());
        // 嵌套过深由 mathra 报错，不会爆栈
        assert!(render_math_svg(&format!("{}x{}", "{".repeat(5000), "}".repeat(5000)), false).is_err());
        // mathra 没有 MathML 写法的交给 Word 导出的内置回退
        assert!(math_mathml_for_export(r"\boxed{x}", false).is_none());
        assert!(render_math_svg(r"\boxed{x}", false).is_ok());
        // 导出用：宽高按 em、行内公式往下对齐基线、颜色跟随网页
        let inline = math_svg_for_export("x^2", false).expect("exports");
        assert!(inline.contains("vertical-align:-") && inline.contains("currentColor") && inline.contains("em\""));
        let mml = math_mathml_for_export(r"\frac{a}{b}", true).expect("mathml");
        assert!(mml.contains("<mfrac>") && mml.contains("display=\"block\""));
    }

    #[test]
    fn every_formula_in_the_sample_documents_renders() {
        use markdown::mdast::Node;
        fn walk(node: &Node, out: &mut Vec<(String, bool)>) {
            match node {
                Node::InlineMath(m) => out.push((m.value.clone(), false)),
                Node::Math(m) => out.push((m.value.clone(), true)),
                _ => {}
            }
            for kid in node.children().into_iter().flatten() {
                walk(kid, out);
            }
        }
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_text = true;
        options.constructs.math_flow = true;
        for locale in [crate::ui::i18n::Locale::Chinese, crate::ui::i18n::Locale::English] {
            let tree = markdown::to_mdast(locale.text("home_sample_md"), &options).expect("sample parses");
            let mut formulas = Vec::new();
            walk(&tree, &mut formulas);
            assert!(formulas.len() >= 3);
            for (tex, display) in formulas {
                assert!(render_math_svg(tex.trim(), display).is_ok(), "{tex}");
            }
        }
    }

    #[test]
    fn cjk_text_in_formula_uses_system_fallback_font() {
        let svg = render_math_svg(r"\text{中文} + x", false).expect("CJK renders");
        assert!(svg.width_em > 2.0, "two CJK glyphs drawn: {}", svg.width_em);
    }

    #[test]
    fn native_mermaid_renders_flowchart_and_sequence() {
        let flow = render_mermaid_sync(
            "flowchart LR\n  A[开始] --> B{检查}\n  B -->|通过| C[发布]",
            false,
            2.0,
        )
        .expect("flowchart renders");
        assert!(flow.width > 20.0 && flow.height > 20.0);
        assert!(flow.cached.to_png().unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));

        let seq = render_mermaid_sync(
            "sequenceDiagram\n  User->>Server: Request\n  Server-->>User: Response",
            true,
            1.0,
        )
        .expect("sequence renders");
        assert!(seq.width > 20.0 && seq.height > 20.0);
        // 1× 屏幕按 1× 光栅化：像素尺寸等于逻辑尺寸，不再固定 2× 多占 4 倍内存
        assert_eq!(seq.cached.width, seq.width.round() as u32);
        assert_eq!(flow.cached.width, (flow.width * 2.0).round() as u32);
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

    fn dummy_math(w: u32, h: u32) -> MathImage {
        let png = image_cache::encode_rgba_to_png(&vec![0u8; (w * h * 4) as usize], w, h).unwrap();
        let cached = image_cache::decode_png_with_logical_size(&png, w as f32, h as f32).unwrap();
        MathImage {
            cached: Arc::new(cached),
            width: w as f32,
            height: h as f32,
            baseline: h as f32 * 0.8,
        }
    }

    #[test]
    fn a_formula_at_a_new_size_borrows_the_nearest_one_until_it_is_drawn() {
        let key = |tex: u64, font: f32, color: u32| (tex, font.to_bits(), color, 1f32.to_bits());
        let mut st = EngineState::default();
        for (k, size) in [(key(1, 10., 0), 10), (key(1, 20., 0), 20), (key(1, 29., 7), 29), (key(2, 30., 0), 30)] {
            st.insert_math_raster_with_budget(k, dummy_math(size, size), 100, 1_000_000);
        }
        // 同一条公式、同样颜色里字号最近的是 20，拉大到 1.5 倍
        let Some(MathStatus::Ready(img)) = math::stand_in(&st, key(1, 30., 0)) else { panic!("no stand-in") };
        assert_eq!((img.cached.width, img.width, img.height), (20, 30., 30.));
        assert!((img.baseline - 24.).abs() < 0.01);
        assert!(math::stand_in(&st, key(3, 30., 0)).is_none());
    }

    #[test]
    fn math_raster_cache_evicts_lru_by_count_and_byte_budget() {
        let mut st = EngineState::default();
        // 每个 100×100 = 40KB，限制上限 2 条 / 100KB
        let k1 = (1, 16, 0, 1);
        let k2 = (2, 16, 0, 1);
        let k3 = (3, 16, 0, 1);
        st.insert_math_raster_with_budget(k1, dummy_math(100, 100), 2, 100_000);
        st.insert_math_raster_with_budget(k2, dummy_math(100, 100), 2, 100_000);
        // 触摸 k1 使其成为最近使用，插入 k3 应淘汰 k2 而保留 k1
        st.touch_math_raster(k1);
        st.insert_math_raster_with_budget(k3, dummy_math(100, 100), 2, 100_000);
        assert!(st.math_rasters.contains_key(&k1), "recently touched k1 must stay");
        assert!(!st.math_rasters.contains_key(&k2), "least recently used k2 must be evicted");
        assert!(st.math_rasters.contains_key(&k3));
        assert_eq!(st.math_raster_bytes, 2 * 40_000);

        // 字节超限：插入一张 80KB 图（100×200），总计会超过 100KB，应逐个淘汰旧图直到落入预算内
        let k4 = (4, 16, 0, 1);
        st.insert_math_raster_with_budget(k4, dummy_math(100, 200), 10, 100_000);
        assert!(st.math_rasters.contains_key(&k4));
        assert!(
            st.math_raster_bytes <= 100_000,
            "byte budget must be enforced (got {})",
            st.math_raster_bytes
        );
    }
}
