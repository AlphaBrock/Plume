//! 公式对话框：上面写 LaTeX，下面是排好的样子，边写边更新。双击画布上的公式、选中后按 Enter 是改这一条，
//! 否则插入一条新的。样子和出现方式与导入 Mermaid 对话框一致。

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Entity, FontWeight, ImageSource, RenderImage, SharedString, Window, div, img, prelude::*, px,
};

use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{Style, Vec2, vec2};
use crate::whiteboard::core::tex;
use crate::whiteboard::render::{self, formula};

use super::export_ui::to_image;
use super::{WhiteboardSession, hsla_to_color};

const WIDTH: f32 = 520.;
const INPUT_HEIGHT: f32 = 96.;
const PREVIEW_HEIGHT: f32 = 170.;
const PREVIEW_PADDING: f32 = 12.;
/// 预览用这么大的字，长的缩小到放得下
const PREVIEW_FONT: f32 = 30.;
/// 第一次打开时放一条例子，改一改就能用
const SAMPLE: &str = "\\mathcal{L} = \\frac{1}{N}\\sum_{i=1}^{N} (y_i - \\hat{y}_i)^2";

#[derive(Default)]
pub(super) struct FormulaDialog {
    /// 改的是画布上的哪条公式；None 是插入新的
    target: Option<String>,
    preview: Option<Arc<RenderImage>>,
    /// 预览图显示多大
    size: Vec2,
    error: Option<SharedString>,
    /// 下一帧把焦点放进输入框：刚打开时输入框还没画出来，这时给它的焦点会丢掉
    focus_input: bool,
    /// 后台排版代号：只采纳最新一次输入的结果
    seq: u64,
    /// 已经关了，正在退场
    closing: bool,
}

impl FormulaDialog {
    /// 关掉对话框时交还预览图的显存。
    pub(super) fn release(&mut self) {
        if let Some(image) = self.preview.take() {
            image_cache::queue_drop_image(image);
        }
    }
}

impl WhiteboardSession {
    /// 文件栏的「公式」、Ctrl+Shift+M：插入一条新公式；`target` 是改画布上的这一条。
    pub(super) fn open_formula(&mut self, target: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.commit_text();
        self.close_popovers();
        self.close_export();
        self.close_mermaid();
        if let Some(mut old) = self.formula.take() {
            old.release();
        }
        let known = target.as_deref().and_then(|id| self.editor.element(id)).and_then(formula::source).map(str::to_string);
        self.formula_input.update(cx, |input, cx| {
            match known {
                Some(tex) => input.set_value(SharedString::from(tex), window, cx),
                None if input.value().trim().is_empty() => input.set_value(SharedString::from(SAMPLE), window, cx),
                None => {}
            }
            input.focus(window, cx);
        });
        self.formula = Some(FormulaDialog { target, focus_input: true, ..FormulaDialog::default() });
        self.refresh_formula(window.scale_factor(), cx);
        cx.notify();
    }

