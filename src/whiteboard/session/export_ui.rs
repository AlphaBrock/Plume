//! 导出对话框（按原版移植）：预览、白底/透明、1×/2×/3× 倍率与像素尺寸，复制到剪贴板、SVG、PNG。
//! 选中了东西时只导出选中的（连同整组），否则导出全部；评论不在图里。
//! 另加「保存 .excalidraw」：原版的 Ctrl+S 存文件，Plume 里 Ctrl+S 是完成并写回文档，存文件放到这里。

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnimationExt, AnyElement, Context, ElementId, FontWeight, ImageSource, MouseButton,
    RenderImage, SharedString, Window, div, img, prelude::*, px,
};
use image::{Frame, RgbaImage};
use tiny_skia::Pixmap;

use crate::Shell;
use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{Vec2, vec2};
use crate::whiteboard::render;

use super::WhiteboardSession;
use super::find_ui::{SETTLE, rise};

const EXPORT_PREVIEW: (f32, f32) = (560., 320.);
const EXPORT_SCALES: [f32; 3] = [1., 2., 3.];
const EXPORT_SCALE: f32 = 2.;
const CHIP_HEIGHT: f32 = 28.;
/// 对话框从下面这么远弹上来
pub(super) const DIALOG_RISE: f32 = 18.;

pub(super) struct ExportDialog {
    pub background: bool,
    pub scale: f32,
    preview: Option<Arc<RenderImage>>,
    /// 预览图显示多大
    size: Vec2,
    /// 按当前倍率导出的像素尺寸
    pixels: (u32, u32),
}

impl ExportDialog {
    /// 关掉对话框时交还预览图的显存。
    pub(super) fn release(&mut self) {
        if let Some(image) = self.preview.take() {
            image_cache::queue_drop_image(image);
        }
    }
}

