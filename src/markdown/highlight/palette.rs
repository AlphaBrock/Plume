//! 代码高亮语义色板与 `gpui-kit` 源码编辑器主题同步。

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::highlighter::{FontStyle as HlFontStyle, HighlightTheme, ThemeStyle};
use gpui_kit::{FontStyle, FontWeight, HighlightStyle, Hsla, StrikethroughStyle, UnderlineStyle, px, rgb};

static CURRENT_DARK: AtomicBool = AtomicBool::new(false);

pub(super) fn is_current_dark() -> bool {
    CURRENT_DARK.load(Ordering::Relaxed)
}

/// 源码模式单行装饰分类（1 字节/行，供 `LineDecorationProvider` O(visible) 绘制整行淡底色）。
pub(super) const LINE_KIND_NORMAL: u8 = 0;
pub(super) const LINE_KIND_H1: u8 = 1;
pub(super) const LINE_KIND_H2: u8 = 2;
pub(super) const LINE_KIND_CODE: u8 = 7;

/// 代码语法语义调色板（单源定义，供编辑器代码块、HTML/PDF 导出、源码模式共用）。
///
/// 取色思路：暖灰底 + 六色高饱和强调色，按 token 角色而非语言分配——
/// 控制流 / 修饰词 / 运算符 / 标签用玫红，声明词（`fn` `let` `class` `def`）与类型用青色（声明词斜体），
/// 函数绿、字符串黄、数字与常量紫、参数橙斜体、注释与标点退到中性灰。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxPalette {
    /// 代码块正文（未着色的标识符、成员访问）
    pub text: u32,
    pub comment: u32,
    /// 控制流与修饰词：`if` `return` `import` `pub` `mut` `async`
    pub keyword: u32,
    /// 声明词：`fn` `let` `const` `class` `def` `function`（斜体）
    pub storage: u32,
    pub operator: u32,
    pub tag: u32,
    pub string: u32,
    pub number: u32,
    /// `true` `null` `None` 等语言常量
    pub literal: u32,
    pub ty: u32,
    pub attr: u32,
    /// JSON / YAML 键、CSS 属性名
    pub property: u32,
    pub function: u32,
    /// 函数参数、Shell 变量
    pub parameter: u32,
    /// `self` `this`
    pub variable_special: u32,
    pub punctuation: u32,
    /// Markdown 标题
    pub heading: u32,
    /// Markdown 粗体 / 斜体
    pub emphasis: u32,
}

/// 浅色代码配色：同一套角色分配，强调色压暗到能在暖白底上读清（正文对比度 ≥ 4.5:1）。
pub const LIGHT_PALETTE: SyntaxPalette = SyntaxPalette {
    text: 0x29242a,
    comment: 0x928b8d,
    keyword: 0xd6336a,
    storage: 0x1a7f9c,
    operator: 0xd6336a,
    tag: 0xd6336a,
    string: 0xb36a00,
    number: 0x6b4fbb,
    literal: 0x6b4fbb,
    ty: 0x1a7f9c,
    attr: 0x1a7f9c,
    property: 0x1a7f9c,
    function: 0x218c5c,
    parameter: 0xd2551f,
    variable_special: 0x6f696c,
    punctuation: 0x837c7f,
    heading: 0xb36a00,
    emphasis: 0xd2551f,
};

/// 深色代码配色：暖灰底上的高饱和六色（玫红 / 橙 / 黄 / 绿 / 青 / 紫）。
pub const DARK_PALETTE: SyntaxPalette = SyntaxPalette {
    text: 0xfcfcfa,
    comment: 0x727072,
    keyword: 0xff6188,
    storage: 0x78dce8,
    operator: 0xff6188,
    tag: 0xff6188,
    string: 0xffd866,
    number: 0xab9df2,
    literal: 0xab9df2,
    ty: 0x78dce8,
    attr: 0x78dce8,
    property: 0x78dce8,
    function: 0xa9dc76,
    parameter: 0xfc9867,
    variable_special: 0xc1c0c0,
    punctuation: 0x939293,
    heading: 0xffd866,
    emphasis: 0xfc9867,
};

