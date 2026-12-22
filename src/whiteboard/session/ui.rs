//! 白板会话悬浮界面（按原版白板逐项移植）：左上文件栏、顶部工具栏（弹簧滑动的选中块）、
//! 左下缩放与撤销栏、左侧属性面板（随选中元素类型显示的分节、调色板、端点弹层、不透明度滑块）。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Div, ElementId, Hsla, ImageSource, MouseButton, SharedString, Stateful, Window, div, img, prelude::*, px, rgb,
};

use crate::ui::i18n::Locale;
use crate::ui::motion::{self, PopoverDirection};
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{
    ArrowKind, Color, FillStyle, Font, Head, Kind, StrokeStyle, Style,
};
use crate::whiteboard::interaction::editor::{Editor, MAX_ZOOM, MIN_ZOOM, Order, Tool};
use crate::whiteboard::platform;
use crate::whiteboard::render::View;
use crate::whiteboard::render::glyphs::{self, Glyph};

use super::palette::{
    BACKGROUNDS, CELL_COLUMNS, CELLS, Cell, ColorTarget, HUES, STROKES, hue_of, rgb_color,
};
use super::{BUTTON_ZOOM, DEFAULT_FILL, WhiteboardSession};

/// 属性面板：宽度、离顶部和底部的距离
const PANEL_WIDTH: f32 = 240.;
const PANEL_TOP: f32 = 64.;
const PANEL_BOTTOM: f32 = 64.;
const SWATCH_SIZE: f32 = 26.;
/// 颜色那一排最后是打开色板的按钮：调色板图标，下面一条当前的颜色
const PALETTE_BUTTON: (f32, f32) = (32., 30.);
const PALETTE_ICON: f32 = 19.;
const PALETTE_BAR: (f32, f32) = (16., 3.);
const PICKER_WIDTH: f32 = 218.;
const CELL_SIZE: f32 = 34.;
/// 端点弹层：一行四个选项
const HEADS_POPOVER_WIDTH: f32 = 194.;
/// 属性面板里的选项是一个个方块，里面是图标
const TILE_SIZE: f32 = 36.;
const TILE_RADIUS: f32 = 8.;
const TILE_ICON: f32 = 18.;
const TILE_COLORS: (u32, u32) = (0xf1f3f7, 0x383838);
const TILE_HOVER_COLORS: (u32, u32) = (0xe4e7ee, 0x464646);
/// 图标在浅色和深色界面下的颜色
const GLYPH_INKS: (Color, Color) = (Color(0x1f, 0x23, 0x28), Color(0xe6, 0xe6, 0xea));
/// 字体选项用那种字体写出自己的名字
const FONT_TILE_WIDTH: f32 = 80.;
/// 工具栏：按钮边长、按钮间距、面板内边距。选中块按这些算位置
const TOOL_SIZE: f32 = 32.;
const TOOL_GAP: f32 = 2.;
const TOOL_INSET: f32 = 4.;
/// 右上评论按钮（内边距 4 + 按钮 32 + 4）占的宽度，顶栏右侧要让出来
const COMMENT_BUTTON_RESERVE: f32 = TOOL_SIZE + TOOL_INSET * 2.;
const OPACITY_INPUT_WIDTH: f32 = 68.;
/// 属性面板和它旁边的弹层从左边滑出来的距离
const PANEL_SLIDE: f32 = 8.;

/// 属性面板显示什么。面板退场时选中的东西已经没了，照最后一次的画。
#[derive(Clone)]
pub(super) struct PanelState {
    /// 油漆桶的颜色和填充方式；其他时候是 None
    bucket: Option<(Option<Color>, FillStyle)>,
    kinds: Vec<Kind>,
    style: Style,
    /// 连线上写了字
    labelled_line: bool,
    heads: (Option<Head>, Option<Head>),
    /// 选中了元素：有图层和操作两节；能不能编组、拆组
    grouping: Option<(bool, bool)>,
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

fn pick(dark: bool, (light, dark_color): (u32, u32)) -> Hsla {
    rgb(if dark { dark_color } else { light }).into()
}

fn to_hsla(color: Color) -> Hsla {
    rgb(((color.0 as u32) << 16) | ((color.1 as u32) << 8) | color.2 as u32).into()
}

fn head_name(head: Option<Head>, locale: Locale) -> &'static str {
    match head {
        None => locale.text("wb_head_none"),
        Some(Head::Arrow) => locale.text("wb_head_arrow"),
        Some(Head::Bar) => locale.text("wb_head_bar"),
        Some(Head::Triangle) => locale.text("wb_head_triangle"),
        Some(Head::TriangleOutline) => locale.text("wb_head_triangle_outline"),
        Some(Head::Circle) => locale.text("wb_head_circle"),
        Some(Head::CircleOutline) => locale.text("wb_head_circle_outline"),
        Some(Head::Diamond) => locale.text("wb_head_diamond"),
        Some(Head::DiamondOutline) => locale.text("wb_head_diamond_outline"),
        Some(Head::One) => locale.text("wb_head_one"),
        Some(Head::Many) => locale.text("wb_head_many"),
        Some(Head::OneOrMany) => locale.text("wb_head_one_or_many"),
        Some(Head::ExactlyOne) => locale.text("wb_head_exactly_one"),
        Some(Head::ZeroOrOne) => locale.text("wb_head_zero_or_one"),
        Some(Head::ZeroOrMany) => locale.text("wb_head_zero_or_many"),
    }
}

