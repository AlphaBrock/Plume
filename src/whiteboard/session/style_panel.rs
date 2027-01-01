//! 样式面板和它弹出的调色板、端点弹层：按选中的元素列出能改的颜色、线型、字体等。

use gpui_kit::base::slider::{Slider, SliderIndicator, SliderThumb, SliderTrack};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Div, ElementId, Hsla, SharedString, Stateful, Window, div, prelude::*, px,
    relative, rgb, rgba, svg, transparent_black, white,
};

use crate::ui::i18n::Locale;
use crate::ui::motion::{self, PopoverDirection};
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{
    Align, ArrowKind, Color, FillStyle, Font, Form, Head, Kind, StrokeStyle,
};
use crate::whiteboard::figure::check::{DOUBLE_COLUMN, IEEE_DOUBLE, MIN_POINTS, SINGLE_COLUMN};
use crate::whiteboard::interaction::editor::{Arrange, Editor, Order, Printed, Subject, Tool, shared_of, shared_style};
use crate::whiteboard::platform;
use crate::whiteboard::render::View;

use super::WhiteboardSession;
use super::palette::{
    BACKGROUNDS, CELL_COLUMNS, CELLS, Cell, ColorTarget, HUES, STROKES, hue_of, rgb_color,
};
use super::previews;

/// 面板离顶部和底部的距离
const PANEL_TOP: f32 = 64.;
const PANEL_BOTTOM: f32 = 64.;
/// 面板内边距：边框另占 1
const PANEL_INSET: (f32, f32) = (15., 15.);
/// 标题单独一行，写在选项上面：这行的高度，和选项之间的缝
const LABEL_HEIGHT: f32 = 16.;
const LABEL_GAP: f32 = 6.;
/// 面板里能点的东西都是一样大的方框，图标画在框里；一行最多五个，每一行都对着同样的列
const BOX_SIZE: f32 = 32.;
const BOX_GAP: f32 = 8.;
const BOX_COLUMNS: usize = 5;
const BOX_RADIUS: f32 = 8.;
/// 放选项的宽度：正好五个方框，面板就这么宽
const OPTIONS_WIDTH: f32 = BOX_SIZE * BOX_COLUMNS as f32 + BOX_GAP * (BOX_COLUMNS as f32 - 1.);
/// 一项和下一项之间的留白，比标题和自己的选项之间宽，不画分隔线也分得开
const ROW_GAP: f32 = 12.;
/// 方框里的预览图。图形四周留了一圈空，画出来和图标一样大
const PREVIEW_SIZE: f32 = 20.;

/// 常用颜色和最后那块当前的颜色一样大，点开当前的是色板
const SWATCH_SIZE: f32 = 24.;
const SWATCH_GAP: f32 = 8.;
/// 色块的圆角占边长的多少，和透明格子的 SVG 一致
const SWATCH_ROUNDING: f32 = 6. / 22.;
/// 选中的色块外面那圈强调色：粗细、和色块之间的缝
const RING: f32 = 1.5;

const CELL_SIZE: f32 = 28.;
const CELL_GAP: f32 = 8.;
/// 端点弹层一行四个，正好四行
const HEAD_COLUMNS: usize = 4;

/// 方框里的图标
const ICON_SIZE: f32 = 18.;
const DISABLED_OPACITY: f32 = 0.35;
const OPACITY_NUMBER_WIDTH: f32 = 28.;
/// 透明度滑块：轨道的粗细，圆钮的直径
const SLIDER_TRACK: f32 = 4.;
const SLIDER_THUMB: f32 = 14.;

/// 下面几组颜色都是浅色、深色界面各一个
const INK: (u32, u32) = (0x1f2328, 0xe6e6ea);
const LABEL_INK: (u32, u32) = (0x5f6670, 0xa3a7af);
/// 方框平时的底色、悬停时的底色；滑块的轨道和悬停时的一样
pub(super) const BOX: (u32, u32) = (0xf3f4f7, 0x33363b);
pub(super) const BOX_HOVER: (u32, u32) = (0xe4e8ed, 0x42464d);
pub(super) const SELECTED: (u32, u32) = (0xdcebfa, 0x23415f);
const SELECTED_INK: (u32, u32) = (0x004a8f, 0xd3e7ff);
const CHECKER_BASE: (u32, u32) = (0xffffff, 0x3b3e44);
const CHECKER_INK: (u32, u32) = (0xdfe2e7, 0x2b2d31);
const SLIDER_RIM: (u32, u32) = (0xc9ced6, 0x6b7078);
/// 分隔线和色块的细边，带透明度
const HAIRLINE: (u32, u32) = (0x0f172a14, 0xffffff17);

/// 面板从左边滑出来的距离
const PANEL_SLIDE: f32 = 8.;

/// 属性面板显示什么。面板退场时选中的东西已经没了，照最后一次的画。
#[derive(Clone)]
pub(super) enum PanelState {
    /// 油漆桶的颜色和填充方式
    Bucket(Option<Color>, FillStyle),
    Style(Box<StyleState>),
}

/// 每一节：外层 None 是不显示这一节，里层 None 是选中的几个元素不一样。
#[derive(Clone)]
pub(super) struct StyleState {
    stroke: Option<Option<Color>>,
    background: Option<Option<Option<Color>>>,
    fill: Option<Option<FillStyle>>,
    width: Option<Option<f32>>,
    line: Option<Option<StrokeStyle>>,
    rough: Option<Option<u8>>,
    /// 只有线条，没有图形：风格的预览画成一笔线而不是一个框
    only_lines: bool,
    round: Option<Option<bool>>,
    arrow: Option<Option<ArrowKind>>,
    /// 起点和终点的样子
    heads: [Option<Option<Head>>; 2],
    font: Option<Option<Font>>,
    font_size: Option<Option<f32>>,
    /// 选中的全是画框时，它们的印刷宽度
    printed: Option<Printed>,
    /// 选中的字都在定了印刷宽度的画框里时，印出来多少磅
    points: Option<Option<f32>>,
    align: Option<Option<Align>>,
    /// 选中的全是形状时可以换成另一种
    shape: Option<Option<(Kind, Option<Form>)>>,
    /// 有没有能调的东西；选中的全锁着时没有
    adjustable: bool,
    /// 选中了元素时有最下面的操作按钮
    actions: Option<ActionState>,
}

