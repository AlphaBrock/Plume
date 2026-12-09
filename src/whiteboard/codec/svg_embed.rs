//! `.excalidraw.svg` 双轨自包含格式编解码：
//! - 视觉层：标准 SVG（任何浏览器 / GitHub / Typora / VS Code 零插件直接渲染，可选文字转曲保证跨设备字体一致）
//! - 数据层：利用 Plume 已有的 `miniz_oxide` Deflate 压缩 Excalidraw v2 JSON 写入 `<metadata>`，
//!   同时兼容读取官方 Excalidraw 导出的 `.excalidraw.svg`（`<!-- payload-start -->...<!-- payload-end -->`）。
//! - 解压强制限制 32MB 上限防压缩炸弹，且 `resvg` 不执行 `<script>`，天然安全。

use serde_json::Value;

use super::file;
use super::svg;
use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::render::picture;

const PAYLOAD_START: &str = "<!-- payload-start -->";
const PAYLOAD_END: &str = "<!-- payload-end -->";
const PLUME_PREFIX: &str = "plume-excalidraw-v1:";
/// 防压缩炸弹：解压后的 Excalidraw JSON 最大允许 32 MB
const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;

/// 把白板元素导出为带内嵌可编辑场景数据的 `.excalidraw.svg`。
/// `outline_text` 为 true 且本地已装手写体时将文字转为路径，确保对方没装手写体也能看到一致字形。
pub fn export_excalidraw_svg(
    elements: &[Element],
    measure: Measure,
    background: bool,
    outline_text: bool,
) -> Option<String> {
    let refs: Vec<&Element> = elements.iter().collect();
    let raw_svg = svg::export(&refs, measure, background)?;
    let visual_svg = if outline_text {
        svg::outlined(&raw_svg)
    } else {
        raw_svg
    };
    let json = file::save_compact(elements, measure);
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(json.as_bytes(), 6);
    let payload = format!("{PLUME_PREFIX}{}", picture::encode_base64(&compressed));
    embed_payload_in_svg(&visual_svg, &payload)
}

fn embed_payload_in_svg(svg_text: &str, payload: &str) -> Option<String> {
    let svg_start = svg_text.find("<svg")?;
    let open_end = svg_start + svg_text[svg_start..].find('>')? + 1;
    let mut out = String::with_capacity(svg_text.len() + payload.len() + 96);
    out.push_str(&svg_text[..open_end]);
    out.push_str("<metadata>");
    out.push_str(PAYLOAD_START);
    out.push_str(payload);
    out.push_str(PAYLOAD_END);
    out.push_str("</metadata>");
    out.push_str(&svg_text[open_end..]);
    Some(out)
}

/// 快速判断原始字节是否像是内嵌了 Excalidraw 场景数据的 SVG（无需完整解压）。
pub fn has_embedded_scene(bytes: &[u8]) -> bool {
    bytes
        .windows(PAYLOAD_START.len())
        .any(|w| w == PAYLOAD_START.as_bytes())
}