/// 代码块卡片底色（深色暖灰、浅色暖白），与上面的语法色板配套。
pub const DARK_CODE_BG: u32 = 0x2d2a2e;
pub const LIGHT_CODE_BG: u32 = 0xfaf6f4;

pub fn palette(dark: bool) -> SyntaxPalette {
    if dark { DARK_PALETTE } else { LIGHT_PALETTE }
}

/// 将同一套语法配色同步到 gpui-kit `HighlightTheme`（供源码模式与 TextView 共用）。
pub fn apply_to_highlight_theme(hl: &mut HighlightTheme, dark: bool) {
    CURRENT_DARK.store(dark, Ordering::Relaxed);
    let Ok(base) = serde_json::from_str::<ThemeStyle>("{}") else {
        return;
    };
    let p = palette(dark);
    let color = |hex: u32| {
        let mut st = base;
        st.color = Some(Hsla::from(rgb(hex)));
        st.font_style = None;
        st.font_weight = None;
        st
    };
    let italic = |hex: u32| {
        let mut st = base;
        st.color = Some(Hsla::from(rgb(hex)));
        st.font_style = Some(HlFontStyle::Italic);
        st.font_weight = None;
        st
    };
    let bold_base = serde_json::from_str::<ThemeStyle>(r#"{"font_weight":700}"#).unwrap_or(base);
    let bold_color = |hex: u32| {
        let mut st = bold_base;
        st.color = Some(Hsla::from(rgb(hex)));
        st.font_style = None;
        st
    };
    let s = &mut hl.style.syntax;
    s.comment = Some(italic(p.comment));
    s.comment_doc = Some(italic(p.comment));
    s.keyword = Some(color(p.keyword));
    s.preproc = Some(color(p.keyword));
    s.operator = Some(color(p.operator));
    s.tag = Some(color(p.tag));
    s.tag_doctype = Some(color(p.tag));
    s.string = Some(color(p.string));
    s.string_escape = Some(color(p.number));
    s.string_regex = Some(color(p.string));
    s.string_special = Some(color(p.string));
    s.string_special_symbol = Some(color(p.literal));
    s.number = Some(color(p.number));
    s.boolean = Some(color(p.literal));
    s.constant = Some(color(p.literal));
    s.type_ = Some(color(p.ty));
    s.constructor = Some(color(p.ty));
    s.enum_ = Some(color(p.ty));
    s.attribute = Some(italic(p.attr));
    s.property = Some(color(p.property));
    s.function = Some(color(p.function));
    s.title = Some(bold_color(p.heading));
    s.emphasis_strong = Some(bold_color(p.emphasis));
    s.emphasis = Some(italic(p.emphasis));
    s.text_literal = Some(color(p.function));
    s.link_uri = Some(color(p.number));
    s.punctuation = Some(color(p.punctuation));
    s.punctuation_list_marker = Some(color(p.keyword));
    s.punctuation_delimiter = Some(color(p.punctuation));
    s.punctuation_bracket = Some(color(p.punctuation));
    s.label = Some(color(p.ty));
    s.variable_special = Some(italic(p.variable_special));
}

/// 源码模式 Markdown 专属富样式映射（参考 Typora 源码层次）：
/// - H1–H6 六级分级色相 + 字重递减 + H1/H2 细底线 + 弱化 `#` 标记，结构主次一目了然；
/// - 行内代码钢蓝文字 + 柔和胶囊底色，粗体保留高对比正文墨色 + 淡化 `**` 标记；
/// - 链接、引用、列表、任务勾、删除线、高亮、数学公式、脚注、HTML 标签各自语义分明。
pub(super) fn markdown_source_style(name: &str, dark: bool) -> Option<HighlightStyle> {
    if !name.starts_with("md.") {
        return None;
    }
    let c = |light_hex: u32, dark_hex: u32| Hsla::from(rgb(if dark { dark_hex } else { light_hex }));
    let code_bg = if dark {
        Hsla::from(rgb(0xffffff)).opacity(0.08)
    } else {
        Hsla::from(rgb(0x0f172a)).opacity(0.055)
    };
    let h1_fg = c(0xb4184a, 0xff7aa2);
    let h2_fg = c(0xc41e58, 0xf584aa);

    let style = match name {
        "md.h1.marker" => HighlightStyle {
            color: Some(c(0xc96285, 0xc86d8c)),
            font_weight: Some(FontWeight::BOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.5),
                color: Some(h1_fg.opacity(if dark { 0.34 } else { 0.28 })),
                wavy: false,
            }),
            ..Default::default()
        },
        "md.h1" => HighlightStyle {
            color: Some(h1_fg),
            font_weight: Some(FontWeight::EXTRA_BOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.5),
                color: Some(h1_fg.opacity(if dark { 0.42 } else { 0.34 })),
                wavy: false,
            }),
            ..Default::default()
        },
        "md.h2.marker" => HighlightStyle {
            color: Some(c(0xca6a8c, 0xc97493)),
            font_weight: Some(FontWeight::BOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(h2_fg.opacity(if dark { 0.26 } else { 0.20 })),
                wavy: false,
            }),
            ..Default::default()
        },
        "md.h2" => HighlightStyle {
            color: Some(h2_fg),
            font_weight: Some(FontWeight::BOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(h2_fg.opacity(if dark { 0.32 } else { 0.25 })),
                wavy: false,
            }),
            ..Default::default()
        },
        "md.h3.marker" => HighlightStyle {
            color: Some(c(0xc97b9a, 0xbe7894)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
        "md.h3" => HighlightStyle {
            color: Some(c(0xcc2a6b, 0xeb8cb0)),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        "md.h4.marker" => HighlightStyle {
            color: Some(c(0xa8749c, 0xab80a8)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
        "md.h4" => HighlightStyle {
            color: Some(c(0x933378, 0xd695cb)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
        "md.h5.marker" => HighlightStyle {
            color: Some(c(0x847aa8, 0x938ab8)),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        "md.h5" => HighlightStyle {
            color: Some(c(0x5b4d96, 0xafa4e6)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
        "md.h6.marker" => HighlightStyle {
            color: Some(c(0x8d96a5, 0x8590a2)),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        "md.h6" => HighlightStyle {
            color: Some(c(0x57657a, 0x9aa7bc)),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        "md.syntax" => HighlightStyle {
            color: Some(c(0x9aa0aa, 0x6c7482)),
            ..Default::default()
        },
        "md.strong" => HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        "md.italic" => HighlightStyle {
            color: Some(c(0x3b4252, 0xd0d7e2)),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        "md.strong_italic" => HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        "md.strike" => {
            let fg = c(0x8891a0, 0x7b8494);
            HighlightStyle {
                color: Some(fg),
                strikethrough: Some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(fg.opacity(0.75)),
                }),
                ..Default::default()
            }
        }
        "md.highlight" => HighlightStyle {
            background_color: Some(Hsla::from(rgb(0xf5c230)).opacity(if dark { 0.22 } else { 0.26 })),
            ..Default::default()
        },
        "md.code.delim" => HighlightStyle {
            color: Some(c(0x7c90a4, 0x788da4)),
            background_color: Some(code_bg),
            ..Default::default()
        },
        "md.code.inline" => HighlightStyle {
            color: Some(c(0x1e6091, 0x7ec4f7)),
            background_color: Some(code_bg),
            ..Default::default()
        },
        "md.code.block" => HighlightStyle {
            color: Some(c(0x3e4756, 0xc6ceda)),
            ..Default::default()
        },
        "md.link.text" => HighlightStyle {
            color: Some(c(0x1d5fa7, 0x7ab8f5)),
            ..Default::default()
        },
        "md.link.uri" => {
            let fg = c(0x2474a6, 0x63b0d8);
            HighlightStyle {
                color: Some(fg),
                underline: Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(fg.opacity(0.38)),
                    wavy: false,
                }),
                ..Default::default()
            }
        }
        "md.list" => HighlightStyle {
            color: Some(c(0xc0566b, 0xe08295)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
        "md.task.done" => HighlightStyle {
            color: Some(c(0x2f855a, 0x68d391)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        },
        "md.quote.marker" => HighlightStyle {
            color: Some(c(0x8c95a6, 0x737d8e)),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        "md.quote" => HighlightStyle {
            color: Some(c(0x5c6470, 0x9aa3b2)),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        "md.html.tag" => HighlightStyle {
            color: Some(c(0xb24952, 0xe07b82)),
            ..Default::default()
        },
        "md.math" => HighlightStyle {
            color: Some(c(0x7c4dab, 0xc49be8)),
            background_color: Some(if dark {
                Hsla::from(rgb(0xc49be8)).opacity(0.08)
            } else {
                Hsla::from(rgb(0x7c4dab)).opacity(0.055)
            }),
            ..Default::default()
        },
        "md.footnote" => HighlightStyle {
            color: Some(c(0x7c4dab, 0xc49be8)),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        "md.hr" => HighlightStyle {
            color: Some(c(0x9aa0aa, 0x6c7482)),
            ..Default::default()
        },
        "md.fence" => HighlightStyle {
            color: Some(c(0x8d94a0, 0x727a88)),
            ..Default::default()
        },
        "md.fence.lang" => HighlightStyle {
            color: Some(c(0x2c6ea8, 0x79b8ec)),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        _ => return None,
    };
    Some(style)
}

/// 源码模式整行背景色带（H1/H2 柔和章节底色 + 围栏代码块淡灰底色），凸显文档层级结构。
pub(super) fn markdown_line_band_color(kind: u8, dark: bool) -> Option<Hsla> {
    match kind {
        LINE_KIND_H1 => Some(if dark {
            Hsla::from(rgb(0xff7aa2)).opacity(0.095)
        } else {
            Hsla::from(rgb(0xc4184a)).opacity(0.062)
        }),
        LINE_KIND_H2 => Some(if dark {
            Hsla::from(rgb(0xf584aa)).opacity(0.052)
        } else {
            Hsla::from(rgb(0xc41e58)).opacity(0.030)
        }),
        LINE_KIND_CODE => Some(if dark {
            Hsla::from(rgb(0xffffff)).opacity(0.036)
        } else {
            Hsla::from(rgb(0x0f172a)).opacity(0.028)
        }),
        _ => None,
    }
}

/// 将 `syntect` 映射出的语义名转为 `(RGB hex, 是否斜体)`，与 `apply_to_highlight_theme` 保持 100% 同源配色。
pub(super) fn style_of_semantic(name: &str, p: SyntaxPalette) -> Option<(u32, bool)> {
    match name {
        "comment" | "comment.doc" => Some((p.comment, true)),
        "keyword" | "preproc" | "punctuation.list_marker" => Some((p.keyword, false)),
        "keyword.storage" => Some((p.storage, true)),
        "operator" => Some((p.operator, false)),
        "tag" | "tag.doctype" => Some((p.tag, false)),
        "string" | "string.regex" | "string.special" => Some((p.string, false)),
        "string.escape" | "number" | "link_uri" => Some((p.number, false)),
        "boolean" | "constant" | "string.special.symbol" => Some((p.literal, false)),
        "type" | "constructor" | "enum" | "label" => Some((p.ty, false)),
        "type.builtin" => Some((p.ty, true)),
        "attribute" => Some((p.attr, true)),
        "property" => Some((p.property, false)),
        "function" | "text.literal" => Some((p.function, false)),
        "variable.parameter" => Some((p.parameter, true)),
        "variable.shell" => Some((p.parameter, false)),
        "variable.special" => Some((p.variable_special, true)),
        "punctuation" | "punctuation.bracket" | "punctuation.delimiter" => {
            Some((p.punctuation, false))
        }
        "title" => Some((p.heading, false)),
        "emphasis" => Some((p.emphasis, true)),
        "emphasis.strong" => Some((p.emphasis, false)),
        _ => None,
    }
}

/// 源码模式里代码 token 的样式：与代码块 / 导出同源取色，先于 gpui-kit 主题解析，
/// 这样 `keyword.storage`、`variable.parameter` 等 gpui-kit 不认识的细分名也能拿到正确颜色与斜体。
pub(super) fn semantic_highlight_style(name: &str, dark: bool) -> Option<HighlightStyle> {
    let (hex, italic) = style_of_semantic(name, palette(dark))?;
    Some(HighlightStyle {
        color: Some(Hsla::from(rgb(hex))),
        font_style: italic.then_some(FontStyle::Italic),
        font_weight: matches!(name, "title" | "emphasis.strong").then_some(FontWeight::BOLD),
        ..Default::default()
    })
}

