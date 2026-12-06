//! 完整 OOXML（ECMA-376 Transitional）部件模板：
//! - 现代技术文档默认样式（A4 纸面、Calibri + 微软雅黑中英混排、Consolas 等宽代码、原生 Heading 1–6）
//! - 真正的多级列表 `numbering.xml`（支持不同有序列表独立重新编号）
//! - 带自动刷新域标记（`updateFields`）与 Cambria Math 公式字体的 `settings.xml`
//! - 原生 `footnotes.xml` 与居中页码 `footer1.xml`

use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::xml::{CONTENT_W_DXA, MARGIN_DXA, PAGE_H_DXA, PAGE_W_DXA, xml_escape};

/// 供 `word/_rels/document.xml.rels` 注册的文档级关系。
pub struct DocRelationship {
    pub id: String,
    pub rel_type: &'static str,
    pub target: String,
    pub external: bool,
}

/// 每个独立有序列表注册一条 `<w:num>`，通过 `<w:startOverride>` 确保从指定层级与序号（默认 1）重新编号。
pub struct OrderedListDef {
    pub num_id: u32,
    pub ilvl: u32,
    pub start: u32,
}

/// 已收集的原生脚注条目（`id` 从 1 开始递增）。
pub struct FootnoteItem {
    pub id: u32,
    /// 已序列化好的段落 XML（`<w:p>…</w:p>`）。
    pub paragraphs_xml: String,
}

pub const REL_STYLES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles";
pub const REL_NUMBERING: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering";
pub const REL_SETTINGS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings";
pub const REL_THEME: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";
pub const REL_FOOTNOTES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes";
pub const REL_FOOTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer";
pub const REL_IMAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
pub const REL_HYPERLINK: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";

pub const RID_STYLES: &str = "rId1";
pub const RID_NUMBERING: &str = "rId2";
pub const RID_SETTINGS: &str = "rId3";
pub const RID_THEME: &str = "rId4";
pub const RID_FOOTNOTES: &str = "rId5";
pub const RID_FOOTER: &str = "rId6";
/// 动态关系（图片、超链接）从 rId10 起分配，永不与内置固定关系冲突。
pub const FIRST_DYNAMIC_RID: u32 = 10;

/// 无序列表统一复用 `numId = 1`；有序列表从 `numId = 2` 起逐个分配。
pub const BULLET_NUM_ID: u32 = 1;
pub const FIRST_ORDERED_NUM_ID: u32 = 2;

pub fn content_types_xml(media_extensions: &BTreeSet<String>) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
"#,
    );
    for ext in media_extensions {
        let mime = match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "svg" => "image/svg+xml",
            "bmp" => "image/bmp",
            _ => "application/octet-stream",
        };
        let _ = writeln!(out, "  <Default Extension=\"{ext}\" ContentType=\"{mime}\"/>");
    }
    out.push_str(
        r#"  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>
  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
  <Override PartName="/word/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>
  <Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
  <Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>
</Types>"#,
    );
    out
}

pub fn root_rels_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>"#
}

pub fn document_rels_xml(extra: &[DocRelationship]) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
    );
    for (id, rel_type, target) in [
        (RID_STYLES, REL_STYLES, "styles.xml"),
        (RID_NUMBERING, REL_NUMBERING, "numbering.xml"),
        (RID_SETTINGS, REL_SETTINGS, "settings.xml"),
        (RID_THEME, REL_THEME, "theme/theme1.xml"),
        (RID_FOOTNOTES, REL_FOOTNOTES, "footnotes.xml"),
        (RID_FOOTER, REL_FOOTER, "footer1.xml"),
    ] {
        let _ = writeln!(
            out,
            "  <Relationship Id=\"{id}\" Type=\"{rel_type}\" Target=\"{target}\"/>"
        );
    }
    for rel in extra {
        let target = xml_escape(&rel.target);
        if rel.external {
            let _ = writeln!(
                out,
                "  <Relationship Id=\"{}\" Type=\"{}\" Target=\"{target}\" TargetMode=\"External\"/>",
                rel.id, rel.rel_type
            );
        } else {
            let _ = writeln!(
                out,
                "  <Relationship Id=\"{}\" Type=\"{}\" Target=\"{target}\"/>",
                rel.id, rel.rel_type
            );
        }
    }
    out.push_str("</Relationships>");
    out
}

