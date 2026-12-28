//! DOCX 图片与矢量图嵌入器：
//! - 本地图片（相对/绝对路径）、`data:` URI 与编辑器内存缓存中的远端图片均可内嵌到 `word/media/`；
//! - WebP / BMP / ICO 自动转码为 PNG，确保 Word 2016–365 与 WPS 100% 兼容；
//! - Mermaid / 白板 / 复杂 SVG 按原始尺寸光栅化为高分辨率 PNG（最高 3× / 8192px / 12M 像素），
//!   不内嵌实时重绘的 `<asvg:svgBlip>`，彻底避免 Word / WPS 滚动卡顿及跨平台字体/箭头错乱；
//! - 轻量级外部 `.svg` 图标与徽章继续按 `[MS-ODRAWXML]` 双轨嵌入（高清 PNG + `<asvg:svgBlip>`）；
//! - 尺寸按 A4 版心自动等比限宽/限高，避免撑破页边距。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Cursor;

use tiny_skia::{Pixmap, Transform};

use crate::export::scope::ExportScope;
use crate::media::image_cache;
use crate::whiteboard::render::picture::{decode_upright, turned_upright};
use super::ooxml_parts::{DocRelationship, REL_IMAGE};
use super::xml::{EMU_PER_PX, MAX_IMAGE_H_EMU, MAX_IMAGE_W_EMU, xml_escape};

/// Word 内嵌图表/SVG 的光栅化倍率与安全上限：
/// - 基于 SVG 原始尺寸（而非 A4 600px 版心）放大，保证在 Word 中放大至 500% 或 600 DPI 打印依然锐利；
/// - 单边上限 8192px 兼容全代 DirectX/Metal GPU 硬件纹理，总像素上限 12M（约 48MB 解码位图，相当于单张 12MP 照片），
///   既避免超宽流程图失真，也不会在 Word / WPS 中造成内存或重绘卡顿。
const DOCX_SVG_DEFAULT_SCALE: f32 = 3.0;
const DOCX_SVG_MAX_SIDE: f32 = 8192.0;
const DOCX_SVG_MAX_PIXELS: f32 = 12.0 * 1024.0 * 1024.0;

/// 允许保留 `<asvg:svgBlip>` 双轨矢量的轻量 SVG 上限：
/// Word / WPS 在滚动和缩放时会在主线程实时重绘 `<asvg:svgBlip>`，仅小图标/徽章安全。
const WORD_SAFE_SVG_MAX_BYTES: usize = 8 * 1024;
const WORD_SAFE_SVG_MAX_SIDE: f32 = 1200.0;
const WORD_SAFE_SVG_MAX_TEXTS: usize = 8;
const WORD_SAFE_SVG_MAX_PRIMITIVES: usize = 64;

pub struct MediaAsset {
    pub zip_path: String,
    pub bytes: Vec<u8>,
    /// SVG 等文本资源适合 DEFLATE 压缩；PNG/JPEG/GIF 自身已压缩，直接 STORE。
    pub deflate: bool,
}

pub struct MediaRegistry {
    pub assets: Vec<MediaAsset>,
    pub extensions: BTreeSet<String>,
    next_image_idx: u32,
    next_doc_pr_id: u32,
}

impl MediaRegistry {
    pub fn new() -> Self {
        Self {
            assets: Vec::new(),
            extensions: BTreeSet::new(),
            next_image_idx: 1,
            next_doc_pr_id: 1,
        }
    }

    fn alloc_media_file(&mut self, ext: &str, bytes: Vec<u8>, deflate: bool) -> String {
        let idx = self.next_image_idx;
        self.next_image_idx += 1;
        let ext_lower = ext.to_ascii_lowercase();
        self.extensions.insert(ext_lower.clone());
        let rel_target = format!("media/image{idx}.{ext_lower}");
        self.assets.push(MediaAsset {
            zip_path: format!("word/{rel_target}"),
            bytes,
            deflate,
        });
        rel_target
    }

    fn alloc_doc_pr_id(&mut self) -> u32 {
        let id = self.next_doc_pr_id;
        self.next_doc_pr_id += 1;
        id
    }

