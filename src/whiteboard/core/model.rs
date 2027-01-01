//! 画布上的元素和几何计算，不依赖界面和绘制。
//! 字段含义和取值与 Excalidraw 的文件格式对应，file.rs 负责两边的转换。

use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::hash::{Hash, Hasher};
use std::ops::{Add, Mul, Sub};
use std::sync::Arc;

use serde_json::{Map, Value};

/// 圆角半径占短边的比例和上限
const ROUND_RATIO: f32 = 0.25;
const ROUND_LIMIT: f32 = 32.;
const ROUND_STEPS: usize = 6;
const ELLIPSE_STEPS: usize = 64;
/// 选中框比元素大一圈，手柄不压在线条上（屏幕像素）
pub const SELECTION_PADDING: f32 = 8.;
const ROTATE_HANDLE_DISTANCE: f32 = 22.;
/// 折线的段至少这么长（屏幕像素）才在中间放圆点
const SEGMENT_HANDLE_ROOM: f32 = 36.;
/// 段上的圆点被连线上的字挡住时挪到字外面，离字这么远（屏幕像素）
const LABEL_HANDLE_GAP: f32 = 10.;
/// 找字外面的位置时，从段的中间往一头最多试这么多步
const HANDLE_SEARCH_STEPS: usize = 32;
const MIN_SIZE: f32 = 1.;
const ROTATE_SNAP: f32 = PI / 12.;
/// 线条的首尾离得这么近就算围成了一圈，和 Excalidraw 一样
const LOOP_REACH: f32 = 8.;
const FRAME_RADIUS: f32 = 8.;
/// 连线上的字平时放在线的正中间
pub const LABEL_MIDDLE: f32 = 0.5;
/// 画框名称写在框的上方，这一条也能点中画框
pub const FRAME_LABEL_SIZE: f32 = 14.;
pub const FRAME_LABEL_HEIGHT: f32 = 24.;
pub const STICKY_SIZE: f32 = 200.;
pub const STICKY_COLOR: Color = Color(0xff, 0xec, 0x99);
/// 画框的边线和名称：边线淡一些，名称要看得清
pub const FRAME_COLOR: Color = Color(0xbb, 0xbb, 0xbb);
pub const FRAME_LABEL_COLOR: Color = Color(0x86, 0x8e, 0x96);
/// 评论标记的边长和默认颜色
pub const COMMENT_SIZE: f32 = 28.;
pub const COMMENT_COLOR: Color = Color(0xf0, 0x8c, 0x00);
/// 套索圈选时线条和笔迹最多取多少个点来判断
const LASSO_SAMPLES: usize = 24;
/// 曲线每一段取多少个点来判断命中
const CURVE_STEPS: usize = 12;
/// 新画的曲线鼓出去多少，相对两端的距离
const CURVE_BULGE: f32 = 0.18;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

pub const fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2 { x, y }
}

impl Add for Vec2 {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        vec2(self.x + other.x, self.y + other.y)
    }
}

impl Sub for Vec2 {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        vec2(self.x - other.x, self.y - other.y)
    }
}

impl Mul<f32> for Vec2 {
    type Output = Self;
    fn mul(self, factor: f32) -> Self {
        vec2(self.x * factor, self.y * factor)
    }
}

impl Vec2 {
    pub fn length(self) -> f32 {
        self.x.hypot(self.y)
    }

    pub fn rotated(self, angle: f32) -> Self {
        let (sin, cos) = angle.sin_cos();
        vec2(self.x * cos - self.y * sin, self.x * sin + self.y * cos)
    }

    pub fn rotated_around(self, center: Self, angle: f32) -> Self {
        center + (self - center).rotated(angle)
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        self + (other - self) * t
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn from_corners(a: Vec2, b: Vec2) -> Self {
        Self {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            w: (a.x - b.x).abs(),
            h: (a.y - b.y).abs(),
        }
    }

    /// 没有点时返回 None。
    pub fn around(points: impl IntoIterator<Item = Vec2>) -> Option<Self> {
        let mut points = points.into_iter();
        let first = points.next()?;
        let (mut low, mut high) = (first, first);
        for point in points {
            low = vec2(low.x.min(point.x), low.y.min(point.y));
            high = vec2(high.x.max(point.x), high.y.max(point.y));
        }
        Some(Self::from_corners(low, high))
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn center(self) -> Vec2 {
        vec2(self.x + self.w / 2., self.y + self.h / 2.)
    }

    pub fn corners(self) -> [Vec2; 4] {
        [
            vec2(self.x, self.y),
            vec2(self.right(), self.y),
            vec2(self.right(), self.bottom()),
            vec2(self.x, self.bottom()),
        ]
    }

    pub fn contains(self, point: Vec2) -> bool {
        point.x >= self.x && point.x <= self.right() && point.y >= self.y && point.y <= self.bottom()
    }

    pub fn contains_rect(self, other: Self) -> bool {
        other.x >= self.x && other.right() <= self.right() && other.y >= self.y && other.bottom() <= self.bottom()
    }

    pub fn intersects(self, other: Self) -> bool {
        self.x <= other.right() && other.x <= self.right() && self.y <= other.bottom() && other.y <= self.bottom()
    }

    pub fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }

    pub fn expanded(self, margin: f32) -> Self {
        Self {
            x: self.x - margin,
            y: self.y - margin,
            w: self.w + margin * 2.,
            h: self.h + margin * 2.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    pub const BLACK: Self = Self(0x1e, 0x1e, 0x1e);
    pub const WHITE: Self = Self(0xff, 0xff, 0xff);

    /// 认 #rgb、#rrggbb 和 #rrggbbaa，透明度不保留。
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        let digit = |index: usize| u8::from_str_radix(hex.get(index..index + 1)?, 16).ok();
        match hex.len() {
            3 => Some(Self(digit(0)? * 17, digit(1)? * 17, digit(2)? * 17)),
            6 | 8 => Some(Self(
                digit(0)? * 16 + digit(1)?,
                digit(2)? * 16 + digit(3)?,
                digit(4)? * 16 + digit(5)?,
            )),
            _ => None,
        }
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Rectangle,
    Diamond,
    Ellipse,
    Line,
    Arrow,
    Draw,
    Text,
    /// 画框：把里面的元素归成一组，名称存在 text 里
    Frame,
    /// 便签：一块纯色的纸，文字写在里面
    Sticky,
    /// 图片，内容在 picture 里
    Image,
    /// 评论：画布上的一个标记，内容在 text 里，导出图片时不带
    Comment,
}

impl Kind {
    /// 里面可以写文字的类型。
    pub fn is_container(self) -> bool {
        self.is_shape() || self == Self::Sticky
    }

    /// 连线可以吸附上去的类型。
    pub fn can_bind(self) -> bool {
        self.is_container() || matches!(self, Self::Text | Self::Image)
    }

    pub fn is_shape(self) -> bool {
        matches!(self, Self::Rectangle | Self::Diamond | Self::Ellipse)
    }

    pub fn is_linear(self) -> bool {
        matches!(self, Self::Line | Self::Arrow)
    }

    pub fn has_points(self) -> bool {
        matches!(self, Self::Line | Self::Arrow | Self::Draw)
    }

    /// 总是带着字的类型。
    pub fn is_lettered(self) -> bool {
        matches!(self, Self::Text | Self::Sticky)
    }

    /// 文字平时靠哪边。
    pub fn usual_align(self) -> Align {
        if self == Self::Text { Align::Start } else { Align::Center }
    }

    /// 有一块可以填颜色的内部：油漆桶对这些类型起作用。
    pub fn is_fillable(self) -> bool {
        self.is_shape() || matches!(self, Self::Sticky | Self::Frame)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FillStyle {
    Hachure,
    CrossHatch,
    Solid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StrokeStyle {
    Solid,
    Dashed,
    Dotted,
}

/// 连线怎么走。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArrowKind {
    /// 两点之间一条直线
    #[default]
    Straight,
    /// 穿过中间控制点的曲线
    Curve,
    /// 横平竖直的折线，自己绕开挡路的形状
    Elbow,
}

/// 连线一头的样子，和 Excalidraw 的端点一一对应。后面几种是 ER 图里表示数量的标记（鸟足）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Head {
    Arrow,
    Bar,
    Triangle,
    TriangleOutline,
    Circle,
    CircleOutline,
    Diamond,
    DiamondOutline,
    One,
    Many,
    OneOrMany,
    ExactlyOne,
    ZeroOrOne,
    ZeroOrMany,
}

impl Head {
    pub const ALL: [Head; 14] = [
        Head::Arrow,
        Head::Bar,
        Head::Triangle,
        Head::TriangleOutline,
        Head::Circle,
        Head::CircleOutline,
        Head::Diamond,
        Head::DiamondOutline,
        Head::One,
        Head::Many,
        Head::OneOrMany,
        Head::ExactlyOne,
        Head::ZeroOrOne,
        Head::ZeroOrMany,
    ];

    /// 文件里的名字。
    pub fn name(self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::Bar => "bar",
            Self::Triangle => "triangle",
            Self::TriangleOutline => "triangle_outline",
            Self::Circle => "circle",
            Self::CircleOutline => "circle_outline",
            Self::Diamond => "diamond",
            Self::DiamondOutline => "diamond_outline",
            Self::One => "cardinality_one",
            Self::Many => "cardinality_many",
            Self::OneOrMany => "cardinality_one_or_many",
            Self::ExactlyOne => "cardinality_exactly_one",
            Self::ZeroOrOne => "cardinality_zero_or_one",
            Self::ZeroOrMany => "cardinality_zero_or_many",
        }
    }

    /// 从文件里的名字认出来，旧版本的名字也认。认不出来的当普通箭头。
    pub fn parse(name: &str) -> Self {
        match name {
            "dot" => Self::Circle,
            "crowfoot_one" => Self::One,
            "crowfoot_many" => Self::Many,
            "crowfoot_one_or_many" => Self::OneOrMany,
            _ => Self::ALL.into_iter().find(|head| head.name() == name).unwrap_or(Self::Arrow),
        }
    }
}

/// 文字的字体。手写体是插件自带的小赖字体，中英文都有；常规是系统界面字体。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Font {
    #[default]
    Hand,
    Normal,
}

/// 文字靠哪边：横着是左、中、右，竖着是上、中、下。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Start,
    Center,
    End,
}

impl Align {
    /// 有 room 这么多空余时，从正中往这一边挪多少。
    pub fn shift(self, room: f32) -> f32 {
        match self {
            Self::Start => -room / 2.,
            Self::Center => 0.,
            Self::End => room / 2.,
        }
    }
}

/// 新元素使用的样式，也是属性面板显示的内容。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub stroke: Color,
    pub background: Option<Color>,
    pub fill: FillStyle,
    pub stroke_width: f32,
    pub stroke_style: StrokeStyle,
    /// 0 工整，1 手绘，2 潦草
    pub roughness: u8,
    pub round: bool,
    /// 0 到 100
    pub opacity: u8,
    pub font_size: f32,
    pub font: Font,
    /// 只对线条和箭头有意义
    pub arrow: ArrowKind,
    /// 文字横着、竖着靠哪边。None 是这种元素平时的样子：文字靠左上，形状里的居中
    pub align: Option<Align>,
    pub vertical_align: Option<Align>,
}

