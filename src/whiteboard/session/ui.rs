//! 白板会话悬浮界面（按原版白板逐项移植）：左上文件栏、顶部工具栏（弹簧滑动的选中块）、
//! 左下缩放与撤销栏。左侧属性面板在 `style_panel`。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Icon, Selectable, h_flex};
use gpui_kit::{
    AnyElement, Context, Div, ElementId, MouseButton, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::Kind;
use crate::whiteboard::figure::Look;
use crate::whiteboard::interaction::editor::{Editor, MAX_ZOOM, MIN_ZOOM, Tool};

use super::{BUTTON_ZOOM, WhiteboardSession};

/// 工具栏：按钮边长、按钮间距、面板内边距。选中块按这些算位置
const TOOL_SIZE: f32 = 32.;
const TOOL_GAP: f32 = 2.;
const TOOL_INSET: f32 = 4.;
/// 右上评论按钮（内边距 4 + 按钮 32 + 4）占的宽度，顶栏右侧要让出来
const COMMENT_BUTTON_RESERVE: f32 = TOOL_SIZE + TOOL_INSET * 2.;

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

    /// 左上的文件栏：完成并保存、导入、导入 Mermaid、公式、论文样式、导出、查找、清空。
    pub(super) fn render_file_bar(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let t = |key| locale.text(key);
        // 已经是论文样式时再点一下换回手绘
        let paper = self.editor.look_is(Look::Paper);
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
                    "wb-formula",
                    "icons/sigma.svg",
                    format!("{} (Ctrl+Shift+M)", t("wb_formula")),
                    cx,
                    |this, window, cx| this.open_formula(None, window, cx),
                )
                .selected(self.formula_open()),
            )
            .child(
                Self::icon_button(
                    "wb-look",
                    "icons/pencil-ruler.svg",
                    if paper { t("wb_look_hand") } else { t("wb_look_paper") },
                    cx,
                    move |this, _, _| this.editor.set_look(if paper { Look::Hand } else { Look::Paper }),
                )
                .selected(paper),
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
        let keep = Self::icon_button("wb-keep-tool", "icons/pin.svg", format!("{} (Q)", t("wb_keep_tool")), cx, |this, _, _| {
            this.editor.keep_tool = !this.editor.keep_tool
        })
        .w(px(TOOL_SIZE))
        .h(px(TOOL_SIZE))
        // 和当前工具一样的底色，开着时一眼看得出
        .when(self.editor.keep_tool, |button| button.bg(pal.popover_active_bg));
        theme::floating_panel(cx)
            .occlude()
            .flex()
            .items_center()
            .flex_shrink_1()
            .min_w(px(TOOL_SIZE * 4. + TOOL_GAP * 2. + TOOL_INSET * 2. + 9.))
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
            .child(div().w(px(1.)).h(px(18.)).mx(px(4.)).flex_none().bg(pal.border))
            .child(keep.flex_none())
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
        let listening = self.voice.listening;
        let voice = theme::floating_panel(cx)
            .occlude()
            .flex()
            .items_center()
            .p(px(TOOL_INSET))
            .child(
                Button::new("wb-voice")
                    .ghost()
                    .icon(Icon::default().path("icons/mic.svg"))
                    .tooltip(format!("{} (Alt+Shift+V)", t("wb_voice")))
                    .w(px(TOOL_SIZE))
                    .h(px(TOOL_SIZE))
                    .when(listening, |button| button.bg(theme::palette(cx).popover_active_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        // 焦点留给正在写的地方：可能是评论框
                        this.voice_focus(window, cx);
                        this.close_popovers();
                        this.toggle_voice(window, cx);
                        cx.notify();
                    })),
            );
        h_flex()
            .absolute()
            .bottom(px(12.))
            .left(px(12.))
            .gap(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(zoom)
            .child(history)
            .child(voice)
            .into_any_element()
    }
}