/// 最下面的操作按钮现在能做什么。
#[derive(Clone, Copy)]
struct ActionState {
    can_group: bool,
    can_ungroup: bool,
    can_paste_style: bool,
    /// 能分成几块来对齐、分布
    blocks: usize,
}

/// 面板旁边打开着的弹层。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum StylePopover {
    Colors(ColorTarget),
    /// 端点样子，`true` 是终点
    Heads(bool),
}

impl StylePopover {
    /// 换成另一个弹层时重新弹一次
    fn epoch(self) -> u64 {
        match self {
            Self::Colors(target) => target as u64,
            Self::Heads(end) => 8 + end as u64,
        }
    }
}

/// 面板的外观：界面配色、语言、深浅。
#[derive(Clone, Copy)]
pub(super) struct Look {
    pub pal: Palette,
    pub locale: Locale,
    pub dark: bool,
}

impl Look {
    pub fn text(self, key: &'static str) -> &'static str {
        self.locale.text(key)
    }

    pub fn pick(self, (light, dark): (u32, u32)) -> Hsla {
        rgb(if self.dark { dark } else { light }).into()
    }

    pub fn ink(self, selected: bool) -> Hsla {
        self.pick(if selected { SELECTED_INK } else { INK })
    }

    fn hairline(self) -> Hsla {
        rgba(if self.dark { HAIRLINE.1 } else { HAIRLINE.0 }).into()
    }
}

/// 面板连边框一共多宽
const PANEL_WIDTH: f32 = OPTIONS_WIDTH + (PANEL_INSET.0 + 1.) * 2.;

/// 方框的底色：平时的、悬停时的。
type TileFill = (Hsla, Hsla);

/// 方框里画什么。
#[derive(Clone, Copy)]
enum Face {
    Preview(&'static str),
    Icon(&'static str),
    Letters(&'static str),
    /// 界面字体写的 Aa
    PlainSample,
}

impl Face {
    fn draw(self, ink: Hsla) -> AnyElement {
        match self {
            Self::Preview(path) => preview(path, ink),
            Self::Icon(path) => Icon::default().path(path).size(px(ICON_SIZE)).text_color(ink).into_any_element(),
            Self::Letters(text) => div().text_size(px(15.)).text_color(ink).child(text).into_any_element(),
            Self::PlainSample => {
                div().font_family(platform::TEXT_FONT).text_size(px(14.)).text_color(ink).child("Aa").into_any_element()
            }
        }
    }
}

fn preview(path: impl Into<SharedString>, ink: Hsla) -> AnyElement {
    svg().path(path).size(px(PREVIEW_SIZE)).flex_none().text_color(ink).into_any_element()
}

pub(super) fn to_hsla(color: Color) -> Hsla {
    rgb(((color.0 as u32) << 16) | ((color.1 as u32) << 8) | color.2 as u32).into()
}

fn head_name(head: Option<Head>, look: Look) -> &'static str {
    match head {
        None => look.text("wb_head_none"),
        Some(Head::Arrow) => look.text("wb_head_arrow"),
        Some(Head::Bar) => look.text("wb_head_bar"),
        Some(Head::Triangle) => look.text("wb_head_triangle"),
        Some(Head::TriangleOutline) => look.text("wb_head_triangle_outline"),
        Some(Head::Circle) => look.text("wb_head_circle"),
        Some(Head::CircleOutline) => look.text("wb_head_circle_outline"),
        Some(Head::Diamond) => look.text("wb_head_diamond"),
        Some(Head::DiamondOutline) => look.text("wb_head_diamond_outline"),
        Some(Head::One) => look.text("wb_head_one"),
        Some(Head::Many) => look.text("wb_head_many"),
        Some(Head::OneOrMany) => look.text("wb_head_one_or_many"),
        Some(Head::ExactlyOne) => look.text("wb_head_exactly_one"),
        Some(Head::ZeroOrOne) => look.text("wb_head_zero_or_one"),
        Some(Head::ZeroOrMany) => look.text("wb_head_zero_or_many"),
    }
}

fn head_side(end: bool, look: Look) -> &'static str {
    if end { look.text("wb_head_end") } else { look.text("wb_head_start") }
}

fn label(title: impl Into<SharedString>, look: Look) -> Div {
    div()
        .h(px(LABEL_HEIGHT))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_size(px(12.))
        .text_color(look.pick(LABEL_INK))
        .child(title.into())
}

/// 面板里的一项：标题在上，选项在下。
fn labelled(title: impl Into<SharedString>, options: impl IntoElement, look: Look) -> AnyElement {
    v_flex().flex_none().gap(px(LABEL_GAP)).child(label(title, look)).child(options).into_any_element()
}

/// 方框从左往右排，一行放不下就换行。
fn boxes(tiles: Vec<AnyElement>) -> Div {
    h_flex().w(px(OPTIONS_WIDTH)).flex_none().flex_wrap().gap(px(BOX_GAP)).children(tiles)
}

/// 色块：透明画成灰白格子；显示成画布上实际的颜色，深色模式下和画出来的一致；不一致时画一条斜杠。
fn color_block(color: Option<Option<Color>>, size: f32, look: Look) -> Div {
    let view = View {
        camera: Default::default(),
        scale: 1.,
        dark: look.dark,
        bgra: false,
    };
    let mark = |path: &'static str, ink: Hsla| svg().path(path).absolute().top_0().left_0().size_full().text_color(ink);
    let block = div().relative().size(px(size)).flex_none().rounded(px(size * SWATCH_ROUNDING));
    let block = match color {
        Some(Some(color)) => block.bg(to_hsla(view.color(color))),
        Some(None) => block.bg(look.pick(CHECKER_BASE)).child(mark(previews::CHECKER, look.pick(CHECKER_INK))),
        None => block.child(mark(previews::MIXED, look.pick(LABEL_INK))),
    };
    // 细边盖在最上面，浅色的色块在浅色面板上也看得出边界
    block.child(
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .rounded(px(size * SWATCH_ROUNDING))
            .border_1()
            .border_color(look.hairline()),
    )
}

/// 选中的色块外面套一圈强调色，中间留一条缝，色块本身不变小。
fn ring(size: f32, look: Look) -> Div {
    let outset = RING * 2.;
    div()
        .absolute()
        .top(px(-outset))
        .left(px(-outset))
        .size(px(size + outset * 2.))
        .rounded(px(size * SWATCH_ROUNDING + outset))
        .border(px(RING))
        .border_color(look.pal.accent)
}

impl WhiteboardSession {
    // ---- 选项按钮 ----