impl Style {
    /// 文字横着靠哪边。
    pub fn align_in(&self, kind: Kind) -> Align {
        self.align.unwrap_or(kind.usual_align())
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            stroke: Color::BLACK,
            background: None,
            fill: FillStyle::Hachure,
            stroke_width: 2.,
            stroke_style: StrokeStyle::Solid,
            roughness: 1,
            round: true,
            opacity: 100,
            font_size: 20.,
            font: Font::Hand,
            arrow: ArrowKind::Straight,
            align: None,
            vertical_align: None,
        }
    }
}

/// 连线的一端连在哪个元素上，或者评论贴在哪个元素上。ratio 是连接点在那个元素外接框里的位置，0 到 1。
#[derive(Clone, Debug, PartialEq)]
pub struct Bind {
    pub id: String,
    pub ratio: Vec2,
}

/// 图片的原始内容（SVG、PNG 或 JPEG）。id 相同就认为内容相同，撤销时不用逐字节比较。
#[derive(Clone)]
pub struct Picture {
    pub id: String,
    pub mime: String,
    pub data: Arc<Vec<u8>>,
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Picture({}, {}, {} bytes)", self.id, self.mime, self.data.len())
    }
}

/// 评论下面的一条回复。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Reply {
    pub text: String,
    /// 写成 2026-11-11 14:02 这样
    pub date: String,
}

/// Plume 不改、但 Excalidraw 要用的属性（链接、裁剪等），原样带着，保存和复制时一起写出去
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    pub own: Map<String, Value>,
    /// 形状里、连线上的文字在文件里是单独的元素，它的属性记在这里
    pub label: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub id: String,
    pub kind: Kind,
    /// 形状和文字是左上角；线条和笔迹是第一个点，points 相对它
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// 绕外接框中心顺时针旋转的弧度
    pub angle: f32,
    pub style: Style,
    /// 手绘抖动的随机种子，同一个元素每次画出来都一样
    pub seed: u32,
    pub points: Vec<Vec2>,
    /// 两头的样子，None 是什么都没有
    pub start_head: Option<Head>,
    pub end_head: Option<Head>,
    /// 文字元素的内容、形状和便签里的文字、画框的名称
    pub text: String,
    /// 所在画框的 id
    pub frame: Option<String>,
    /// 所在的编组，里层在前、最外层在最后（和 Excalidraw 的 groupIds 一样）。同一最外层编组的元素一起选中、一起动
    pub groups: Vec<String>,
    pub start_bind: Option<Bind>,
    pub end_bind: Option<Bind>,
    /// 折线上手动拖过、固定下来的段（第 i 段是第 i 个点到第 i+1 个点），从小到大
    pub fixed: Vec<usize>,
    /// 连线上的字在线走到多远的地方：0 是起点，1 是终点
    pub label_at: f32,
    pub picture: Option<Picture>,
    /// 图片只显示这一块，各项是占整张图的比例
    pub crop: Option<Rect>,
    /// 图片左右、上下翻转
    pub flip: (bool, bool),
    /// 锁定的元素不能动、不能改，解锁才行
    pub locked: bool,
    /// 形状里的文字和边框不同色时的文字颜色（导入的图表会用到）
    pub text_color: Option<Color>,
    /// 便签的创建日期，写成 2026-11-11 这样；评论的还带时间（2026-11-11 14:02）。没有时是空的
    pub date: String,
    /// 评论下面的回复，按先后
    pub replies: Vec<Reply>,
    /// 评论已经处理完了。处理完的评论平时不显示
    pub resolved: bool,
    /// 评论贴在哪个元素上、贴在它的什么位置。那个元素动了评论跟着走；None 是固定在画布上
    pub on: Option<Bind>,
    pub kept: Option<Arc<Kept>>,
}

/// customData 里记形状样子用的键
const FORM: &str = "plumeShape";
/// 圆柱顶上那个椭圆的半高：占宽度的比例，最多占高度的比例
const CYLINDER_CAP: (f32, f32) = (0.1, 0.16);
/// 六边形、平行四边形的斜边往里收多少：占高度的比例，最多占宽度的比例
const SLANT: (f32, f32) = (0.3, 0.2);
/// 圆柱顶上、底下的弧线用折线近似时分几段
const CAP_STEPS: usize = 24;