/// 独立脚注关系表（`word/_rels/footnotes.xml.rels`），使脚注里的超链接与图片在 Word 中严格有效。
pub fn extra_rels_xml(rels: &[DocRelationship]) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
    );
    for rel in rels {
        let target = xml_escape(&rel.target);
        if rel.external {
            let _ = writeln!(
                out,
                "  <Relationship Id=\"{}\" Type=\"{}\" Target=\"{target}\" TargetMode=\"External\"/>",
                rel.id, rel.rel_type
            );
        } else {
            let _ = writeln!(
                out,
                "  <Relationship Id=\"{}\" Type=\"{}\" Target=\"{target}\"/>",
                rel.id, rel.rel_type
            );
        }
    }
    out.push_str("</Relationships>");
    out
}

pub fn core_props_xml(title: &str) -> String {
    let escaped_title = xml_escape(title);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>{escaped_title}</dc:title>
  <dc:creator>Plume</dc:creator>
  <cp:lastModifiedBy>Plume</cp:lastModifiedBy>
</cp:coreProperties>"#
    )
}

pub fn app_props_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">
  <Application>Plume</Application>
</Properties>"#
}

/// 现代技术文档主题（Office Theme）：蓝色强调色 `#2563EB` + Calibri / 微软雅黑字体槽。
pub fn theme_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Plume Modern">
  <a:themeElements>
    <a:clrScheme name="Plume">
      <a:dk1><a:srgbClr val="1F2328"/></a:dk1>
      <a:lt1><a:srgbClr val="FFFFFF"/></a:lt1>
      <a:dk2><a:srgbClr val="374151"/></a:dk2>
      <a:lt2><a:srgbClr val="F6F8FA"/></a:lt2>
      <a:accent1><a:srgbClr val="2563EB"/></a:accent1>
      <a:accent2><a:srgbClr val="16A34A"/></a:accent2>
      <a:accent3><a:srgbClr val="7C3AED"/></a:accent3>
      <a:accent4><a:srgbClr val="D97706"/></a:accent4>
      <a:accent5><a:srgbClr val="DC2626"/></a:accent5>
      <a:accent6><a:srgbClr val="0EA5E9"/></a:accent6>
      <a:hlink><a:srgbClr val="2563EB"/></a:hlink>
      <a:folHlink><a:srgbClr val="6D28D9"/></a:folHlink>
    </a:clrScheme>
    <a:fontScheme name="Plume">
      <a:majorFont>
        <a:latin typeface="Calibri"/>
        <a:ea typeface="Microsoft YaHei"/>
        <a:cs typeface="Calibri"/>
      </a:majorFont>
      <a:minorFont>
        <a:latin typeface="Calibri"/>
        <a:ea typeface="Microsoft YaHei"/>
        <a:cs typeface="Calibri"/>
      </a:minorFont>
    </a:fontScheme>
    <a:fmtScheme name="Plume">
      <a:fillStyleLst>
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
      </a:fillStyleLst>
      <a:lnStyleLst>
        <a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln>
        <a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln>
        <a:ln w="25400"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln>
      </a:lnStyleLst>
      <a:effectStyleLst>
        <a:effectStyle><a:effectLst/></a:effectStyle>
        <a:effectStyle><a:effectLst/></a:effectStyle>
        <a:effectStyle><a:effectLst/></a:effectStyle>
      </a:effectStyleLst>
      <a:bgFillStyleLst>
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
        <a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
      </a:bgFillStyleLst>
    </a:fmtScheme>
  </a:themeElements>
</a:theme>"#
}

