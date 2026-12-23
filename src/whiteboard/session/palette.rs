//! 属性面板的色板：快速色、Open Color 色系表、色板格子与「正在改哪个颜色」（与原版白板逐项一致）。

use crate::whiteboard::core::model::{Color, Kind};
use crate::whiteboard::interaction::editor::{Editor, shared_style};

/// 快速选色，和 Excalidraw 默认的几种相同，两边的文件颜色能对上
pub(super) const STROKES: [Color; 5] = [
    Color(0x1e, 0x1e, 0x1e),
    Color(0xe0, 0x31, 0x31),
    Color(0x2f, 0x9e, 0x44),
    Color(0x19, 0x71, 0xc2),
    Color(0xf0, 0x8c, 0x00),
];
pub(super) const BACKGROUNDS: [Option<Color>; 5] = [
    None,
    Some(Color(0xff, 0xc9, 0xc9)),
    Some(Color(0xb2, 0xf2, 0xbb)),
    Some(Color(0xa5, 0xd8, 0xff)),
    Some(Color(0xff, 0xec, 0x99)),
];

/// 色板里的色系，每个有从浅到深五档。数值取自 Open Color，和 Excalidraw 的文件能对上。
pub(super) const HUES: [[u32; 5]; 12] = [
    [0xf8f9fa, 0xe9ecef, 0xced4da, 0x868e96, 0x343a40],
    [0xf8f1ee, 0xeaddd7, 0xd2bab0, 0xa18072, 0x846358],
    [0xe3fafc, 0x99e9f2, 0x3bc9db, 0x15aabf, 0x0c8599],
    [0xe7f5ff, 0xa5d8ff, 0x4dabf7, 0x228be6, 0x1971c2],
    [0xf3f0ff, 0xd0bfff, 0x9775fa, 0x7950f2, 0x6741d9],
    [0xf8f0fc, 0xeebefa, 0xda77f2, 0xbe4bdb, 0x9c36b5],
    [0xfff0f6, 0xfcc2d7, 0xf783ac, 0xe64980, 0xc2255c],
    [0xebfbee, 0xb2f2bb, 0x69db7c, 0x40c057, 0x2f9e44],
    [0xe6fcf5, 0x96f2d7, 0x38d9a9, 0x12b886, 0x099268],
    [0xfff9db, 0xffec99, 0xffd43b, 0xfab005, 0xf08c00],
    [0xfff4e6, 0xffd8a8, 0xffa94d, 0xfd7e14, 0xe8590c],
    [0xfff5f5, 0xffc9c9, 0xff8787, 0xfa5252, 0xe03131],
];

/// 色板格子里的一格。
#[derive(Clone, Copy)]
pub(super) enum Cell {
    Transparent,
    Plain(Color),
    /// HUES 里的第几个色系
    Hue(usize),
}

/// 色板的格子，一行五个：透明、白、灰、黑、棕；青、蓝、紫、紫红、粉；绿、蓝绿、黄、橙、红。
pub(super) const CELLS: [Cell; 15] = [
    Cell::Transparent,
    Cell::Plain(Color::WHITE),
    Cell::Hue(0),
    Cell::Plain(Color::BLACK),
    Cell::Hue(1),
    Cell::Hue(2),
    Cell::Hue(3),
    Cell::Hue(4),
    Cell::Hue(5),
    Cell::Hue(6),
    Cell::Hue(7),
    Cell::Hue(8),
    Cell::Hue(9),
    Cell::Hue(10),
    Cell::Hue(11),
];
pub(super) const CELL_COLUMNS: usize = 5;
/// 描边默认用色系里最深的一档，背景用第二浅的
const STROKE_SHADE: usize = 4;
const BACKGROUND_SHADE: usize = 1;
/// 画布上用过的自定义颜色最多列几个
const CUSTOM_COLORS: usize = 5;

pub(super) fn rgb_color(value: u32) -> Color {
    Color((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// color 属于哪个色系。
pub(super) fn hue_of(color: Color) -> Option<usize> {
    HUES.iter()
        .position(|shades| shades.iter().any(|shade| rgb_color(*shade) == color))
}

/// 色板正在改哪个颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ColorTarget {
    Stroke,
    Background,
    /// 油漆桶要填的颜色
    Bucket,
}

impl ColorTarget {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Stroke => "stroke",
            Self::Background => "background",
            Self::Bucket => "bucket",
        }
    }

    /// 现在的颜色，里层 None 是透明；选中的几个元素颜色不一样时外层是 None。
    pub(super) fn get(self, editor: &Editor) -> Option<Option<Color>> {
        // 没有选中能改颜色的东西时，是新元素会用的颜色
        let (subjects, shown) = (editor.subjects(), editor.shown_style());
        match self {
            Self::Stroke => shared_style(&subjects, |subject| subject.kind != Kind::Image, |style| Some(style.stroke))
                .unwrap_or(Some(Some(shown.stroke))),
            Self::Background => shared_style(&subjects, |subject| subject.fillable, |style| style.background)
                .unwrap_or(Some(shown.background)),
            Self::Bucket => Some(editor.bucket.0),
        }
    }

    /// 描边没有透明这个选项，给 None 时用默认的黑色。
    pub(super) fn set(self, editor: &mut Editor, color: Option<Color>) {
        match self {
            Self::Stroke => editor.set_style(|style| style.stroke = color.unwrap_or(Color::BLACK)),
            Self::Background => editor.set_style(|style| style.background = color),
            Self::Bucket => editor.bucket.0 = color,
        }
    }

    /// 色板格子里的色系默认用哪一档。
    pub(super) fn shade(self) -> usize {
        if self == Self::Stroke {
            STROKE_SHADE
        } else {
            BACKGROUND_SHADE
        }
    }

    /// 画布上用过、色板里没有的颜色，用得多的在前。
    pub(super) fn custom_colors(self, editor: &Editor) -> Vec<Color> {
        let mut counts: Vec<(Color, usize)> = Vec::new();
        for element in &editor.elements {
            let used = if self == Self::Stroke {
                Some(element.style.stroke)
            } else {
                element.style.background
            };
            let Some(color) = used.filter(|color| {
                hue_of(*color).is_none() && ![Color::BLACK, Color::WHITE].contains(color)
            }) else {
                continue;
            };
            match counts.iter_mut().find(|(counted, _)| *counted == color) {
                Some((_, count)) => *count += 1,
                None => counts.push((color, 1)),
            }
        }
        counts.sort_by_key(|a| std::cmp::Reverse(a.1));
        counts
            .into_iter()
            .take(CUSTOM_COLORS)
            .map(|(color, _)| color)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_colors_belong_to_the_palette() {
        // 快速色都能在色板里找到所属色系（黑色除外，它是单独一格），切到色板时能定位到深浅
        for color in STROKES.iter().skip(1) {
            assert!(hue_of(*color).is_some(), "{color:?}");
        }
        for color in BACKGROUNDS.iter().flatten() {
            assert!(hue_of(*color).is_some(), "{color:?}");
        }
        assert_eq!(CELLS.len(), CELL_COLUMNS * 3);
    }
}