/// 基本形状之外的样子。记在 customData 里：别的程序打开时看到的是基本形状，不会丢东西。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Form {
    /// 数据库圆柱（矩形）
    Cylinder,
    /// 六边形（矩形）
    Hexagon,
    /// 平行四边形，表示输入输出（矩形）
    Slanted,
    /// 两层边线：细胞、细胞核、线粒体这类有膜的区室（矩形、椭圆）
    Walled,
    /// 横着的一段磷脂双分子层：上下两排头、中间是尾（矩形）
    Membrane,
}

impl Form {
    pub const ALL: [Self; 5] = [Self::Cylinder, Self::Hexagon, Self::Slanted, Self::Walled, Self::Membrane];

    pub fn name(self) -> &'static str {
        match self {
            Self::Cylinder => "cylinder",
            Self::Hexagon => "hexagon",
            Self::Slanted => "slanted",
            Self::Walled => "walled",
            Self::Membrane => "membrane",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|form| form.name() == name)
    }
}

impl Element {
    /// customData 里别的工具或 Plume 自己记的一项
    pub fn custom(&self, key: &str) -> Option<&Value> {
        self.kept.as_ref()?.own.get("customData")?.get(key)
    }

    /// 改 customData 里的一项，None 是去掉
    pub fn set_custom(&mut self, key: &str, value: Option<Value>) {
        if value.is_none() && self.custom(key).is_none() {
            return;
        }
        let own = &mut Arc::make_mut(self.kept.get_or_insert_default()).own;
        let data = own.entry("customData").or_insert_with(|| Value::Object(Map::new()));
        if !data.is_object() {
            *data = Value::Object(Map::new());
        }
        if let Some(data) = data.as_object_mut() {
            match value {
                Some(value) => data.insert(key.into(), value),
                None => data.remove(key),
            };
            if data.is_empty() {
                own.remove("customData");
            }
        }
        // 没剩下东西就和从来没有过一样，不然撤销时会多出一步
        if self.kept.as_deref() == Some(&Kept::default()) {
            self.kept = None;
        }
    }

    /// 基本形状之外的样子，没有时是 None
    pub fn form(&self) -> Option<Form> {
        let form = Form::parse(self.custom(FORM)?.as_str()?)?;
        match self.kind {
            Kind::Rectangle => Some(form),
            Kind::Ellipse if form == Form::Walled => Some(form),
            _ => None,
        }
    }

    /// 圆柱顶上椭圆的半高；六边形、平行四边形斜边收进去的宽度。别的形状是 0
    pub fn form_inset(&self) -> f32 {
        let part = |(ratio, limit): (f32, f32), size: f32, other: f32| (size * ratio).min(other * limit);
        match self.form() {
            Some(Form::Cylinder) => part(CYLINDER_CAP, self.width, self.height),
            Some(Form::Hexagon | Form::Slanted) => part(SLANT, self.height, self.width),
            _ => 0.,
        }
    }

    pub fn set_form(&mut self, form: Option<Form>) {
        self.set_custom(FORM, form.map(|form| form.name().into()));
    }

    /// 画框边线的颜色。描边还是默认的黑色时用不抢眼的灰色。
    pub fn frame_color(&self) -> Color {
        if self.style.stroke == Color::BLACK { FRAME_COLOR } else { self.style.stroke }
    }

    pub fn frame_label_color(&self) -> Color {
        if self.style.stroke == Color::BLACK { FRAME_LABEL_COLOR } else { self.style.stroke }
    }

    pub fn new(kind: Kind, id: String, seed: u32, style: Style, origin: Vec2) -> Self {
        Self {
            id,
            kind,
            x: origin.x,
            y: origin.y,
            width: 0.,
            height: 0.,
            angle: 0.,
            style,
            seed,
            points: if kind.has_points() { vec![Vec2::default()] } else { Vec::new() },
            start_head: None,
            end_head: (kind == Kind::Arrow).then_some(Head::Arrow),
            text: String::new(),
            frame: None,
            groups: Vec::new(),
            start_bind: None,
            end_bind: None,
            fixed: Vec::new(),
            label_at: LABEL_MIDDLE,
            picture: None,
            crop: None,
            flip: (false, false),
            locked: false,
            text_color: None,
            date: String::new(),
            replies: Vec::new(),
            resolved: false,
            on: None,
            kept: None,
        }
    }

    /// 评论指着的位置：标记的左下角。
    pub fn tip(&self) -> Vec2 {
        vec2(self.x, self.y + self.height)
    }

    /// 没有旋转时的外接框。
    pub fn bounds(&self) -> Rect {
        let origin = vec2(self.x, self.y);
        if self.kind.has_points()
            && let Some(rect) = Rect::around(self.points.iter().map(|point| origin + *point))
        {
            return rect;
        }
        Rect {
            x: self.x,
            y: self.y,
            w: self.width,
            h: self.height,
        }
    }

    pub fn center(&self) -> Vec2 {
        self.bounds().center()
    }

    /// 旋转之后在画布上占的范围。
    pub fn aabb(&self) -> Rect {
        let bounds = self.bounds();
        if self.angle == 0. {
            return bounds;
        }
        let center = bounds.center();
        let corners = bounds.corners().map(|corner| corner.rotated_around(center, self.angle));
        Rect::around(corners).unwrap_or(bounds)
    }

    /// 把画布上的点转到元素没有旋转时的坐标系。
    pub fn unrotate(&self, point: Vec2) -> Vec2 {
        point.rotated_around(self.center(), -self.angle)
    }

    pub fn translate(&mut self, delta: Vec2) {
        self.x += delta.x;
        self.y += delta.y;
    }

    /// 线条和笔迹的宽高由点决定。
    pub fn refresh_size(&mut self) {
        if self.kind.has_points() {
            let bounds = self.bounds();
            self.width = bounds.w;
            self.height = bounds.h;
        }
    }

    pub fn corner_radius(&self) -> f32 {
        if matches!(self.form(), Some(Form::Cylinder | Form::Hexagon | Form::Slanted | Form::Membrane)) {
            return 0.;
        }
        match self.kind {
            Kind::Rectangle if self.style.round => (self.width.min(self.height) * ROUND_RATIO).min(ROUND_LIMIT),
            // 菱形按边长算：从顶点沿着边往回退这么远
            Kind::Diamond if self.style.round => {
                (self.width.hypot(self.height) / 2. * ROUND_RATIO).min(ROUND_LIMIT)
            }
            Kind::Frame => FRAME_RADIUS,
            _ => 0.,
        }
    }

    /// ratio 对应的画布坐标，算上旋转。(0.5, 0) 是上边的中点。
    pub fn point_at(&self, ratio: Vec2) -> Vec2 {
        let bounds = self.bounds();
        vec2(bounds.x + bounds.w * ratio.x, bounds.y + bounds.h * ratio.y).rotated_around(bounds.center(), self.angle)
    }

    /// point_at 的反过程，结果限制在外接框内。
    pub fn ratio_of(&self, point: Vec2) -> Vec2 {
        let bounds = self.bounds();
        let local = self.unrotate(point);
        let part = |value: f32, start: f32, extent: f32| {
            if extent > 0. { ((value - start) / extent).clamp(0., 1.) } else { 0.5 }
        };
        vec2(part(local.x, bounds.x, bounds.w), part(local.y, bounds.y, bounds.h))
    }

    /// 连线优先吸附的四个点：各边的中点。
    pub fn anchors(&self) -> [Vec2; 4] {
        // 平行四边形左右两边的中点在外接框里面
        let side = if self.form() == Some(Form::Slanted) { self.form_inset() / 2. / self.width.max(MIN_SIZE) } else { 0. };
        [vec2(0.5, 0.), vec2(1. - side, 0.5), vec2(0.5, 1.), vec2(side, 0.5)].map(|ratio| self.point_at(ratio))
    }