    /// 面板里的一个方框，名称放在提示里。
    fn tile(
        id: impl Into<ElementId>,
        content: AnyElement,
        tip: impl Into<SharedString>,
        (idle, hover): TileFill,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let tip: SharedString = tip.into();
        div()
            .id(id)
            .size(px(BOX_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(BOX_RADIUS))
            .bg(idle)
            .hover(move |style| style.bg(hover))
            .cursor_pointer()
            .child(content)
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                action(this, window, cx);
                this.after(cx);
            }))
            .into_any_element()
    }

    /// 一行选项。选中的底色是单独一块，换选项时用弹簧滑过去；current 是 None（几个元素不一样）时没有这块。
    #[allow(clippy::too_many_arguments)]
    fn options<T: Copy + PartialEq + 'static, const N: usize>(
        name: &'static str,
        title: impl Into<SharedString>,
        current: Option<T>,
        options: [(T, Face, &'static str); N],
        look: Look,
        set: fn(&mut Editor, T),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let slot = options.iter().position(|(value, ..)| current == Some(*value));
        let lens = slot.map(|slot| {
            let pitch = motion::lens_pitch(BOX_SIZE, BOX_GAP, window);
            let x = motion::spring_px((name, N), slot as f32 * pitch, motion::LENS_SPRING, window, cx);
            motion::offset(
                // 冲过头也不出这一行
                x.clamp(0., (N as f32 - 1.) * pitch),
                0.,
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(BOX_SIZE))
                    .rounded(px(BOX_RADIUS))
                    .bg(look.pick(SELECTED)),
            )
        });
        let clear = transparent_black();
        let tiles: Vec<AnyElement> = options
            .into_iter()
            .enumerate()
            .map(|(index, (value, face, tip))| {
                let selected = slot == Some(index);
                let hover = if selected { clear } else { look.pick(BOX_HOVER) };
                let content = face.draw(look.ink(selected));
                Self::tile((name, index), content, tip, (clear, hover), cx, move |this, _, _| {
                    set(&mut this.editor, value)
                })
            })
            .collect();
        // 三层：方框的底色、滑动的选中底色、图标
        let grounds = (0..N).map(|_| div().size(px(BOX_SIZE)).flex_none().rounded(px(BOX_RADIUS)).bg(look.pick(BOX)));
        let ground = h_flex().absolute().top_0().left_0().gap(px(BOX_GAP)).children(grounds);
        let row = h_flex().relative().gap(px(BOX_GAP)).child(ground).children(lens).children(tiles);
        labelled(title, row, look)
    }

    fn fill_options(
        current: Option<FillStyle>,
        look: Look,
        set: fn(&mut Editor, FillStyle),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = [
            (FillStyle::Hachure, Face::Preview("board/fill-hachure.svg"), look.text("wb_hachure")),
            (FillStyle::CrossHatch, Face::Preview("board/fill-cross.svg"), look.text("wb_cross_hatch")),
            (FillStyle::Solid, Face::Preview("board/fill-solid.svg"), look.text("wb_solid")),
        ];
        Self::options("wb-fill", look.text("wb_fill"), current, options, look, set, window, cx)
    }

    // ---- 颜色 ----

