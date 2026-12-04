//! DOCX 图片与矢量图嵌入器：
//! - 本地图片（相对/绝对路径）、`data:` URI 与编辑器内存缓存中的远端图片均可内嵌到 `word/media/`；
//! - WebP / BMP / ICO 自动转码为 PNG，确保 Word 2016–365 与 WPS 100% 兼容；
//! - Mermaid 图表与 `.svg` 矢量图按 `[MS-ODRAWXML]` 双轨嵌入：主 `<a:blip>` 放 2× 高清 PNG 兜底，
//!   `<a:extLst>` 内嵌 `<asvg:svgBlip>` 矢量 SVG（Word 2019/365 无限高清缩放）；
//! - 尺寸按 A4 版心自动等比限宽/限高，避免撑破页边距。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use crate::media::image_cache;
use super::ooxml_parts::{DocRelationship, REL_IMAGE};
use super::xml::{EMU_PER_PX, MAX_IMAGE_H_EMU, MAX_IMAGE_W_EMU, xml_escape};

const MAX_IMAGE_FILE_BYTES: u64 = 20 * 1024 * 1024;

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

    /// 按 `[MS-ODRAWXML]` 双轨嵌入矢量 SVG（含 Mermaid 图表与本地 SVG 图片）：
    /// 主 `<a:blip>` 指向 2× 高清 PNG，扩展槽 `<asvg:svgBlip>` 指向原矢量 `.svg`。
    pub fn embed_svg(
        &mut self,
        svg: &str,
        alt: &str,
        max_px_w: f32,
        scale: f32,
        alloc_rid: &mut impl FnMut(DocRelationship) -> String,
    ) -> Option<String> {
        let (cached, width_px, height_px) =
            image_cache::rasterize_svg_bytes(svg.as_bytes(), max_px_w, scale).ok()?;
        let png_bytes = cached.to_png().ok()?;
        let png_target = self.alloc_media_file("png", png_bytes, false);
        let png_rid = alloc_rid(DocRelationship {
            id: String::new(),
            rel_type: REL_IMAGE,
            target: png_target,
            external: false,
        });
        let svg_target = self.alloc_media_file("svg", svg.as_bytes().to_vec(), true);
        let svg_rid = alloc_rid(DocRelationship {
            id: String::new(),
            rel_type: REL_IMAGE,
            target: svg_target,
            external: false,
        });
        let (cx_emu, cy_emu) = clamp_image_emu(f64::from(width_px), f64::from(height_px), max_px_w);
        Some(self.drawing_xml(&png_rid, Some(&svg_rid), cx_emu, cy_emu, alt))
    }

    /// 嵌入普通图片（本地路径、`data:` URI 或编辑器已缓存的远端图片）。
    /// `max_px_w` 是所在容器（正文或表格单元格）放得下的最大宽度；`want_px_w` 是 `<img width>` 指定的显示宽度。
    pub fn embed_image_src(
        &mut self,
        raw_src: &str,
        alt: &str,
        base_dir: Option<&Path>,
        max_px_w: f32,
        want_px_w: Option<f32>,
        alloc_rid: &mut impl FnMut(DocRelationship) -> String,
    ) -> Option<String> {
        let max_px_w = want_px_w.map_or(max_px_w, |w| w.min(max_px_w)).max(16.0);
        let (bytes, hint_ext) = load_image_source(raw_src, base_dir)?;
        let trimmed = bytes.trim_ascii_start();
        let is_svg = hint_ext.as_deref() == Some("svg")
            || trimmed.starts_with(b"<svg")
            || (trimmed.starts_with(b"<?xml") && bytes.windows(4).any(|w| w == b"<svg"));
        if is_svg {
            if let Ok(svg_str) = std::str::from_utf8(&bytes) {
                return self.embed_svg(svg_str, alt, max_px_w, 2.0, alloc_rid);
            }
        }

        let fmt = image::guess_format(&bytes).ok();
        let (final_ext, final_bytes, w, h) = match fmt {
            Some(image::ImageFormat::Png) => {
                let (w, h) = image_dimensions(&bytes)?;
                ("png", bytes, w, h)
            }
            Some(image::ImageFormat::Jpeg) => {
                let (w, h) = image_dimensions(&bytes)?;
                ("jpeg", bytes, w, h)
            }
            Some(image::ImageFormat::Gif) => {
                let (w, h) = image_dimensions(&bytes)?;
                ("gif", bytes, w, h)
            }
            // WebP / BMP / ICO 统一转码为 PNG，彻底消除旧版 Word / WPS 不识别问题
            _ => {
                let img = image::load_from_memory(&bytes).ok()?;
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
        // 指定了显示宽度时按它等比缩放（放大也照办，和编辑器里看到的一致），再按容器宽度限宽
        let (w, h) = match want_px_w {
            Some(want) if want > 0.0 => {
                let want = f64::from(want.min(max_px_w));
                (want, f64::from(h) * want / f64::from(w.max(1)))
            }
            _ => (f64::from(w), f64::from(h)),
        };
        let (cx_emu, cy_emu) = clamp_image_emu(w, h, max_px_w);
        Some(self.drawing_xml(&rid, None, cx_emu, cy_emu, alt))
    }

    fn drawing_xml(
        &mut self,
        blip_rid: &str,
        svg_rid: Option<&str>,
        cx_emu: i64,
        cy_emu: i64,
        alt: &str,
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
                 <a:ext uri=\"{{28A0092B-C50C-407E-A947-70E740481C1C}}\">\
                 <asvg:svgBlip r:embed=\"{s_rid}\"/>\
                 </a:ext>\
                 </a:extLst>\
                 </a:blip>"
            );
        } else {
            let _ = write!(blip, "<a:blip r:embed=\"{blip_rid}\"/>");
        }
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
             <a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr>\
             </pic:pic>\
             </a:graphicData></a:graphic>\
             </wp:inline>\
             </w:drawing>"
        )
    }
}

fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    (w > 0 && h > 0).then_some((w, h))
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

fn load_image_source(raw_src: &str, base_dir: Option<&Path>) -> Option<(Vec<u8>, Option<String>)> {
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
        return Some((bytes, ext));
    }

    if let Some(path) = image_cache::resolve_local_image_path(trimmed, base_dir) {
        let meta = fs::metadata(&path).ok()?;
        if meta.is_file() && meta.len() <= MAX_IMAGE_FILE_BYTES {
            let bytes = fs::read(&path).ok()?;
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            return Some((bytes, ext));
        }
    }

    // 远端图片如果编辑器已缓存过，直接转为 PNG 内嵌（离线导出也不丢图）
    if let Some(cached) = image_cache::get_cached_image(trimmed, base_dir) {
        if let Ok(png) = cached.to_png() {
            return Some((png, Some("png".to_string())));
        }
    }
    None
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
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