    /// 轮廓上离 point 最近的点（画布坐标）。
    pub fn nearest_on_outline(&self, point: Vec2) -> Vec2 {
        let origin = vec2(self.x, self.y);
        let local = self.unrotate(point) - origin;
        let outline = self.outline();
        let mut best = (f32::MAX, local);
        for (a, b) in outline.iter().zip(outline.iter().cycle().skip(1)) {
            let candidate = closest_on_segment(local, *a, *b);
            let distance = (candidate - local).length();
            if distance < best.0 {
                best = (distance, candidate);
            }
        }
        (best.1 + origin).rotated_around(self.center(), self.angle)
    }

    /// 矩形和菱形的顶点，相对元素左上角。
    pub fn vertices(&self) -> Vec<Vec2> {
        let (w, h) = (self.width, self.height);
        let inset = self.form_inset();
        match self.kind {
            _ if self.form() == Some(Form::Hexagon) => {
                vec![vec2(inset, 0.), vec2(w - inset, 0.), vec2(w, h / 2.), vec2(w - inset, h), vec2(inset, h), vec2(0., h / 2.)]
            }
            _ if self.form() == Some(Form::Slanted) => vec![vec2(inset, 0.), vec2(w, 0.), vec2(w - inset, h), vec2(0., h)],
            Kind::Diamond => vec![vec2(w / 2., 0.), vec2(w, h / 2.), vec2(w / 2., h), vec2(0., h / 2.)],
            _ => vec![vec2(0., 0.), vec2(w, 0.), vec2(w, h), vec2(0., h)],
        }
    }

    /// 是不是首尾相接、围成一圈的线条：和形状一样可以填颜色。
    pub fn is_loop(&self) -> bool {
        self.kind == Kind::Line
            && !self.is_elbow()
            && self.points.len() > 2
            && (self.points[self.points.len() - 1] - self.points[0]).length() <= LOOP_REACH
    }

    /// 有没有可以填颜色的内部。
    pub fn is_fillable(&self) -> bool {
        self.kind.is_fillable() || self.is_loop()
    }

    /// 形状的轮廓，相对元素左上角；围成一圈的线条是线走过的点。用于填充和命中判断，圆角和椭圆用折线近似。
    pub fn outline(&self) -> Vec<Vec2> {
        if self.is_loop() {
            return self.trace();
        }
        if self.kind == Kind::Ellipse {
            let radius = vec2(self.width / 2., self.height / 2.);
            return (0..ELLIPSE_STEPS)
                .map(|step| {
                    let angle = step as f32 / ELLIPSE_STEPS as f32 * TAU;
                    vec2(radius.x + radius.x * angle.cos(), radius.y + radius.y * angle.sin())
                })
                .collect();
        }
        if self.form() == Some(Form::Cylinder) {
            // 顶上的半个椭圆从左到右，底下的从右到左
            let (w, h, cap) = (self.width, self.height, self.form_inset());
            let arc = |start: f32, middle: f32| {
                (0..=CAP_STEPS).map(move |step| {
                    let angle = start + step as f32 / CAP_STEPS as f32 * PI;
                    vec2(w / 2. + w / 2. * angle.cos(), middle + cap * angle.sin())
                })
            };
            return arc(PI, cap).chain(arc(0., h - cap)).collect();
        }
        let vertices = self.vertices();
        let radius = self.corner_radius();
        if radius <= 0. {
            return vertices;
        }
        let mut outline = Vec::new();
        for corner in rounded_corners(&vertices, radius) {
            for step in 0..=ROUND_STEPS {
                outline.push(corner.at(step as f32 / ROUND_STEPS as f32, self.kind == Kind::Diamond));
            }
        }
        outline
    }

    /// point 是画布坐标，tolerance 是能点中线条的距离。
    pub fn hit(&self, point: Vec2, tolerance: f32) -> bool {
        let bounds = self.bounds();
        let reach = tolerance + self.style.stroke_width / 2.;
        let local = self.unrotate(point);
        if self.kind == Kind::Frame && self.label_area().contains(local) {
            return true;
        }
        if !bounds.expanded(reach).contains(local) {
            return false;
        }
        let relative = local - vec2(self.x, self.y);
        match self.kind {
            Kind::Text | Kind::Sticky | Kind::Image | Kind::Comment => true,
            Kind::Frame => {
                // 只有边框和上方的名称能点中，框里面留给里面的元素
                let inner = bounds.expanded(-reach);
                inner.w <= 0. || inner.h <= 0. || !inner.contains(local)
            }
            Kind::Line | Kind::Arrow | Kind::Draw => {
                if self.points.len() == 1 {
                    return (relative - self.points[0]).length() <= reach;
                }
                if self.style.background.is_some() && self.is_loop() && inside_polygon(relative, &self.outline()) {
                    return true;
                }
                self.trace().windows(2).any(|pair| distance_to_segment(relative, pair[0], pair[1]) <= reach)
            }
            _ => {
                let outline = self.outline();
                let solid = self.style.background.is_some() || !self.text.is_empty();
                if solid && inside_polygon(relative, &outline) {
                    return true;
                }
                let closed = outline.iter().zip(outline.iter().cycle().skip(1));
                closed.into_iter().any(|(a, b)| distance_to_segment(relative, *a, *b) <= reach)
            }
        }
    }

    /// point 在不在元素围起来的那块地方里，不管里面有没有填颜色。
    pub fn encloses(&self, point: Vec2) -> bool {
        let local = self.unrotate(point);
        if !self.bounds().contains(local) {
            return false;
        }
        !(self.kind.is_shape() || self.is_loop()) || inside_polygon(local - vec2(self.x, self.y), &self.outline())
    }

    /// 套索用来判断元素在不在圈里的几个点（画布坐标）：线条和笔迹取线上的点，其他取四个角和中心。
    pub fn probes(&self) -> Vec<Vec2> {
        let center = self.center();
        let points: Vec<Vec2> = if self.kind.has_points() && self.points.len() > 1 {
            let origin = vec2(self.x, self.y);
            let trace = self.trace();
            let step = trace.len().div_ceil(LASSO_SAMPLES);
            trace.into_iter().step_by(step).map(|point| origin + point).collect()
        } else {
            let mut corners = self.bounds().corners().to_vec();
            corners.push(center);
            corners
        };
        points.into_iter().map(|point| point.rotated_around(center, self.angle)).collect()
    }