/// tiny-skia 的预乘 RGBA 转成 GPUI 要的非预乘 BGRA。
pub(super) fn to_image(pixmap: Pixmap) -> Option<Arc<RenderImage>> {
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut bgra = Vec::with_capacity(pixmap.data().len());
    for pixel in pixmap.pixels() {
        let c = pixel.demultiply();
        bgra.extend_from_slice(&[c.blue(), c.green(), c.red(), c.alpha()]);
    }
    let image = RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

/// 对话框里的单选项，选中的样子和属性面板的选项一致。
fn chip(id: impl Into<ElementId>, label: SharedString, selected: bool, pal: Palette) -> gpui_kit::Stateful<gpui_kit::Div> {
    let (accent, border, hover) = (pal.accent, pal.border, pal.hover_bg);
    div()
        .id(id)
        .h(px(CHIP_HEIGHT))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(if selected { accent } else { border })
        .text_sm()
        .when(selected, |chip| chip.bg(accent.opacity(0.12)))
        .when(!selected, |chip| chip.hover(move |style| style.bg(hover)))
        .cursor_pointer()
        .child(label)
}

impl WhiteboardSession {
    /// 文件栏的导出按钮、Ctrl+Shift+E：打开导出对话框。
    pub(super) fn open_export(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.editor.commit_text();
        self.close_popovers();
        // 只有评论的画布也没有东西可导出
        if self.editor.export_set().is_empty() {
            let locale = cx.global::<Shell>().locale;
            self.notify_user(locale.text("wb_empty_card"), cx);
            return;
        }
        self.close_export();
        self.export = Some(ExportDialog {
            background: true,
            scale: EXPORT_SCALE,
            preview: None,
            size: Vec2::default(),
            pixels: (0, 0),
        });
        self.refresh_export(window.scale_factor());
        cx.notify();
    }

    pub(super) fn close_export(&mut self) -> bool {
        match self.export.take() {
            Some(mut dialog) => {
                dialog.release();
                true
            }
            None => false,
        }
    }

    /// 按对话框里的选项重新生成预览。
    fn refresh_export(&mut self, window_scale: f32) {
        let Some(background) = self.export.as_ref().map(|dialog| dialog.background) else {
            return;
        };
        let chosen = self.editor.export_set();
        let area = render::export_area(&chosen).unwrap_or_default();
        // 预览不用比显示的地方更清楚
        let fit = (EXPORT_PREVIEW.0 / area.w.max(1.))
            .min(EXPORT_PREVIEW.1 / area.h.max(1.))
            .min(1.);
        let pixmap = render::export(&mut self.renderer, &chosen, fit * window_scale, background);
        let image = pixmap.and_then(to_image);
        if let Some(dialog) = &mut self.export {
            if let Some(old) = std::mem::replace(&mut dialog.preview, image) {
                image_cache::queue_drop_image(old);
            }
            dialog.size = vec2(area.w * fit, area.h * fit);
            dialog.pixels = (
                (area.w * dialog.scale).ceil() as u32,
                (area.h * dialog.scale).ceil() as u32,
            );
        }
    }

    /// 点了导出对话框里的一个按钮：按选项导出，对话框关掉。
    fn export_with(&mut self, ext: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((scale, background)) = self.export.as_ref().map(|dialog| (dialog.scale, dialog.background)) else {
            return;
        };
        self.close_export();
        window.focus(&self.focus, cx);
        match ext {
            "clipboard" => self.copy_board_image(scale, background, cx),
            _ => self.export_board_file(ext, scale, background, window, cx),
        }
        cx.notify();
    }

    /// 盖住整个画布的半透明底，中间放一个对话框。点底板关闭。出现时从下面弹上来落位。
    pub(super) fn render_export_dialog(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.export.as_ref()?;
        let t = |key| locale.text(key);
        let muted = pal.text_muted;
        let toggle = |id: &'static str, label: &'static str, on: bool, selected: bool, cx: &mut Context<Self>| {
            chip(id, label.into(), selected, pal).on_click(cx.listener(move |this, _, window, cx| {
                if let Some(dialog) = &mut this.export {
                    dialog.background = on;
                }
                this.refresh_export(window.scale_factor());
                cx.notify();
            }))
        };
        let scales: Vec<gpui_kit::Stateful<gpui_kit::Div>> = EXPORT_SCALES
            .into_iter()
            .enumerate()
            .map(|(index, scale)| {
                chip(("wb-export-scale", index), format!("{scale}x").into(), dialog.scale == scale, pal).on_click(
                    cx.listener(move |this, _, window, cx| {
                        if let Some(dialog) = &mut this.export {
                            dialog.scale = scale;
                        }
                        this.refresh_export(window.scale_factor());
                        cx.notify();
                    }),
                )
            })
            .collect();
        let label = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let options = h_flex()
            .gap(px(8.))
            .items_center()
            .child(label(t("wb_export_background")))
            .child(toggle("wb-export-bg-on", t("wb_with_background"), true, dialog.background, cx))
            .child(toggle("wb-export-bg-off", t("wb_transparent"), false, !dialog.background, cx))
            .child(div().w(px(12.)))
            .child(label(t("wb_export_scale")))
            .children(scales)
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("{} × {} px", dialog.pixels.0, dialog.pixels.1)),
            );
        let actions = h_flex()
            .gap(px(8.))
            .justify_end()
            .child(
                Button::new("wb-export-file")
                    .ghost()
                    .icon(Icon::default().path("icons/save.svg"))
                    .label(t("wb_export_file"))
                    .on_click(cx.listener(|this, _, window, cx| this.export_with("excalidraw", window, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("wb-export-copy")
                    .outline()
                    .icon(Icon::default().path("icons/clipboard-copy.svg"))
                    .label(t("wb_copy_image"))
                    .on_click(cx.listener(|this, _, window, cx| this.export_with("clipboard", window, cx))),
            )
            .child(
                Button::new("wb-export-svg")
                    .outline()
                    .icon(Icon::default().path("icons/download.svg"))
                    .label("SVG")
                    .on_click(cx.listener(|this, _, window, cx| this.export_with("excalidraw.svg", window, cx))),
            )
            .child(
                Button::new("wb-export-png")
                    .primary()
                    .icon(Icon::default().path("icons/download.svg"))
                    .label("PNG")
                    .on_click(cx.listener(|this, _, window, cx| this.export_with("png", window, cx))),
            );
        // 预览区：图居中，放不满的地方用浅灰底，透明背景时能看出边界
        let preview = div()
            .w(px(EXPORT_PREVIEW.0))
            .h(px(EXPORT_PREVIEW.1))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .border_1()
            .border_color(pal.border)
            .bg(pal.hover_bg)
            .overflow_hidden()
            .when_some(dialog.preview.clone(), |area, image| {
                area.child(
                    img(ImageSource::Render(image))
                        .w(px(dialog.size.x))
                        .h(px(dialog.size.y)),
                )
            });
        let content = v_flex().gap(px(12.)).child(preview).child(options).child(actions);
        let close = Button::new("wb-export-close")
            .ghost()
            .small()
            .icon(Icon::default().path("icons/x.svg"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_export();
                window.focus(&this.focus, cx);
                cx.notify();
            }));
        let panel = theme::floating_panel(cx)
            .id("wb-export-dialog")
            .occlude()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            // 点在对话框里不算点底板
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t("wb_export_image")))
                    .child(close),
            )
            .child(content)
            .relative()
            .with_animation("wb-export-enter", rise(SETTLE, Duration::ZERO), |panel, t| {
                panel.top(px(DIALOG_RISE * (1. - t))).opacity(t.clamp(0., 1.))
            });
        Some(
            div()
                .id("wb-export-backdrop")
                // 不给位置的话按块布局排在画布后面，落到视口外
                .absolute()
                .inset_0()
                .rounded(px(super::INNER_RADIUS))
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::black().opacity(0.35))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_export();
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }),
                )
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(panel)
                .with_animation(
                    "wb-export-fade",
                    rise(SETTLE, Duration::ZERO),
                    |backdrop, t| backdrop.opacity(t.clamp(0., 1.)),
                )
                .into_any_element(),
        )
    }
}