    fn swatch(
        id: (&'static str, usize),
        color: Option<Color>,
        selected: bool,
        size: f32,
        look: Look,
        target: ColorTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        color_block(Some(color), size, look)
            .id(id)
            .when(selected, |swatch| swatch.child(ring(size, look)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.act(window, cx, |editor| target.set(editor, color))))
            .into_any_element()
    }

    /// 一排常用颜色，隔一条线，最后一块是当前的颜色，点开是色板。
    fn color_row(
        &self,
        target: ColorTarget,
        title: &'static str,
        current: Option<Option<Color>>,
        quick: &[Option<Color>],
        look: Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = target.name();
        let open = self.picker == Some(target);
        let tip = look.text("wb_pick_color");
        let quick_colors: Vec<AnyElement> = quick
            .iter()
            .enumerate()
            .map(|(index, color)| Self::swatch((name, index), *color, current == Some(*color), SWATCH_SIZE, look, target, cx))
            .collect();
        let button = color_block(current, SWATCH_SIZE, look)
            .id((name, quick.len()))
            .when(open, |button| button.child(ring(SWATCH_SIZE, look)))
            .cursor_pointer()
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.picker = if open { None } else { Some(target) };
                this.heads_picker = None;
                cx.notify();
            }));
        let row = h_flex()
            .w(px(OPTIONS_WIDTH))
            .items_center()
            .justify_between()
            .child(h_flex().gap(px(SWATCH_GAP)).children(quick_colors))
            .child(div().w(px(1.)).h(px(16.)).flex_none().bg(look.hairline()))
            .child(button);
        labelled(title, row, look)
    }

    /// 面板旁边的弹层，顶上和面板对齐。
    fn side_popover(id: &'static str, look: Look, cx: &mut Context<Self>) -> Stateful<Div> {
        theme::floating_panel(cx)
            .id(id)
            .absolute()
            .left(px(12. + PANEL_WIDTH + 8.))
            .top(px(PANEL_TOP))
            .px(px(PANEL_INSET.0))
            .py(px(PANEL_INSET.1))
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(12.))
            .text_color(look.pick(LABEL_INK))
    }

    /// 色板：画布上用过的自定义颜色、一格格的色系、选中色系的深浅，最后可以直接输入色号。
    fn color_picker(&self, target: ColorTarget, look: Look, cx: &mut Context<Self>) -> Stateful<Div> {
        let current = target.get(&self.editor);
        let hue = current.flatten().and_then(hue_of);
        let cells = || h_flex().gap(px(CELL_GAP));
        let mut sections: Vec<AnyElement> = Vec::new();

        let custom = target.custom_colors(&self.editor);
        if !custom.is_empty() {
            let swatches: Vec<AnyElement> = custom
                .into_iter()
                .enumerate()
                .map(|(index, color)| {
                    let color = Some(color);
                    Self::swatch(("wb-custom", index), color, current == Some(color), CELL_SIZE, look, target, cx)
                })
                .collect();
            sections.push(look.text("wb_custom_colors").into_any_element());
            sections.push(cells().children(swatches).into_any_element());
        }

        let mut rows = Vec::new();
        for (row, line) in CELLS.chunks(CELL_COLUMNS).enumerate() {
            let mut swatches = Vec::new();
            for (column, cell) in line.iter().enumerate() {
                let (color, selected) = match *cell {
                    // 描边没有透明这一说
                    Cell::Transparent if target == ColorTarget::Stroke => continue,
                    Cell::Transparent => (None, current == Some(None)),
                    Cell::Plain(color) => (Some(color), current == Some(Some(color))),
                    // 已经在这个色系里时显示现在的颜色，再点一下不换深浅
                    Cell::Hue(index) if hue == Some(index) => (current.flatten(), true),
                    Cell::Hue(index) => (Some(rgb_color(HUES[index][target.shade()])), false),
                };
                let id = ("wb-palette", row * CELL_COLUMNS + column);
                swatches.push(Self::swatch(id, color, selected, CELL_SIZE, look, target, cx));
            }
            rows.push(cells().children(swatches));
        }
        sections.push(look.text("wb_palette").into_any_element());
        sections.push(v_flex().gap(px(CELL_GAP)).children(rows).into_any_element());

        sections.push(look.text("wb_shades").into_any_element());
        sections.push(match hue {
            Some(index) => {
                let swatches: Vec<AnyElement> = HUES[index]
                    .iter()
                    .enumerate()
                    .map(|(shade, value)| {
                        let color = Some(rgb_color(*value));
                        Self::swatch(("wb-shade", shade), color, current == Some(color), CELL_SIZE, look, target, cx)
                    })
                    .collect();
                cells().children(swatches).into_any_element()
            }
            None => h_flex().h(px(CELL_SIZE)).items_center().child(look.text("wb_no_shades")).into_any_element(),
        });

        sections.push(look.text("wb_hex_color").into_any_element());
        sections.push(
            text_field::input(&self.hex_input)
                .small()
                .focus_bordered(false)
                .prefix(div().child("#"))
                .into_any_element(),
        );
        let columns = CELL_COLUMNS as f32;
        Self::side_popover("wb-color-picker", look, cx)
            .w(px(CELL_SIZE * columns + CELL_GAP * (columns - 1.) + (PANEL_INSET.0 + 1.) * 2.))
            .children(sections)
    }

    // ---- 端点 ----

    /// 起点和终点各一个按钮：画着现在的样子，点一下在旁边弹出可选的样子。
    fn heads_row(&self, heads: [Option<Option<Head>>; 2], look: Look, cx: &mut Context<Self>) -> AnyElement {
        let buttons: Vec<AnyElement> = heads
            .into_iter()
            .enumerate()
            .map(|(index, head)| {
                let end = index == 1;
                let open = self.heads_picker == Some(end);
                let side = head_side(end, look);
                let (content, tip) = match head {
                    Some(head) => {
                        (preview(previews::head(head, end), look.ink(open)), format!("{side}：{}", head_name(head, look)))
                    }
                    None => {
                        let mark = svg().path(previews::MIXED).size(px(ICON_SIZE)).text_color(look.pick(LABEL_INK));
                        (mark.into_any_element(), side.to_string())
                    }
                };
                let fill = match open {
                    true => (look.pick(SELECTED), look.pick(SELECTED)),
                    false => (look.pick(BOX), look.pick(BOX_HOVER)),
                };
                Self::tile(("wb-head-end", index), content, tip, fill, cx, move |this, _, _| {
                    this.heads_picker = if open { None } else { Some(end) };
                    this.picker = None;
                })
            })
            .collect();
        labelled(look.text("wb_arrowheads"), boxes(buttons), look)
    }

    /// 选端点样子的弹层，位置和色板一样在面板右边。
    fn heads_popover(&self, end: bool, look: Look, cx: &mut Context<Self>) -> Stateful<Div> {
        let current = self.editor.shown_head(end);
        let options = std::iter::once(None).chain(Head::ALL.into_iter().map(Some));
        let mut tiles: Vec<AnyElement> = Vec::new();
        for (index, head) in options.enumerate() {
            let selected = current == Some(head);
            let fill = match selected {
                true => (look.pick(SELECTED), look.pick(SELECTED)),
                false => (look.pick(BOX), look.pick(BOX_HOVER)),
            };
            let content = preview(previews::head(head, end), look.ink(selected));
            tiles.push(Self::tile(("wb-head-option", index), content, head_name(head, look), fill, cx, move |this, _, _| {
                this.editor.set_head(end, head);
                this.heads_picker = None;
            }));
        }
        let mut rows = Vec::new();
        while !tiles.is_empty() {
            let line: Vec<AnyElement> = tiles.drain(..HEAD_COLUMNS.min(tiles.len())).collect();
            rows.push(h_flex().gap(px(BOX_GAP)).children(line));
        }
        Self::side_popover("wb-heads-popover", look, cx)
            .child(head_side(end, look))
            .child(v_flex().gap(px(BOX_GAP)).children(rows))
    }

    // ---- 面板 ----

    /// 浮在画布左边的面板，里面是一项项选项。
    fn panel(&self, rows: Vec<AnyElement>, cx: &mut Context<Self>) -> Stateful<Div> {
        theme::floating_panel(cx)
            .id("wb-style-panel")
            .absolute()
            .left(px(12.))
            .top(px(PANEL_TOP))
            .w(px(PANEL_WIDTH))
            .max_h(px((self.size.y - PANEL_TOP - PANEL_BOTTOM).max(120.)))
            .overflow_y_scroll()
            .track_scroll(&self.props_scroll)
            .px(px(PANEL_INSET.0))
            .py(px(PANEL_INSET.1))
            .flex()
            .flex_col()
            .gap(px(ROW_GAP))
            .children(rows)
    }

    /// 本机没装手写体时的轻提示：仍用回退字体显示，可去设置里下载。
    fn hand_font_hint(&self, look: Look, cx: &mut Context<Self>) -> AnyElement {
        let accent = look.pal.accent;
        v_flex()
            .flex_none()
            .gap(px(4.))
            .p(px(7.))
            .rounded(px(7.))
            .bg(accent.opacity(0.08))
            .border_1()
            .border_color(accent.opacity(0.22))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(look.pick(LABEL_INK))
                    .child(look.text("wb_hand_font_missing_hint")),
            )
            .child(
                div()
                    .id("wb-go-font-settings")
                    .text_size(px(11.5))
                    .text_color(accent)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finish_session(true, window, cx);
                    }))
                    .child(look.text("wb_go_download_font")),
            )
            .into_any_element()
    }

    /// 现在该显示什么样的属性面板，不该显示时是 None。
    fn panel_state(&self) -> Option<PanelState> {
        let editor = &self.editor;
        if editor.tool == Tool::Bucket {
            return Some(PanelState::Bucket(editor.bucket.0, editor.bucket.1));
        }
        let subjects = editor.subjects();
        if subjects.is_empty() && !editor.selection_locked() {
            return None;
        }
        let selecting = !editor.selected.is_empty();
        let shapes = selecting && subjects.iter().all(|subject| subject.kind.is_shape());
        let drawn = |subject: &Subject| subject.kind.is_shape() || subject.kind.is_linear();
        let lettered = |subject: &Subject| subject.lettered;
        Some(PanelState::Style(Box::new(StyleState {
            stroke: shared_style(&subjects, |subject| subject.kind != Kind::Image || subject.formula, |style| style.stroke),
            background: shared_style(&subjects, |subject| subject.fillable, |style| style.background),
            // 透明的背景上看不出填充方式
            fill: shared_style(
                &subjects,
                |subject| (subject.kind.is_shape() || subject.kind.is_linear()) && subject.fillable && subject.style.background.is_some(),
                |style| style.fill,
            ),
            width: shared_style(
                &subjects,
                |subject| subject.kind.is_shape() || subject.kind.has_points(),
                |style| style.stroke_width,
            ),
            line: shared_style(&subjects, drawn, |style| style.stroke_style),
            rough: shared_style(&subjects, drawn, |style| style.roughness),
            only_lines: !subjects.iter().any(|subject| subject.kind.is_shape()),
            round: shared_style(
                &subjects,
                |subject| matches!(subject.kind, Kind::Rectangle | Kind::Diamond),
                |style| style.round,
            ),
            arrow: shared_style(&subjects, |subject| subject.kind.is_linear(), |style| style.arrow),
            heads: [false, true].map(|end| editor.shown_head(end)),
            font: shared_style(&subjects, lettered, |style| style.font),
            font_size: shared_style(&subjects, |subject| subject.lettered || subject.formula, |style| style.font_size),
            printed: editor.printed(),
            points: editor.printed_points(),
            align: shared_of(
                &subjects,
                |subject| subject.lettered && !subject.kind.is_linear(),
                |subject| subject.style.align_in(subject.kind),
            ),
            shape: if shapes { shared_of(&subjects, |_| true, |subject| (subject.kind, subject.form)) } else { None },
            adjustable: !subjects.is_empty(),
            actions: selecting.then(|| {
                let (can_group, can_ungroup) = editor.grouping();
                ActionState { can_group, can_ungroup, can_paste_style: editor.can_paste_style(), blocks: editor.block_count() }
            }),
        })))
    }

    /// 左边的属性面板：选中元素、选了工具时滑出来，没有可调的东西时收回去。
    pub(super) fn render_style_panel(
        &mut self,
        pal: Palette,
        locale: Locale,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let current = self.panel_state();
        let presence = motion::overlay_presence("wb-panel-presence", current.is_some(), window, cx);
        if current.is_some() {
            self.panel_shown = current;
        }
        if !presence.visible() {
            self.panel_shown = None;
        }
        let look = Look { pal, locale, dark };
        let rows = match self.panel_shown.clone()? {
            // 油漆桶：要填的颜色和填充方式
            PanelState::Bucket(color, fill) => {
                let set = |editor: &mut Editor, value| editor.bucket.1 = value;
                let color_row = self.color_row(ColorTarget::Bucket, look.text("wb_background"), Some(color), &BACKGROUNDS, look, cx);
                let fill_row = color.map(|_| Self::fill_options(Some(fill), look, set, window, cx));
                std::iter::once(color_row).chain(fill_row).collect()
            }
            PanelState::Style(state) => self.style_rows(&state, look, window, cx),
        };
        let panel = Self::shielded(self.panel(rows, cx), presence.open);
        Some(presence.apply(panel, PopoverDirection::Right(PANEL_SLIDE)))
    }

    /// 面板里的一项项选项：颜色、画法、连线、文字、透明度、图层和操作。
    fn style_rows(&self, state: &StyleState, look: Look, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if let Some(stroke) = state.stroke {
            let quick = STROKES.map(Some);
            rows.push(self.color_row(ColorTarget::Stroke, look.text("wb_stroke"), stroke.map(Some), &quick, look, cx));
        }
        if let Some(background) = state.background {
            rows.push(self.color_row(ColorTarget::Background, look.text("wb_background"), background, &BACKGROUNDS, look, cx));
        }

        if let Some(shape) = state.shape {
            let options = [
                ((Kind::Rectangle, None), Face::Icon("icons/square.svg"), look.text("wb_rectangle")),
                ((Kind::Diamond, None), Face::Icon("icons/diamond.svg"), look.text("wb_diamond")),
                ((Kind::Ellipse, None), Face::Icon("icons/circle.svg"), look.text("wb_ellipse")),
                ((Kind::Rectangle, Some(Form::Cylinder)), Face::Icon("icons/cylinder.svg"), look.text("wb_cylinder")),
                ((Kind::Rectangle, Some(Form::Hexagon)), Face::Icon("icons/hexagon.svg"), look.text("wb_hexagon")),
            ];
            rows.push(Self::options("wb-shape", look.text("wb_shape"), shape, options, look, Editor::set_shape, window, cx));
            // 生物示意图常用的区域，和流程图里表示输入输出的平行四边形
            let regions = [
                ((Kind::Rectangle, Some(Form::Walled)), Face::Icon("icons/square-square.svg"), look.text("wb_walled")),
                ((Kind::Ellipse, Some(Form::Walled)), Face::Icon("icons/circle-dot.svg"), look.text("wb_walled_round")),
                ((Kind::Rectangle, Some(Form::Membrane)), Face::Icon("icons/grip-horizontal.svg"), look.text("wb_membrane")),
                ((Kind::Rectangle, Some(Form::Slanted)), Face::Icon("icons/italic.svg"), look.text("wb_slanted")),
            ];
            rows.push(Self::options("wb-region", look.text("wb_region"), shape, regions, look, Editor::set_shape, window, cx));
        }
        if let Some(fill) = state.fill {
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.fill = value);
            rows.push(Self::fill_options(fill, look, set, window, cx));
        }
        if let Some(width) = state.width {
            let options = [
                (1., Face::Preview("board/width-1.svg"), look.text("wb_thin")),
                (2., Face::Preview("board/width-2.svg"), look.text("wb_bold")),
                (4., Face::Preview("board/width-4.svg"), look.text("wb_extra_bold")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.stroke_width = value);
            rows.push(Self::options("wb-width", look.text("wb_stroke_width"), width, options, look, set, window, cx));
        }
        if let Some(line) = state.line {
            let options = [
                (StrokeStyle::Solid, Face::Preview("board/dash-solid.svg"), look.text("wb_solid_line")),
                (StrokeStyle::Dashed, Face::Preview("board/dash-dashed.svg"), look.text("wb_dashed")),
                (StrokeStyle::Dotted, Face::Preview("board/dash-dotted.svg"), look.text("wb_dotted")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.stroke_style = value);
            rows.push(Self::options("wb-line", look.text("wb_stroke_style"), line, options, look, set, window, cx));
        }
        if let Some(rough) = state.rough {
            let [neat, loose, wild] = match state.only_lines {
                true => ["board/rough-line-0.svg", "board/rough-line-1.svg", "board/rough-line-2.svg"],
                false => ["board/rough-0.svg", "board/rough-1.svg", "board/rough-2.svg"],
            };
            let options = [
                (0, Face::Preview(neat), look.text("wb_architect")),
                (1, Face::Preview(loose), look.text("wb_artist")),
                (2, Face::Preview(wild), look.text("wb_cartoonist")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.roughness = value);
            rows.push(Self::options("wb-rough", look.text("wb_sloppiness"), rough, options, look, set, window, cx));
        }
        if let Some(round) = state.round {
            let options = [
                (false, Face::Preview("board/edge-sharp.svg"), look.text("wb_sharp")),
                (true, Face::Preview("board/edge-round.svg"), look.text("wb_round")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.round = value);
            rows.push(Self::options("wb-edges", look.text("wb_edges"), round, options, look, set, window, cx));
        }

        if let Some(arrow) = state.arrow {
            let options = [
                (ArrowKind::Straight, Face::Preview("board/arrow-straight.svg"), look.text("wb_arrow_straight")),
                (ArrowKind::Curve, Face::Preview("board/arrow-curve.svg"), look.text("wb_arrow_curve")),
                (ArrowKind::Elbow, Face::Preview("board/arrow-elbow.svg"), look.text("wb_arrow_elbow")),
            ];
            rows.push(Self::options("wb-arrow", look.text("wb_arrow_type"), arrow, options, look, Editor::set_arrow, window, cx));
            rows.push(self.heads_row(state.heads, look, cx));
        }

        if let Some(font) = state.font {
            let options = [
                // 手写字体只有画布能用，这里是它的 Aa 描成的图
                (Font::Hand, Face::Preview("board/font-hand.svg"), look.text("wb_font_hand")),
                (Font::Normal, Face::PlainSample, look.text("wb_font_normal")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.font = value);
            rows.push(Self::options("wb-font-family", look.text("wb_font_family"), font, options, look, set, window, cx));
            if font == Some(Font::Hand) && !platform::is_hand_font_installed() {
                rows.push(self.hand_font_hint(look, cx));
            }
        }
        if let Some(printed) = state.printed {
            rows.push(self.print_row(printed, look, window, cx));
        }
        if let Some(points) = state.points {
            // 在定了印刷宽度的画框里：直接按印出来的磅数选
            let options = [
                (50, Face::Letters("5"), "5 pt"),
                (60, Face::Letters("6"), "6 pt"),
                (70, Face::Letters("7"), "7 pt"),
                (80, Face::Letters("8"), "8 pt"),
            ];
            let set = |editor: &mut Editor, tenths: i32| editor.set_printed_points(tenths as f32 / 10.);
            let title = match points {
                Some(points) => format!("{} · {points:.1} pt", look.text("wb_print_size")),
                None => look.text("wb_print_size").to_string(),
            };
            let tenths = points.map(|points| (points * 10.).round() as i32);
            rows.push(Self::options("wb-print-size", title, tenths, options, look, set, window, cx));
        }
        if let Some(size) = state.font_size {
            let options = [
                (16., Face::Letters("S"), look.text("wb_small")),
                (20., Face::Letters("M"), look.text("wb_medium")),
                (28., Face::Letters("L"), look.text("wb_large")),
                (36., Face::Letters("XL"), look.text("wb_extra_large")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.font_size = value);
            rows.push(Self::options("wb-font-size", look.text("wb_font_size"), size, options, look, set, window, cx));
        }

        if let Some(align) = state.align {
            let options = [
                (Align::Start, Face::Icon("icons/text-align-start.svg"), look.text("wb_text_left")),
                (Align::Center, Face::Icon("icons/text-align-center.svg"), look.text("wb_text_center")),
                (Align::End, Face::Icon("icons/text-align-end.svg"), look.text("wb_text_right")),
            ];
            rows.push(Self::options("wb-text-align", look.text("wb_text_align"), align, options, look, Editor::set_align, window, cx));
        }

        if state.adjustable {
            rows.push(self.opacity_row(look, window, cx));
        }
        match state.actions {
            Some(actions) if state.adjustable => rows.extend(Self::actions(actions, look, cx)),
            Some(_) => rows.push(Self::unlock_button(look, cx)),
            None => {}
        }
        rows
    }

    /// 透明度的滑块：细轨道加白色圆钮，比组件库自带的轻。
    fn opacity_slider(&self, look: Look, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = &self.opacity_slider;
        let focus = window.use_keyed_state("wb-opacity-focus", cx, |_, cx| cx.focus_handle()).read(cx).clone();
        let filled = relative(state.read(cx).percentage().end);
        let thumb = SliderThumb::new(state)
            .absolute()
            .left(filled)
            .ml(px(-SLIDER_THUMB / 2.))
            .top(px((SLIDER_TRACK - SLIDER_THUMB) / 2.))
            .size(px(SLIDER_THUMB))
            .rounded_full()
            .bg(white())
            .border_1()
            .border_color(look.pick(SLIDER_RIM))
            .shadow_sm();
        let bar = SliderIndicator::new(state)
            .relative()
            .w_full()
            .h(px(SLIDER_TRACK))
            .rounded_full()
            .bg(look.pick(BOX_HOVER))
            .child(div().h_full().w(filled).rounded_full().bg(look.pal.accent))
            .child(thumb);
        Slider::new(state)
            .track_focus(&focus)
            .flex_1()
            .cursor_pointer()
            .child(SliderTrack::new(state).flex().items_center().w_full().h(px(SLIDER_THUMB)).child(bar))
    }

    /// 透明度：标题右边写着数字，可以点进去改；下面是滑块。
    /// 画框的印刷宽度：常用的栏宽，或者自己填；下面写着印出来多高、最小的字多大。
    fn print_row(&self, printed: Printed, look: Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let options = [
            (None, Face::Icon("icons/ban.svg"), look.text("wb_print_none")),
            (Some(SINGLE_COLUMN), Face::Letters("89"), look.text("wb_print_single")),
            (Some(IEEE_DOUBLE), Face::Letters("182"), look.text("wb_print_ieee")),
            (Some(DOUBLE_COLUMN), Face::Letters("183"), look.text("wb_print_double")),
        ];
        let tiles = Self::options("wb-print", look.text("wb_print_width"), printed.width, options, look, Editor::set_print_width, window, cx);
        let input = text_field::input(&self.print_input).small().focus_bordered(false).suffix(div().child("mm"));
        let note = match (printed.height, printed.smallest) {
            (Some(height), Some(points)) => {
                format!("{} · {}", look.locale.format("wb_print_height", "size", &format_args!("{height:.0}")), look.locale.format("wb_print_smallest", "size", &format_args!("{points:.1}")))
            }
            (Some(height), None) => look.locale.format("wb_print_height", "size", &format_args!("{height:.0}")),
            _ => look.text("wb_print_hint").to_string(),
        };
        let small = printed.smallest.is_some_and(|points| points < MIN_POINTS);
        let note = div()
            .text_size(px(11.))
            .text_color(if small { look.pal.diff_removed } else { look.pick(LABEL_INK) })
            .child(note);
        v_flex().flex_none().w(px(OPTIONS_WIDTH)).gap(px(LABEL_GAP)).child(tiles).child(input).child(note).into_any_element()
    }

    fn opacity_row(&self, look: Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let number = div().w(px(OPACITY_NUMBER_WIDTH)).flex_none().text_color(look.ink(false)).child(
            text_field::input(&self.opacity_input)
                .small()
                .appearance(false)
                .h(px(LABEL_HEIGHT))
                .px_0()
                .text_size(px(12.))
                .text_right(),
        );
        v_flex()
            .flex_none()
            .w(px(OPTIONS_WIDTH))
            .gap(px(LABEL_GAP))
            .child(h_flex().h(px(LABEL_HEIGHT)).justify_between().child(label(look.text("wb_opacity"), look)).child(number))
            // 滑到头时圆钮会伸出去半个
            .child(h_flex().px(px(SLIDER_THUMB / 2.)).child(self.opacity_slider(look, window, cx)))
            .into_any_element()
    }

    /// 最下面几行按钮：几个元素的排列，图层顺序，复制、锁定、编组这些操作。
    fn actions(state: ActionState, look: Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let keyed = |name: &str, shortcut: &str| format!("{name} ({shortcut})");
        let mut rows = Vec::new();

        if state.blocks >= Arrange::Left.minimum() {
            let mut across = vec![
                Self::action("wb-align-left", Face::Icon("icons/align-start-vertical.svg"), keyed(look.text("wb_align_left"), "Ctrl+Shift+←"), look, cx, |editor| editor.arrange(Arrange::Left)),
                Self::action("wb-align-center-x", Face::Icon("icons/align-center-vertical.svg"), look.text("wb_align_center_x").to_string(), look, cx, |editor| editor.arrange(Arrange::CenterX)),
                Self::action("wb-align-right", Face::Icon("icons/align-end-vertical.svg"), keyed(look.text("wb_align_right"), "Ctrl+Shift+→"), look, cx, |editor| editor.arrange(Arrange::Right)),
            ];
            let mut down = vec![
                Self::action("wb-align-top", Face::Icon("icons/align-start-horizontal.svg"), keyed(look.text("wb_align_top"), "Ctrl+Shift+↑"), look, cx, |editor| editor.arrange(Arrange::Top)),
                Self::action("wb-align-center-y", Face::Icon("icons/align-center-horizontal.svg"), look.text("wb_align_center_y").to_string(), look, cx, |editor| editor.arrange(Arrange::CenterY)),
                Self::action("wb-align-bottom", Face::Icon("icons/align-end-horizontal.svg"), keyed(look.text("wb_align_bottom"), "Ctrl+Shift+↓"), look, cx, |editor| editor.arrange(Arrange::Bottom)),
            ];
            if state.blocks >= Arrange::SpreadX.minimum() {
                across.push(Self::action("wb-spread-x", Face::Icon("icons/align-horizontal-space-between.svg"), look.text("wb_spread_x").to_string(), look, cx, |editor| editor.arrange(Arrange::SpreadX)));
                down.push(Self::action("wb-spread-y", Face::Icon("icons/align-vertical-space-between.svg"), look.text("wb_spread_y").to_string(), look, cx, |editor| editor.arrange(Arrange::SpreadY)));
            }
            // 横着的一行，竖着的一行，上下对得上
            let both = v_flex().gap(px(BOX_GAP)).child(boxes(across)).child(boxes(down));
            rows.push(labelled(look.text("wb_arrange"), both, look));
        }

        let layers = vec![
            Self::action("wb-to-back", Face::Preview("board/layer-back.svg"), look.text("wb_send_to_back").to_string(), look, cx, |editor| editor.reorder(Order::Back)),
            Self::action("wb-backward", Face::Preview("board/layer-backward.svg"), look.text("wb_backward").to_string(), look, cx, |editor| editor.reorder(Order::Backward)),
            Self::action("wb-forward", Face::Preview("board/layer-forward.svg"), look.text("wb_forward").to_string(), look, cx, |editor| editor.reorder(Order::Forward)),
            Self::action("wb-to-front", Face::Preview("board/layer-front.svg"), look.text("wb_bring_to_front").to_string(), look, cx, |editor| editor.reorder(Order::Front)),
        ];
        rows.push(labelled(look.text("wb_layers"), boxes(layers), look));

        let paste = Self::action("wb-paste-style", Face::Icon("icons/paintbrush.svg"), keyed(look.text("wb_paste_style"), "Ctrl+Shift+V"), look, cx, Editor::paste_style);
        let mut actions = vec![
            Self::action("wb-duplicate", Face::Icon("icons/copy-plus.svg"), keyed(look.text("wb_duplicate"), "Ctrl+D"), look, cx, Editor::duplicate_selected),
            Self::action("wb-delete", Face::Icon("icons/trash.svg"), keyed(look.text("wb_delete"), "Delete"), look, cx, Editor::delete_selected),
            Self::action("wb-lock", Face::Icon("icons/lock.svg"), keyed(look.text("wb_lock"), "Ctrl+Shift+L"), look, cx, Editor::toggle_lock),
            Self::action("wb-copy-style", Face::Icon("icons/pipette.svg"), keyed(look.text("wb_copy_style"), "Ctrl+Shift+C"), look, cx, Editor::copy_style),
            div().when(!state.can_paste_style, |paste| paste.opacity(DISABLED_OPACITY)).child(paste).into_any_element(),
        ];
        if state.can_group {
            actions.push(Self::action("wb-group", Face::Icon("icons/group.svg"), keyed(look.text("wb_group"), "Ctrl+G"), look, cx, Editor::group_selected));
        }
        if state.can_ungroup {
            actions.push(Self::action("wb-ungroup", Face::Icon("icons/ungroup.svg"), keyed(look.text("wb_ungroup"), "Ctrl+Shift+G"), look, cx, Editor::ungroup_selected));
        }
        rows.push(labelled(look.text("wb_actions"), boxes(actions), look));
        rows
    }

    /// 点一下就做一件事的方框。
    fn action(id: &'static str, icon: Face, tip: String, look: Look, cx: &mut Context<Self>, action: fn(&mut Editor)) -> AnyElement {
        let fill = (look.pick(BOX), look.pick(BOX_HOVER));
        Self::tile(id, icon.draw(look.ink(false)), tip, fill, cx, move |this, _, _| action(&mut this.editor))
    }

    /// 选中的全锁着时，面板里只有这一个按钮。
    fn unlock_button(look: Look, cx: &mut Context<Self>) -> AnyElement {
        let button = Self::action("wb-unlock", Face::Icon("icons/lock-open.svg"), "Ctrl+Shift+L".into(), look, cx, Editor::toggle_lock);
        labelled(look.text("wb_unlock"), button, look)
    }

    /// 面板右边该打开哪个弹层。面板不在时（比如换了工具）一起不显示。
    fn style_popover(&self) -> Option<StylePopover> {
        let subjects = self.editor.subjects();
        let bucket = self.editor.tool == Tool::Bucket;
        if !bucket && subjects.is_empty() {
            return None;
        }
        if let Some(target) = self.picker {
            // 换到油漆桶以外时色板跟着面板走，目标对不上就不显示
            return ((target == ColorTarget::Bucket) == bucket).then_some(StylePopover::Colors(target));
        }
        let end = self.heads_picker?;
        subjects.iter().any(|subject| subject.kind.is_linear()).then_some(StylePopover::Heads(end))
    }

    /// 面板右边的弹层：色板或端点样子。
    pub(super) fn render_style_popover(
        &mut self,
        pal: Palette,
        locale: Locale,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let current = self.style_popover();
        self.popover_shown = current.or(self.popover_shown);
        let epoch = self.popover_shown.map_or(0, StylePopover::epoch);
        let presence =
            motion::overlay_presence_with("wb-popover-presence", current.is_some(), epoch, motion::SPRING_MENU, window, cx);
        if !presence.visible() {
            self.popover_shown = None;
        }
        let look = Look { pal, locale, dark };
        let popover = match self.popover_shown? {
            StylePopover::Colors(target) => self.color_picker(target, look, cx),
            StylePopover::Heads(end) => self.heads_popover(end, look, cx),
        };
        Some(presence.apply(Self::shielded(popover, presence.open), PopoverDirection::Right(6.)))
    }
}