    /// 将 Mermaid / 白板 / 公式兜底 SVG 以纯高清 PNG 嵌入（不附带 `<asvg:svgBlip>`，避免 Word / WPS 滚动卡顿）。
    pub fn embed_svg_diagram(
        &mut self,
        svg: &str,
        alt: &str,
        max_px_w: f32,
        scale: f32,
        alloc_rid: &mut impl FnMut(DocRelationship) -> String,
    ) -> Option<String> {
        self.embed_svg_sized(svg, alt, max_px_w, None, None, scale, false, alloc_rid)
    }

    /// 嵌入矢量 SVG（可选双轨 `<asvg:svgBlip>`）：
    /// - 始终基于 SVG 原始尺寸与目标显示尺寸中的较大者光栅化高清 PNG（不再受 A4 600px 版心压扁）；
    /// - 仅当 `allow_svg_blip == true` 且 SVG 足够轻量（无 `<marker>`/`<filter>`/`<mask>`、小尺寸、少文本图元）时
    ///   附加 `<asvg:svgBlip>`，复杂图表一律只嵌高清 PNG。
    #[allow(clippy::too_many_arguments)]
    pub fn embed_svg_sized(
        &mut self,
        svg: &str,
        alt: &str,
        max_px_w: f32,
        want_px_w: Option<f32>,
        want_px_h: Option<f32>,
        scale: f32,
        allow_svg_blip: bool,
        alloc_rid: &mut impl FnMut(DocRelationship) -> String,
    ) -> Option<String> {
        // Word 与 resvg 均不认 CSS 自定义属性：`fill: var(--x)` 会填黑，先替换为实际值
        let svg = image_cache::resolve_css_vars(svg.as_bytes());
        let tree = image_cache::parse_svg(&svg).ok()?;
        let natural_w = tree.size().width().max(1.0);
        let natural_h = tree.size().height().max(1.0);

        let (disp_w, disp_h) = resolve_display_dims(
            f64::from(natural_w),
            f64::from(natural_h),
            want_px_w,
            want_px_h,
            max_px_w,
        );
        let (cx_emu, cy_emu) = clamp_image_emu(disp_w, disp_h, max_px_w);

        let png_bytes = rasterize_tree_to_docx_png(&tree, natural_w, natural_h, disp_w, disp_h, scale)?;
        let png_target = self.alloc_media_file("png", png_bytes, false);
        let png_rid = alloc_rid(DocRelationship {
            id: String::new(),
            rel_type: REL_IMAGE,
            target: png_target,
            external: false,
        });

        let attach_svg_blip = allow_svg_blip
            && std::str::from_utf8(&svg)
                .is_ok_and(|s| is_word_safe_svg(s, natural_w, natural_h));
        let svg_rid = if attach_svg_blip {
            let svg_target = self.alloc_media_file("svg", svg.into_owned(), true);
            Some(alloc_rid(DocRelationship {
                id: String::new(),
                rel_type: REL_IMAGE,
                target: svg_target,
                external: false,
            }))
        } else {
            None
        };
        Some(self.drawing_xml(&png_rid, svg_rid.as_deref(), cx_emu, cy_emu, alt, false))
    }

