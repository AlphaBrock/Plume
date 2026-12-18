//! 导入 Mermaid 对话框（移植自白板插件）：左边写源码，右边就是要放进画布的样子，边写边更新。
//! 写到一半画不出来是常态，预览的位置显示出错说明；能转成图形的图插入后可以继续编辑，
//! 其他类型作为一张矢量图插入。样子和出现方式与导出对话框一致。

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnimationExt, AnyElement, Context, Entity, FontWeight, ImageSource, MouseButton, RenderImage, SharedString, Window,
    div, img, prelude::*, px,
};

use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{Element, Vec2, vec2};
use crate::whiteboard::{mermaid, render};

use super::WhiteboardSession;
use super::export_ui::{DIALOG_RISE, to_image};
use super::find_ui::{SETTLE, rise};

/// 预览区和输入框的大小
const PREVIEW: (f32, f32) = (460., 380.);
const INPUT_WIDTH: f32 = 340.;
/// 输入框空着时先放一张例子，改一改就能用
const SAMPLE: &str = "flowchart TD\n    A[开始] --> B{条件成立?}\n    B -->|是| C[处理]\n    B -->|否| D[结束]\n    C --> D\n";

#[derive(Default)]
pub(super) struct MermaidDialog {
    /// 要放进画布的元素，写错了画不出来时是空的
    elements: Vec<Element>,
    editable: bool,
    preview: Option<Arc<RenderImage>>,
    /// 预览图显示多大
    size: Vec2,
    error: Option<SharedString>,
    /// 打开时窗口的缩放倍率：预览按它画，一个像素对一个屏幕像素
    scale: f32,
    /// 下一帧把焦点放进输入框：刚打开时输入框还没画出来，这时给它的焦点会丢掉
    focus_input: bool,
}

impl MermaidDialog {
    /// 关掉对话框时交还预览图的显存。
    pub(super) fn release(&mut self) {
        if let Some(image) = self.preview.take() {
            image_cache::queue_drop_image(image);
        }
    }
}

