//! Markdown 核心：块级/行内解析、富文本模型、语法高亮、排版样式、语言清单与 Emoji 目录。

pub mod blocks;
pub mod carousel;
pub mod emoji;
pub mod highlight;
pub mod html_ast;
pub mod html_to_md;
pub mod inline;
pub mod lang;
pub mod richtext;
pub mod style;
pub mod wikilink;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlign {
    /// `---`：没指定，显示为左对齐
    None,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)] // CodeBlock / MathBlock / HtmlBlock 是通用叫法，改名只会添乱
pub enum Block {
    Frontmatter {
        yaml: String,
    },
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    Blockquote {
        text: String,
    },
    BulletListItem {
        indent: u8,
        text: String,
    },
    OrderedListItem {
        indent: u8,
        number: u32,
        text: String,
    },
    TaskListItem {
        indent: u8,
        checked: bool,
        text: String,
    },
    CodeBlock {
        lang: String,
        code: String,
    },
    Table {
        alignments: Vec<TableAlign>,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    ThematicBreak,
    /// `$$` 公式块
    MathBlock {
        tex: String,
    },
    /// 整段 HTML
    HtmlBlock {
        html: String,
    },
    /// 链接定义 `[ref]: url`（原文）
    Definition {
        text: String,
    },
    /// 脚注定义 `[^1]: 内容`
    FootnoteDef {
        label: String,
        text: String,
    },
    /// `[TOC]` 目录
    Toc,
}

/// 大纲条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineItem {
    pub block_index: usize,
    pub level: u8,
    pub title: String,
}

/// 文档统计信息（支持中英文混排字数统计）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocStats {
    pub words: usize,
    pub chars: usize,
    pub lines: usize,
}

pub(crate) fn is_thematic_break(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    matches!(first, '-' | '*' | '_') && chars.iter().all(|&c| c == first)
}

pub(crate) fn parse_atx_heading(line: &str) -> Option<(u8, String)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
        let text = rest.trim();
        // 结尾的 # 前面是空格（或整行都是 #）才算收尾符号，`# C#` 的标题是 C#
        let without_closing = text.trim_end_matches('#');
        let text = if without_closing.is_empty() {
            ""
        } else if without_closing.ends_with(' ') && !without_closing.ends_with("\\ ") {
            without_closing.trim_end()
        } else {
            text
        };
        Some((hashes as u8, text.to_string()))
    } else {
        None
    }
}

/// 行首空格数。
pub(crate) fn leading_spaces(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// 列表项内容从第几列开始：续行和子列表要缩进到这一列。任务项的 `[ ] ` 算内容。
pub(crate) fn list_content_column(line: &str) -> usize {
    let rest = line.trim_start_matches([' ', '\t']);
    let lead = line[..line.len() - rest.len()]
        .chars()
        .fold(0, |col, c| if c == '\t' { col / 4 * 4 + 4 } else { col + 1 });
    let marker = if rest.starts_with(['-', '*', '+']) {
        1
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits + 1
    };
    let gap = rest[marker.min(rest.len())..]
        .bytes()
        .take_while(|&b| b == b' ')
        .count();
    // 标记后空格超过 4 个时，内容按标记后一个空格算（多出的是缩进代码）
    lead + marker + if (1..=4).contains(&gap) { gap } else { 1 }
}

pub(crate) fn parse_fence_open(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let lang = trimmed[count..].trim().to_string();
    if first == '`' && lang.contains('`') {
        return None;
    }
    Some((first, count, lang))
}