    /// 嵌入普通图片（本地路径、`data:` URI 或编辑器已缓存的远端图片），同时支持显式 `width` 与 `height`。
    #[allow(clippy::too_many_arguments)]
    pub fn embed_image_src_sized(
        &mut self,
        raw_src: &str,
        alt: &str,
        scope: &ExportScope,
        max_px_w: f32,
        want_px_w: Option<f32>,
        want_px_h: Option<f32>,
        alloc_rid: &mut impl FnMut(DocRelationship) -> String,
    ) -> Option<String> {
        let effective_max_w = max_px_w.max(16.0);
        let (bytes, hint_ext, logical_hint) = load_image_source(raw_src, scope)?;
        let trimmed = bytes.trim_ascii_start();
        let is_svg = hint_ext.as_deref() == Some("svg")
            || trimmed.starts_with(b"<svg")
            || (trimmed.starts_with(b"<?xml") && bytes.windows(4).any(|w| w == b"<svg"));
        if is_svg
            && let Ok(svg_str) = std::str::from_utf8(&bytes)
        {
            return self.embed_svg_sized(
                svg_str,
                alt,
                effective_max_w,
                want_px_w,
                want_px_h,
                DOCX_SVG_DEFAULT_SCALE,
                true,
                alloc_rid,
            );
        }

        let fmt = image::guess_format(&bytes).ok();
        let (final_ext, final_bytes, w, h) = match fmt {
            Some(image::ImageFormat::Png) => {
                let (w, h) = image_dimensions(&bytes)?;
                ("png", bytes, w, h)
            }
            Some(image::ImageFormat::Jpeg) => {
                let (bytes, w, h) = match turned_upright(&bytes) {
                    Some(upright) => upright,
                    None => image_dimensions(&bytes).map(|(w, h)| (bytes, w, h))?,
                };
                ("jpeg", bytes, w, h)
            }
            Some(image::ImageFormat::Gif) => {
                let (w, h) = image_dimensions(&bytes)?;
                ("gif", bytes, w, h)
            }
            // WebP / BMP / ICO 统一转码为 PNG，彻底消除旧版 Word / WPS 不识别问题
            _ => {
                let img = decode_upright(&bytes)?;
                let (w, h) = (img.width(), img.height());
                let mut png = Vec::new();
                img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                    .ok()?;
                ("png", png, w, h)
            }
        };

        let target = self.alloc_media_file(final_ext, final_bytes, false);
        let rid = alloc_rid(DocRelationship {
            id: String::new(),
            rel_type: REL_IMAGE,
            target,
            external: false,
        });
        // 2× 高清缓存图（如 shields.io SVG 徽章、WebView2 SVG 光栅图）保留其 1× 逻辑显示尺寸
        let (nat_w, nat_h) = logical_hint
            .map(|(lw, lh)| (f64::from(lw), f64::from(lh)))
            .unwrap_or((f64::from(w), f64::from(h)));
        let (disp_w, disp_h) = resolve_display_dims(nat_w, nat_h, want_px_w, want_px_h, effective_max_w);
        let (cx_emu, cy_emu) = clamp_image_emu(disp_w, disp_h, effective_max_w);
        Some(self.drawing_xml(&rid, None, cx_emu, cy_emu, alt, true))
    }

    fn drawing_xml(
        &mut self,
        blip_rid: &str,
        svg_rid: Option<&str>,
        cx_emu: i64,
        cy_emu: i64,
        alt: &str,
        rounded: bool,
    ) -> String {
        let doc_id = self.alloc_doc_pr_id();
        let name = format!("Picture {doc_id}");
        let descr = xml_escape(if alt.is_empty() { &name } else { alt });
        let mut blip = String::new();
        if let Some(s_rid) = svg_rid {
            let _ = write!(
                blip,
                "<a:blip r:embed=\"{blip_rid}\">\
                 <a:extLst>\
                 <a:ext uri=\"{{96DAC541-7B7A-43D3-8B79-37D633B846F1}}\">\
                 <asvg:svgBlip r:embed=\"{s_rid}\"/>\
                 </a:ext>\
                 </a:extLst>\
                 </a:blip>"
            );
        } else {
            let _ = write!(blip, "<a:blip r:embed=\"{blip_rid}\"/>");
        }
        // 照片和截图带 8px 圆角；图表、公式与矢量图保持直角
        let geometry = if rounded {
            let radius = (8 * 9525 * 100_000 / cx_emu.min(cy_emu).max(1)).min(50_000);
            format!("<a:prstGeom prst=\"roundRect\"><a:avLst><a:gd name=\"adj\" fmla=\"val {radius}\"/></a:avLst></a:prstGeom>")
        } else {
            "<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom>".to_string()
        };
        format!(
            "<w:drawing>\
             <wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
             <wp:extent cx=\"{cx_emu}\" cy=\"{cy_emu}\"/>\
             <wp:effectExtent l=\"0\" t=\"0\" r=\"0\" b=\"0\"/>\
             <wp:docPr id=\"{doc_id}\" name=\"{name}\" descr=\"{descr}\"/>\
             <wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect=\"1\"/></wp:cNvGraphicFramePr>\
             <a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
             <pic:pic>\
             <pic:nvPicPr><pic:cNvPr id=\"{doc_id}\" name=\"{name}\" descr=\"{descr}\"/><pic:cNvPicPr/></pic:nvPicPr>\
             <pic:blipFill>{blip}<a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
             <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx_emu}\" cy=\"{cy_emu}\"/></a:xfrm>\
             {geometry}</pic:spPr>\
             </pic:pic>\
             </a:graphicData></a:graphic>\
             </wp:inline>\
             </w:drawing>"
        )
    }
}