impl WhiteboardSession {
    /// 文件栏的「导入 Mermaid」、Ctrl+M：打开对话框，焦点放进输入框。
    pub(super) fn open_mermaid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.commit_text();
        self.close_popovers();
        self.close_export();
        self.close_mermaid();
        self.mermaid_input.update(cx, |input, cx| {
            if input.value().trim().is_empty() {
                input.set_value(SharedString::from(SAMPLE), window, cx);
            }
            input.focus(window, cx);
        });
        self.mermaid = Some(MermaidDialog { scale: window.scale_factor(), focus_input: true, ..MermaidDialog::default() });
        self.refresh_mermaid(cx);
    }

    /// 每一帧开头：上一帧刚打开的对话框，把焦点放进输入框。
    pub(super) fn sync_mermaid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.mermaid
            && std::mem::take(&mut dialog.focus_input)
        {
            self.mermaid_input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    pub(super) fn close_mermaid(&mut self) -> bool {
        match self.mermaid.take() {
            Some(mut dialog) => {
                dialog.release();
                true
            }
            None => false,
        }
    }

    /// 输入变了就重新画预览。写到一半的内容画不出来时，把出错说明显示在预览的位置。
    fn refresh_mermaid(&mut self, cx: &mut Context<Self>) {
        let Some(scale) = self.mermaid.as_ref().map(|dialog| dialog.scale) else {
            return;
        };
        let source = self.mermaid_input.read(cx).value().to_string();
        let focus_input = self.mermaid.as_ref().is_some_and(|dialog| dialog.focus_input);
        let mut next = MermaidDialog { scale, focus_input, ..MermaidDialog::default() };
        match mermaid::render(&source) {
            Ok(diagram) => {
                // 预览画的就是要放进画布的东西，用画布当前的样式；深色主题下按画布深色时的样子画
                let dark = cx.global::<crate::Shell>().dark;
                let elements = diagram.to_elements(self.editor.style, render::measure);
                let shown: Vec<&Element> = elements.iter().collect();
                let area = render::export_area(&shown).unwrap_or_default();
                let fit = (PREVIEW.0 / area.w.max(1.)).min(PREVIEW.1 / area.h.max(1.)).min(1.);
                next.preview = render::export_toned(&mut self.renderer, &shown, fit * scale, true, dark).and_then(to_image);
                next.size = vec2(area.w * fit, area.h * fit);
                next.editable = diagram.editable();
                next.elements = elements;
            }
            Err(error) => next.error = Some(error.into()),
        }
        if let Some(mut previous) = self.mermaid.replace(next) {
            previous.release();
        }
        cx.notify();
    }

    pub(super) fn mermaid_typed(&mut self, _: Entity<TextareaState>, event: &InputEvent, cx: &mut Context<Self>) {
        if matches!(event, InputEvent::Change) {
            self.refresh_mermaid(cx);
        }
    }

    /// 插入：放在视口正中，换成新的 id；插入的图形整组选中，可以直接拖。
    pub(super) fn insert_mermaid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let elements = self.mermaid.as_ref().map(|dialog| dialog.elements.clone()).unwrap_or_default();
        if elements.is_empty() {
            return;
        }
        self.close_mermaid();
        self.editor.insert_centered(elements, self.size);
        window.focus(&self.focus, cx);
        self.after(cx);
    }

    /// 文件里读出来的 Mermaid（.mmd 之类）：加到现有内容里，不替换。读不出来返回 false。
    pub(super) fn insert_mermaid_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Ok(diagram) = mermaid::render(text) else {
            return false;
        };
        let elements = diagram.to_elements(self.editor.style, render::measure);
        if elements.is_empty() {
            return false;
        }
        self.editor.insert_centered(elements, self.size);
        self.after(cx);
        true
    }

    fn dismiss_mermaid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_mermaid();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 盖住整个画布的半透明底，中间放对话框。点底板关闭。出现时从下面弹上来落位。
    pub(super) fn render_mermaid_dialog(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.mermaid.as_ref()?;
        let t = |key| locale.text(key);
        let hint = match (dialog.elements.is_empty(), dialog.editable) {
            (true, _) => t("wb_mermaid_invalid"),
            (false, true) => t("wb_mermaid_editable"),
            (false, false) => t("wb_mermaid_picture"),
        };
        let editor = div()
            .w(px(INPUT_WIDTH))
            .h(px(PREVIEW.1))
            .flex_none()
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(pal.border)
            .bg(pal.paper_bg)
            .font_family(crate::platform::MONO_FONT)
            .child(Textarea::new(&self.mermaid_input).appearance(false).h(px(PREVIEW.1 - 10.)));
        // 预览区：图居中，放不满的地方用浅灰底；写错时显示出错说明
        let preview = div()
            .w(px(PREVIEW.0))
            .h(px(PREVIEW.1))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .p(px(12.))
            .rounded(px(8.))
            .border_1()
            .border_color(pal.border)
            .bg(pal.hover_bg)
            .overflow_hidden()
            .when_some(dialog.preview.clone(), |area, image| {
                area.child(img(ImageSource::Render(image)).w(px(dialog.size.x)).h(px(dialog.size.y)))
            })
            .when_some(dialog.error.clone(), |area, error| {
                area.child(div().text_xs().text_color(pal.text_muted).child(error))
            });
        let actions = h_flex()
            .gap(px(8.))
            .items_center()
            .child(div().flex_1().text_xs().text_color(pal.text_muted).child(hint))
            .child(
                Button::new("wb-mermaid-cancel")
                    .outline()
                    .label(t("cancel"))
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss_mermaid(window, cx))),
            )
            .child(
                Button::new("wb-mermaid-insert")
                    .primary()
                    .label(t("wb_insert"))
                    .disabled(dialog.elements.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.insert_mermaid(window, cx))),
            );
        let close = Button::new("wb-mermaid-close")
            .ghost()
            .small()
            .icon(Icon::default().path("icons/x.svg"))
            .on_click(cx.listener(|this, _, window, cx| this.dismiss_mermaid(window, cx)));
        let panel = theme::floating_panel(cx)
            .id("wb-mermaid-dialog")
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
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t("wb_mermaid")))
                    .child(close),
            )
            .child(v_flex().gap(px(12.)).child(h_flex().gap(px(12.)).items_start().child(editor).child(preview)).child(actions))
            .relative()
            .with_animation("wb-mermaid-enter", rise(SETTLE, Duration::ZERO), |panel, t| {
                panel.top(px(DIALOG_RISE * (1. - t))).opacity(t.clamp(0., 1.))
            });
        Some(
            div()
                .id("wb-mermaid-backdrop")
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
                        this.dismiss_mermaid(window, cx);
                    }),
                )
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(panel)
                .with_animation("wb-mermaid-fade", rise(SETTLE, Duration::ZERO), |backdrop, t| backdrop.opacity(t.clamp(0., 1.)))
                .into_any_element(),
        )
    }
}

