//! 块级节点 `RichBlock`、`LeafAddr` 与稳定 `leaf_key` 编解码、块级序列化及 `editor_host` 节点映射。

use gpui_kit::base::text::editor_host::{BlockNode, CodeBlock, ColumnAlign, Span, Table};
use gpui_kit::SharedString;

use crate::markdown::richtext::InlineContext;
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::text_util::{
    code_lang, escape_heading_end, escape_line_start, extract_video_src, list_item_markdown,
    quote_lines,
};
use crate::markdown::style::AlertKind;
use crate::markdown::TableAlign;

/// 128 位确定性内容哈希（两路独立 64 位流），块指纹与 `RichText` 源码哈希共用。
pub(super) struct Hasher128 {
    h1: u64,
    h2: u64,
}
impl Hasher128 {
    pub(super) fn new() -> Self {
        Self {
            h1: 0xcbf2_9ce4_8422_2325,
            h2: 0x8422_2325_cbf2_9ce4 ^ 0x9e37_79b9_7f4a_7c15,
        }
    }
    #[inline]
    pub(super) fn write_u8(&mut self, v: u8) {
        self.h1 ^= u64::from(v);
        self.h1 = self.h1.wrapping_mul(0x0000_0100_0000_01b3);
        self.h2 = self.h2.rotate_left(7) ^ u64::from(v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.h2 = self.h2.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }
    #[inline]
    pub(super) fn write_u64(&mut self, v: u64) {
        for b in v.to_le_bytes() {
            self.write_u8(b);
        }
    }
    #[inline]
    pub(super) fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        for &b in s.as_bytes() {
            self.h1 ^= u64::from(b);
            self.h1 = self.h1.wrapping_mul(0x0000_0100_0000_01b3);
            self.h2 = self.h2.wrapping_mul(0x94d0_49bb_1331_11eb) ^ u64::from(b);
            self.h2 = self.h2.rotate_left(13);
        }
        self.write_u8(0xff);
    }
    /// 写入行内文本：用它缓存的源码哈希（已含长度）一步混入，代替逐字节哈希
    /// （每帧虚拟化都要算全部块的指纹，表格每个单元格都是一段文本）
    #[inline]
    pub(super) fn write_text(&mut self, text: &RichText) {
        let hash = text.facts().src_hash;
        let (hi, lo) = ((hash >> 64) as u64, hash as u64);
        self.h1 = (self.h1 ^ lo).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(29) ^ hi;
        self.h2 = (self.h2 ^ hi).wrapping_mul(0xbf58_476d_1ce4_e5b9).rotate_left(31) ^ lo;
        self.write_u8(0xff);
    }
    #[inline]
    pub(super) fn finish(self) -> u128 {
        let mix = |mut x: u64| -> u64 {
            x ^= x >> 30;
            x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x ^= x >> 27;
            x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        };
        ((u128::from(mix(self.h1 ^ self.h2.rotate_left(19)))) << 64)
            | u128::from(mix(self.h2 ^ self.h1.rotate_right(23)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RichBlock {
    Frontmatter {
        id: u64,
        yaml: String,
    },
    Heading {
        id: u64,
        level: u8,
        content: RichText,
    },
    Paragraph {
        id: u64,
        content: RichText,
    },
    Blockquote {
        id: u64,
        content: RichText,
    },
    Alert {
        id: u64,
        kind: AlertKind,
        emoji: Option<String>,
        content: RichText,
    },
    BulletListItem {
        id: u64,
        indent: u8,
        content: RichText,
    },
    OrderedListItem {
        id: u64,
        indent: u8,
        number: u32,
        content: RichText,
    },
    TaskListItem {
        id: u64,
        indent: u8,
        checked: bool,
        content: RichText,
    },
    CodeBlock {
        id: u64,
        lang: String,
        code: String,
    },
    Table {
        id: u64,
        alignments: Vec<TableAlign>,
        headers: Vec<RichText>,
        rows: Vec<Vec<RichText>>,
    },
    ThematicBreak {
        id: u64,
    },
    /// `$$` 公式块（原文编辑，下方出图）
    MathBlock {
        id: u64,
        tex: String,
    },
    /// 整段 HTML（原文编辑）
    HtmlBlock {
        id: u64,
        html: String,
    },
    /// 链接定义 `[ref]: url`（原文编辑）
    Definition {
        id: u64,
        text: String,
    },
    /// 脚注定义 `[^label]: 内容`
    FootnoteDef {
        id: u64,
        label: String,
        content: RichText,
    },
    /// `[TOC]`：显示标题目录，不可编辑
    Toc {
        id: u64,
    },
}

/// 精确定位文档中任意可编辑叶子（普通块或表格单元格）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LeafAddr {
    Block(usize),
    TableCell {
        block: usize,
        /// None = 表头，Some(r) = 数据行
        row: Option<usize>,
        col: usize,
    },
}

impl LeafAddr {
    #[inline]
    pub fn block_index(self) -> usize {
        match self {
            Self::Block(i) | Self::TableCell { block: i, .. } => i,
        }
    }

    /// 在文档里的先后：(第几块, 第几行（表头是 0）, 第几列)
    pub fn position(self) -> (usize, usize, usize) {
        match self {
            Self::Block(i) => (i, 0, 0),
            Self::TableCell { block, row, col } => (block, row.map_or(0, |r| r + 1), col),
        }
    }
}

pub fn encode_block_leaf_key(block_id: u64) -> u64 {
    block_id << 20
}

pub fn encode_table_cell_key(block_id: u64, row: Option<usize>, col: usize) -> u64 {
    let row_code = match row {
        None => 1u64,
        Some(r) => (r as u64 + 2).min(1023),
    };
    (block_id << 20) | (row_code << 10) | ((col as u64) & 0x3ff)
}

impl RichBlock {
    pub fn id(&self) -> u64 {
        match self {
            Self::Frontmatter { id, .. }
            | Self::Heading { id, .. }
            | Self::Paragraph { id, .. }
            | Self::Blockquote { id, .. }
            | Self::Alert { id, .. }
            | Self::BulletListItem { id, .. }
            | Self::OrderedListItem { id, .. }
            | Self::TaskListItem { id, .. }
            | Self::CodeBlock { id, .. }
            | Self::Table { id, .. }
            | Self::ThematicBreak { id }
            | Self::MathBlock { id, .. }
            | Self::HtmlBlock { id, .. }
            | Self::Definition { id, .. }
            | Self::FootnoteDef { id, .. }
            | Self::Toc { id } => *id,
        }
    }

    /// 换成另一个块 ID（重新解析后沿用旧块的 ID，见 [`RichDoc::reuse_block_ids`]）
    pub(crate) fn set_id(&mut self, new_id: u64) {
        match self {
            Self::Frontmatter { id, .. }
            | Self::Heading { id, .. }
            | Self::Paragraph { id, .. }
            | Self::Blockquote { id, .. }
            | Self::Alert { id, .. }
            | Self::BulletListItem { id, .. }
            | Self::OrderedListItem { id, .. }
            | Self::TaskListItem { id, .. }
            | Self::CodeBlock { id, .. }
            | Self::Table { id, .. }
            | Self::ThematicBreak { id }
            | Self::MathBlock { id, .. }
            | Self::HtmlBlock { id, .. }
            | Self::Definition { id, .. }
            | Self::FootnoteDef { id, .. }
            | Self::Toc { id } => *id = new_id,
        }
    }

    /// 测试用：去掉 id，只比较内容。
    #[cfg(test)]
    pub fn without_id(&self) -> RichBlock {
        let mut block = self.clone();
        match &mut block {
            Self::Frontmatter { id, .. }
            | Self::Heading { id, .. }
            | Self::Paragraph { id, .. }
            | Self::Blockquote { id, .. }
            | Self::Alert { id, .. }
            | Self::BulletListItem { id, .. }
            | Self::OrderedListItem { id, .. }
            | Self::TaskListItem { id, .. }
            | Self::CodeBlock { id, .. }
            | Self::Table { id, .. }
            | Self::ThematicBreak { id }
            | Self::MathBlock { id, .. }
            | Self::HtmlBlock { id, .. }
            | Self::Definition { id, .. }
            | Self::FootnoteDef { id, .. }
            | Self::Toc { id } => *id = 0,
        }
        block
    }

    /// 计算块级内容的 128 位确定性指纹（覆盖 `RichBlock::PartialEq` 比较的全部字段，含 `id` 与 `RichText::src()`）。
    /// 用于替代 `BlockOrigin`、`MeasureKey`、`stats_cache` 中的整块深拷贝，大幅降低大文档常驻内存。
    pub fn content_fingerprint(&self) -> u128 {
        self.fingerprint(true)
    }

    /// 不含块 ID 的内容指纹：重新解析出的块 ID 全换了，内容相同仍能命中按内容缓存的派生数据（如字数统计）。
    pub fn content_fingerprint_ignoring_id(&self) -> u128 {
        self.fingerprint(false)
    }

    fn fingerprint(&self, with_id: bool) -> u128 {
        let mut h = Hasher128::new();
        match self {
            Self::Frontmatter { id, yaml } => {
                h.write_u8(0);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_str(yaml);
            }
            Self::Heading { id, level, content } => {
                h.write_u8(1);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_u8(*level);
                h.write_text(content);
            }
            Self::Paragraph { id, content } => {
                h.write_u8(2);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_text(content);
            }
            Self::Blockquote { id, content } => {
                h.write_u8(3);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_text(content);
            }
            Self::Alert {
                id,
                kind,
                emoji,
                content,
            } => {
                h.write_u8(4);
                if with_id {
                    h.write_u64(*id);
                }
                let kind_tag = match kind {
                    AlertKind::Note => 0,
                    AlertKind::Tip => 1,
                    AlertKind::Important => 2,
                    AlertKind::Warning => 3,
                    AlertKind::Caution => 4,
                };
                h.write_u8(kind_tag);
                match emoji {
                    Some(e) => {
                        h.write_u8(1);
                        h.write_str(e);
                    }
                    None => h.write_u8(0),
                }
                h.write_text(content);
            }
            Self::BulletListItem {
                id,
                indent,
                content,
            } => {
                h.write_u8(5);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_u8(*indent);
                h.write_text(content);
            }
            Self::OrderedListItem {
                id,
                indent,
                number,
                content,
            } => {
                h.write_u8(6);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_u8(*indent);
                h.write_u64(u64::from(*number));
                h.write_text(content);
            }
            Self::TaskListItem {
                id,
                indent,
                checked,
                content,
            } => {
                h.write_u8(7);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_u8(*indent);
                h.write_u8(u8::from(*checked));
                h.write_text(content);
            }
            Self::CodeBlock { id, lang, code } => {
                h.write_u8(8);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_str(lang);
                h.write_str(code);
            }
            Self::Table {
                id,
                alignments,
                headers,
                rows,
            } => {
                h.write_u8(9);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_u64(alignments.len() as u64);
                for a in alignments {
                    let a_tag = match a {
                        TableAlign::None => 0,
                        TableAlign::Left => 1,
                        TableAlign::Center => 2,
                        TableAlign::Right => 3,
                    };
                    h.write_u8(a_tag);
                }
                h.write_u64(headers.len() as u64);
                for cell in headers {
                    h.write_text(cell);
                }
                h.write_u64(rows.len() as u64);
                for row in rows {
                    h.write_u64(row.len() as u64);
                    for cell in row {
                        h.write_text(cell);
                    }
                }
            }
            Self::ThematicBreak { id } => {
                h.write_u8(10);
                if with_id {
                    h.write_u64(*id);
                }
            }
            Self::MathBlock { id, tex } => {
                h.write_u8(11);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_str(tex);
            }
            Self::HtmlBlock { id, html } => {
                h.write_u8(12);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_str(html);
            }
            Self::Definition { id, text } => {
                h.write_u8(13);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_str(text);
            }
            Self::FootnoteDef { id, label, content } => {
                h.write_u8(14);
                if with_id {
                    h.write_u64(*id);
                }
                h.write_str(label);
                h.write_text(content);
            }
            Self::Toc { id } => {
                h.write_u8(15);
                if with_id {
                    h.write_u64(*id);
                }
            }
        }
        h.finish()
    }

    pub fn is_list_item(&self) -> bool {
        matches!(
            self,
            Self::BulletListItem { .. } | Self::OrderedListItem { .. } | Self::TaskListItem { .. }
        )
    }

    pub fn is_mermaid(&self) -> bool {
        matches!(self, Self::CodeBlock { lang, .. } if code_lang(lang).eq_ignore_ascii_case("mermaid"))
    }

    pub fn is_whiteboard(&self) -> bool {
        matches!(
            self,
            Self::CodeBlock { lang, .. }
                if code_lang(lang).eq_ignore_ascii_case("excalidraw")
                    || code_lang(lang).eq_ignore_ascii_case("whiteboard")
        )
    }

    pub fn is_carousel(&self) -> bool {
        matches!(self, Self::CodeBlock { lang, .. } if crate::markdown::carousel::is_carousel_lang(lang))
    }

    /// 不可在正文流中直接文本编辑的卡片型代码块（Mermaid 图表、Excalidraw 白板与轮播图）。
    pub fn is_card_block(&self) -> bool {
        self.is_mermaid() || self.is_whiteboard() || self.is_carousel()
    }

    /// 若当前块为 `<video ...>` / `<audio ...>` HTML 块或独立的单行标签段落，返回解析出的媒体源地址。
    /// （CommonMark 规范中单行 `<video ...></video>` 会归为段落内联 HTML，多行 `<video>\n<source ...>\n</video>` 归为 HTML 块，两者均完整兼容）
    /// 采用零分配前缀/后缀检查，避免每帧虚拟化遍历对全文档所有段落分配小写副本。
    pub fn video_src(&self) -> Option<String> {
        match self {
            Self::HtmlBlock { html, .. } => {
                if !html.as_bytes().contains(&b'<') {
                    return None;
                }
                extract_video_src(html)
            }
            Self::Paragraph { content, .. } => {
                let t = content.src().trim();
                let bytes = t.as_bytes();
                let wrapped_in = |open: &[u8; 6], close: &[u8; 8]| {
                    bytes[..6].eq_ignore_ascii_case(open)
                        && bytes[bytes.len() - 8..].eq_ignore_ascii_case(close)
                };
                if bytes.len() >= 15
                    && bytes[0] == b'<'
                    && (wrapped_in(b"<video", b"</video>") || wrapped_in(b"<audio", b"</audio>"))
                {
                    extract_video_src(t)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// 按原文编辑的叶子（代码、Frontmatter、公式、HTML、链接定义）的文字
    pub fn raw_text(&self) -> Option<&String> {
        match self {
            Self::CodeBlock { code, .. }
            | Self::Frontmatter { yaml: code, .. }
            | Self::MathBlock { tex: code, .. }
            | Self::HtmlBlock { html: code, .. }
            | Self::Definition { text: code, .. } => Some(code),
            _ => None,
        }
    }

    /// 测试里用来直接改源码块的原文。
    pub fn raw_text_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::CodeBlock { code, .. }
            | Self::Frontmatter { yaml: code, .. }
            | Self::MathBlock { tex: code, .. }
            | Self::HtmlBlock { html: code, .. }
            | Self::Definition { text: code, .. } => Some(code),
            _ => None,
        }
    }

    pub fn rich_text(&self) -> Option<&RichText> {
        match self {
            Self::Heading { content, .. }
            | Self::Paragraph { content, .. }
            | Self::Blockquote { content, .. }
            | Self::Alert { content, .. }
            | Self::BulletListItem { content, .. }
            | Self::OrderedListItem { content, .. }
            | Self::TaskListItem { content, .. }
            | Self::FootnoteDef { content, .. } => Some(content),
            _ => None,
        }
    }

    pub fn rich_text_mut(&mut self) -> Option<&mut RichText> {
        match self {
            Self::Heading { content, .. }
            | Self::Paragraph { content, .. }
            | Self::Blockquote { content, .. }
            | Self::Alert { content, .. }
            | Self::BulletListItem { content, .. }
            | Self::OrderedListItem { content, .. }
            | Self::TaskListItem { content, .. }
            | Self::FootnoteDef { content, .. } => Some(content),
            _ => None,
        }
    }

    /// 丢掉块内各段文本缓存的行内解析结果（用到时再按源码重建），返回丢掉了几份
    pub(crate) fn release_inline_views(&mut self) -> usize {
        match self {
            Self::Table { headers, rows, .. } => headers
                .iter_mut()
                .chain(rows.iter_mut().flatten())
                .map(|cell| usize::from(cell.release_view()))
                .sum(),
            other => other
                .rich_text_mut()
                .map_or(0, |rt| usize::from(rt.release_view())),
        }
    }

    /// 单独生成这一块的 Markdown（复制块时用）；列表项按每级两个空格缩进。
    pub fn to_markdown(&self) -> String {
        let leading = self.list_indent().map_or(0, |level| usize::from(level) * super::codec::LIST_INDENT);
        self.to_markdown_at(leading, '-').0
    }

    /// 列表项的缩进层级，不是列表项时为 `None`。
    pub fn list_indent(&self) -> Option<u8> {
        match self {
            Self::BulletListItem { indent, .. }
            | Self::OrderedListItem { indent, .. }
            | Self::TaskListItem { indent, .. } => Some(*indent),
            _ => None,
        }
    }

    /// 生成这一块的 Markdown。`leading` 是列表项、代码块每行行首的空格数；
    /// 返回值第二项是列表项内容开始的列，续行和子列表要缩进到这一列。
    pub(super) fn to_markdown_at(&self, leading: usize, bullet: char) -> (String, usize) {
        let pad = " ".repeat(leading);
        match self {
            Self::Frontmatter { yaml, .. } => {
                let mut out = String::from("---\n");
                out.push_str(yaml);
                if !yaml.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("---");
                (out, 0)
            }
            Self::Heading { level, content, .. } => {
                let body = escape_heading_end(content.to_markdown_in(InlineContext::SingleLine));
                (
                    format!("{} {body}", "#".repeat((*level).clamp(1, 6) as usize)),
                    0,
                )
            }
            Self::Paragraph { content, .. } => {
                let md = content.to_markdown();
                let lines: Vec<String> = md
                    .split('\n')
                    .enumerate()
                    .map(|(k, line)| escape_line_start(line, k > 0, false))
                    .collect();
                (lines.join("\n"), 0)
            }
            // 引用里本解析器不再分块，列表、代码等嵌套写法以文字形式存着，原样写回
            Self::Blockquote { content, .. } => (quote_lines(&content.to_markdown()), 0),
            Self::Alert {
                kind,
                emoji,
                content,
                ..
            } => {
                let tag = match emoji.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
                    Some(em) => format!("> [!{}] {em}", kind.label()),
                    None => format!("> [!{}]", kind.label()),
                };
                let body = content.to_markdown();
                if body.is_empty() {
                    (tag, 0)
                } else {
                    (format!("{tag}\n{}", quote_lines(&body)), 0)
                }
            }
            Self::BulletListItem { content, .. } => {
                list_item_markdown(&pad, &format!("{bullet} "), 2, content, true)
            }
            Self::OrderedListItem {
                number, content, ..
            } => {
                let marker = format!("{number}. ");
                let width = marker.len();
                list_item_markdown(&pad, &marker, width, content, false)
            }
            Self::TaskListItem {
                checked, content, ..
            } => {
                let marker = format!("{bullet} [{}] ", if *checked { 'x' } else { ' ' });
                list_item_markdown(&pad, &marker, 2, content, false)
            }
            Self::CodeBlock { lang, code, .. } => {
                // 选择严格长于代码内最长连续反引号（或波浪线）的围栏，确保同时含 ``` 与 ~~~~ 的代码块无损往返
                let max_run = |ch: u8| -> usize {
                    let mut best = 0usize;
                    let mut cur = 0usize;
                    for &b in code.as_bytes() {
                        if b == ch {
                            cur += 1;
                            best = best.max(cur);
                        } else {
                            cur = 0;
                        }
                    }
                    best
                };
                let max_bt = max_run(b'`');
                let max_tilde = max_run(b'~');
                let fence = if max_bt < 3 {
                    "```".to_string()
                } else if max_tilde < 4 {
                    "~~~~".to_string()
                } else {
                    "`".repeat(max_bt + 1)
                };
                let mut out = format!("{fence}{}\n{code}", lang.trim());
                if !code.is_empty() && !code.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&fence);
                // 列表项里的代码块：每行加回原来的缩进
                if leading > 0 {
                    out = out
                        .split('\n')
                        .map(|line| {
                            if line.is_empty() {
                                String::new()
                            } else {
                                format!("{pad}{line}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                }
                (out, 0)
            }
            Self::Table {
                alignments,
                headers,
                rows,
                ..
            } => {
                let cells = |row: &[RichText]| {
                    row.iter()
                        .map(|cell| cell.to_markdown_in(InlineContext::TableCell))
                        .collect::<Vec<_>>()
                        .join(" | ")
                };
                let mut out = format!(
                    "| {} |\n| {} |",
                    cells(headers),
                    alignments
                        .iter()
                        .map(|a| match a {
                            TableAlign::None => "---",
                            TableAlign::Left => ":---",
                            TableAlign::Center => ":---:",
                            TableAlign::Right => "---:",
                        })
                        .collect::<Vec<_>>()
                        .join(" | ")
                );
                for row in rows {
                    out.push_str("\n| ");
                    out.push_str(&cells(row));
                    out.push_str(" |");
                }
                (out, 0)
            }
            Self::ThematicBreak { .. } => ("---".to_string(), 0),
            Self::MathBlock { tex, .. } => (format!("$$\n{}\n$$", tex.trim_end_matches('\n')), 0),
            Self::HtmlBlock { html, .. } => (html.clone(), 0),
            Self::Definition { text, .. } => (text.clone(), 0),
            Self::FootnoteDef { label, content, .. } => {
                // 续行缩进 4 格，留在脚注里
                let body = content
                    .to_markdown()
                    .split('\n')
                    .enumerate()
                    .map(|(k, l)| if k == 0 || l.is_empty() { l.to_string() } else { format!("    {l}") })
                    .collect::<Vec<_>>()
                    .join("\n");
                (format!("[^{label}]: {body}"), 0)
            }
            Self::Toc { .. } => ("[TOC]".to_string(), 0),
        }
    }

    #[cfg(test)]
    pub fn searchable_text(&self) -> String {
        self.text_by(RichText::plain_text)
    }

    /// 块里的纯文字。不把中间结果留在块里：只算一次的全文统计用，免得整篇的解析结果常驻内存
    pub(super) fn searchable_text_once(&self) -> String {
        self.text_by(RichText::plain_text_once)
    }

    fn text_by(&self, plain: fn(&RichText) -> String) -> String {
        match self {
            Self::Frontmatter { yaml, .. } => yaml.clone(),
            Self::Heading { content, .. }
            | Self::Paragraph { content, .. }
            | Self::Blockquote { content, .. }
            | Self::Alert { content, .. }
            | Self::BulletListItem { content, .. }
            | Self::OrderedListItem { content, .. }
            | Self::TaskListItem { content, .. } => plain(content),
            Self::CodeBlock { code, .. } => code.clone(),
            Self::Table { headers, rows, .. } => {
                let mut out = headers
                    .iter()
                    .map(plain)
                    .collect::<Vec<_>>()
                    .join(" ");
                for row in rows {
                    out.push(' ');
                    out.push_str(
                        &row.iter()
                            .map(plain)
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
                out
            }
            Self::ThematicBreak { .. } | Self::Toc { .. } => String::new(),
            Self::MathBlock { tex: t, .. } | Self::HtmlBlock { html: t, .. } | Self::Definition { text: t, .. } => t.clone(),
            Self::FootnoteDef { content, .. } => plain(content),
        }
    }

    /// 构造 `editor_host::BlockNode`（带稳定 `leaf_key`），用于零闪烁所见即所得渲染。
    #[cfg(test)]
    pub fn to_gpui_block(&self) -> Option<BlockNode> {
        self.to_gpui_block_with_images(None, 1.0)
    }

    /// 构造 `editor_host::BlockNode`；传入 `Some(base_dir)` 时，未就绪或失败的图片自动转为
    /// 原生 GPUI 骨架屏/失败占位原子节点，就绪后自动切回响应式 `InlineNode::image`。
    pub fn to_gpui_block_with_images(
        &self,
        image_base_dir: Option<Option<&std::path::Path>>,
        zoom: f32,
    ) -> Option<BlockNode> {
        let key = encode_block_leaf_key(self.id());
        match self {
            Self::Frontmatter { yaml, .. } => Some(BlockNode::CodeBlock(
                CodeBlock::new(
                    SharedString::from(yaml.clone()),
                    Some(SharedString::from("yaml")),
                    None::<Span>,
                )
                .with_leaf_key(key),
            )),
            Self::Heading { level, content, .. } => Some(BlockNode::Heading {
                level: *level,
                children: content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
                span: None,
            }),
            Self::Paragraph { content, .. } => Some(BlockNode::Paragraph(
                content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
            )),
            Self::Blockquote { content, .. } => Some(BlockNode::Blockquote {
                children: vec![BlockNode::Paragraph(
                    content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
                )],
                span: None,
            }),
            Self::Alert { content, .. } => Some(BlockNode::Paragraph(
                content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
            )),
            Self::BulletListItem { content, .. } => Some(BlockNode::Paragraph(
                content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
            )),
            Self::OrderedListItem { content, .. } => Some(BlockNode::Paragraph(
                content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
            )),
            Self::TaskListItem { checked, content, .. } => Some(BlockNode::Paragraph(
                content.to_gpui_paragraph_with_images(key, false, *checked, image_base_dir, zoom),
            )),
            Self::CodeBlock { lang, code, .. } => {
                if self.is_card_block() {
                    // Mermaid 与白板由工作区渲染为实时卡片与交互编辑器
                    return None;
                }
                // 信息串 `rust title="x"` 只拿第一个词做语言；写入 `meta` 供高亮器读取，
                // `lang` 传 `None` 以关闭 gpui-base 右上角内置语言小字（由外层统一标题栏展示）。
                let first = code_lang(lang);
                let lang_opt = (!first.is_empty()).then(|| SharedString::from(first.to_string()));
                Some(BlockNode::CodeBlock(
                    CodeBlock::new(SharedString::from(code.clone()), None, None::<Span>)
                        .with_meta(lang_opt)
                        .with_leaf_key(key),
                ))
            }
            Self::Table {
                id,
                alignments,
                headers,
                rows,
            } => {
                let mut gpui_rows = Vec::with_capacity(rows.len() + 1);
                gpui_rows.push(
                    headers
                        .iter()
                        .enumerate()
                        .map(|(col, cell)| {
                            cell.to_gpui_paragraph_with_images(
                                encode_table_cell_key(*id, None, col),
                                true,
                                false,
                                image_base_dir,
                                zoom,
                            )
                        })
                        .collect(),
                );
                for (r_idx, row) in rows.iter().enumerate() {
                    gpui_rows.push(
                        row.iter()
                            .enumerate()
                            .map(|(col, cell)| {
                                cell.to_gpui_paragraph_with_images(
                                    encode_table_cell_key(*id, Some(r_idx), col),
                                    true,
                                    false,
                                    image_base_dir,
                                    zoom,
                                )
                            })
                            .collect(),
                    );
                }
                let aligns = alignments
                    .iter()
                    .map(|a| match a {
                        TableAlign::None | TableAlign::Left => ColumnAlign::Left,
                        TableAlign::Center => ColumnAlign::Center,
                        TableAlign::Right => ColumnAlign::Right,
                    })
                    .collect();
                Some(BlockNode::Table(Table::new(gpui_rows, aligns)))
            }
            Self::ThematicBreak { .. } => Some(BlockNode::HorizontalRule { span: None }),
            Self::MathBlock { tex: raw, .. } | Self::HtmlBlock { html: raw, .. } | Self::Definition { text: raw, .. } => {
                let lang = match self {
                    Self::MathBlock { .. } => "latex",
                    Self::HtmlBlock { .. } => "html",
                    _ => "markdown",
                };
                Some(BlockNode::CodeBlock(
                    CodeBlock::new(SharedString::from(raw.clone()), None, None::<Span>)
                        .with_meta(Some(SharedString::from(lang)))
                        .with_leaf_key(key),
                ))
            }
            Self::FootnoteDef { content, .. } => Some(BlockNode::Paragraph(
                content.to_gpui_paragraph_with_images(key, false, false, image_base_dir, zoom),
            )),
            // 目录由工作区自己画
            Self::Toc { .. } => None,
        }
    }
}

