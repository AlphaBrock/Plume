//! 图片放大查看弹窗：基于 `gpui-kit` 原生 `Dialog`（自带轻盈半透明遮罩、居中定位、FadeSlide 进出场动效、
//! 焦点陷阱、Esc / 点击外部关闭）+ shadcn/ui 风格圆角内嵌画布，支持滚轮缩放、拖拽平移、双击切换与高清原图后台升级。

use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::{ScrollDelta, ScrollEvent};

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, Context, FocusHandle, FontWeight, ImageSource, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Point, Render,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, img, point, px,
};
use gpui_kit::component::button::Button;
use gpui_kit::component::{Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::markdown::style as plugins_md;
use crate::media::image_cache;
use crate::Shell;
use crate::ui::i18n::Locale;
use crate::ui::theme;
use crate::workspace::chrome::menu::{
    floating_toolbar, tool_cell, tool_divider, tool_icon_btn, tool_tip,
};
use crate::workspace::MarkdownWorkspace;

const LIGHTBOX_MIN_ZOOM: f32 = 0.2;
const LIGHTBOX_MAX_ZOOM: f32 = 5.0;
const LIGHTBOX_ZOOM_STEP: f32 = 1.2;

struct ImageLightboxView {
    workspace: WeakEntity<MarkdownWorkspace>,
    base_dir: Option<PathBuf>,
    url: String,
    alt: String,
    focus_handle: FocusHandle,
    /// 后台解码的高清原图（与图片缓存不共享指针时标记 `owns_full_texture = true`，视图销毁时释放 GPU 纹理）
    full_image: Option<Arc<image_cache::CachedImage>>,
    owns_full_texture: bool,
    loading_full: bool,
    load_error: Option<String>,
    /// 缩放倍率：`None` 表示自动适应画布（Fit），`Some(z)` 表示手动倍率
    zoom: Option<f32>,
    /// 拖拽平移偏移（逻辑像素）
    pan: Point<Pixels>,
    /// 拖拽起点 `(鼠标按下坐标, 初始 pan)`
    drag_origin: Option<(Point<Pixels>, Point<Pixels>)>,
    load_gen: u64,
}

impl Drop for ImageLightboxView {
    fn drop(&mut self) {
        if self.owns_full_texture
            && let Some(img) = self.full_image.take()
        {
            image_cache::queue_drop_image(img.render_image.clone());
        }
    }
}

impl ImageLightboxView {
    fn dialog_metrics(viewport: gpui_kit::Size<Pixels>) -> (f32, f32) {
        let vw = f32::from(viewport.width);
        let vh = f32::from(viewport.height);
        let dialog_w = (vw - 72.0).clamp(380.0, 1120.0).min((vw - 24.0).max(280.0));
        // 扣除 Dialog 上下 14px 内边距与窗口边距，得出内容区总高度
        let body_h = (vh - 104.0).clamp(300.0, 760.0).min((vh - 56.0).max(220.0));
        (dialog_w, body_h)
    }

    fn stage_metrics(viewport: gpui_kit::Size<Pixels>) -> (f32, f32) {
        let (dialog_w, body_h) = Self::dialog_metrics(viewport);
        let stage_w = (dialog_w - 28.0).max(240.0);
        // 扣除 32px 头部行与 12px 间距
        let stage_h = (body_h - 44.0).max(180.0);
        (stage_w, stage_h)
    }

    fn compute_fit_scale(natural_w: f32, natural_h: f32, viewport: gpui_kit::Size<Pixels>) -> f32 {
        let (stage_w, stage_h) = Self::stage_metrics(viewport);
        let avail_w = (stage_w - 40.0).max(160.0);
        // 底部留出悬浮缩放栏呼吸空间
        let avail_h = (stage_h - 76.0).max(120.0);
        (avail_w / natural_w.max(1.0))
            .min(avail_h / natural_h.max(1.0))
            .min(1.0)
            .clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM)
    }

    fn effective_zoom(&self, natural_w: f32, natural_h: f32, viewport: gpui_kit::Size<Pixels>) -> f32 {
        self.zoom
            .unwrap_or_else(|| Self::compute_fit_scale(natural_w, natural_h, viewport))
            .clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM)
    }

    fn current_image(&self) -> Option<Arc<image_cache::CachedImage>> {
        if let Some(full) = &self.full_image {
            return Some(full.clone());
        }
        image_cache::get_cached_image(&self.url, self.base_dir.as_deref())
    }

    fn start_full_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.owns_full_texture {
            if let Some(old) = self.full_image.take() {
                image_cache::queue_drop_image(old.render_image.clone());
            }
        } else {
            self.full_image = None;
        }
        self.owns_full_texture = false;
        self.load_error = None;

        let cached = image_cache::get_cached_image(&self.url, self.base_dir.as_deref());
        let needs_full = cached.as_ref().is_none_or(|c| c.is_display_reduced());
        self.loading_full = needs_full;
        self.load_gen = self.load_gen.wrapping_add(1);
        let load_seq = self.load_gen;
        cx.notify();

        if !needs_full {
            return;
        }

        let url_bg = self.url.clone();
        let base_bg = self.base_dir.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    image_cache::load_image_full(&url_bg, base_bg.as_deref())
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.load_gen != load_seq {
                    if let Ok(img) = res {
                        let shared = image_cache::get_cached_image(
                            &this.url,
                            this.base_dir.as_deref(),
                        )
                        .is_some_and(|c| Arc::ptr_eq(&c.render_image, &img.render_image));
                        if !shared {
                            image_cache::queue_drop_image(img.render_image.clone());
                        }
                    }
                    return;
                }
                this.loading_full = false;
                match res {
                    Ok(img) => {
                        let shared = image_cache::get_cached_image(
                            &this.url,
                            this.base_dir.as_deref(),
                        )
                        .is_some_and(|c| Arc::ptr_eq(&c.render_image, &img.render_image));
                        this.full_image = Some(img);
                        this.owns_full_texture = !shared;
                        this.load_error = None;
                    }
                    Err(err) => {
                        this.load_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn step_zoom(&mut self, factor: f32, window: &Window, cx: &mut Context<Self>) {
        let (nw, nh) = self
            .current_image()
            .map_or((800.0, 600.0), |i| (i.logical_width, i.logical_height));
        let cur = self.effective_zoom(nw, nh, window.viewport_size());
        let next = (cur * factor).clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);
        self.zoom = Some(next);
        if next <= 1.0 {
            self.pan = point(px(0.), px(0.));
        }
        cx.notify();
    }

    fn reset_fit(&mut self, cx: &mut Context<Self>) {
        self.zoom = None;
        self.pan = point(px(0.), px(0.));
        self.drag_origin = None;
        cx.notify();
    }

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = Some(zoom.clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM));
        self.pan = point(px(0.), px(0.));
        self.drag_origin = None;
        cx.notify();
    }

    fn copy_image(&self, window: &mut Window, cx: &mut Context<Self>) {
        let img = self.current_image();
        let url = self.url.clone();
        let _ = self.workspace.update(cx, |ws, cx| {
            if let Some(cached) = img {
                ws.copy_cached_image_to_clipboard(cached, window, cx);
            } else {
                ws.copy_image_to_clipboard(url, window, cx);
            }
        });
    }
}