fn rasterize_tree_to_docx_png(
    tree: &resvg::usvg::Tree,
    natural_w: f32,
    natural_h: f32,
    disp_w: f64,
    disp_h: f64,
    target_scale: f32,
) -> Option<Vec<u8>> {
    if !natural_w.is_finite() || !natural_h.is_finite() || natural_w <= 0.0 || natural_h <= 0.0 {
        return None;
    }
    // 小图标被显式拉大显示（如 32px SVG 设 width="360"）时按显示尺寸放大；超宽图按自然尺寸保真
    let disp_scale = ((disp_w as f32) / natural_w)
        .max((disp_h as f32) / natural_h)
        .max(1.0);
    let desired_scale = target_scale.max(1.0) * disp_scale;
    let scale = desired_scale
        .min(DOCX_SVG_MAX_SIDE / natural_w.max(natural_h))
        .min((DOCX_SVG_MAX_PIXELS / (natural_w * natural_h)).sqrt());
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let px_w = ((natural_w * scale).ceil() as u32).clamp(1, DOCX_SVG_MAX_SIDE as u32);
    let px_h = ((natural_h * scale).ceil() as u32).clamp(1, DOCX_SVG_MAX_SIDE as u32);
    let draw_scale = scale.min(px_w as f32 / natural_w).min(px_h as f32 / natural_h);
    let mut pixmap = Pixmap::new(px_w, px_h)?;
    resvg::render(tree, Transform::from_scale(draw_scale, draw_scale), &mut pixmap.as_mut());
    // tiny-skia 输出预乘 RGBA，原地反预乘为标准 RGBA，防止抗锯齿边缘发暗
    let mut rgba = pixmap.take();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let a32 = u32::from(a);
            px[0] = ((u32::from(px[0]) * 255 + a32 / 2) / a32).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + a32 / 2) / a32).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + a32 / 2) / a32).min(255) as u8;
        }
    }
    image_cache::encode_rgba_to_png_compact(&rgba, px_w, px_h).ok()
}

fn is_word_safe_svg(svg: &str, natural_w: f32, natural_h: f32) -> bool {
    if svg.len() > WORD_SAFE_SVG_MAX_BYTES
        || !natural_w.is_finite()
        || !natural_h.is_finite()
        || natural_w > WORD_SAFE_SVG_MAX_SIDE
        || natural_h > WORD_SAFE_SVG_MAX_SIDE
    {
        return false;
    }
    let lower = svg.to_ascii_lowercase();
    if lower.contains("excalidraw") {
        return false;
    }
    let mut text_nodes = 0usize;
    let mut primitives = 0usize;
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let start = i + 1;
            if start < bytes.len() && bytes[start].is_ascii_alphabetic() {
                let mut end = start + 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b':' | b'-' | b'_'))
                {
                    end += 1;
                }
                let tag = &lower[start..end];
                let local = tag.rsplit_once(':').map_or(tag, |(_, name)| name);
                match local {
                    "marker" | "filter" | "mask" | "foreignobject" | "image" | "textpath" => {
                        return false;
                    }
                    "text" | "tspan" => {
                        text_nodes += 1;
                        if text_nodes > WORD_SAFE_SVG_MAX_TEXTS {
                            return false;
                        }
                    }
                    "path" | "rect" | "line" | "circle" | "ellipse" | "polygon" | "polyline" => {
                        primitives += 1;
                        if primitives > WORD_SAFE_SVG_MAX_PRIMITIVES {
                            return false;
                        }
                    }
                    _ => {}
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    true
}

fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn resolve_display_dims(
    natural_w: f64,
    natural_h: f64,
    want_w: Option<f32>,
    want_h: Option<f32>,
    max_px_w: f32,
) -> (f64, f64) {
    let nw = natural_w.max(1.0);
    let nh = natural_h.max(1.0);
    let aspect = nw / nh;
    let max_w = f64::from(max_px_w.max(16.0));
    let (mut w, mut h) = match (want_w.filter(|v| *v > 0.0), want_h.filter(|v| *v > 0.0)) {
        (Some(ww), Some(hh)) => (f64::from(ww), f64::from(hh)),
        (Some(ww), None) => {
            let w = f64::from(ww);
            (w, (w / aspect).max(1.0))
        }
        (None, Some(hh)) => {
            let h = f64::from(hh);
            ((h * aspect).max(1.0), h)
        }
        (None, None) => (nw, nh),
    };
    if w > max_w {
        let ratio = max_w / w;
        w = max_w;
        h = (h * ratio).max(1.0);
    }
    (w, h)
}

fn clamp_image_emu(w_px: f64, h_px: f64, max_px_w: f32) -> (i64, i64) {
    let w_px = w_px.max(1.0);
    let h_px = h_px.max(1.0);
    let max_w = ((f64::from(max_px_w) * EMU_PER_PX) as i64).min(MAX_IMAGE_W_EMU);
    let mut cx = (w_px * EMU_PER_PX).round() as i64;
    let mut cy = (h_px * EMU_PER_PX).round() as i64;
    if cx > max_w {
        let ratio = (max_w as f64) / (cx as f64);
        cx = max_w;
        cy = ((cy as f64) * ratio).round() as i64;
    }
    if cy > MAX_IMAGE_H_EMU {
        let ratio = (MAX_IMAGE_H_EMU as f64) / (cy as f64);
        cy = MAX_IMAGE_H_EMU;
        cx = ((cx as f64) * ratio).round() as i64;
    }
    (cx.max(9525), cy.max(9525))
}

/// 读到的图片：(字节, 扩展名提示, 逻辑尺寸提示)
type LoadedImage = (Vec<u8>, Option<String>, Option<(f32, f32)>);

fn load_image_source(
    raw_src: &str,
    scope: &ExportScope,
) -> Option<LoadedImage> {
    let trimmed = raw_src.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',')?;
        if !meta.contains(";base64") {
            return None;
        }
        let ext = if meta.contains("svg") {
            Some("svg".to_string())
        } else if meta.contains("jpeg") || meta.contains("jpg") {
            Some("jpeg".to_string())
        } else if meta.contains("gif") {
            Some("gif".to_string())
        } else {
            Some("png".to_string())
        };
        let bytes = base64_decode(payload)?;
        return Some((bytes, ext, None));
    }

    if !image_cache::is_remote_uri(&image_cache::normalize_uri(trimmed)) {
        let (path, bytes) = scope.read_image(trimmed)?;
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        return Some((bytes, ext, None));
    }

    // 远端图片如果编辑器已缓存过，直接转为 PNG 并保留逻辑尺寸（避免 2× SVG 徽章在 Word 里放大两倍）；
    // 缓存里那张若按屏幕少解了像素，从磁盘缓存重解一张清晰原图
    if image_cache::get_cached_image(trimmed, scope.base_dir).is_some()
        && let Ok(cached) = image_cache::load_image_full(trimmed, scope.base_dir)
        && let Ok(png) = cached.to_png()
    {
        return Some((
            png,
            Some("png".to_string()),
            Some((cached.logical_width, cached.logical_height)),
        ));
    }

    // 离屏远端图（如未滚动到的 Star History 或 shields.io 徽章）：导出在后台线程执行，按需读取磁盘缓存/拉取
    #[cfg(not(test))]
    if let Ok(cached) = image_cache::load_image_full(trimmed, scope.base_dir)
        && let Ok(png) = cached.to_png()
    {
        return Some((
            png,
            Some("png".to_string()),
            Some((cached.logical_width, cached.logical_height)),
        ));
    }
    None
}

pub(crate) fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}
