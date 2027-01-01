//! 图的样子：论文样式（线条工整、常规字体）和手绘样式，以及按角色上色的配色。

use crate::whiteboard::core::model::{Element, FillStyle, Font, Kind, Style};

/// 论文样式的线宽和字号
const PAPER_STROKE: f32 = 1.5;
const FONT_SIZE: f32 = 16.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// 线条工整、常规字体
    #[default]
    Paper,
    /// 手绘线条、手写字体
    Hand,
}

impl Look {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "paper" => Some(Self::Paper),
            "hand" => Some(Self::Hand),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Paper => "paper",
            Self::Hand => "hand",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Paper => Self::Hand,
            Self::Hand => Self::Paper,
        }
    }

    /// 新画一张图用的样式
    pub fn style(self) -> Style {
        let mut style = Style { font_size: FONT_SIZE, fill: FillStyle::Solid, ..Style::default() };
        if self == Self::Paper {
            style.stroke_width = PAPER_STROKE;
        }
        self.apply(&mut style);
        style
    }

    /// 只换线条和字体，颜色、线宽、字号不动
    pub fn apply(self, style: &mut Style) {
        (style.roughness, style.font) = match self {
            Self::Paper => (0, Font::Normal),
            Self::Hand => (1, Font::Hand),
        };
    }

    /// 换样子时要改的元素：图片、评论没有线条可换，画框总是画成工整的，锁定的不动
    pub fn applies(element: &Element) -> bool {
        !element.locked && !matches!(element.kind, Kind::Image | Kind::Comment | Kind::Frame)
    }

    /// 这些元素已经全是这个样子了。有字的才看字体：没字的形状文件里不记字体
    pub fn is_on<'a>(self, elements: impl IntoIterator<Item = &'a Element>) -> bool {
        let mut target = Style::default();
        self.apply(&mut target);
        elements
            .into_iter()
            .filter(|element| Self::applies(element))
            .all(|element| element.style.roughness == target.roughness && (element.text.is_empty() || element.style.font == target.font))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Palette {
    /// 柔和的浅色底
    #[default]
    Soft,
    /// 色盲也分得清（Okabe–Ito）
    Colorblind,
    /// 黑白印刷
    Gray,
}

/// 角色（Mermaid 里的样式类名）、填充色、边框色
type Role = (&'static str, &'static str, &'static str);

impl Palette {
    pub const ALL: [Self; 3] = [Self::Soft, Self::Colorblind, Self::Gray];

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "soft" => Some(Self::Soft),
            "colorblind" => Some(Self::Colorblind),
            "gray" => Some(Self::Gray),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Colorblind => "colorblind",
            Self::Gray => "gray",
        }
    }

    /// 区域的填充色、边框色，`kind` 是 `figure/spec.rs` 里的区域类型。底色很淡，不抢节点
    pub fn region(self, kind: &str) -> (&'static str, &'static str) {
        match (self, kind) {
            (Self::Gray, "membrane") => ("#dadada", "#595959"),
            (Self::Gray, "nucleus" | "organelle") => ("#ececec", "#595959"),
            (Self::Gray, _) => ("#f7f7f7", "#8c8c8c"),
            (Self::Soft, "cell") => ("#fdf8e9", "#b39a52"),
            (Self::Soft, "nucleus") => ("#eee9f7", "#7a63a8"),
            (Self::Soft, "organelle") => ("#fbeae6", "#b0604f"),
            (Self::Soft, "membrane") => ("#f5dfb3", "#94743a"),
            (Self::Soft, _) => ("#f6f8fa", "#9aa4af"),
            (Self::Colorblind, "cell") => ("#fdf9e3", "#a8982a"),
            (Self::Colorblind, "nucleus") => ("#f5e9f0", "#a8537f"),
            (Self::Colorblind, "organelle") => ("#fbeade", "#b85a13"),
            (Self::Colorblind, "membrane") => ("#f6dfa4", "#8f6a00"),
            (Self::Colorblind, _) => ("#f5f7f8", "#8a949c"),
        }
    }

    /// 输入、处理、重点、输出
    pub fn roles(self) -> [Role; 4] {
        match self {
            Self::Soft => [
                ("input", "#e3eefb", "#3b6ea8"),
                ("process", "#eef1f4", "#5b6670"),
                ("emphasis", "#fdebd3", "#b8690f"),
                ("output", "#e1f3e5", "#36834a"),
            ],
            Self::Colorblind => [
                ("input", "#d6ebf7", "#0072b2"),
                ("process", "#f2f2f2", "#595959"),
                ("emphasis", "#fbe0cc", "#d55e00"),
                ("output", "#d0efe4", "#009e73"),
            ],
            // 只靠深浅和边框分：重点最深。输入差一点不是纯白，换配色时才分得出它和没有角色的白底形状
            Self::Gray => [
                ("input", "#fefefe", "#1e1e1e"),
                ("process", "#eeeeee", "#1e1e1e"),
                ("emphasis", "#bdbdbd", "#1e1e1e"),
                ("output", "#dadada", "#1e1e1e"),
            ],
        }
    }
}