    /// 画框名称占的位置，在框的上方。
    pub fn label_area(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y - FRAME_LABEL_HEIGHT,
            w: self.width,
            h: FRAME_LABEL_HEIGHT,
        }
    }

    /// 把元素放进 target。线条和笔迹按比例移动每个点，flip 表示拖过了对边。
    pub fn fit(&mut self, target: Rect, flip_x: bool, flip_y: bool) {
        let bounds = self.bounds();
        if self.kind.has_points() {
            let scale = |value: f32, start: f32, extent: f32, flip: bool, to: f32, to_extent: f32| {
                let ratio = if extent > 0. { (value - start) / extent } else { 0.5 };
                to + if flip { 1. - ratio } else { ratio } * to_extent
            };
            let origin = vec2(self.x, self.y);
            let moved: Vec<Vec2> = self
                .points
                .iter()
                .map(|point| {
                    let point = origin + *point;
                    vec2(
                        scale(point.x, bounds.x, bounds.w, flip_x, target.x, target.w),
                        scale(point.y, bounds.y, bounds.h, flip_y, target.y, target.h),
                    )
                })
                .collect();
            self.set_absolute_points(&moved);
            return;
        }
        if self.kind == Kind::Text && bounds.h > 0. {
            self.style.font_size = (self.style.font_size * target.h / bounds.h).max(MIN_SIZE);
        }
        (self.x, self.y, self.width, self.height) = (target.x, target.y, target.w, target.h);
    }

    /// 用画布坐标的点替换 points，第一个点成为元素原点。
    pub fn set_absolute_points(&mut self, points: &[Vec2]) {
        let Some(first) = points.first().copied() else {
            return;
        };
        (self.x, self.y) = (first.x, first.y);
        self.points = points.iter().map(|point| *point - first).collect();
        self.refresh_size();
    }

    pub fn absolute_points(&self) -> Vec<Vec2> {
        let origin = vec2(self.x, self.y);
        self.points.iter().map(|point| origin + *point).collect()
    }

    /// 是不是画成曲线的连线。
    pub fn is_curve(&self) -> bool {
        self.kind.is_linear() && self.style.arrow == ArrowKind::Curve && self.points.len() > 2
    }

    /// 是不是折线连线。
    pub fn is_elbow(&self) -> bool {
        self.kind.is_linear() && self.style.arrow == ArrowKind::Elbow
    }

    /// 线条实际经过的点（相对元素原点）：曲线取样成折线，其他就是 points。
    pub fn trace(&self) -> Vec<Vec2> {
        if !self.is_curve() {
            return self.points.clone();
        }
        let mut trace = vec![self.points[0]];
        for index in 0..self.points.len() - 1 {
            let [from, first, second, to] = curve_segment(&self.points, index);
            for step in 1..=CURVE_STEPS {
                let t = step as f32 / CURVE_STEPS as f32;
                let (a, b, c) = (from.lerp(first, t), first.lerp(second, t), second.lerp(to, t));
                trace.push(a.lerp(b, t).lerp(b.lerp(c, t), t));
            }
        }
        trace
    }

    /// 连线上文字的中心（相对元素原点）：沿着线走到 label_at 的地方，平时是一半。
    pub fn label_center(&self) -> Vec2 {
        let trace = self.trace();
        let total: f32 = trace.windows(2).map(|pair| (pair[1] - pair[0]).length()).sum();
        let mut left = total * self.label_at.clamp(0., 1.);
        for pair in trace.windows(2) {
            let length = (pair[1] - pair[0]).length();
            if length > 0. && length >= left {
                return pair[0].lerp(pair[1], left / length);
            }
            left -= length;
        }
        trace.last().copied().unwrap_or_default()
    }

    /// 让文字的中心落在线上离 target（画布坐标）最近的地方。
    pub fn put_label_near(&mut self, target: Vec2) {
        let (trace, target) = (self.trace(), target - vec2(self.x, self.y));
        let mut passed = 0.;
        let mut best = (f32::MAX, 0.);
        for pair in trace.windows(2) {
            let step = pair[1] - pair[0];
            let length = step.length();
            if length <= 0. {
                continue;
            }
            let to = target - pair[0];
            let part = ((to.x * step.x + to.y * step.y) / (length * length)).clamp(0., 1.);
            let away = (pair[0].lerp(pair[1], part) - target).length();
            if away < best.0 {
                best = (away, passed + length * part);
            }
            passed += length;
        }
        self.label_at = if passed > 0. { best.1 / passed } else { LABEL_MIDDLE };
    }

    /// 连线的两端挪到新的位置（画布坐标）。曲线中间的控制点跟着转和伸缩，弯的样子不变。
    pub fn move_ends(&mut self, start: Vec2, end: Vec2) {
        let mut points = self.absolute_points();
        let last = points.len() - 1;
        if last == 0 {
            return;
        }
        let (old_start, old_end) = (points[0], points[last]);
        if self.is_curve() {
            let (before, after) = (old_end - old_start, end - start);
            let (old_length, new_length) = (before.length(), after.length());
            if old_length > 0. && new_length > 0. {
                let turn = after.y.atan2(after.x) - before.y.atan2(before.x);
                for point in &mut points[1..last] {
                    *point = start + ((*point - old_start) * (new_length / old_length)).rotated(turn);
                }
            }
        }
        (points[0], points[last]) = (start, end);
        self.set_absolute_points(&points);
    }

    /// 曲线刚画出来时中间那个控制点的位置：在两端连线的中点旁边鼓出去一点。
    pub fn bend(&mut self) {
        let points = self.absolute_points();
        let (start, end) = (points[0], points[points.len() - 1]);
        let along = end - start;
        let middle = start.lerp(end, 0.5) + vec2(along.y, -along.x) * CURVE_BULGE;
        self.set_absolute_points(&[start, middle, end]);
    }

    /// 把旋转算进点的位置，之后可以直接拖端点。
    pub fn bake_rotation(&mut self) {
        if self.angle == 0. || !self.kind.has_points() {
            return;
        }
        let center = self.center();
        let rotated: Vec<Vec2> = self
            .absolute_points()
            .into_iter()
            .map(|point| point.rotated_around(center, self.angle))
            .collect();
        self.angle = 0.;
        // 转过的折线不再横平竖直，手动调过的段也就作废了
        self.fixed.clear();
        self.set_absolute_points(&rotated);
    }

    /// 决定画出来的形状的全部内容，不含位置和角度：移动和旋转时不用重新生成路径。
    /// 起点、终点是一条顶着形状的横杠（⊣）时，那里的边框朝哪边（长度为 1，指向形状外面）。
    /// 横杠挨着边框就看不出来了，画的时候要离开一点。
    pub fn bars_at_shapes(&self) -> [Option<Vec2>; 2] {
        // 连在外接框的边上时就是那条边的朝向，连在椭圆、菱形的斜边上时取从中心往外的方向
        const ON_SIDE: f32 = 0.49;
        [(self.start_head, &self.start_bind), (self.end_head, &self.end_bind)].map(|(head, bind)| {
            let from_center = bind.as_ref().filter(|_| head == Some(Head::Bar))?.ratio - vec2(0.5, 0.5);
            let side = if from_center.x.abs() > ON_SIDE {
                vec2(from_center.x, 0.)
            } else if from_center.y.abs() > ON_SIDE {
                vec2(0., from_center.y)
            } else {
                from_center
            };
            Some(side * (1. / side.length().max(f32::EPSILON)))
        })
    }

    pub fn hash_shape(&self, state: &mut impl Hasher) {
        self.kind.hash(state);
        self.seed.hash(state);
        for value in [self.width, self.height, self.style.stroke_width, self.style.font_size, self.label_at] {
            value.to_bits().hash(state);
        }
        let style = &self.style;
        (style.stroke, style.background, style.fill, style.stroke_style).hash(state);
        (style.roughness, style.round, self.start_head, self.end_head).hash(state);
        for side in self.bars_at_shapes() {
            side.map(|side| (side.x.to_bits(), side.y.to_bits())).hash(state);
        }
        (style.font, style.arrow, self.text_color, &self.date, self.form()).hash(state);
        (style.align, style.vertical_align, self.flip).hash(state);
        for value in self.crop.iter().flat_map(|crop| [crop.x, crop.y, crop.w, crop.h]) {
            value.to_bits().hash(state);
        }
        for point in &self.points {
            (point.x.to_bits(), point.y.to_bits()).hash(state);
        }
        self.text.hash(state);
        (&self.replies, self.resolved).hash(state);
        self.picture.as_ref().map(|picture| &picture.id).hash(state);
    }

    pub fn hash_all(&self, state: &mut impl Hasher) {
        self.id.hash(state);
        self.hash_shape(state);
        for value in [self.x, self.y, self.angle] {
            value.to_bits().hash(state);
        }
        self.style.opacity.hash(state);
        // 画出来一样，但固定的段、编组、锁定不同也要存
        (&self.fixed, self.locked).hash(state);
        if let Some(on) = &self.on {
            (&on.id, on.ratio.x.to_bits(), on.ratio.y.to_bits()).hash(state);
        }
        self.groups.hash(state);
    }
}