    /// 每一帧开头：上一帧刚打开的对话框，把焦点放进输入框。
    pub(super) fn sync_formula(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.formula
            && std::mem::take(&mut dialog.focus_input)
        {
            self.formula_input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    pub(super) fn close_formula(&mut self) -> bool {
        match &mut self.formula {
            Some(dialog) => !std::mem::replace(&mut dialog.closing, true),
            None => false,
        }
    }

    /// 对话框开着（正在退场的不算）。
    pub(super) fn formula_open(&self) -> bool {
        self.formula.as_ref().is_some_and(|dialog| !dialog.closing)
    }

    /// 后台排版并画预览。写到一半排不出来是常态，显示出错说明。
    fn refresh_formula(&mut self, scale: f32, cx: &mut Context<Self>) {
        let Some(dialog) = self.formula.as_mut() else {
            return;
        };
        dialog.seq = dialog.seq.wrapping_add(1);
        let seq = dialog.seq;
        let source = self.formula_input.read(cx).value().to_string();
        // 预览跟着界面的深浅，用界面的文字颜色
        let ink = hsla_to_color(theme::palette(cx).text);
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let style = Style { stroke: ink, font_size: PREVIEW_FONT, ..Style::default() };
                    let element = formula::element("preview".into(), 1, &source, style)?;
                    let room = (WIDTH - PREVIEW_PADDING * 2., PREVIEW_HEIGHT - PREVIEW_PADDING * 2.);
                    let fit = (room.0 / element.width).min(room.1 / element.height).min(1.);
                    let size = vec2(element.width * fit, element.height * fit);
                    let pixels = |length: f32| (length * scale).ceil().max(1.) as u32;
                    let picture = element.picture.as_ref().ok_or_else(String::new)?;
                    let preview = render::picture::rasterize(picture, pixels(size.x), pixels(size.y)).and_then(to_image);
                    Ok::<_, String>((preview, size))
                })
                .await;
            let mut pending = Some(outcome);
            let _ = this.update(cx, |this, cx| {
                let Some(dialog) = this.formula.as_mut().filter(|dialog| dialog.seq == seq) else {
                    return;
                };
                match pending.take() {
                    Some(Ok((preview, size))) => {
                        dialog.release();
                        (dialog.preview, dialog.size, dialog.error) = (preview, size, None);
                    }
                    Some(Err(error)) => {
                        dialog.release();
                        dialog.error = Some(error.into());
                    }
                    None => {}
                }
                cx.notify();
            });
            // 对话框已关或被更新的输入取代：交还多余预览纹理
            if let Some(Ok((Some(image), _))) = pending {
                image_cache::queue_drop_image(image);
            }
        })
        .detach();
    }

    pub(super) fn formula_typed(&mut self, _: Entity<TextareaState>, event: &InputEvent, cx: &mut Context<Self>) {
        if matches!(event, InputEvent::Change) && self.formula_open() {
            self.refresh_formula(self.formula_scale, cx);
        }
    }

    /// 插入，或者存好改过的公式。写错了留在对话框里显示出错说明。
    pub(super) fn accept_formula(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.formula_input.read(cx).value().to_string();
        let source = tex::bare(&source).to_string();
        let Some(target) = self.formula.as_ref().map(|dialog| dialog.target.clone()) else {
            return;
        };
        let mut outcome = Ok(());
        match target {
            Some(id) => outcome = self.editor.set_formula(&id, &source),
            None => self.glide_change(cx, |editor, viewport| outcome = editor.insert_formula(&source, viewport)),
        }
        if let Err(error) = outcome {
            if let Some(dialog) = &mut self.formula {
                dialog.release();
                dialog.error = Some(error.into());
            }
            cx.notify();
            return;
        }
        self.dismiss_formula(window, cx);
        self.after(cx);
    }

    pub(super) fn dismiss_formula(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_formula();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn render_formula_dialog(
        &mut self,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.formula_scale = window.scale_factor();
        let presence = motion::overlay_presence("wb-formula-presence", self.formula_open(), window, cx);
        if !presence.visible() {
            // 退场画完了，这才放掉对话框和它的预览图
            if let Some(mut dialog) = self.formula.take() {
                dialog.release();
            }
            return None;
        }
        let dialog = self.formula.as_ref()?;
        let t = |key| locale.text(key);
        let editor = div()
            .w(px(WIDTH))
            .h(px(INPUT_HEIGHT))
            .flex_none()
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(pal.border)
            .bg(pal.paper_bg)
            .font_family(crate::platform::MONO_FONT)
            .child(text_field::textarea(&self.formula_input).appearance(false).h(px(INPUT_HEIGHT - 10.)));
        let preview = div()
            .w(px(WIDTH))
            .h(px(PREVIEW_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .p(px(PREVIEW_PADDING))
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
        let accept = if dialog.target.is_some() { t("btn_save") } else { t("wb_insert") };
        let actions = h_flex()
            .gap(px(8.))
            .justify_end()
            .child(div().flex_1().text_xs().text_color(pal.text_muted).child(t("wb_formula_hint")))
            .child(
                theme::action_button("wb-formula-cancel")
                    .outline()
                    .label(t("cancel"))
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss_formula(window, cx))),
            )
            .child(
                theme::action_button("wb-formula-accept")
                    .primary()
                    .label(accept)
                    .disabled(dialog.error.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.accept_formula(window, cx))),
            );
        let close = Button::new("wb-formula-close")
            .ghost()
            .small()
            .icon(Icon::default().path("icons/x.svg"))
            .on_click(cx.listener(|this, _, window, cx| this.dismiss_formula(window, cx)));
        let panel = theme::floating_panel(cx)
            .id("wb-formula-dialog")
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t("wb_formula")))
                    .child(close),
            )
            .child(v_flex().gap(px(12.)).child(editor).child(preview).child(actions));
        Some(self.modal_layer("wb-formula-backdrop", panel, presence, cx, |this, window, cx| this.dismiss_formula(window, cx)))
    }
}
