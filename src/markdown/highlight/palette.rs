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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxPalette {
    pub comment: u32,
    pub keyword: u32,
    pub tag: u32,
    pub string: u32,
    pub number: u32,
    pub literal: u32,
    pub ty: u32,
    pub attr: u32,
    pub function: u32,
}

/// 浅色代码配色（柔和绯红关键字、暖赭字符串、橄榄函数、钢蓝类型、淡紫字面量）。
pub const LIGHT_PALETTE: SyntaxPalette = SyntaxPalette {
    comment: 0x8d9096,
    keyword: 0xb2565c,
    tag: 0xb2565c,
    string: 0x89713a,
    number: 0x9759b3,
    literal: 0x9759b3,
    ty: 0x3878b1,
    attr: 0x3878b1,
    function: 0x5f7e43,
};

/// 深色代码配色（同色相提亮，在 `#18191d` 深底上保持柔和克制且清晰易读）。
pub const DARK_PALETTE: SyntaxPalette = SyntaxPalette {
    comment: 0x8b919d,
    keyword: 0xe07b82,
    tag: 0xe07b82,
    string: 0xcfb47a,
    number: 0xc594de,
    literal: 0xc594de,
    ty: 0x73b0e6,
    attr: 0x73b0e6,
    function: 0x98be74,
};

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
    let mut bold_only = bold_base;
    bold_only.color = None;
    bold_only.font_style = None;

    let s = &mut hl.style.syntax;
    s.comment = Some(italic(p.comment));
    s.comment_doc = Some(italic(p.comment));
    s.keyword = Some(color(p.keyword));
    s.preproc = Some(color(p.keyword));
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
    s.attribute = Some(color(p.attr));
    s.property = Some(color(p.attr));
    s.function = Some(color(p.function));
    s.title = Some(bold_color(if dark { 0xf584aa } else { 0xcc2a6b }));
    s.emphasis_strong = Some(bold_only);
    s.emphasis = Some(italic(if dark { 0xd0d7e2 } else { 0x3b4252 }));
    s.text_literal = Some(color(if dark { 0x7ec4f7 } else { 0x1e6091 }));
    s.link_uri = Some(color(if dark { 0x63b0d8 } else { 0x2474a6 }));
    s.punctuation_list_marker = Some(color(if dark { 0xe08295 } else { 0xc0566b }));
    s.punctuation_delimiter = Some(color(if dark { 0x6c7482 } else { 0x9aa0aa }));
    s.punctuation_bracket = Some(color(if dark { 0x6c7482 } else { 0x9aa0aa }));
    s.label = Some(color(p.ty));
    s.variable_special = Some(color(p.keyword));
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
        "keyword" | "preproc" | "variable.special" => Some((p.keyword, false)),
        "tag" | "tag.doctype" => Some((p.tag, false)),
        "string" | "string.regex" | "string.special" | "text.literal" => Some((p.string, false)),
        "string.escape" | "number" => Some((p.number, false)),
        "boolean" | "constant" | "string.special.symbol" => Some((p.literal, false)),
        "type" | "constructor" | "enum" | "label" => Some((p.ty, false)),
        "attribute" | "property" => Some((p.attr, false)),
        "function" | "title" => Some((p.function, false)),
        _ => None,
    }
}