/// 穿过 points 的平滑曲线（Catmull-Rom 样条）第 index 段的四个贝塞尔控制点。
pub fn curve_segment(points: &[Vec2], index: usize) -> [Vec2; 4] {
    let at = |index: isize| points[index.clamp(0, points.len() as isize - 1) as usize];
    let index = index as isize;
    let (before, from, to, after) = (at(index - 1), at(index), at(index + 1), at(index + 2));
    [from, from + (to - before) * (1. / 6.), to - (after - from) * (1. / 6.), to]
}

#[derive(Clone, Copy)]
pub struct Corner {
    pub enter: Vec2,
    pub vertex: Vec2,
    pub leave: Vec2,
}

impl Corner {
    /// 不拐弯的一点，或者直角。
    pub fn sharp(point: Vec2) -> Self {
        Self { enter: point, vertex: point, leave: point }
    }

    pub fn moved(self, offset: Vec2) -> Self {
        Self { enter: self.enter + offset, vertex: self.vertex + offset, leave: self.leave + offset }
    }

    /// 圆角上的点，t 从 0 到 1。菱形的圆角是两个控制点都压在顶点上的三次曲线（pointed），角比二次曲线尖。
    fn at(self, t: f32, pointed: bool) -> Vec2 {
        if pointed {
            let rest = 1. - t;
            return self.enter * rest.powi(3) + self.vertex * (3. * rest * t) + self.leave * t.powi(3);
        }
        self.enter.lerp(self.vertex, t).lerp(self.vertex.lerp(self.leave, t), t)
    }
}

/// 每个顶点处圆角的起点和终点，圆角最多占相邻边的一半。
pub fn rounded_corners(vertices: &[Vec2], radius: f32) -> Vec<Corner> {
    let count = vertices.len();
    (0..count)
        .map(|index| {
            let vertex = vertices[index];
            let toward = |other: Vec2| {
                let edge = other - vertex;
                let length = edge.length();
                if length <= 0. {
                    return vertex;
                }
                vertex + edge * (radius.min(length / 2.) / length)
            };
            Corner {
                enter: toward(vertices[(index + count - 1) % count]),
                vertex,
                leave: toward(vertices[(index + 1) % count]),
            }
        })
        .collect()
}

pub fn closest_on_segment(point: Vec2, a: Vec2, b: Vec2) -> Vec2 {
    let edge = b - a;
    let length_squared = edge.x * edge.x + edge.y * edge.y;
    if length_squared <= 0. {
        return a;
    }
    let offset = point - a;
    let t = ((offset.x * edge.x + offset.y * edge.y) / length_squared).clamp(0., 1.);
    a.lerp(b, t)
}

pub fn distance_to_segment(point: Vec2, a: Vec2, b: Vec2) -> f32 {
    (point - closest_on_segment(point, a, b)).length()
}

