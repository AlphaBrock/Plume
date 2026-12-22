//! 粘贴时判断剪贴板里是什么。复制方常常同时放好几种格式：Excel 除了文字和 HTML 还附一张截图，
//! 浏览器「复制图片」除了位图还附一段只有 `<img>` 的 HTML，只看有没有图片会认错。

use crate::markdown::html_to_md::{HtmlShape, html_shape};

/// 剪贴板里和判断有关的东西
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ClipboardParts<'a> {
    /// 只算真正的文字格式。复制文件时 GPUI 的 `ClipboardItem::text` 会拿路径充数，不能用它
    pub text: Option<&'a str>,
    /// CF_HTML 里的片段
    pub html: Option<&'a str>,
    /// 有位图
    pub image: bool,
    /// 有图片、视频文件
    pub media_files: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PasteKind {
    /// 表格软件或网页里的一片格子
    Sheet { rows: usize, cells: usize },
    /// 图片或媒体文件
    Media,
    /// 文字，带不带格式都算
    Text,
}

impl ClipboardParts<'_> {
    /// `raw_block`：光标在代码块、公式块里，有文字就用文字
    pub(super) fn kind(&self, raw_block: bool) -> PasteKind {
        let has_media = self.image || self.media_files;
        let text = self.text.map(str::trim).filter(|t| !t.is_empty());
        let shape = self.html.map_or(HtmlShape::Other, html_shape);
        match (shape, text) {
            // 全是空格子时文字只剩制表符和换行，也不能拿截图顶替
            (HtmlShape::Table { rows, cells }, _) => PasteKind::Sheet { rows, cells },
            (_, Some(_)) if raw_block => PasteKind::Text,
            // 复制图片时附带的文字只是地址或替代文字
            (HtmlShape::Image, _) if has_media => PasteKind::Media,
            (_, Some(text)) if has_media && self.html.is_none() && (self.media_files || is_address(text)) => {
                PasteKind::Media
            }
            (_, None) if has_media => PasteKind::Media,
            _ => PasteKind::Text,
        }
    }
}

fn is_address(text: &str) -> bool {
    !text.contains(char::is_whitespace)
        && ["http://", "https://", "file://", "data:image/"].iter().any(|scheme| text.starts_with(scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANGE: &str = " <col width=64 style='width:48pt'>\r\n <tr height=20><td class=xl65>a</td><td>b</td></tr>\r\n \
                         <tr><td></td><td align=right>1</td></tr>";
    const CELL: &str = " <col width=64>\r\n <tr height=20><td height=20 class=xl65>a</td></tr>";
    const WPS: &str = "<table width=\"144\" border=\"0\"><colgroup><col width=\"72\" span=\"2\"/></colgroup><tbody>\
                       <tr height=\"18\"><td class=\"et2\">a</td><td class=\"et2\">b</td></tr></tbody></table>";
    const IMG: &str = "<img src=\"https://example.com/a.png\" alt=\"cat\">";

    fn kind(text: Option<&str>, html: Option<&str>, image: bool, media_files: bool) -> PasteKind {
        ClipboardParts { text, html, image, media_files }.kind(false)
    }

    #[test]
    fn cells_win_over_the_picture_of_them() {
        let sheet = |rows, cells| PasteKind::Sheet { rows, cells };
        assert_eq!(kind(Some("a\tb\n\t1\n"), Some(RANGE), true, false), sheet(2, 4));
        assert_eq!(kind(Some("a\n"), Some(CELL), true, false), sheet(1, 1));
        assert_eq!(kind(Some("a\tb\n"), Some(WPS), true, false), sheet(1, 2));
        let blank = "<col width=64><tr height=20><td></td><td></td></tr>";
        assert_eq!(kind(Some("\t\n"), Some(blank), true, false), sheet(1, 2));
        // 单元格里只有一个网址
        assert_eq!(kind(Some("https://e.com\n"), Some(CELL), true, false), sheet(1, 1));
    }

    #[test]
    fn cells_without_usable_html_are_still_text() {
        for text in ["a\tb\n", "a\nb\n", "a\n"] {
            assert_eq!(kind(Some(text), None, true, false), PasteKind::Text);
            assert_eq!(kind(Some(text), Some("<p>?</p>"), true, false), PasteKind::Text);
        }
    }

    #[test]
    fn pictures_stay_pictures() {
        // 截图、Plume 复制的图片（只写 PNG 和 DIB）、没有附带文字的图表
        assert_eq!(kind(None, None, true, false), PasteKind::Media);
        assert_eq!(kind(Some(" \n"), None, true, false), PasteKind::Media);
        // 浏览器「复制图片」，有的还带上网址或替代文字
        assert_eq!(kind(None, Some(IMG), true, false), PasteKind::Media);
        assert_eq!(kind(Some("https://example.com/a.png"), Some(IMG), true, false), PasteKind::Media);
        assert_eq!(kind(Some("cat"), Some(IMG), true, false), PasteKind::Media);
        assert_eq!(kind(Some("https://example.com/a.png"), None, true, false), PasteKind::Media);
        // 图片、视频文件，聊天软件会同时给位图
        assert_eq!(kind(None, None, false, true), PasteKind::Media);
        assert_eq!(kind(None, None, true, true), PasteKind::Media);
        assert_eq!(kind(Some("C:\\a b.png"), None, false, true), PasteKind::Media);
    }

    #[test]
    fn formatted_text_with_a_picture_is_text() {
        // Word、网页里图文一起复制；网页里选中一张图（没有位图）仍转成链接
        assert_eq!(kind(Some("x"), Some("<p>x</p><img src=a.png>"), true, false), PasteKind::Text);
        assert_eq!(kind(Some("x"), Some("<p>x</p>"), false, false), PasteKind::Text);
        assert_eq!(kind(Some("cat"), Some(IMG), false, false), PasteKind::Text);
        assert_eq!(kind(Some("x"), None, false, false), PasteKind::Text);
        assert_eq!(kind(None, None, false, false), PasteKind::Text);
    }

    #[test]
    fn code_blocks_take_the_text() {
        let raw = |text, html| ClipboardParts { text, html, image: true, media_files: false }.kind(true);
        assert_eq!(raw(Some("a\tb\n"), Some(RANGE)), PasteKind::Sheet { rows: 2, cells: 4 });
        assert_eq!(raw(Some("https://example.com/a.png"), Some(IMG)), PasteKind::Text);
        assert_eq!(raw(Some("a\n"), None), PasteKind::Text);
        assert_eq!(raw(None, None), PasteKind::Media);
    }
}