/// Word 文档设置：开启现代排版引擎（Word 2013–365 `compatibilityMode=15`）、
/// 声明原生公式字体 `Cambria Math` 与脚注分隔线。
/// 注意：不写入 `w:updateFields`，避免 Microsoft Word 打开时弹出「是否更新可能引用其他文件的域」警告。
pub fn settings_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:defaultTabStop w:val="420"/>
  <w:footnotePr>
    <w:footnote w:id="-1"/>
    <w:footnote w:id="0"/>
  </w:footnotePr>
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
  </w:compat>
  <m:mathPr>
    <m:mathFont m:val="Cambria Math"/>
    <m:brkBin m:val="before"/>
    <m:brkBinSub m:val="--"/>
    <m:smallFrac m:val="0"/>
    <m:dispDef/>
    <m:lMargin m:val="0"/>
    <m:rMargin m:val="0"/>
    <m:defJc m:val="centerGroup"/>
    <m:wrapIndent m:val="1440"/>
    <m:intLim m:val="subSup"/>
    <m:naryLim m:val="undOvr"/>
  </m:mathPr>
</w:settings>"#
}

/// 现代技术文档默认样式表：
/// - 正文 10.5pt（五号），1.5 倍行距，Calibri + 微软雅黑
/// - 原生 `Heading1`–`Heading6`（绑定 `outlineLvl` 与 `keepNext`，Word 导航窗格和自动目录即开即用）
/// - `Hyperlink`、`InlineCode`、`Quote`、`ListParagraph`、`FootnoteText`、`FootnoteReference`、`TOC1`–`TOC3`
pub fn styles_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault>
      <w:rPr>
        <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
        <w:color w:val="1F2328"/>
        <w:sz w:val="21"/>
        <w:szCs w:val="21"/>
        <w:lang w:val="en-US" w:eastAsia="zh-CN"/>
      </w:rPr>
    </w:rPrDefault>
    <w:pPrDefault>
      <w:pPr>
        <w:spacing w:after="120" w:line="360" w:lineRule="auto"/>
      </w:pPr>
    </w:pPrDefault>
  </w:docDefaults>

  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:qFormat/>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:pBdr>
        <w:bottom w:val="single" w:sz="6" w:space="6" w:color="E5E7EB"/>
      </w:pBdr>
      <w:spacing w:before="320" w:after="160" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="0"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
      <w:b/>
      <w:bCs/>
      <w:color w:val="111827"/>
      <w:sz w:val="36"/>
      <w:szCs w:val="36"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="280" w:after="120" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="1"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
      <w:b/>
      <w:bCs/>
      <w:color w:val="111827"/>
      <w:sz w:val="30"/>
      <w:szCs w:val="30"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading3">
    <w:name w:val="heading 3"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="220" w:after="100" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="2"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
      <w:b/>
      <w:bCs/>
      <w:color w:val="1F2328"/>
      <w:sz w:val="26"/>
      <w:szCs w:val="26"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading4">
    <w:name w:val="heading 4"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="180" w:after="80" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="3"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
      <w:b/>
      <w:bCs/>
      <w:color w:val="1F2328"/>
      <w:sz w:val="23"/>
      <w:szCs w:val="23"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading5">
    <w:name w:val="heading 5"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="160" w:after="60" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="4"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
      <w:b/>
      <w:bCs/>
      <w:color w:val="374151"/>
      <w:sz w:val="21"/>
      <w:szCs w:val="21"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Heading6">
    <w:name w:val="heading 6"/>
    <w:basedOn w:val="Normal"/>
    <w:next w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:keepNext/>
      <w:keepLines/>
      <w:spacing w:before="140" w:after="60" w:line="300" w:lineRule="auto"/>
      <w:outlineLvl w:val="5"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Microsoft YaHei" w:cs="Calibri"/>
      <w:b/>
      <w:bCs/>
      <w:color w:val="57606A"/>
      <w:sz w:val="20"/>
      <w:szCs w:val="20"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="ListParagraph">
    <w:name w:val="List Paragraph"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:spacing w:after="60" w:line="340" w:lineRule="auto"/>
    </w:pPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Quote">
    <w:name w:val="Quote"/>
    <w:basedOn w:val="Normal"/>
    <w:qFormat/>
    <w:pPr>
      <w:pBdr>
        <w:left w:val="single" w:sz="18" w:space="10" w:color="D0D7DE"/>
      </w:pBdr>
      <w:shd w:val="clear" w:color="auto" w:fill="F9FAFB"/>
      <w:spacing w:before="80" w:after="100" w:line="340" w:lineRule="auto"/>
      <w:ind w:left="240" w:right="120"/>
    </w:pPr>
    <w:rPr>
      <w:color w:val="57606A"/>
    </w:rPr>
  </w:style>

  <w:style w:type="character" w:styleId="Hyperlink">
    <w:name w:val="Hyperlink"/>
    <w:rPr>
      <w:color w:val="2563EB"/>
      <w:u w:val="single"/>
    </w:rPr>
  </w:style>

  <w:style w:type="character" w:styleId="InlineCode">
    <w:name w:val="Inline Code"/>
    <w:rPr>
      <w:rFonts w:ascii="Consolas" w:hAnsi="Consolas" w:eastAsia="Microsoft YaHei" w:cs="Consolas"/>
      <w:color w:val="1F2328"/>
      <w:sz w:val="19"/>
      <w:szCs w:val="19"/>
      <w:shd w:val="clear" w:color="auto" w:fill="F3F4F6"/>
    </w:rPr>
  </w:style>

  <w:style w:type="character" w:styleId="FootnoteReference">
    <w:name w:val="footnote reference"/>
    <w:rPr>
      <w:color w:val="2563EB"/>
      <w:vertAlign w:val="superscript"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="FootnoteText">
    <w:name w:val="footnote text"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:spacing w:after="60" w:line="280" w:lineRule="auto"/>
    </w:pPr>
    <w:rPr>
      <w:color w:val="57606A"/>
      <w:sz w:val="18"/>
      <w:szCs w:val="18"/>
    </w:rPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="TOC1">
    <w:name w:val="toc 1"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:spacing w:after="60" w:line="300" w:lineRule="auto"/></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="TOC2">
    <w:name w:val="toc 2"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:spacing w:after="40" w:line="300" w:lineRule="auto"/><w:ind w:left="280"/></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="TOC3">
    <w:name w:val="toc 3"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:spacing w:after="40" w:line="300" w:lineRule="auto"/><w:ind w:left="560"/></w:pPr>
  </w:style>

  <w:style w:type="paragraph" w:styleId="Footer">
    <w:name w:val="footer"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:spacing w:after="0" w:line="240" w:lineRule="auto"/>
      <w:jc w:val="center"/>
    </w:pPr>
    <w:rPr>
      <w:color w:val="8C959F"/>
      <w:sz w:val="18"/>
      <w:szCs w:val="18"/>
    </w:rPr>
  </w:style>
