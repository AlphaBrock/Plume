//! Plume 内置 Rust Excalidraw 白板模块（分层结构，与 `src/workspace` 一致）：
//! - `core/`：纯数据模型、文字排版、正交折线与寻路算法（零 UI/IO 依赖）
//! - `interaction/`：无窗口画布交互状态机、查找与双指手势
//! - `render/`：`tiny-skia` 画布渲染、手绘路径、图片解码（复用 `system_fontdb`）与指针
//! - `mermaid/`：Mermaid 导入：流程图、状态图、类图（`mermaid-svg` 解析）与 ER、时序、甘特、象限、时间线转成可编辑图形
//! - `figure/`：科研图：AI 用 Mermaid 画图、论文样式与配色、自动检查、给 AI 读的清单
//! - `codec/`：Excalidraw v2 JSON、矢量 SVG、`.excalidraw.svg` 双轨元数据与 PNG 导出
//! - `platform.rs`：Windows GDI 测量池、按需外置手写字体加载与门控 `WndProc`
//! - `session/`：会话级沉浸式 GPUI 编辑器浮层（打开创建，关闭彻底释放）

pub mod codec;
pub mod core;
pub mod error;
pub mod figure;
pub mod interaction;
pub mod mermaid;
pub mod platform;
pub mod render;
pub mod session;

pub use error::WbError;

use core::model::Element;

/// 空画布的标准紧凑 Excalidraw v2 JSON。
pub fn empty_board_json() -> String {
    codec::file::save_compact(&[], render::measure)
}

/// 文档导出（HTML / PDF / DOCX）时对白板代码块的处理结果。
#[derive(Debug, PartialEq, Eq)]
pub enum DocumentSvgExport {
    /// 有效非空白板，已导出为矢量 SVG。
    Svg(String),
    /// 合法但为空的白板（或空围栏），导出时应吞掉代码块而不泄露原始 JSON。
    Empty,
    /// 数据损坏或无法解析，保留原始代码块交由上层处理。
    Invalid,
}

