//! `.excalidraw.svg` 双轨自包含格式编解码（写入官方 Excalidraw 格式，读取同时兼容旧版 Plume 载荷）：
//! - 视觉层：标准 SVG（带 `<!-- svg-source:excalidraw -->` 标记，任意阅读器零插件直出高清矢量图）；
//! - 数据层：`<metadata>` 内按 Excalidraw 官方约定写入：
//!   `<!-- payload-type:application/vnd.excalidraw+json --><!-- payload-version:2 --><!-- payload-start -->...<!-- payload-end -->`，
//!   外层载荷为 Latin-1 字节的 Base64（与浏览器 `btoa`/`atob` 一致），内容为 `{"version":"2","encoding":"bstring","compressed":true,"encoded":...}`；
//! - 解压强制限制 32 MB 上限防压缩炸弹，且 `resvg` 不执行 `<script>`，天然安全。

use serde_json::Value;

use super::file::{self, SceneExtras};
use super::svg;
use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::figure::paper::Page;
use crate::whiteboard::render::picture;

const SVG_SOURCE_COMMENT: &str = "<!-- svg-source:excalidraw -->";
const PAYLOAD_META_HEADER: &str =
    "<!-- payload-type:application/vnd.excalidraw+json --><!-- payload-version:2 -->";
const PAYLOAD_START: &str = "<!-- payload-start -->";
const PAYLOAD_END: &str = "<!-- payload-end -->";
const PLUME_PREFIX: &str = "plume-excalidraw-v1:";
/// 防压缩炸弹：解压后的 Excalidraw JSON 最大允许 32 MB
const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;

/// 测试用：不带原文件里其他内容的导出
#[cfg(test)]
pub fn export_excalidraw_svg(
    elements: &[Element],
    measure: Measure,
    background: bool,
    outline_text: bool,
) -> Option<String> {
    export_excalidraw_svg_with_extras(elements, &SceneExtras::default(), measure, background, outline_text)
}

pub fn export_excalidraw_svg_with_extras(
    elements: &[Element],
    extras: &SceneExtras,
    measure: Measure,
    background: bool,
    outline_text: bool,
) -> Option<String> {
    // 评论不画进图里（只在编辑器里浮在画布上），也不撑大图的范围；但随场景数据一起保存，再打开时还在。
    // 只有评论时没有可画的东西，仍按评论的位置定范围出一张空图，评论数据照样存得下
    let drawn: Vec<&Element> = elements
        .iter()
        .filter(|element| element.kind != crate::whiteboard::core::model::Kind::Comment)
        .collect();
    let refs: Vec<&Element> = if drawn.is_empty() {
        elements.iter().collect()
    } else {
        drawn
    };
    embed_scene(svg::export(&refs, measure, background)?, elements, extras, measure, outline_text)
}

/// 同上，只画 `page` 这一页；定了毫米宽度时 SVG 的宽高也写成毫米。场景数据仍是 `elements` 全部。
pub fn export_page_svg(
    page: &Page,
    elements: &[Element],
    extras: &SceneExtras,
    measure: Measure,
    background: bool,
    outline_text: bool,
) -> Option<String> {
    let svg = embed_scene(svg::draw(&page.elements, page.area, measure, background), elements, extras, measure, outline_text)?;
    Some(if page.width_mm.is_some() { svg::sized(&svg, page.size_mm()) } else { svg })
}

fn embed_scene(raw_svg: String, elements: &[Element], extras: &SceneExtras, measure: Measure, outline_text: bool) -> Option<String> {
    let visual_svg = if outline_text {
        svg::outlined(&raw_svg)
    } else {
        raw_svg
    };
    let json = file::save_compact_with_extras(elements, extras, measure);
    let payload = encode_official_payload(&json);
    embed_payload_in_svg(&visual_svg, &payload)
}

/// 按 Excalidraw 官方格式编码：zlib 压缩 → bstring JSON → Latin-1 字节（同浏览器 `btoa`）→ Base64。
fn encode_official_payload(json: &str) -> String {
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(json.as_bytes(), 6);
    let bstring: String = compressed.into_iter().map(|b| b as char).collect();
    let wrapper = serde_json::json!({
        "version": "2",
        "encoding": "bstring",
        "compressed": true,
        "encoded": bstring,
    })
    .to_string();
    // 浏览器 btoa 对字符串每个 UTF-16 码元（0..=255）取低字节做 Latin-1 Base64
    let latin1: Vec<u8> = wrapper.chars().map(|c| c as u8).collect();
    picture::encode_base64(&latin1)
}