impl WhiteboardSession {
    /// 浮在画布上的面板挡住鼠标：点它、在它上面滚动不落到画布上。退场的面板不挡。
    pub(super) fn shielded(panel: Stateful<Div>, open: bool) -> Stateful<Div> {
        panel.when(open, |panel| {
            panel
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
        })
    }

    // ---- 按钮 ----

    /// 浮动栏上的图标按钮。点完焦点回到画布，键盘快捷键和文字输入才能继续用。
    fn icon_button(
        id: impl Into<ElementId>,
        icon: &'static str,
        tooltip: impl Into<SharedString>,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id)
            .ghost()
            .icon(Icon::default().path(icon))
            .tooltip(tooltip)
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.close_popovers();
                action(this, window, cx);
                this.after(cx);
            }))
    }

    /// 左上的文件栏：完成并保存、导入、导入 Mermaid、导出、查找、清空。
    pub(super) fn render_file_bar(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let t = |key| locale.text(key);
        theme::floating_panel(cx)
            .occlude()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(TOOL_GAP))
            .p(px(TOOL_INSET))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(Self::icon_button(
                "wb-done",
                "icons/save.svg",
                format!("{} (Ctrl+S)", t("wb_done")),
                cx,
                |this, window, cx| this.finish_session(false, window, cx),
            ))
            .child(Self::icon_button(
                "wb-open",
                "icons/folder-open.svg",
                format!("{} (Ctrl+O)", t("wb_import_file")),
                cx,
                |this, window, cx| this.import_excalidraw_file(window, cx),
            ))
            .child(
                Self::icon_button(
                    "wb-mermaid",
                    "icons/workflow.svg",
                    format!("{} (Ctrl+M)", t("wb_mermaid")),
                    cx,
                    |this, window, cx| this.open_mermaid(window, cx),
                )
                .selected(self.mermaid_open()),
            )
            .child(
                Self::icon_button(
                    "wb-export",
                    "icons/image-down.svg",
                    format!("{} (Ctrl+Shift+E)", t("wb_export_image")),
                    cx,
                    |this, window, cx| this.open_export(window, cx),
                )
                .selected(self.export_open()),
            )
            .child(
                Self::icon_button(
                    "wb-find",
                    "icons/search.svg",
                    format!("{} (Ctrl+F)", t("wb_find")),
                    cx,
                    |this, window, cx| this.toggle_find(window, cx),
                )
                .selected(self.find.open),
            )
            .child(Self::icon_button("wb-clear", "icons/trash.svg", t("wb_clear"), cx, |this, _, _| {
                this.editor.clear()
            }))
            .child(div().w(px(1.)).h(px(18.)).mx(px(2.)).bg(pal.border))
            .child(Self::icon_button(
                "wb-discard",
                "icons/x.svg",
                t("wb_discard"),
                cx,
                |this, window, cx| this.request_discard(window, cx),
            ))
            .into_any_element()
    }

    /// 顶部工具栏。选中的底色不跟着按钮走，是单独一块，换工具时用弹簧从原来那格滑过去。
    pub(super) fn render_toolbar(&self, pal: Palette, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = |key| locale.text(key);
        let tools = [
            (Tool::Select, "mouse-pointer-2", t("wb_select"), "V"),
            (Tool::Hand, "hand", t("wb_hand"), "H"),
            (Tool::Lasso, "lasso", t("wb_lasso"), "S"),
            (Tool::Create(Kind::Rectangle), "square", t("wb_rectangle"), "R"),
            (Tool::Create(Kind::Diamond), "diamond", t("wb_diamond"), "D"),
            (Tool::Create(Kind::Ellipse), "circle", t("wb_ellipse"), "O"),
            (Tool::Create(Kind::Arrow), "arrow-right", t("wb_arrow"), "A"),
            (Tool::Create(Kind::Line), "minus", t("wb_line"), "L"),
            (Tool::Create(Kind::Draw), "pencil", t("wb_draw"), "P"),
            (Tool::Create(Kind::Text), "type", t("wb_text"), "T"),
            (Tool::Create(Kind::Sticky), "sticky-note", t("wb_sticky"), "N"),
            (Tool::Create(Kind::Frame), "frame", t("wb_frame"), "F"),
            (Tool::Create(Kind::Image), "image", t("wb_image"), "I"),
            (Tool::Create(Kind::Comment), "message-square", t("wb_comment"), "C"),
            (Tool::Bucket, "paint-bucket", t("wb_bucket"), "B"),
            (Tool::Laser, "mouse-pointer-click", t("wb_laser"), "K"),
            (Tool::Eraser, "eraser", t("wb_eraser"), "E"),
        ];
        let current = self.editor.tool;
        let selected = tools.iter().position(|(tool, ..)| *tool == current);
        // 冲过头也不出面板：两头的格子停在原地
        let last = tools.len() as f32 - 1.;
        let buttons: Vec<Button> = tools
            .into_iter()
            .enumerate()
            .map(|(index, (tool, icon, label, key))| {
                let path: &'static str = match icon {
                    "mouse-pointer-2" => "icons/mouse-pointer-2.svg",
                    "hand" => "icons/hand.svg",
                    "lasso" => "icons/lasso.svg",
                    "square" => "icons/square.svg",
                    "diamond" => "icons/diamond.svg",
                    "circle" => "icons/circle.svg",
                    "arrow-right" => "icons/arrow-right.svg",
                    "minus" => "icons/minus.svg",
                    "pencil" => "icons/pencil.svg",
                    "type" => "icons/type.svg",
                    "sticky-note" => "icons/sticky-note.svg",
                    "frame" => "icons/frame.svg",
                    "image" => "icons/image.svg",
                    "message-square" => "icons/message-square.svg",
                    "paint-bucket" => "icons/paint-bucket.svg",
                    "mouse-pointer-click" => "icons/mouse-pointer-click.svg",
                    _ => "icons/eraser.svg",
                };
                Self::icon_button(("wb-tool", index), path, format!("{label} ({key})"), cx, move |this, window, cx| {
                    // 图片不是拖出来的：点了就去选文件
                    match tool {
                        Tool::Create(Kind::Image) => this.pick_insert_image(window, cx),
                        _ => this.editor.set_tool(tool),
                    }
                })
            })
            .collect();
        let pitch = motion::lens_pitch(TOOL_SIZE, TOOL_GAP, window);
        let slot = motion::spring_px(
            "wb-tool-lens",
            selected.unwrap_or(0) as f32 * pitch,
            motion::LENS_SPRING,
            window,
            cx,
        );
        let indicator = motion::offset(
            slot.clamp(0., last * pitch),
            0.,
            div()
                .absolute()
                .top_0()
                .left_0()
                .size(px(TOOL_SIZE))
                .rounded(px(6.))
                .bg(pal.popover_active_bg)
                .when(selected.is_none(), |block| block.invisible()),
        );
        // 窗口窄到放不下整排工具时，面板跟着变窄、里面横向滚动（滚轮即可），不去盖住两边的栏
        let row = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(TOOL_GAP))
            .children(buttons)
            // 叠在按钮上面：按钮悬停时的灰底不透明，放下面会把它盖住
            .child(indicator);
        theme::floating_panel(cx)
            .occlude()
            .flex()
            .flex_shrink_1()
            .min_w(px(TOOL_SIZE * 3. + TOOL_GAP * 2. + TOOL_INSET * 2.))
            .p(px(TOOL_INSET))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("wb-toolbar-scroll")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .child(row),
            )
            .into_any_element()
    }

    /// 顶部一行：左边文件栏，中间工具栏（两侧等宽，窗口够宽时正好居中）。
    /// 变窄时左边至少留住文件栏、右边至少让出评论按钮，工具栏先被挤偏、再变窄滚动，三者互不遮挡。
    pub(super) fn render_top_bars(&self, pal: Palette, locale: Locale, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .absolute()
            .top(px(12.))
            .left(px(12.))
            .right(px(12.))
            .items_center()
            .gap(px(8.))
            // 不设 min_w_0：最窄就是文件栏本身的宽度
            .child(div().flex_1().flex().child(self.render_file_bar(pal, locale, cx)))
            .child(self.render_toolbar(pal, locale, window, cx))
            .child(div().flex_1().min_w(px(COMMENT_BUTTON_RESERVE)))
            .into_any_element()
    }

    /// 左下：缩放一组、撤销重做一组。
    pub(super) fn render_view_bar(&self, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let t = |key| locale.text(key);
        let percent = format!("{}%", (self.editor.camera.zoom * 100.).round());
        let (can_undo, can_redo) = (self.editor.can_undo(), self.editor.can_redo());
        let zoom = theme::floating_panel(cx)
            .occlude()
            .flex()
            .items_center()
            .gap(px(TOOL_GAP))
            .p(px(TOOL_INSET))
            .child(
                Self::icon_button("wb-zoom-out", "icons/minus.svg", format!("{} (Ctrl+-)", t("wb_zoom_out")), cx, |this, _, cx| {
                    this.zoom_by(1. / BUTTON_ZOOM, cx)
                })
                .disabled(self.editor.camera.zoom <= MIN_ZOOM),
            )
            .child(
                Button::new("wb-zoom-reset")
                    .ghost()
                    .w(px(64.))
                    .label(percent)
                    .tooltip(format!("{} (Ctrl+0)", t("wb_reset_zoom")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.glide_change(cx, |editor, viewport| editor.zoom_to(1., viewport * 0.5));
                    })),
            )
            .child(
                Self::icon_button("wb-zoom-in", "icons/plus.svg", format!("{} (Ctrl++)", t("wb_zoom_in")), cx, |this, _, cx| {
                    this.zoom_by(BUTTON_ZOOM, cx)
                })
                .disabled(self.editor.camera.zoom >= MAX_ZOOM),
            )
            .child(Self::icon_button("wb-fit", "icons/scan.svg", format!("{} (Shift+1)", t("wb_fit")), cx, |this, _, cx| {
                this.glide_change(cx, Editor::fit)
            }));
        let history = theme::floating_panel(cx)
            .occlude()
            .flex()
            .items_center()
            .gap(px(TOOL_GAP))
            .p(px(TOOL_INSET))
            .child(
                Self::icon_button("wb-undo", "icons/undo-2.svg", format!("{} (Ctrl+Z)", t("wb_undo")), cx, |this, _, _| {
                    this.editor.undo()
                })
                .disabled(!can_undo),
            )
            .child(
                Self::icon_button("wb-redo", "icons/redo-2.svg", format!("{} (Ctrl+Y)", t("wb_redo")), cx, |this, _, _| {
                    this.editor.redo()
                })
                .disabled(!can_redo),
            );
        h_flex()
            .absolute()
            .bottom(px(12.))
            .left(px(12.))
            .gap(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(zoom)
            .child(history)
            .into_any_element()
    }

    // ---- 属性面板 ----

    /// 选项上的小图标，按屏幕缩放比例画好后缓存。
    fn glyph_element(&self, glyph: Glyph, scale: f32, dark: bool) -> AnyElement {
        let ink = if dark { GLYPH_INKS.1 } else { GLYPH_INKS.0 };
        match self.glyph_image(glyph, scale, ink) {
            Some(image) => img(ImageSource::Render(image)).size(px(glyphs::SIZE)).into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// 属性面板里的一个选项：一个方块，里面是图标，名称放在提示里。
    #[allow(clippy::too_many_arguments)]
    fn tile(
        id: impl Into<ElementId>,
        content: AnyElement,
        tip: impl Into<SharedString>,
        selected: bool,
        width: f32,
        pal: Palette,
        dark: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let (idle, hover, accent) = (pick(dark, TILE_COLORS), pick(dark, TILE_HOVER_COLORS), pal.accent);
        let tip: SharedString = tip.into();
        div()
            .id(id)
            .w(px(width))
            .h(px(TILE_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(TILE_RADIUS))
            .border_1()
            .text_color(pal.text)
            .map(|tile| match selected {
                true => tile
                    .bg(accent.opacity(if dark { 0.32 } else { 0.16 }))
                    .border_color(accent.opacity(0.6)),
                false => tile
                    .bg(idle)
                    .border_color(idle)
                    .hover(move |style| style.bg(hover).border_color(hover)),
            })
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

    /// 一组用图标表示的选项。
    #[allow(clippy::too_many_arguments)]
    fn glyph_tiles<T: Copy + PartialEq + 'static>(
        &self,
        name: &'static str,
        current: T,
        options: &[(T, Glyph, &'static str)],
        pal: Palette,
        scale: f32,
        dark: bool,
        set: fn(&mut Editor, T),
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        options
            .iter()
            .enumerate()
            .map(|(index, (value, glyph, tip))| {
                let value = *value;
                let content = self.glyph_element(*glyph, scale, dark);
                Self::tile((name, index), content, *tip, current == value, TILE_SIZE, pal, dark, cx, move |this, _, _| {
                    set(&mut this.editor, value)
                })
            })
            .collect()
    }

    /// 面板上用现成图标的按钮，样子和选项方块一样。
    fn icon_tile(
        id: &'static str,
        icon: &'static str,
        tip: impl Into<SharedString>,
        pal: Palette,
        dark: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Editor) + 'static,
    ) -> AnyElement {
        let content = Icon::default().path(icon).size(px(TILE_ICON)).into_any_element();
        Self::tile(id, content, tip, false, TILE_SIZE, pal, dark, cx, move |this, _, _| action(&mut this.editor))
    }

    /// 色块里面的那块颜色。透明画成灰白格子；显示成画布上实际的颜色，深色模式下和画出来的一致。
    fn color_fill(&self, color: Option<Color>, radius: f32, pal: Palette, scale: f32, dark: bool) -> AnyElement {
        let view = View {
            camera: Default::default(),
            scale: 1.,
            dark,
            bgra: false,
        };
        let ink = if dark { GLYPH_INKS.1 } else { GLYPH_INKS.0 };
        match (color, self.glyph_image(Glyph::Checker, scale, ink)) {
            (Some(color), _) => div()
                .size_full()
                .rounded(px(radius))
                .border_1()
                .border_color(pal.border)
                .bg(to_hsla(view.color(color)))
                .into_any_element(),
            (None, Some(image)) => div()
                .size_full()
                .rounded(px(radius))
                .border_1()
                .border_color(pal.border)
                .overflow_hidden()
                .child(img(ImageSource::Render(image)).size_full().rounded(px(radius)))
                .into_any_element(),
            (None, None) => div().size_full().into_any_element(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn swatch(
        &self,
        id: (&'static str, usize),
        color: Option<Color>,
        selected: bool,
        size: f32,
        pal: Palette,
        scale: f32,
        dark: bool,
        target: ColorTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 选中的色块外面套一圈强调色，中间留一条缝
        let fill = self.color_fill(color, if selected { 4. } else { 7. }, pal, scale, dark);
        div()
            .id(id)
            .size(px(size))
            .flex_none()
            .rounded(px(8.))
            .when(selected, |swatch| swatch.border_2().border_color(pal.accent).p(px(1.5)))
            .cursor_pointer()
            .child(fill)
            .on_click(cx.listener(move |this, _, window, cx| this.act(window, cx, |editor| target.set(editor, color))))
            .into_any_element()
    }

    /// 一排常用颜色，隔一条线，最后是打开色板的按钮：调色板图标，下面一条是当前的颜色。
    #[allow(clippy::too_many_arguments)]
    fn color_row(
        &self,
        target: ColorTarget,
        current: Option<Color>,
        quick: &[Option<Color>],
        tip: &'static str,
        pal: Palette,
        scale: f32,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let name = target.name();
        let mut items: Vec<AnyElement> = quick
            .iter()
            .enumerate()
            .map(|(index, color)| {
                self.swatch((name, index), *color, current == *color, SWATCH_SIZE, pal, scale, dark, target, cx)
            })
            .collect();
        let (idle, hover, accent) = (pick(dark, TILE_COLORS), pick(dark, TILE_HOVER_COLORS), pal.accent);
        items.push(div().w(px(1.)).h(px(SWATCH_SIZE - 6.)).flex_none().bg(pal.border).into_any_element());
        let open = self.picker == Some(target);
        let bar = self.color_fill(current, 1.5, pal, scale, dark);
        items.push(
            div()
                .id((name, quick.len()))
                .w(px(PALETTE_BUTTON.0))
                .h(px(PALETTE_BUTTON.1))
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(1.))
                .rounded(px(TILE_RADIUS))
                .border_1()
                .text_color(pal.text)
                .map(|button| match open {
                    true => button
                        .bg(accent.opacity(if dark { 0.32 } else { 0.16 }))
                        .border_color(accent.opacity(0.6)),
                    false => button
                        .bg(idle)
                        .border_color(idle)
                        .hover(move |style| style.bg(hover).border_color(hover)),
                })
                .cursor_pointer()
                .child(Icon::default().path("icons/palette.svg").size(px(PALETTE_ICON)))
                .child(div().w(px(PALETTE_BAR.0)).h(px(PALETTE_BAR.1)).child(bar))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.picker = if open { None } else { Some(target) };
                    this.heads_picker = None;
                    cx.notify();
                }))
                .into_any_element(),
        );
        items
    }

    /// 色板：画布上用过的自定义颜色、一格格的色系、选中色系的深浅，最后可以直接输入色号。
    fn color_picker(
        &self,
        target: ColorTarget,
        pal: Palette,
        locale: Locale,
        scale: f32,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = |key| locale.text(key);
        let current = target.get(&self.editor);
        let muted = pal.text_muted;
        let title = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let hue = current.and_then(hue_of);
        let mut sections: Vec<AnyElement> = Vec::new();

        let custom = target.custom_colors(&self.editor);
        if !custom.is_empty() {
            let swatches: Vec<AnyElement> = custom
                .into_iter()
                .enumerate()
                .map(|(index, color)| {
                    self.swatch(("wb-custom", index), Some(color), current == Some(color), CELL_SIZE, pal, scale, dark, target, cx)
                })
                .collect();
            sections.push(title(t("wb_custom_colors")).into_any_element());
            sections.push(h_flex().gap(px(6.)).children(swatches).into_any_element());
        }

        let mut rows = Vec::new();
        for (row, cells) in CELLS.chunks(CELL_COLUMNS).enumerate() {
            let mut swatches = Vec::new();
            for (column, cell) in cells.iter().enumerate() {
                let (color, selected) = match *cell {
                    // 描边没有透明这一说
                    Cell::Transparent if target == ColorTarget::Stroke => continue,
                    Cell::Transparent => (None, current.is_none()),
                    Cell::Plain(color) => (Some(color), current == Some(color)),
                    Cell::Hue(index) => (Some(rgb_color(HUES[index][target.shade()])), hue == Some(index)),
                };
                // 已经在这个色系里时再点一下不换深浅
                let color = if selected { current } else { color };
                swatches.push(self.swatch(
                    ("wb-palette", row * CELL_COLUMNS + column),
                    color,
                    selected,
                    CELL_SIZE,
                    pal,
                    scale,
                    dark,
                    target,
                    cx,
                ));
            }
            rows.push(h_flex().gap(px(6.)).children(swatches));
        }
        sections.push(title(t("wb_palette")).into_any_element());
        sections.push(v_flex().gap(px(6.)).children(rows).into_any_element());

        sections.push(title(t("wb_shades")).into_any_element());
        match hue {
            Some(index) => {
                let swatches: Vec<AnyElement> = HUES[index]
                    .iter()
                    .enumerate()
                    .map(|(shade, value)| {
                        let color = Some(rgb_color(*value));
                        self.swatch(("wb-shade", shade), color, current == color, CELL_SIZE, pal, scale, dark, target, cx)
                    })
                    .collect();
                sections.push(h_flex().gap(px(6.)).children(swatches).into_any_element());
            }
            None => sections.push(
                div()
                    .h(px(CELL_SIZE))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(muted)
                    .child(t("wb_no_shades"))
                    .into_any_element(),
            ),
        }

        sections.push(title(t("wb_hex_color")).into_any_element());
        sections.push(
            Input::new(&self.hex_input)
                .small()
                .focus_bordered(false)
                .prefix(div().text_color(muted).child("#"))
                .into_any_element(),
        );
        theme::floating_panel(cx)
            .id("wb-color-picker")
            .absolute()
            .left(px(12. + PANEL_WIDTH + 8.))
            .top(px(PANEL_TOP))
            .w(px(PICKER_WIDTH))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(sections)
    }

    /// 面板上起点或终点的按钮：画着现在的样子，点一下在旁边弹出可选的样子。
    #[allow(clippy::too_many_arguments)]
    fn head_button(
        &self,
        end: bool,
        head: Option<Head>,
        pal: Palette,
        locale: Locale,
        scale: f32,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = self.glyph_element(Glyph::Head(head, !end), scale, dark);
        let side = if end { locale.text("wb_head_end") } else { locale.text("wb_head_start") };
        let tip = format!("{side}：{}", head_name(head, locale));
        let open = self.heads_picker == Some(end);
        Self::tile(("wb-head-end", end as usize), content, tip, open, TILE_SIZE, pal, dark, cx, move |this, _, _| {
            this.heads_picker = if open { None } else { Some(end) };
            this.picker = None;
        })
    }

    /// 选端点样子的弹层，位置和色板一样在面板右边。
    fn heads_popover(
        &self,
        end: bool,
        pal: Palette,
        locale: Locale,
        scale: f32,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (start_head, end_head) = self.editor.shown_heads();
        let current = if end { end_head } else { start_head };
        let options = std::iter::once(None).chain(Head::ALL.into_iter().map(Some));
        let mut tiles = Vec::new();
        for (index, head) in options.enumerate() {
            let content = self.glyph_element(Glyph::Head(head, !end), scale, dark);
            tiles.push(Self::tile(
                ("wb-head-option", index),
                content,
                head_name(head, locale),
                current == head,
                TILE_SIZE,
                pal,
                dark,
                cx,
                move |this, _, _| {
                    this.editor.set_head(end, head);
                    this.heads_picker = None;
                },
            ));
        }
        let title = if end { locale.text("wb_head_end") } else { locale.text("wb_head_start") };
        theme::floating_panel(cx)
            .id("wb-heads-popover")
            .absolute()
            .left(px(12. + PANEL_WIDTH + 8.))
            .top(px(PANEL_TOP))
            .w(px(HEADS_POPOVER_WIDTH))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_xs().text_color(pal.text_muted).child(title))
            .child(h_flex().flex_wrap().gap(px(8.)).children(tiles))
    }

    fn section(title: &'static str, items: Vec<AnyElement>, pal: Palette) -> AnyElement {
        v_flex()
            .gap(px(6.))
            .child(div().text_xs().text_color(pal.text_muted).child(title))
            .child(h_flex().flex_wrap().gap(px(8.)).items_center().children(items))
            .into_any_element()
    }

    /// 填充方式的三个选项。
    #[allow(clippy::too_many_arguments)]
    fn fill_tiles(
        &self,
        current: FillStyle,
        pal: Palette,
        locale: Locale,
        scale: f32,
        dark: bool,
        set: fn(&mut Editor, FillStyle),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = |key| locale.text(key);
        let options = [
            (FillStyle::Hachure, Glyph::Fill(FillStyle::Hachure), t("wb_hachure")),
            (FillStyle::CrossHatch, Glyph::Fill(FillStyle::CrossHatch), t("wb_cross_hatch")),
            (FillStyle::Solid, Glyph::Fill(FillStyle::Solid), t("wb_solid")),
        ];
        let items = self.glyph_tiles("wb-fill", current, &options, pal, scale, dark, set, cx);
        Self::section(t("wb_fill"), items, pal)
    }

    /// 浮在画布左边的面板，里面是一节节选项。
    fn panel(&self, sections: Vec<AnyElement>, cx: &mut Context<Self>) -> Stateful<Div> {
        theme::floating_panel(cx)
            .id("wb-style-panel")
            .absolute()
            .left(px(12.))
            .top(px(PANEL_TOP))
            .w(px(PANEL_WIDTH))
            .max_h(px((self.size.y - PANEL_TOP - PANEL_BOTTOM).max(120.)))
            .overflow_y_scroll()
            .track_scroll(&self.props_scroll)
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .children(sections)
    }

    /// 本机没装手写体时的轻提示：仍用回退字体显示，可去设置里下载。
    fn hand_font_hint(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap(px(4.))
            .p(px(7.))
            .rounded(px(7.))
            .bg(pal.accent.opacity(0.08))
            .border_1()
            .border_color(pal.accent.opacity(0.22))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(pal.text_muted)
                    .child(locale.text("wb_hand_font_missing_hint")),
            )
            .child(
                div()
                    .id("wb-go-font-settings")
                    .text_size(px(11.5))
                    .text_color(pal.accent)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finish_session(true, window, cx);
                    }))
                    .child(locale.text("wb_go_download_font")),
            )
            .into_any_element()
    }

    /// 现在该显示什么样的属性面板，不该显示时是 None。
    fn panel_state(&self) -> Option<PanelState> {
        let editor = &self.editor;
        let bucket = (editor.tool == Tool::Bucket).then_some(editor.bucket);
        let kinds = editor.styled_kinds();
        if bucket.is_none() && kinds.is_empty() {
            return None;
        }
        Some(PanelState {
            bucket,
            kinds,
            style: editor.shown_style(),
            // 连线上写了字时也能换字体和字号
            labelled_line: editor
                .selected_elements()
                .any(|element| element.kind.is_linear() && !element.text.is_empty())
                || editor.editing_kind().is_some_and(Kind::is_linear),
            heads: editor.shown_heads(),
            grouping: (!editor.selected.is_empty()).then(|| editor.grouping()),
        })
    }

    /// 左边的属性面板：选中元素、选了工具时滑出来，没有可调的东西时收回去。
    pub(super) fn render_style_panel(
        &mut self,
        pal: Palette,
        locale: Locale,
        scale: f32,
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
        let state = self.panel_shown.clone()?;
        let sections = self.panel_sections(&state, pal, locale, scale, dark, cx);
        let panel = Self::shielded(self.panel(sections, cx), presence.open);
        Some(presence.apply(panel, PopoverDirection::Right(PANEL_SLIDE)))
    }

    /// 面板里的一节节选项。
    fn panel_sections(
        &self,
        state: &PanelState,
        pal: Palette,
        locale: Locale,
        scale: f32,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = |key| locale.text(key);
        if let Some((color, fill)) = state.bucket {
            // 油漆桶：要填的颜色和填充方式
            let items = self.color_row(ColorTarget::Bucket, color, &BACKGROUNDS, t("wb_pick_color"), pal, scale, dark, cx);
            return vec![
                Self::section(t("wb_bucket_color"), items, pal),
                self.fill_tiles(fill, pal, locale, scale, dark, |editor, value| editor.bucket.1 = value, cx),
            ];
        }
        let (kinds, style, labelled_line) = (&state.kinds, state.style, state.labelled_line);
        let any = |test: fn(&Kind) -> bool| kinds.iter().any(test);
        let colored = any(|kind| !matches!(kind, Kind::Image | Kind::Comment));
        let filled = any(|kind| kind.is_fillable() || *kind == Kind::Comment);
        let patterned = any(|kind| kind.is_shape() || *kind == Kind::Frame);
        let lines = any(|kind| kind.is_shape() || kind.has_points());
        let rough = any(|kind| kind.is_shape() || kind.is_linear());
        let linear = any(|kind| kind.is_linear());
        let corners = any(|kind| matches!(kind, Kind::Rectangle | Kind::Diamond));
        let lettered = labelled_line
            || any(|kind| matches!(kind, Kind::Text | Kind::Frame | Kind::Comment) || kind.is_container());
        let sized = labelled_line || any(|kind| *kind == Kind::Text || kind.is_container());
        let fades = any(|kind| !matches!(kind, Kind::Frame | Kind::Comment));

        let mut sections: Vec<AnyElement> = Vec::new();
        if colored {
            let quick = STROKES.map(Some);
            let items = self.color_row(ColorTarget::Stroke, Some(style.stroke), &quick, t("wb_pick_color"), pal, scale, dark, cx);
            sections.push(Self::section(t("wb_stroke"), items, pal));
        }
        if filled {
            let items = self.color_row(ColorTarget::Background, style.background, &BACKGROUNDS, t("wb_pick_color"), pal, scale, dark, cx);
            sections.push(Self::section(t("wb_background"), items, pal));
        }
        if patterned {
            let set = |editor: &mut Editor, value| {
                editor.set_style(|style| {
                    style.fill = value;
                    // 还没有背景色时顺手给一个，否则看不出选了什么
                    style.background = style.background.or(Some(DEFAULT_FILL));
                })
            };
            sections.push(self.fill_tiles(style.fill, pal, locale, scale, dark, set, cx));
        }
        if lines {
            let options = [
                (1., Glyph::Width(0), t("wb_thin")),
                (2., Glyph::Width(1), t("wb_bold")),
                (4., Glyph::Width(2), t("wb_extra_bold")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.stroke_width = value);
            let items = self.glyph_tiles("wb-width", style.stroke_width, &options, pal, scale, dark, set, cx);
            sections.push(Self::section(t("wb_stroke_width"), items, pal));
            let options = [
                (StrokeStyle::Solid, Glyph::Line(StrokeStyle::Solid), t("wb_solid_line")),
                (StrokeStyle::Dashed, Glyph::Line(StrokeStyle::Dashed), t("wb_dashed")),
                (StrokeStyle::Dotted, Glyph::Line(StrokeStyle::Dotted), t("wb_dotted")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.stroke_style = value);
            let items = self.glyph_tiles("wb-line", style.stroke_style, &options, pal, scale, dark, set, cx);
            sections.push(Self::section(t("wb_stroke_style"), items, pal));
        }
        if rough {
            let options = [
                (0, Glyph::Rough(0), t("wb_architect")),
                (1, Glyph::Rough(1), t("wb_artist")),
                (2, Glyph::Rough(2), t("wb_cartoonist")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.roughness = value);
            let items = self.glyph_tiles("wb-rough", style.roughness, &options, pal, scale, dark, set, cx);
            sections.push(Self::section(t("wb_sloppiness"), items, pal));
        }
        if linear {
            let options = [
                (ArrowKind::Straight, Glyph::Arrow(ArrowKind::Straight), t("wb_arrow_straight")),
                (ArrowKind::Curve, Glyph::Arrow(ArrowKind::Curve), t("wb_arrow_curve")),
                (ArrowKind::Elbow, Glyph::Arrow(ArrowKind::Elbow), t("wb_arrow_elbow")),
            ];
            let set = |editor: &mut Editor, value| editor.set_arrow(value);
            let items = self.glyph_tiles("wb-arrow", style.arrow, &options, pal, scale, dark, set, cx);
            sections.push(Self::section(t("wb_arrow_type"), items, pal));
            // 起点和终点各一个按钮，点开选样子
            let (start, end) = state.heads;
            let items = vec![
                self.head_button(false, start, pal, locale, scale, dark, cx),
                self.head_button(true, end, pal, locale, scale, dark, cx),
            ];
            sections.push(Self::section(t("wb_arrowheads"), items, pal));
        }
        if corners {
            let options = [
                (false, Glyph::Edge(false), t("wb_sharp")),
                (true, Glyph::Edge(true), t("wb_round")),
            ];
            let set = |editor: &mut Editor, value| editor.set_style(|style| style.round = value);
            let items = self.glyph_tiles("wb-edges", style.round, &options, pal, scale, dark, set, cx);
            sections.push(Self::section(t("wb_edges"), items, pal));
        }
        if lettered {
            // 字体选项用各自的字体写自己的名字
            let options = [(Font::Hand, t("wb_font_hand")), (Font::Normal, t("wb_font_normal"))];
            let mut items = Vec::new();
            for (index, (font, name)) in options.into_iter().enumerate() {
                let content = div()
                    .text_size(px(15.))
                    .map(|label| match font {
                        Font::Hand => label.font_family(if platform::is_hand_font_installed() {
                            platform::HAND_FONT
                        } else {
                            platform::HAND_FONT_FALLBACK
                        }),
                        Font::Normal => label.font_family(platform::TEXT_FONT).font_weight(gpui_kit::FontWeight::MEDIUM),
                    })
                    .child(name)
                    .into_any_element();
                items.push(Self::tile(
                    ("wb-font-family", index),
                    content,
                    name,
                    style.font == font,
                    FONT_TILE_WIDTH,
                    pal,
                    dark,
                    cx,
                    move |this, _, _| this.editor.set_style(|style| style.font = font),
                ));
            }
            sections.push(Self::section(t("wb_font_family"), items, pal));
            if style.font == Font::Hand && !platform::is_hand_font_installed() {
                sections.push(self.hand_font_hint(pal, locale, cx));
            }
        }
        if sized {
            let options = [
                (16., "S", t("wb_small")),
                (20., "M", t("wb_medium")),
                (28., "L", t("wb_large")),
                (36., "XL", t("wb_extra_large")),
            ];
            let items = options
                .into_iter()
                .enumerate()
                .map(|(index, (value, letter, tip))| {
                    let content = div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(letter)
                        .into_any_element();
                    Self::tile(("wb-font-size", index), content, tip, style.font_size == value, TILE_SIZE, pal, dark, cx, move |this, _, _| {
                        this.editor.set_style(|style| style.font_size = value)
                    })
                })
                .collect();
            sections.push(Self::section(t("wb_font_size"), items, pal));
        }
        if fades {
            let muted = pal.text_muted;
            // 滑块用强调色：浅色的轨道，实心的圆钮，下面标出两头的数值
            let slider = v_flex()
                .flex_1()
                .child(Slider::new(&self.opacity_slider).bg(pal.accent).text_color(pal.accent))
                .child(
                    h_flex()
                        .justify_between()
                        .text_xs()
                        .text_color(muted)
                        .child("0")
                        .child("100"),
                );
            let input = div().w(px(OPACITY_INPUT_WIDTH)).flex_none().child(
                Input::new(&self.opacity_input)
                    .small()
                    .focus_bordered(false)
                    .suffix(div().text_xs().text_color(muted).child("%")),
            );
            sections.push(
                v_flex()
                    .gap(px(4.))
                    .child(div().text_xs().text_color(muted).child(t("wb_opacity")))
                    .child(h_flex().gap(px(12.)).items_start().child(slider).child(input))
                    .into_any_element(),
            );
        }

        if let Some((can_group, can_ungroup)) = state.grouping {
            let order = |id, icon, tip: &'static str, order, cx: &mut Context<Self>| {
                Self::icon_tile(id, icon, tip, pal, dark, cx, move |editor| editor.reorder(order))
            };
            let items = vec![
                order("wb-to-back", "icons/arrow-down-to-line.svg", t("wb_send_to_back"), Order::Back, cx),
                order("wb-backward", "icons/arrow-down.svg", t("wb_backward"), Order::Backward, cx),
                order("wb-forward", "icons/arrow-up.svg", t("wb_forward"), Order::Forward, cx),
                order("wb-to-front", "icons/arrow-up-to-line.svg", t("wb_bring_to_front"), Order::Front, cx),
            ];
            sections.push(Self::section(t("wb_layers"), items, pal));
            let mut items = vec![
                Self::icon_tile(
                    "wb-duplicate",
                    "icons/copy-plus.svg",
                    format!("{} (Ctrl+D)", t("wb_duplicate")),
                    pal,
                    dark,
                    cx,
                    Editor::duplicate_selected,
                ),
                Self::icon_tile(
                    "wb-delete",
                    "icons/trash.svg",
                    format!("{} (Delete)", t("wb_delete")),
                    pal,
                    dark,
                    cx,
                    Editor::delete_selected,
                ),
            ];
            if can_group {
                items.push(Self::icon_tile(
                    "wb-group",
                    "icons/group.svg",
                    format!("{} (Ctrl+G)", t("wb_group")),
                    pal,
                    dark,
                    cx,
                    Editor::group_selected,
                ));
            }
            if can_ungroup {
                items.push(Self::icon_tile(
                    "wb-ungroup",
                    "icons/ungroup.svg",
                    format!("{} (Ctrl+Shift+G)", t("wb_ungroup")),
                    pal,
                    dark,
                    cx,
                    Editor::ungroup_selected,
                ));
            }
            sections.push(Self::section(t("wb_actions"), items, pal));
        }
        sections
    }

    /// 面板右边该打开哪个弹层。面板不在时（比如换了工具）一起不显示。
    fn style_popover(&self) -> Option<StylePopover> {
        let kinds = self.editor.styled_kinds();
        let bucket = self.editor.tool == Tool::Bucket;
        if !bucket && kinds.is_empty() {
            return None;
        }
        if let Some(target) = self.picker {
            // 换到油漆桶以外时色板跟着面板走，目标对不上就不显示
            return ((target == ColorTarget::Bucket) == bucket).then_some(StylePopover::Colors(target));
        }
        let end = self.heads_picker?;
        kinds.iter().any(|kind| kind.is_linear()).then_some(StylePopover::Heads(end))
    }

    /// 面板右边的弹层：色板或端点样子。
    pub(super) fn render_style_popover(
        &mut self,
        pal: Palette,
        locale: Locale,
        scale: f32,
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
        let popover = match self.popover_shown? {
            StylePopover::Colors(target) => self.color_picker(target, pal, locale, scale, dark, cx),
            StylePopover::Heads(end) => self.heads_popover(end, pal, locale, scale, dark, cx),
        };
        Some(presence.apply(Self::shielded(popover, presence.open), PopoverDirection::Right(6.)))
    }
}
