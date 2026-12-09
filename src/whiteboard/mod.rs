//! Plume 内置 Rust Excalidraw 白板模块（分层结构，与 `src/workspace` 一致）：
//! - `core/`：纯数据模型、文字排版、正交折线与寻路算法（零 UI/IO 依赖）
//! - `interaction/`：无窗口画布交互状态机、查找与双指手势
//! - `render/`：`tiny-skia` 画布渲染、手绘路径、图片解码（复用 `system_fontdb`）、图标与指针
//! - `codec/`：Excalidraw v2 JSON、矢量 SVG、`.excalidraw.svg` 双轨元数据与 PNG 导出
//! - `platform.rs`：Windows GDI 测量池、按需外置手写字体加载与门控 `WndProc`
//! - `session/`：会话级沉浸式 GPUI 编辑器浮层（打开创建，关闭彻底释放）

#![allow(dead_code)]

pub mod codec;
pub mod core;
pub mod interaction;
pub mod platform;
pub mod render;
pub mod session;

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;

use core::model::Element;

/// 计算白板全部元素的内容指纹（用于判断保存前后是否实际修改、缓存键等）。
pub fn elements_fingerprint(elements: &[Element]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for element in elements {
        element.hash_all(&mut hasher);
    }
    hasher.finish()
}

/// 空画布的标准紧凑 Excalidraw v2 JSON。
pub fn empty_board_json() -> String {
    codec::file::save_compact(&[], render::measure)
}

/// 导出白板为标准矢量 SVG（供 HTML / PDF / DOCX 导出与剪贴板使用）。
pub fn export_svg_for_document(source: &str, background: bool) -> Option<String> {
    let loaded = codec::file::load(source)?;
    let refs: Vec<&Element> = loaded.elements.iter().collect();
    codec::svg::export(&refs, render::measure, background)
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
        assert_eq!(doc.to_markdown(), md);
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
        let bytes = crate::export::docx::render_docx("Spec", &md, None).unwrap();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert!(bytes.len() > 2000);
    }
}