</w:styles>"#
}

/// 生成标准多级列表 `word/numbering.xml`：
/// - `abstractNumId=0`：无序列表（9 级嵌套：`•` / `◦` / `▪` 循环）
/// - `abstractNumId=1`：有序列表（9 级嵌套：`1.` / `a.` / `i.` 循环）
/// - 每个独立有序列表各自拥有 `<w:num>` + `<w:startOverride>`，避免跨列表编号连续累加。
pub fn numbering_xml(ordered_lists: &[OrderedListDef]) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:multiLevelType w:val="hybridMultilevel"/>
"#,
    );
    let bullets = ["•", "◦", "▪"];
    for lvl in 0..9u32 {
        let ch = bullets[(lvl as usize) % bullets.len()];
        let left = super::builder::list_indent_dxa(lvl);
        let _ = write!(
            out,
            "    <w:lvl w:ilvl=\"{lvl}\">\
             <w:start w:val=\"1\"/>\
             <w:numFmt w:val=\"bullet\"/>\
             <w:lvlText w:val=\"{ch}\"/>\
             <w:lvlJc w:val=\"left\"/>\
             <w:pPr><w:ind w:left=\"{left}\" w:hanging=\"260\"/></w:pPr>\
             <w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Microsoft YaHei\"/></w:rPr>\
             </w:lvl>\n"
        );
    }
    out.push_str(
        r#"  </w:abstractNum>
  <w:abstractNum w:abstractNumId="1">
    <w:multiLevelType w:val="hybridMultilevel"/>
"#,
    );
    let fmts = ["decimal", "lowerLetter", "lowerRoman"];
    for lvl in 0..9u32 {
        let fmt = fmts[(lvl as usize) % fmts.len()];
        let left = super::builder::list_indent_dxa(lvl);
        let marker = lvl + 1;
        let _ = write!(
            out,
            "    <w:lvl w:ilvl=\"{lvl}\">\
             <w:start w:val=\"1\"/>\
             <w:numFmt w:val=\"{fmt}\"/>\
             <w:lvlText w:val=\"%{marker}.\"/>\
             <w:lvlJc w:val=\"left\"/>\
             <w:pPr><w:ind w:left=\"{left}\" w:hanging=\"280\"/></w:pPr>\
             </w:lvl>\n"
        );
    }
    out.push_str("  </w:abstractNum>\n");
    let _ = writeln!(
        out,
        "  <w:num w:numId=\"{BULLET_NUM_ID}\"><w:abstractNumId w:val=\"0\"/></w:num>"
    );
    for def in ordered_lists {
        let ilvl = def.ilvl.min(8);
        let _ = writeln!(
            out,
            "  <w:num w:numId=\"{}\"><w:abstractNumId w:val=\"1\"/><w:lvlOverride w:ilvl=\"{}\"><w:startOverride w:val=\"{}\"/></w:lvlOverride></w:num>",
            def.num_id, ilvl, def.start
        );
    }
    out.push_str("</w:numbering>");
    out
}