impl Render for ImageLightboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let locale = cx
            .try_global::<Shell>()
            .map_or(Locale::English, |s| s.locale);
        let viewport = window.viewport_size();
        let (_, body_h) = Self::dialog_metrics(viewport);
        let (stage_w, stage_h) = Self::stage_metrics(viewport);
        let current_img = self.current_image();

        let display_title = if !self.alt.trim().is_empty() {
            self.alt.trim().to_string()
        } else {
            image_cache::percent_decode_utf8(&self.url)
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("image")
                .to_string()
        };

        let (eff_zoom, dim_label, is_at_100) = match &current_img {
            Some(img) => {
                let z = self.effective_zoom(img.logical_width, img.logical_height, viewport);
                let dims = format!(
                    "{} × {}",
                    img.logical_width.round() as u32,
                    img.logical_height.round() as u32
                );
                let at_100 = (z - 1.0).abs() < 0.02;
                (z, Some(dims), at_100)
            }
            None => (1.0, None, true),
        };
        let zoom_pct = format!("{}%", (eff_zoom * 100.0).round() as u32);
        let is_dragging = self.drag_origin.is_some();

        // 顶部栏直接落在原生 Dialog 表面（不设独立背景色，绝不溢出外层 12px 圆角）
        let header = h_flex()
            .w_full()
            .h(px(32.))
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Icon::default()
                            .path("icons/image.svg")
                            .size(px(15.))
                            .flex_shrink_0()
                            .text_color(pal.text_muted),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text)
                            .child(display_title),
                    )
                    .when_some(dim_label, |d, dims| {
                        d.child(
                            div()
                                .flex_none()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(6.))
                                .bg(pal.muted_surface)
                                .text_size(px(11.5))
                                .text_color(pal.text_muted)
                                .child(dims),
                        )
                    })
                    .when(self.loading_full && current_img.is_some(), |d| {
                        d.child(
                            div()
                                .id(("img-lb-hd-spin", self.load_gen))
                                .flex_none()
                                .child(
                                    gpui_kit::component::spinner::Spinner::new()
                                        .icon(Icon::default().path("icons/loader-circle.svg"))
                                        .with_size(gpui_kit::component::Size::Size(px(13.)))
                                        .color(pal.text_dimmed)
                                        .ease(gpui_kit::linear),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        tool_icon_btn(
                            "img-lb-copy",
                            pal,
                            false,
                            "icons/copy.svg",
                            locale.text("copy_image"),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.copy_image(window, cx);
                        })),
                    )
                    .child(
                        tool_icon_btn(
                            "img-lb-close",
                            pal,
                            false,
                            "icons/x.svg",
                            locale.text("tab_close"),
                        )
                        .on_click(|_, window, cx| {
                            window.close_dialog(cx);
                        }),
                    ),
            );

        // 中央预览内容
        let pan = self.pan;
        let stage_content: AnyElement = if let Some(cached) = current_img.clone() {
            let disp_w = (cached.logical_width * eff_zoom).max(1.0);
            let disp_h = (cached.logical_height * eff_zoom).max(1.0);
            let fit_scale =
                Self::compute_fit_scale(cached.logical_width, cached.logical_height, viewport);
            let is_fit_mode = self.zoom.is_none();
            let toggle_zoom = if is_fit_mode {
                if fit_scale >= 0.95 { 2.0 } else { 1.0 }
            } else {
                0.0
            };

            div()
                .id("img-lightbox-canvas")
                .relative()
                .left(pan.x)
                .top(pan.y)
                .rounded(px(8.))
                .border_1()
                .border_color(pal.subtle_border)
                .bg(pal.card_surface)
                .overflow_hidden()
                .shadow(theme::card_shadow(cx))
                .when(is_dragging, |d| d.cursor_grabbing())
                .when(!is_dragging, |d| d.cursor_grab())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if ev.click_count >= 2 {
                            if toggle_zoom > 0.0 {
                                this.set_zoom(toggle_zoom, cx);
                            } else {
                                this.reset_fit(cx);
                            }
                            return;
                        }
                        this.drag_origin = Some((ev.position, this.pan));
                        cx.notify();
                    }),
                )
                .child(
                    img(ImageSource::Render(cached.render_image.clone()))
                        .w(px(disp_w))
                        .h(px(disp_h))
                        .object_fit(gpui_kit::ObjectFit::Contain),
                )
                .into_any_element()
        } else if self.loading_full {
            let spec = plugins_md::ImagePlaceholderSpec {
                width: (stage_w * 0.48).clamp(220.0, 400.0),
                height: (stage_h * 0.42).clamp(136.0, 220.0),
                compact: false,
                id_seed: self.load_gen.wrapping_add(0x51a7_0001),
                alt: String::new(),
            };
            plugins_md::render_image_placeholder(true, &spec, cx)
        } else {
            let err_msg = self
                .load_error
                .clone()
                .unwrap_or_else(|| locale.text("image_load_failed").to_string());
            v_flex()
                .items_center()
                .gap(px(12.))
                .px(px(28.))
                .py(px(24.))
                .rounded(px(12.))
                .bg(pal.card_surface)
                .border_1()
                .border_color(pal.subtle_border)
                .shadow(theme::card_shadow(cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.))
                        .rounded(px(10.))
                        .bg(pal.muted_surface)
                        .border_1()
                        .border_color(pal.subtle_border)
                        .child(
                            Icon::default()
                                .path("icons/image-off.svg")
                                .size(px(18.))
                                .text_color(pal.text_dimmed),
                        ),
                )
                .child(
                    div()
                        .max_w(px(340.))
                        .text_center()
                        .text_size(px(13.))
                        .text_color(pal.text_muted)
                        .child(err_msg),
                )
                .child(
                    Button::new("img-lightbox-retry")
                        .outline()
                        .small()
                        .icon(Icon::default().path("icons/refresh-cw.svg").size(px(13.5)))
                        .label(locale.text("image_reload"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_full_load(window, cx);
                        })),
                )
                .into_any_element()
        };

        // 底部轻盈悬浮缩放条（沿用 Plume 统一 shadcn floating_toolbar）
        let fit_or_actual_tip = if self.zoom.is_some() {
            locale.text("image_zoom_fit")
        } else if is_at_100 {
            locale.text("image_zoom_in")
        } else {
            locale.text("image_zoom_actual")
        };
        let is_zoom_override = self.zoom.is_some();

        let zoom_pill = floating_toolbar(cx, true)
            .px(px(5.))
            .py(px(4.))
            .gap(px(2.))
            .child(
                tool_icon_btn(
                    "img-lb-zoom-out",
                    pal,
                    false,
                    "icons/zoom-out.svg",
                    locale.text("image_zoom_out"),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.step_zoom(1.0 / LIGHTBOX_ZOOM_STEP, window, cx);
                })),
            )
            .child(
                tool_tip(
                    tool_cell("img-lb-zoom-pct", pal, false)
                        .min_w(px(52.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text)
                        .child(zoom_pct),
                    locale.text("image_zoom_reset"),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.reset_fit(cx);
                })),
            )
            .child(
                tool_icon_btn(
                    "img-lb-zoom-in",
                    pal,
                    false,
                    "icons/zoom-in.svg",
                    locale.text("image_zoom_in"),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.step_zoom(LIGHTBOX_ZOOM_STEP, window, cx);
                })),
            )
            .child(tool_divider(pal))
            .child(
                tool_icon_btn(
                    "img-lb-fit-toggle",
                    pal,
                    is_zoom_override,
                    if is_zoom_override {
                        "icons/minimize-2.svg"
                    } else {
                        "icons/maximize-2.svg"
                    },
                    fit_or_actual_tip,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if is_zoom_override {
                        this.reset_fit(cx);
                    } else if is_at_100 {
                        this.step_zoom(LIGHTBOX_ZOOM_STEP, window, cx);
                    } else {
                        this.set_zoom(1.0, cx);
                    }
                })),
            );

        // 内嵌独立圆角画布（四周保留 Dialog 14px 内边距，彻底杜绝子底色穿透外层圆角产生尖角）
        let stage = div()
            .id("img-lightbox-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .rounded(px(10.))
            .bg(pal.home_canvas_bg)
            .border_1()
            .border_color(pal.subtle_border)
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| {
                cx.stop_propagation();
                let dy = match ev.delta {
                    ScrollDelta::Lines(p) => p.y,
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 36.0,
                };
                if dy.abs() < 0.01 {
                    return;
                }
                let factor = if dy > 0.0 {
                    LIGHTBOX_ZOOM_STEP
                } else {
                    1.0 / LIGHTBOX_ZOOM_STEP
                };
                this.step_zoom(factor, window, cx);
            }))
            .child(stage_content)
            .when(current_img.is_some(), |d| {
                d.child(
                    h_flex()
                        .absolute()
                        .bottom(px(14.))
                        .left_0()
                        .right_0()
                        .justify_center()
                        .child(zoom_pill),
                )
            });

        v_flex()
            .id("img-lightbox-body")
            .track_focus(&self.focus_handle)
            .w_full()
            .h(px(body_h))
            .gap(px(12.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                match key {
                    "+" | "=" => {
                        cx.stop_propagation();
                        this.step_zoom(LIGHTBOX_ZOOM_STEP, window, cx);
                    }
                    "-" | "_" => {
                        cx.stop_propagation();
                        this.step_zoom(1.0 / LIGHTBOX_ZOOM_STEP, window, cx);
                    }
                    "0" => {
                        cx.stop_propagation();
                        this.reset_fit(cx);
                    }
                    "1" => {
                        cx.stop_propagation();
                        this.set_zoom(1.0, cx);
                    }
                    "c" if ctrl => {
                        cx.stop_propagation();
                        this.copy_image(window, cx);
                    }
                    _ => {}
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if let Some((start_pos, start_pan)) = this.drag_origin {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.pan = point(
                            start_pan.x + (ev.position.x - start_pos.x),
                            start_pan.y + (ev.position.y - start_pos.y),
                        );
                        cx.notify();
                    } else {
                        this.drag_origin = None;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(header)
            .child(stage)
    }
}

impl MarkdownWorkspace {
    /// 打开基于 `gpui-kit` 原生 `Dialog` 的图片放大查看弹窗。
    pub(in crate::workspace) fn open_image_lightbox(
        &mut self,
        url: String,
        alt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = url.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.close_transient_overlays();

        let base_dir = self.asset_base_dir();
        let weak_ws = cx.entity().downgrade();
        let restore_focus = self.focus_handle.clone();
        let view = cx.new(|cx| ImageLightboxView {
            workspace: weak_ws,
            base_dir,
            url: trimmed,
            alt,
            focus_handle: cx.focus_handle(),
            full_image: None,
            owns_full_texture: false,
            loading_full: false,
            load_error: None,
            zoom: None,
            pan: point(px(0.), px(0.)),
            drag_origin: None,
            load_gen: 0,
        });
        view.update(cx, |this, cx| this.start_full_load(window, cx));

        let focus_guard = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if focus_guard.replace(false) {
                let fh = view.read(cx).focus_handle.clone();
                window.defer(cx, move |window, cx| fh.focus(window, cx));
            }
            let (dialog_w, _) = ImageLightboxView::dialog_metrics(window.viewport_size());
            let view_el = view.clone();
            let focus_back = restore_focus.clone();
            dialog
                .centered()
                .w(px(dialog_w))
                .p(px(14.))
                .close_button(false)
                .entrance(DialogEntrance::FadeSlide)
                .overlay(true)
                .overlay_closable(true)
                .keyboard(true)
                .on_close(move |_, window, cx| {
                    window.focus(&focus_back, cx);
                })
                .content(move |content, _, _| content.gap_0().child(view_el.clone()))
        });
    }
}
