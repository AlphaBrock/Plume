//! XML 1.0 安全转义、非法控制字符过滤与 OOXML 排版单位换算常量。

use std::fmt::Write as _;

/// A4 纸张尺寸与版心尺寸（单位：twips / dxa，1 inch = 1440 dxa）。
pub const PAGE_W_DXA: u32 = 11_906;
pub const PAGE_H_DXA: u32 = 16_838;
pub const MARGIN_DXA: u32 = 1_440;
/// 可打印正文宽度（`11906 - 1440 * 2 = 9026 dxa ≈ 15.92 cm ≈ 601.7 px @ 96 DPI`）。
pub const CONTENT_W_DXA: u32 = PAGE_W_DXA - MARGIN_DXA * 2;
/// 96 DPI 下 1 px 对应的 EMU（1 inch = 914400 EMU）。
pub const EMU_PER_PX: f64 = 9_525.0;
/// 1 dxa = 635 EMU；正文最大图片宽度（EMU）与高度上限（防止高图溢出单页）。
pub const MAX_IMAGE_W_EMU: i64 = (CONTENT_W_DXA as i64) * 635;
pub const MAX_IMAGE_H_EMU: i64 = ((PAGE_H_DXA - MARGIN_DXA * 2 - 720) as i64) * 635;

// 颜色和网页、PDF 导出的 `page.css` 是同一套
pub const INK: &str = "1D1D1F";
pub const MUTED: &str = "6E6E73";
pub const SURFACE: &str = "F5F5F7";
pub const HAIRLINE: &str = "E0E0E0";
pub const FILL: &str = "F2F2F2";
pub const ACCENT: &str = "0066CC";
pub const MARK: &str = "FFF1A8";
/// 西文和代码字体，中文一律用雅黑
pub const LATIN: &str = "Segoe UI";
pub const MONO: &str = "Consolas";
pub const CJK: &str = "Microsoft YaHei";
/// 正文行高（二十分之一磅），和 `lineRule="atLeast"` 一起用：雅黑在 Word 里自带的行高已经接近 1.7 倍，
/// 用倍数行距会过松，单倍又让纯英文过紧
pub const LINE: u32 = 357;
/// 引用块的左缩进（dxa）：左边的竖线正好和正文对齐
pub const QUOTE_INDENT_DXA: u32 = 405;

/// 过滤 XML 1.0 非法控制字符（`\x00-\x08`、`\x0B`、`\x0C`、`\x0E-\x1F`、`\u{FFFE}`、`\u{FFFF}`）并做实体转义。
/// 保证生成的 `.docx` 绝不会因异常控制字符导致 Microsoft Word 报错「文件已损坏」。
pub fn write_xml_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    write_xml_escaped(&mut out, text);
    out
}

/// 写入保留首尾空格的 `<w:t>` 元素（`xml:space="preserve"`）。
pub fn write_w_t(out: &mut String, text: &str) {
    let needs_preserve = text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || text.contains("  ");
    if needs_preserve {
        out.push_str("<w:t xml:space=\"preserve\">");
    } else {
        out.push_str("<w:t>");
    }
    write_xml_escaped(out, text);
    out.push_str("</w:t>");
}

/// 写入符合 `<w:rFonts>` 中英混排规范的字体声明。
pub fn write_rfonts(out: &mut String, latin: &str, east_asia: &str) {
    let _ = write!(
        out,
        "<w:rFonts w:ascii=\"{latin}\" w:hAnsi=\"{latin}\" w:eastAsia=\"{east_asia}\" w:cs=\"{latin}\"/>"
    );
}

/// 写入带文本样式的运行段 `<w:r>`（含自动处理换行 `\n` 为 `<w:br/>` 与制表符 `\t` 为 `<w:tab/>`）。
pub fn write_text_run(out: &mut String, rpr_inner: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    out.push_str("<w:r>");
    if !rpr_inner.is_empty() {
        out.push_str("<w:rPr>");
        out.push_str(rpr_inner);
        out.push_str("</w:rPr>");
    }
    let mut first_line = true;
    for line in text.split('\n') {
        if !first_line {
            out.push_str("<w:br/>");
        }
        first_line = false;
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut first_seg = true;
        for seg in line.split('\t') {
            if !first_seg {
                out.push_str("<w:tab/>");
            }
            first_seg = false;
            if !seg.is_empty() {
                write_w_t(out, seg);
            }
        }
    }
    out.push_str("</w:r>");
}
