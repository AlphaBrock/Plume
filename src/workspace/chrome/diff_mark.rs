//! 前后对比的画法，AI 改动审阅和版本历史共用。参照 VS Code：改动的行整行铺一层淡底，行里真正变了的字再深一档，
//! 左边缘一道细条；不加删除线，旧文字保持原来的颜色，读起来和正文一样。

use std::ops::Range;

use gpui_kit::prelude::*;
use gpui_kit::{Div, Hsla, ParentElement, Styled, div, px};

use crate::ui::theme::Palette;

/// 底色从正文左边往外伸多少（细条画在最外侧）
pub(in crate::workspace) const BLEED_LEFT: f32 = 10.;
/// 底色从正文右边往外伸多少
pub(in crate::workspace) const BLEED_RIGHT: f32 = 10.;
/// 一处改动的首尾比文字多留出的高度
pub(in crate::workspace) const EDGE_PAD: f32 = 3.;
const BAR_W: f32 = 3.;
const RADIUS: f32 = 4.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum DiffKind {
    Added,
    Removed,
}

impl DiffKind {
    pub(in crate::workspace) fn bar(self, pal: Palette) -> Hsla {
        match self {
            Self::Added => pal.diff_added,
            Self::Removed => pal.diff_removed,
        }
    }

    pub(in crate::workspace) fn line(self, pal: Palette) -> Hsla {
        match self {
            Self::Added => pal.diff_added_line,
            Self::Removed => pal.diff_removed_line,
        }
    }

    pub(in crate::workspace) fn word(self, pal: Palette) -> Hsla {
        match self {
            Self::Added => pal.diff_added_word,
            Self::Removed => pal.diff_removed_word,
        }
    }
}

/// 一行底色的上（下）边：往外伸多少，是不是和相邻的改动连着（连着的那边不倒圆角）
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::workspace) struct Edge {
    pub(in crate::workspace) extend: f32,
    pub(in crate::workspace) joined: bool,
}

impl Edge {
    /// 一处改动的开头或结尾
    pub(in crate::workspace) const END: Self = Self { extend: EDGE_PAD, joined: false };
    /// 紧贴着相邻的改动
    pub(in crate::workspace) const FLUSH: Self = Self { extend: 0., joined: true };

    /// 隔着 `gap` 的外边距和相邻的改动连成一片
    pub(in crate::workspace) fn joined_over(gap: f32) -> Self {
        Self { extend: gap, joined: true }
    }
}

/// 垫在内容下面的底色和左侧细条；放进 `relative` 的容器里、排在内容前面。
/// `indent` 是内容相对正文左边的缩进，底色总是从正文左边开始，各行左缘对齐。
/// `tint` 为 `false` 时只画细条；`boost`（0–1）是跳转定位时的加深程度
pub(in crate::workspace) fn row_backdrop(kind: DiffKind, pal: Palette, indent: f32, top: Edge, bottom: Edge, tint: bool, boost: f32) -> Div {
    let line = kind.line(pal);
    div()
        .absolute()
        .left(px(-(BLEED_LEFT + indent)))
        .right(px(-BLEED_RIGHT))
        .top(px(-top.extend))
        .bottom(px(-bottom.extend))
        .when(tint, |d| {
            d.bg(line.alpha((line.a * (1. + boost)).min(1.)))
                .when(!top.joined, |d| d.rounded_tr(px(RADIUS)))
                .when(!bottom.joined, |d| d.rounded_br(px(RADIUS)))
        })
        .child(div().absolute().left_0().top_0().bottom_0().w(px(BAR_W)).bg(kind.bar(pal)))
}

/// 行里要加深的字：只隔一个字的改动并成一段，免得碎成一截一截；
/// 大半行都变了就不再逐字标，整行的底色已经说明了
pub(in crate::workspace) fn emphasis(text: &str, ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(prev) if text.get(prev.end..r.start).is_some_and(|gap| !gap.contains('\n') && gap.chars().count() <= 1) => prev.end = r.end,
            _ => out.push(r.clone()),
        }
    }
    let solid = |s: &str| s.chars().filter(|c| !c.is_whitespace()).count();
    let changed: usize = out.iter().filter_map(|r| text.get(r.clone())).map(solid).sum();
    if changed * 5 >= solid(text) * 4 { Vec::new() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked<'a>(text: &'a str, words: &[&str]) -> Vec<&'a str> {
        let ranges: Vec<_> = words.iter().map(|w| text.find(w).map(|i| i..i + w.len()).unwrap()).collect();
        emphasis(text, &ranges).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn close_changes_read_as_one() {
        assert_eq!(picked("Plume 是一款原生的编辑器，打开只要三分之一秒", &["一款", "生的"]), ["一款原生的"]);
        // 隔着一个词就分开标，没改的词看得出来
        assert_eq!(picked("加入了手绘白板，画完就留在正文里", &["手绘", "，画完"]), ["手绘", "，画完"]);
        assert_eq!(picked("ship it tomorrow at the latest, not today", &["tomorrow", "today"]), ["tomorrow", "today"]);
    }

    #[test]
    fn mostly_changed_lines_are_not_marked_word_by_word() {
        assert!(picked("写到一半想画图", &["写到一半想画"]).is_empty());
        assert_eq!(picked("文件保存在本地，换个软件也能打开", &["，换个软件也"]), ["，换个软件也"]);
    }

    #[test]
    fn separate_lines_stay_separate() {
        let text = "one two three\nfour five six seven eight";
        assert_eq!(picked(text, &["three", "four"]), ["three", "four"]);
    }
}