fn embed_payload_in_svg(svg_text: &str, payload: &str) -> Option<String> {
    let svg_start = svg_text.find("<svg")?;
    let open_end = svg_start + svg_text[svg_start..].find('>')? + 1;
    let mut out = String::with_capacity(svg_text.len() + payload.len() + 200);
    out.push_str(&svg_text[..open_end]);
    out.push_str(SVG_SOURCE_COMMENT);
    out.push_str("<metadata>");
    out.push_str(PAYLOAD_META_HEADER);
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

/// 从 `.excalidraw.svg` 字节中提取标准 Excalidraw JSON 字符串
/// （同时兼容官方 Latin-1 `btoa` 载荷、UTF-8 载荷以及旧版 `plume-excalidraw-v1:` 载荷）。
pub fn extract_scene_json(svg_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(svg_bytes).ok()?;
    let start = text.find(PAYLOAD_START)? + PAYLOAD_START.len();
    let end = start + text[start..].find(PAYLOAD_END)?;
    let raw_payload = text[start..end].trim();

    // 1. 兼容旧版 Plume 压缩载荷：plume-excalidraw-v1:<base64(zlib(json))>
    if let Some(b64) = raw_payload.strip_prefix(PLUME_PREFIX) {
        let compressed = picture::decode_base64(b64)?;
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(
            &compressed,
            MAX_DECOMPRESSED_BYTES,
        )
        .ok()?;
        let json = String::from_utf8(raw).ok()?;
        let _ = file::load(&json)?;
        return Some(json);
    }

    // 2. 官方 Excalidraw `.excalidraw.svg` 载荷：外层 base64 解码后按 Latin-1（同浏览器 atob）还原字符串
    let outer_bytes = picture::decode_base64(raw_payload)?;
    let latin1_str: String = outer_bytes.iter().map(|&b| b as char).collect();
    if let Some(json) = decode_outer_wrapper(&latin1_str) {
        return Some(json);
    }
    // 兜底：兼容个别第三方工具把外层 JSON 用 UTF-8 直接 base64 编码的情况
    if let Ok(utf8_str) = String::from_utf8(outer_bytes) {
        return decode_outer_wrapper(&utf8_str);
    }
    None
}

fn decode_outer_wrapper(outer_str: &str) -> Option<String> {
    if file::load(outer_str).is_some() {
        return Some(outer_str.to_string());
    }
    let wrapper: Value = serde_json::from_str(outer_str).ok()?;
    let encoded = wrapper.get("encoded")?.as_str()?;
    let compressed = wrapper
        .get("compressed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !compressed {
        return file::load(encoded).map(|_| encoded.to_string());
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
    fn official_excalidraw_svg_write_and_read_round_trips() {
        let mut rect = element(Kind::Rectangle, 10., 20., 120., 60.);
        rect.text = "Hello 白板".into();
        let svg_str = export_excalidraw_svg(std::slice::from_ref(&rect), measure, true, false).unwrap();
        assert!(svg_str.starts_with("<svg "));
        assert!(svg_str.contains(SVG_SOURCE_COMMENT));
        assert!(svg_str.contains("payload-type:application/vnd.excalidraw+json"));
        assert!(svg_str.contains("payload-version:2"));
        assert!(has_embedded_scene(svg_str.as_bytes()));
        let extracted = extract_scene_json(svg_str.as_bytes()).unwrap();
        let loaded = file::load(&extracted).unwrap();
        assert_eq!(loaded.elements, vec![rect]);
    }

    fn comment(x: f32, y: f32) -> Element {
        let mut pin = element(Kind::Comment, x, y, 28., 28.);
        pin.text = "看这里".into();
        pin
    }

    /// 读回来时评论的颜色按评论自己的样式补齐，只比它是谁、在哪、写了什么
    fn summary(elements: &[Element]) -> Vec<(String, Kind, f32, f32, String)> {
        elements
            .iter()
            .map(|e| (e.id.clone(), e.kind, e.x, e.y, e.text.clone()))
            .collect()
    }

    fn view_box(svg: &str) -> String {
        let start = svg.find("viewBox=\"").unwrap() + 9;
        svg[start..start + svg[start..].find('"').unwrap()].to_string()
    }

    #[test]
    fn comments_are_saved_but_do_not_widen_the_picture() {
        let rect = element(Kind::Rectangle, 10., 20., 120., 60.);
        let alone = export_excalidraw_svg(std::slice::from_ref(&rect), measure, true, false).unwrap();
        let with_pin = vec![rect.clone(), comment(900., 700.)];
        let svg_str = export_excalidraw_svg(&with_pin, measure, true, false).unwrap();
        assert_eq!(view_box(&svg_str), view_box(&alone));
        let loaded = file::load(&extract_scene_json(svg_str.as_bytes()).unwrap()).unwrap();
        assert_eq!(summary(&loaded.elements), summary(&with_pin));
    }

    #[test]
    fn a_board_with_only_comments_still_saves_them() {
        let pins = vec![comment(40., 50.)];
        let svg_str = export_excalidraw_svg(&pins, measure, true, false).unwrap();
        let loaded = file::load(&extract_scene_json(svg_str.as_bytes()).unwrap()).unwrap();
        assert_eq!(summary(&loaded.elements), summary(&pins));
    }

    #[test]
    fn heatmaps_stay_visible_in_the_saved_picture() {
        use crate::media::image_cache;
        use crate::whiteboard::render::picture;
        // 画图工具导出的热图：SVG 里放一张位图
        let png = image_cache::encode_rgba_to_png(&[250, 0, 0, 255].repeat(16), 4, 4).unwrap();
        let chart = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100"><image width="100" height="100" xlink:href="data:image/png;base64,{}"/></svg>"#,
            picture::encode_base64(&png)
        );
        let (content, size) = picture::from_bytes(chart.into_bytes()).unwrap();
        let mut board = element(Kind::Image, 0., 0., size.0, size.1);
        board.picture = Some(content);
        for outline_text in [false, true] {
            let saved = export_excalidraw_svg(std::slice::from_ref(&board), measure, true, outline_text).unwrap();
            // 白板自己读，和在文档里预览，都看得到
            let tree = image_cache::parse_svg(saved.as_bytes()).unwrap();
            let (w, h) = (tree.size().width() as u32, tree.size().height() as u32);
            let mut preview = tiny_skia::Pixmap::new(w, h).unwrap();
            resvg::render(&tree, tiny_skia::Transform::identity(), &mut preview.as_mut());
            for pixmap in [preview, picture::render_svg(saved.as_bytes(), w, h).unwrap()] {
                let middle = pixmap.pixel(w / 2, h / 2).unwrap();
                assert!(middle.red() > 200 && middle.green() < 60, "{outline_text} {middle:?}");
            }
        }
    }

    #[test]
    fn browser_btoa_latin1_payload_is_decoded() {
        let rect = element(Kind::Ellipse, 0., 0., 50., 50.);
        let json = file::save_compact(std::slice::from_ref(&rect), measure);
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(json.as_bytes(), 6);
        // 确保压缩结果里确实包含 >= 0x80 的高字节（非 UTF-8 裸字节）
        assert!(compressed.iter().any(|&b| b >= 0x80));
        let bstring: String = compressed.into_iter().map(|b| b as char).collect();
        let wrapper = serde_json::json!({
            "version": "2",
            "encoding": "bstring",
            "compressed": true,
            "encoded": bstring,
        })
        .to_string();
        // 模拟浏览器 window.btoa：逐字符取 Latin-1 单字节，结果不是合法 UTF-8
        let latin1: Vec<u8> = wrapper.chars().map(|c| c as u8).collect();
        assert!(String::from_utf8(latin1.clone()).is_err());
        let payload = picture::encode_base64(&latin1);
        let fake_svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="60"><metadata>{PAYLOAD_START}{payload}{PAYLOAD_END}</metadata></svg>"#
        );
        let extracted = extract_scene_json(fake_svg.as_bytes()).unwrap();
        assert_eq!(file::load(&extracted).unwrap().elements, vec![rect]);
    }

    #[test]
    fn legacy_plume_v1_payload_remains_readable() {
        let rect = element(Kind::Diamond, 5., 5., 80., 80.);
        let json = file::save_compact(std::slice::from_ref(&rect), measure);
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(json.as_bytes(), 6);
        let payload = format!("{PLUME_PREFIX}{}", picture::encode_base64(&compressed));
        let legacy_svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="90"><metadata>{PAYLOAD_START}{payload}{PAYLOAD_END}</metadata></svg>"#
        );
        let extracted = extract_scene_json(legacy_svg.as_bytes()).unwrap();
        assert_eq!(file::load(&extracted).unwrap().elements, vec![rect]);
    }

    #[test]
    fn uri_detector_handles_query_and_fragment() {
        assert!(is_excalidraw_svg_uri("./assets/arch.excalidraw.svg"));
        assert!(is_excalidraw_svg_uri("https://cdn.example.com/a.EXCALIDRAW.SVG?v=1#top"));
        assert!(!is_excalidraw_svg_uri("./assets/icon.svg"));
    }
}