/// 从 `.excalidraw.svg` 字节中提取标准 Excalidraw JSON 字符串（支持 Plume 压缩格式与官方 Excalidraw SVG 格式）。
pub fn extract_scene_json(svg_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(svg_bytes).ok()?;
    let start = text.find(PAYLOAD_START)? + PAYLOAD_START.len();
    let end = start + text[start..].find(PAYLOAD_END)?;
    let raw_payload = text[start..end].trim();

    // 1. Plume 压缩载荷：plume-excalidraw-v1:<base64(zlib(json))>
    if let Some(b64) = raw_payload.strip_prefix(PLUME_PREFIX) {
        let compressed = picture::decode_base64(b64)?;
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(
            &compressed,
            MAX_DECOMPRESSED_BYTES,
        )
        .ok()?;
        let json = String::from_utf8(raw).ok()?;
        // 验证确为 Excalidraw 文档
        let _ = file::load(&json)?;
        return Some(json);
    }

    // 2. 官方 Excalidraw `.excalidraw.svg` 载荷：base64(JSON({"encoded": ..., "encoding": "bstring", "compressed": true/false, "version": "2"}))
    let outer_bytes = picture::decode_base64(raw_payload)?;
    let outer_str = String::from_utf8(outer_bytes).ok()?;
    if file::load(&outer_str).is_some() {
        return Some(outer_str);
    }
    let wrapper: Value = serde_json::from_str(&outer_str).ok()?;
    let encoded = wrapper.get("encoded")?.as_str()?;
    let compressed = wrapper
        .get("compressed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !compressed {
        if file::load(encoded).is_some() {
            return Some(encoded.to_string());
        }
        return None;
    }
    // Excalidraw "bstring" 编码：每个字符的 Unicode 码点（0..=255）即原始 zlib 字节
    let mut zlib_bytes = Vec::with_capacity(encoded.len());
    for ch in encoded.chars() {
        let code = ch as u32;
        if code > 255 {
            return None;
        }
        zlib_bytes.push(code as u8);
    }
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(
        &zlib_bytes,
        MAX_DECOMPRESSED_BYTES,
    )
    .ok()?;
    let json = String::from_utf8(raw).ok()?;
    let _ = file::load(&json)?;
    Some(json)
}

/// 判断图片 URI 路径名是否以 `.excalidraw.svg` 结尾（忽略 `?query` / `#fragment`）。
pub fn is_excalidraw_svg_uri(uri: &str) -> bool {
    let clean = uri.trim().trim_start_matches('<').trim_end_matches('>');
    let clean = clean.split_once('#').map_or(clean, |(p, _)| p);
    let clean = clean.split_once('?').map_or(clean, |(p, _)| p);
    clean.to_ascii_lowercase().ends_with(".excalidraw.svg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;
    use crate::whiteboard::core::model::tests::element;
    use crate::whiteboard::core::model::Kind;

    #[test]
    fn plume_excalidraw_svg_round_trips() {
        let mut rect = element(Kind::Rectangle, 10., 20., 120., 60.);
        rect.text = "Hello 白板".into();
        let svg_str = export_excalidraw_svg(&[rect.clone()], measure, true, false).unwrap();
        assert!(svg_str.starts_with("<svg "));
        assert!(has_embedded_scene(svg_str.as_bytes()));
        let extracted = extract_scene_json(svg_str.as_bytes()).unwrap();
        let loaded = file::load(&extracted).unwrap();
        assert_eq!(loaded.elements, vec![rect]);
    }

    #[test]
    fn official_excalidraw_svg_payload_is_decoded() {
        let rect = element(Kind::Ellipse, 0., 0., 50., 50.);
        let json = file::save_compact(&[rect.clone()], measure);
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(json.as_bytes(), 6);
        let bstring: String = compressed.into_iter().map(|b| b as char).collect();
        let wrapper = serde_json::json!({
            "version": "2",
            "encoding": "bstring",
            "compressed": true,
            "encoded": bstring,
        })
        .to_string();
        let payload = picture::encode_base64(wrapper.as_bytes());
        let fake_svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60"><metadata>{PAYLOAD_START}{payload}{PAYLOAD_END}</metadata></svg>"#
        );
        let extracted = extract_scene_json(fake_svg.as_bytes()).unwrap();
        assert_eq!(file::load(&extracted).unwrap().elements, vec![rect]);
    }

    #[test]
    fn uri_detector_handles_query_and_fragment() {
        assert!(is_excalidraw_svg_uri("./assets/arch.excalidraw.svg"));
        assert!(is_excalidraw_svg_uri("https://cdn.example.com/a.EXCALIDRAW.SVG?v=1#top"));
        assert!(!is_excalidraw_svg_uri("./assets/icon.svg"));
    }
}