pub fn inside_polygon(point: Vec2, polygon: &[Vec2]) -> bool {
    let mut inside = false;
    let closed = polygon.iter().zip(polygon.iter().cycle().skip(1));
    for (a, b) in closed {
        if (a.y > point.y) != (b.y > point.y) && point.x < a.x + (point.y - a.y) / (b.y - a.y) * (b.x - a.x) {
            inside = !inside;
        }
    }
    inside
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Handle {
    /// 横向和纵向各自拖哪条边：-1 左或上，1 右或下，0 不动
    Resize(i8, i8),
    Rotate,
    /// 连线直接拖端点，曲线还能拖中间的控制点
    Point(usize),
    /// 折线第几段中间的圆点，拖它平移这一段；后面是这段是不是横的
    Segment(usize, bool),
    /// 直线和曲线第几段中间的圆点，拖它在这里加一个拐点
    Insert(usize),
}

/// 选中一个元素时的手柄位置（画布坐标）。zoom 用来让手柄离元素的屏幕距离不变。
#[cfg(test)]
pub fn handles(element: &Element, zoom: f32) -> Vec<(Handle, Vec2)> {
    handles_beside(element, zoom, None)
}

/// 同 handles。label 是连线上的字占的地方：段中间的圆点落在字上时，沿着这段挪到字的旁边。
pub fn handles_beside(element: &Element, zoom: f32, label: Option<Rect>) -> Vec<(Handle, Vec2)> {
    // 评论标记大小固定，只能移动；锁定的什么都不能动
    if element.kind == Kind::Comment || element.locked {
        return Vec::new();
    }
    let last = element.points.len().saturating_sub(1);
    if element.kind.is_linear() && last >= 1 {
        let center = element.center();
        let points = element.absolute_points();
        let elbow = element.is_elbow();
        let place = |point: Vec2| point.rotated_around(center, element.angle);
        // 折线中间的拐点是算出来的，只有两端能拖；端点排在前面，和段上的圆点挨得近时先拖端点
        let mut handles: Vec<(Handle, Vec2)> = points
            .iter()
            .enumerate()
            .filter(|(index, _)| !elbow || *index == 0 || *index == last)
            .map(|(index, point)| (Handle::Point(index), place(*point)))
            .collect();
        // 每段中间一个圆点：折线拖它平移这一段，直线和曲线拖它在这里加一个拐点
        if elbow && element.angle != 0. {
            return handles;
        }
        for index in 0..last {
            let (from, to) = (points[index], points[index + 1]);
            // 太短的段放不下圆点，会和端点、拐角挤在一起
            if (to - from).length() * zoom < SEGMENT_HANDLE_ROOM {
                continue;
            }
            let curve = element.is_curve().then(|| curve_segment(&points, index));
            let at = |t: f32| match curve {
                Some([start, first, second, end]) => {
                    let (a, b, c) = (start.lerp(first, t), first.lerp(second, t), second.lerp(end, t));
                    a.lerp(b, t).lerp(b.lerp(c, t), t)
                }
                None => from.lerp(to, t),
            };
            let mut t = 0.5;
            // 落在连线上的字上时，沿着这段往两边找第一个在字外面的地方；整段都被字盖住就不放
            if let Some(area) = label.map(|label| label.expanded(LABEL_HANDLE_GAP / zoom)).filter(|area| area.contains(at(0.5))) {
                let found = (1..=HANDLE_SEARCH_STEPS).find_map(|step| {
                    let offset = step as f32 / (2 * HANDLE_SEARCH_STEPS) as f32;
                    [0.5 - offset, 0.5 + offset].into_iter().find(|t| !area.contains(at(*t)))
                });
                match found {
                    Some(found) => t = found,
                    None => continue,
                }
            }
            let handle = if elbow {
                let along = to - from;
                Handle::Segment(index, along.y.abs() <= along.x.abs())
            } else {
                Handle::Insert(index)
            };
            handles.push((handle, place(at(t))));
        }
        return handles;
    }
    let frame = element.bounds().expanded(SELECTION_PADDING / zoom);
    let center = frame.center();
    let place = |x: f32, y: f32| vec2(x, y).rotated_around(center, element.angle);
    let mut handles = Vec::new();
    for vertical in [-1i8, 0, 1] {
        for horizontal in [-1i8, 0, 1] {
            // 文字只能按比例缩放，不给边上的手柄
            let side = horizontal == 0 || vertical == 0;
            if (horizontal, vertical) == (0, 0) || (side && element.kind == Kind::Text) {
                continue;
            }
            let x = frame.x + frame.w * (horizontal + 1) as f32 / 2.;
            let y = frame.y + frame.h * (vertical + 1) as f32 / 2.;
            handles.push((Handle::Resize(horizontal, vertical), place(x, y)));
        }
    }
    // 画框不能旋转，里面的元素没法跟着转
    if element.kind != Kind::Frame {
        handles.push((Handle::Rotate, place(center.x, frame.y - ROTATE_HANDLE_DISTANCE / zoom)));
    }
    handles
}

/// 拖动缩放手柄后的元素。对边（或对角）保持不动，旋转过的元素也一样。
pub fn resized(original: &Element, horizontal: i8, vertical: i8, pointer: Vec2, keep_ratio: bool) -> Element {
    let bounds = original.bounds();
    let (hx, hy) = (horizontal as f32, vertical as f32);
    let anchor = bounds.center() + vec2(-hx * bounds.w / 2., -hy * bounds.h / 2.).rotated(original.angle);
    let reach = (pointer - anchor).rotated(-original.angle);
    let mut width = if horizontal != 0 { reach.x * hx } else { bounds.w };
    let mut height = if vertical != 0 { reach.y * hy } else { bounds.h };
    if (keep_ratio || original.kind == Kind::Text) && bounds.w > 0. && bounds.h > 0. {
        let ratio = bounds.w / bounds.h;
        if horizontal != 0 && vertical != 0 {
            let scale = (width / bounds.w).abs().max((height / bounds.h).abs());
            width = scale * bounds.w * sign(width);
            height = scale * bounds.h * sign(height);
        } else if horizontal != 0 {
            height = width.abs() / ratio;
        } else {
            width = height.abs() * ratio;
        }
    }
    let keep_size = |value: f32| sign(value) * value.abs().max(MIN_SIZE);
    let (width, height) = (keep_size(width), keep_size(height));
    let center = anchor + vec2(hx * width / 2., hy * height / 2.).rotated(original.angle);
    let target = Rect {
        x: center.x - width.abs() / 2.,
        y: center.y - height.abs() / 2.,
        w: width.abs(),
        h: height.abs(),
    };
    let mut element = original.clone();
    element.fit(target, width < 0., height < 0.);
    element
}

fn sign(value: f32) -> f32 {
    if value < 0. { -1. } else { 1. }
}

/// 拖动旋转手柄时的角度，手柄在正上方时是 0。snap 时按 15 度一档。
pub fn rotation_toward(center: Vec2, pointer: Vec2, snap: bool) -> f32 {
    let offset = pointer - center;
    let angle = (offset.y.atan2(offset.x) + FRAC_PI_2).rem_euclid(TAU);
    if snap { (angle / ROTATE_SNAP).round() * ROTATE_SNAP % TAU } else { angle }
}

/// 把 to 吸附到从 from 出发、15 度一档的方向上，长度不变。
pub fn snap_direction(from: Vec2, to: Vec2) -> Vec2 {
    let offset = to - from;
    let angle = (offset.y.atan2(offset.x) / ROTATE_SNAP).round() * ROTATE_SNAP;
    from + vec2(angle.cos(), angle.sin()) * offset.length()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn element(kind: Kind, x: f32, y: f32, w: f32, h: f32) -> Element {
        let mut element = Element::new(kind, format!("{kind:?}-{x}-{y}"), 7, Style::default(), vec2(x, y));
        if kind.has_points() {
            element.points.push(vec2(w, h));
            element.refresh_size();
        } else {
            (element.width, element.height) = (w, h);
        }
        element
    }

    fn close(a: Vec2, b: Vec2) -> bool {
        (a - b).length() < 0.01
    }

    #[test]
    fn colors_parse_in_every_hex_form() {
        assert_eq!(Color::parse("#1e1e1e"), Some(Color::BLACK));
        assert_eq!(Color::parse("#fff"), Some(Color::WHITE));
        assert_eq!(Color::parse("#ffc9c980"), Some(Color(0xff, 0xc9, 0xc9)));
        assert_eq!(Color::parse("transparent"), None);
        assert_eq!(Color::parse("#12"), None);
        assert_eq!(Color(0x1e, 0x71, 0xc2).hex(), "#1e71c2");
    }

    #[test]
    fn line_bounds_follow_the_points() {
        let line = element(Kind::Line, 100., 100., -40., 30.);
        assert_eq!(line.bounds(), Rect { x: 60., y: 100., w: 40., h: 30. });
        assert_eq!((line.width, line.height), (40., 30.));
    }

    #[test]
    fn outline_only_is_hit_near_the_border() {
        let rect = element(Kind::Rectangle, 0., 0., 100., 60.);
        assert!(rect.hit(vec2(1., 30.), 4.));
        assert!(!rect.hit(vec2(50., 30.), 4.));
        assert!(!rect.hit(vec2(120., 30.), 4.));
    }

    #[test]
    fn words_go_to_the_nearest_place_on_the_line() {
        let mut arrow = element(Kind::Arrow, 10., 20., 0., 0.);
        arrow.points = vec![vec2(0., 0.), vec2(100., 0.), vec2(100., 300.)];
        assert_eq!(arrow.label_center(), vec2(100., 100.));
        arrow.put_label_near(vec2(60., 25.));
        assert_eq!(arrow.label_at, 0.125);
        assert_eq!(arrow.label_center(), vec2(50., 0.));
        arrow.put_label_near(vec2(500., 900.));
        assert_eq!(arrow.label_center(), vec2(100., 300.));
    }

    #[test]
    fn encloses_looks_at_the_inside_even_without_a_fill() {
        let rect = element(Kind::Rectangle, 0., 0., 100., 60.);
        assert!(rect.encloses(vec2(50., 30.)) && !rect.encloses(vec2(120., 30.)));
        let ellipse = element(Kind::Ellipse, 0., 0., 100., 60.);
        assert!(ellipse.encloses(vec2(50., 30.)) && !ellipse.encloses(vec2(3., 3.)));
        let mut turned = element(Kind::Rectangle, 0., 0., 200., 20.);
        turned.angle = FRAC_PI_2;
        assert!(turned.encloses(vec2(100., 90.)) && !turned.encloses(vec2(10., 10.)));
        assert!(element(Kind::Frame, 0., 0., 100., 60.).encloses(vec2(50., 30.)));
    }

    #[test]
    fn probes_follow_lines_and_cover_shapes() {
        let rect = element(Kind::Rectangle, 0., 0., 100., 60.);
        assert_eq!(rect.probes().len(), 5);
        assert!(rect.probes().contains(&vec2(50., 30.)));
        let mut draw = element(Kind::Draw, 10., 10., 1., 1.);
        draw.points = (0..200).map(|step| vec2(step as f32, 0.)).collect();
        let probes = draw.probes();
        assert!(probes.len() <= LASSO_SAMPLES && probes.len() > LASSO_SAMPLES / 2);
        assert_eq!(probes[0], vec2(10., 10.));
    }

    #[test]
    fn comments_are_hit_as_a_whole_and_have_no_handles() {
        let comment = element(Kind::Comment, 0., 0., COMMENT_SIZE, COMMENT_SIZE);
        assert!(comment.hit(vec2(14., 14.), 2.) && !comment.hit(vec2(60., 14.), 2.));
        assert!(handles(&comment, 1.).is_empty());
        let mut locked = element(Kind::Rectangle, 0., 0., 10., 10.);
        locked.locked = true;
        assert!(handles(&locked, 1.).is_empty());
    }

    #[test]
    fn font_text_color_and_date_change_what_is_drawn() {
        let key = |element: &Element| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            element.hash_all(&mut hasher);
            hasher.finish()
        };
        let mut note = element(Kind::Sticky, 0., 0., 200., 200.);
        note.text = "abc".into();
        let plain = key(&note);
        let mut changed = note.clone();
        changed.style.font = Font::Normal;
        assert_ne!(key(&changed), plain);
        changed = note.clone();
        changed.text_color = Some(Color::WHITE);
        assert_ne!(key(&changed), plain);
        note.date = "2026-11-11".into();
        assert_ne!(key(&note), plain);
    }

    #[test]
    fn filled_shape_is_hit_inside() {
        let mut ellipse = element(Kind::Ellipse, 0., 0., 100., 60.);
        ellipse.style.background = Some(Color::WHITE);
        assert!(ellipse.hit(vec2(50., 30.), 4.));
        // 外接框的角落不在椭圆里
        assert!(!ellipse.hit(vec2(3., 3.), 1.));
    }

    #[test]
    fn rotated_shape_is_hit_where_it_is_drawn() {
        let mut rect = element(Kind::Rectangle, 0., 0., 200., 20.);
        rect.style.background = Some(Color::WHITE);
        rect.angle = FRAC_PI_2;
        assert!(rect.hit(vec2(100., 90.), 2.));
        assert!(!rect.hit(vec2(10., 10.), 2.));
        let aabb = rect.aabb();
        assert!((aabb.w - 20.).abs() < 0.01 && (aabb.h - 200.).abs() < 0.01);
    }

    #[test]
    fn lines_are_hit_along_the_segment() {
        let line = element(Kind::Arrow, 0., 0., 100., 100.);
        assert!(line.hit(vec2(50., 52.), 4.));
        assert!(!line.hit(vec2(80., 20.), 4.));
    }

    #[test]
    fn text_is_hit_anywhere_in_its_box() {
        let text = element(Kind::Text, 0., 0., 80., 25.);
        assert!(text.hit(vec2(40., 12.), 0.));
    }

    #[test]
    fn special_shapes_survive_as_custom_data_and_keep_their_outline_in_the_box() {
        for form in Form::ALL {
            assert_eq!(Form::parse(form.name()), Some(form));
            let mut shape = element(Kind::Rectangle, 10., 20., 200., 100.);
            shape.set_form(Some(form));
            assert_eq!(shape.form(), Some(form));
            let bounds = Rect { x: 0., y: 0., w: 200., h: 100. }.expanded(0.01);
            assert!(shape.outline().iter().all(|point| bounds.contains(*point)), "{form:?}");
            for anchor in shape.anchors() {
                assert!((shape.nearest_on_outline(anchor) - anchor).length() < 0.6, "{form:?}");
            }
            // 换回普通形状时不留东西；别的工具写的不动
            shape.set_custom("other", Some(1.into()));
            shape.set_form(None);
            assert_eq!((shape.form(), shape.custom("other")), (None, Some(&1.into())));
            shape.set_custom("other", None);
            assert!(shape.kept.is_none());
        }
    }

    #[test]
    fn rounded_outline_stays_inside_the_box() {
        let rect = element(Kind::Rectangle, 0., 0., 100., 60.);
        let outline = rect.outline();
        assert!(outline.len() > 4);
        assert!(outline.iter().all(|point| Rect { x: 0., y: 0., w: 100., h: 60. }.expanded(0.01).contains(*point)));
        assert!(!outline.iter().any(|point| close(*point, vec2(0., 0.))));
    }

    #[test]
    fn corner_handle_keeps_the_opposite_corner() {
        let rect = element(Kind::Rectangle, 10., 10., 100., 50.);
        let bigger = resized(&rect, 1, 1, vec2(210., 110.), false);
        assert_eq!(bigger.bounds(), Rect { x: 10., y: 10., w: 200., h: 100. });
        let narrower = resized(&rect, -1, 0, vec2(60., 0.), false);
        assert_eq!(narrower.bounds(), Rect { x: 60., y: 10., w: 50., h: 50. });
    }

    #[test]
    fn dragging_past_the_anchor_flips() {
        let rect = element(Kind::Rectangle, 10., 10., 100., 50.);
        let flipped = resized(&rect, 1, 0, vec2(-40., 0.), false);
        assert_eq!(flipped.bounds(), Rect { x: -40., y: 10., w: 50., h: 50. });
        let line = element(Kind::Line, 0., 0., 100., 50.);
        let mirrored = resized(&line, 1, 0, vec2(-100., 0.), false);
        assert!(close(mirrored.absolute_points()[1], vec2(-100., 50.)));
    }

    #[test]
    fn keep_ratio_scales_both_sides() {
        let rect = element(Kind::Rectangle, 0., 0., 100., 50.);
        let scaled = resized(&rect, 1, 1, vec2(200., 60.), true);
        assert_eq!(scaled.bounds(), Rect { x: 0., y: 0., w: 200., h: 100. });
    }

    #[test]
    fn resizing_a_rotated_shape_keeps_the_anchor_on_screen() {
        let mut rect = element(Kind::Rectangle, 0., 0., 100., 50.);
        rect.angle = 0.6;
        let anchor = |element: &Element| vec2(element.x, element.y).rotated_around(element.center(), element.angle);
        let before = anchor(&rect);
        let after = resized(&rect, 1, 1, vec2(180., 160.), false);
        assert!(close(before, anchor(&after)));
        assert_ne!(after.width, rect.width);
    }

    #[test]
    fn text_resize_changes_the_font_size() {
        let text = element(Kind::Text, 0., 0., 80., 25.);
        let bigger = resized(&text, 1, 1, vec2(160., 50.), false);
        assert_eq!(bigger.style.font_size, 40.);
        assert!(!handles(&text, 1.).iter().any(|(handle, _)| *handle == Handle::Resize(0, 1)));
    }

    #[test]
    fn lines_have_endpoint_handles_and_a_dot_to_add_a_bend() {
        let line = element(Kind::Line, 10., 10., 50., 0.);
        let found = handles(&line, 1.);
        assert_eq!(found, vec![(Handle::Point(0), vec2(10., 10.)), (Handle::Point(1), vec2(60., 10.)), (Handle::Insert(0), vec2(35., 10.))]);
        // 太短的线放不下中间的圆点
        assert_eq!(handles(&element(Kind::Line, 10., 10., 20., 0.), 1.).len(), 2);
        // 多点的直线每个拐点都能拖，没有缩放框
        let mut bent = element(Kind::Line, 0., 0., 100., 100.);
        bent.points = vec![vec2(0., 0.), vec2(100., 0.), vec2(100., 100.)];
        let kinds: Vec<Handle> = handles(&bent, 1.).into_iter().map(|(handle, _)| handle).collect();
        assert_eq!(kinds, vec![Handle::Point(0), Handle::Point(1), Handle::Point(2), Handle::Insert(0), Handle::Insert(1)]);
        assert_eq!(handles(&element(Kind::Rectangle, 0., 0., 10., 10.), 1.).len(), 9);
    }

    #[test]
    fn baking_rotation_keeps_the_line_in_place() {
        let mut line = element(Kind::Line, 0., 0., 100., 0.);
        line.angle = FRAC_PI_2;
        line.bake_rotation();
        assert_eq!(line.angle, 0.);
        let points = line.absolute_points();
        assert!(close(points[0], vec2(50., -50.)) && close(points[1], vec2(50., 50.)));
    }

    #[test]
    fn rotation_handle_starts_at_zero_and_snaps() {
        assert!(rotation_toward(vec2(0., 0.), vec2(0., -10.), false).abs() < 0.001);
        assert!((rotation_toward(vec2(0., 0.), vec2(10., 0.), false) - FRAC_PI_2).abs() < 0.001);
        let snapped = rotation_toward(vec2(0., 0.), vec2(10., 1.), true);
        assert!((snapped - FRAC_PI_2).abs() < 0.001);
    }

    #[test]
    fn direction_snaps_to_fifteen_degrees() {
        assert!(close(snap_direction(vec2(0., 0.), vec2(100., 5.)), vec2(100.125, 0.)));
    }

    #[test]
    fn moving_does_not_change_the_shape_hash() {
        use std::collections::hash_map::DefaultHasher;
        let hash = |element: &Element| {
            let mut hasher = DefaultHasher::new();
            element.hash_shape(&mut hasher);
            hasher.finish()
        };
        let rect = element(Kind::Rectangle, 0., 0., 100., 50.);
        let mut moved = rect.clone();
        moved.translate(vec2(30., 40.));
        assert_eq!(hash(&rect), hash(&moved));
        moved.width = 120.;
        assert_ne!(hash(&rect), hash(&moved));
    }
}