/// 简洁居中页脚页码（Word 原生 `PAGE` / `NUMPAGES` 域）。
pub fn footer_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p>
    <w:pPr><w:pStyle w:val="Footer"/></w:pPr>
    <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    <w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>
    <w:r><w:fldChar w:fldCharType="separate"/></w:r>
    <w:r><w:t>1</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="end"/></w:r>
    <w:r><w:t xml:space="preserve"> / </w:t></w:r>
    <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    <w:r><w:instrText xml:space="preserve"> NUMPAGES </w:instrText></w:r>
    <w:r><w:fldChar w:fldCharType="separate"/></w:r>
    <w:r><w:t>1</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="end"/></w:r>
  </w:p>
</w:ftr>"#
}

/// 原生脚注部件（严格包含 `id="-1"` 分隔线与 `id="0"` 续页分隔线，避免 Word 报错）。
pub fn footnotes_xml(items: &[FootnoteItem]) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:footnote w:type="separator" w:id="-1">
    <w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p>
  </w:footnote>
  <w:footnote w:type="continuationSeparator" w:id="0">
    <w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:continuationSeparator/></w:r></w:p>
  </w:footnote>
"#,
    );
    for item in items {
        let _ = writeln!(out, "  <w:footnote w:id=\"{}\">", item.id);
        out.push_str(&item.paragraphs_xml);
        out.push_str("\n  </w:footnote>\n");
    }
    out.push_str("</w:footnotes>");
    out
}

/// 组装主文档 `word/document.xml`（包含完整命名空间声明与 A4 分节属性）。
pub fn document_xml(body_xml: &str) -> String {
    let mut out = String::with_capacity(body_xml.len() + 1024);
    out.push_str(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14">
  <w:body>
"#,
    );
    out.push_str(body_xml);
    let _ = write!(
        out,
        "\n    <w:sectPr>\
         <w:footerReference w:type=\"default\" r:id=\"{RID_FOOTER}\"/>\
         <w:pgSz w:w=\"{PAGE_W_DXA}\" w:h=\"{PAGE_H_DXA}\"/>\
         <w:pgMar w:top=\"{MARGIN_DXA}\" w:right=\"{MARGIN_DXA}\" w:bottom=\"{MARGIN_DXA}\" w:left=\"{MARGIN_DXA}\" w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/>\
         </w:sectPr>\n  </w:body>\n</w:document>"
    );
    let _ = CONTENT_W_DXA;
    out
}
