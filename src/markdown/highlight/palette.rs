//! 代码高亮语义色板与 `gpui-kit` 源码编辑器主题同步。

use gpui_kit::component::highlighter::{FontStyle as HlFontStyle, HighlightTheme, ThemeStyle};
use gpui_kit::{Hsla, rgb};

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
    s.title = Some(color(p.function));
    s.variable_special = Some(color(p.keyword));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tok {
    Comment,
    Keyword,
    Literal,
    String,
    Number,
    BuiltIn,
    Type,
    Title,
    Tag,
    Attr,
}

pub(super) fn color_of(t: Tok, p: SyntaxPalette) -> u32 {
    match t {
        Tok::Comment => p.comment,
        Tok::Keyword => p.keyword,
        Tok::Tag => p.tag,
        Tok::Literal => p.literal,
        Tok::Number => p.number,
        Tok::String => p.string,
        Tok::Type => p.ty,
        Tok::Attr => p.attr,
        Tok::BuiltIn | Tok::Title => p.function,
    }
}