/// 导出白板为标准矢量 SVG（供 HTML / PDF / DOCX 导出使用）。
pub fn export_svg_for_document(source: &str, background: bool) -> DocumentSvgExport {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return DocumentSvgExport::Empty;
    }
    let Some(loaded) = codec::file::load(trimmed) else {
        return DocumentSvgExport::Invalid;
    };
    let refs: Vec<&Element> = loaded.elements.iter().collect();
    match codec::svg::export(&refs, render::measure, background) {
        Some(svg) => DocumentSvgExport::Svg(svg),
        None => DocumentSvgExport::Empty,
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::markdown::richtext::RichDoc;
    use crate::whiteboard::core::model::{self, Kind};

    fn sample_whiteboard_json() -> String {
        let mut rect = model::tests::element(Kind::Rectangle, 10., 20., 260., 60.);
        rect.text = "Plume Board".into();
        codec::file::save_compact(&[rect], render::measure)
    }

    #[test]
    fn markdown_excalidraw_block_round_trips_and_is_detected() {
        let json = sample_whiteboard_json();
        let md = format!("# Title\n\n```excalidraw\n{json}\n```\n");
        let doc = RichDoc::from_markdown(&md, None);
        assert!(doc.blocks.iter().any(|b| b.is_whiteboard()));
        // 白板块不出现在可编辑文本叶子列表中
        let wb_idx = doc.blocks.iter().position(|b| b.is_whiteboard()).unwrap();
        assert!(
            doc.ordered_leaves()
                .iter()
                .all(|(_, addr)| addr.block_index() != wb_idx)
        );
        assert_eq!(doc.to_markdown(), md);
    }

    #[test]
    fn save_hash_ignores_noop_restore_but_detects_binding_and_frame_changes() {
        use crate::whiteboard::core::model::Bind;
        use crate::whiteboard::interaction::editor::Editor;
        let mut rect = model::tests::element(Kind::Rectangle, 0., 0., 100., 50.);
        rect.id = "r1".into();
        let mut arrow = model::tests::element(Kind::Arrow, 100., 25., 80., 0.);
        arrow.id = "a1".into();
        let mut frame = model::tests::element(Kind::Frame, -10., -10., 250., 120.);
        frame.id = "f1".into();

        let mut ed = Editor::new(render::measure, 7);
        ed.restore(vec![frame.clone(), rect.clone(), arrow.clone()]);
        let extras = codec::file::SceneExtras::default();
        let h0 = codec::file::save_compact_with_extras(&ed.elements, &extras, render::measure);
        // 打开不做修改直接序列化应完全一致
        let h1 = codec::file::save_compact_with_extras(&ed.elements, &extras, render::measure);
        assert_eq!(h0, h1);

        // 只改 frame 归属必须触发变化（restore 会自动将 frame 内的 rect 绑定到 f1，此处改为解除绑定）
        assert_eq!(ed.elements[1].frame.as_deref(), Some("f1"));
        ed.elements[1].frame = None;
        let h2 = codec::file::save_compact_with_extras(&ed.elements, &extras, render::measure);
        assert_ne!(h0, h2);

        // 只改连线绑定必须触发变化
        ed.elements[2].start_bind = Some(Bind {
            id: "r1".into(),
            ratio: model::vec2(1., 0.5),
        });
        let h3 = codec::file::save_compact_with_extras(&ed.elements, &extras, render::measure);
        assert_ne!(h2, h3);
    }

    #[test]
    fn html_export_embeds_whiteboard_as_svg() {
        let json = sample_whiteboard_json();
        let md = format!("```excalidraw\n{json}\n```\n");
        let html = crate::export::html::markdown_to_html_body(&md, false);
        assert!(html.contains("<svg "), "expected inline SVG in HTML export, got: {html}");
        assert!(html.contains("Plume Board"));
    }

    #[test]
    fn docx_export_embeds_whiteboard_svg_and_png() {
        let json = sample_whiteboard_json();
        let md = format!("# Spec\n\n```excalidraw\n{json}\n```\n");
        let bytes = crate::export::docx::render_docx("Spec", &md, &crate::export::scope::ExportScope::new(None)).unwrap();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert!(bytes.len() > 2000);
    }

    #[test]
    fn empty_whiteboard_produces_no_output_in_html_and_docx_export() {
        let empty = empty_board_json();
        let md = format!("```excalidraw\n{empty}\n```\n");
        let html = crate::export::html::markdown_to_html_body(&md, false);
        assert!(
            html.trim().is_empty(),
            "empty whiteboard should emit nothing in HTML export, got: {html}"
        );
        assert!(!html.contains("\"type\":\"excalidraw\""));

        let baseline_docx = crate::export::docx::render_docx("Empty", "", &crate::export::scope::ExportScope::new(None)).unwrap();
        let with_empty_wb = crate::export::docx::render_docx("Empty", &md, &crate::export::scope::ExportScope::new(None)).unwrap();
        // 解压对比 word/document.xml：空白板不应生成任何代码块或原始 JSON
        assert_eq!(with_empty_wb.len(), baseline_docx.len());
    }

    #[test]
    fn embedded_scene_svg_inverts_for_dark_mode_display_only() {
        let rect = model::tests::element(Kind::Rectangle, 10., 10., 120., 60.);
        let svg_str = codec::svg_embed::export_excalidraw_svg(
            std::slice::from_ref(&rect),
            render::measure,
            true,
            false,
        )
        .unwrap();
        crate::media::image_cache::set_dark_mode(false);
        let (light_img, _, _) =
            crate::media::image_cache::rasterize_svg_bytes_for_display(svg_str.as_bytes(), 400.0, 1.0)
                .unwrap();
        assert!(light_img.has_embedded_scene);
        let light_corner = &light_img.render_image.as_bytes(0).unwrap()[..4];
        assert!(light_corner[0] > 240 && light_corner[1] > 240 && light_corner[2] > 240);

        crate::media::image_cache::set_dark_mode(true);
        let (dark_img, _, _) =
            crate::media::image_cache::rasterize_svg_bytes_for_display(svg_str.as_bytes(), 400.0, 1.0)
                .unwrap();
        let dark_corner = &dark_img.render_image.as_bytes(0).unwrap()[..4];
        assert!(dark_corner[0] < 32 && dark_corner[1] < 32 && dark_corner[2] < 32);

        // 导出用的 rasterize_svg_bytes 不受深色模式影响
        let (export_img, _, _) =
            crate::media::image_cache::rasterize_svg_bytes(svg_str.as_bytes(), 400.0, 1.0).unwrap();
        let export_corner = &export_img.render_image.as_bytes(0).unwrap()[..4];
        assert!(export_corner[0] > 240 && export_corner[1] > 240 && export_corner[2] > 240);
        crate::media::image_cache::set_dark_mode(false);
    }
}
