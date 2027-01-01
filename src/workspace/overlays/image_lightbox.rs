//! 图片放大查看：覆盖编辑区的沉浸式画布（配色跟随主题）。打开时从编辑卡片展开、盖住侧栏铺满编辑区，
//! 可再展开为全屏；进出与全屏切换都有过渡动画。
//! 图片悬浮在画布中央，标题栏与缩放条浮在上下边缘；
//! Ctrl+滚轮 / 鼠标滚轮 / 触控板捏合以指针为中心缩放，触控板双指滑动或按住拖动平移，双击在适应窗口与 100% 间切换，
//! 点击图片外的空白处关闭。高清原图后台加载，弹窗关闭即释放。
//! 矢量图（SVG、Mermaid、白板）放大停稳后，把看得见的那一块按屏幕像素重画一遍盖在上面，多大都清楚。
//! 表格、轮播图、时序图的逐步播放也在这个浮层里，内容见 `table_viewer`、`page_viewer`、`player_viewer`；轮播图放大后可以接着翻页。
//! 缩放和拖动的手感在 `pan_zoom`，图片和表格共用。

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, Bounds, Context, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Render, ScrollEvent,
    StatefulInteractiveElement, Styled, WeakEntity, Window, canvas, div, point, px, rgba,
};
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;

use crate::markdown::carousel::SolePicture;
use crate::media::{image_cache, mermaid_engine};
use crate::media::vector_view::VectorView;
use crate::Shell;
use crate::ui::i18n::Locale;
use crate::ui::{motion, theme};
use crate::workspace::MarkdownWorkspace;

use super::diagram_player::DiagramPlayer;
use super::page_viewer::{Deck, PageViewer};
use super::table_viewer::TableView;
use super::pan_zoom::{
    FitToggle, PanZoom, Pose, ZOOM_STEP, ZoomView, content_bounds, on_press, on_scroll, stage_events, zoom_controls,
};

const LIGHTBOX_MIN_ZOOM: f32 = 0.1;
const LIGHTBOX_MAX_ZOOM: f32 = 8.0;
/// 适应窗口时图片与画布边缘的留白：上下留出标题栏和缩放条的位置
const FIT_PAD_X: f32 = 48.0;
const FIT_PAD_Y: f32 = 68.0;
/// 缩放、平移停下来多久才重画清楚的那一块：连着滚滚轮时不用每一格都画
const SHARPEN_DELAY: std::time::Duration = std::time::Duration::from_millis(80);

fn lb_color(hex_rgba: u32) -> Hsla {
    Hsla::from(rgba(hex_rgba))
}

/// 看图画布配色：跟随应用主题，画布与标题栏渐隐底沿用编辑器纸面底色，查看器像是编辑区本身展开
#[derive(Clone, Copy)]
pub(super) struct LbColors {
    pub(super) canvas: Hsla,
    pub(super) fg: Hsla,
    fg_muted: Hsla,
    fg_dim: Hsla,
    pub(super) hover: Hsla,
    active: Hsla,
    /// 顶部标题栏渐隐底：从这个颜色渐变到透明，图片拖到标题下面时字仍看得清
    header_fade: Hsla,
    bar_bg: Hsla,
    bar_border: Hsla,
    divider: Hsla,
    image_shadow: Hsla,
    bar_shadow: Hsla,
}

impl LbColors {
    pub(super) fn for_theme(dark: bool, paper: Hsla) -> Self {
        if dark {
            Self {
                canvas: paper,
                fg: lb_color(0xffffffeb),
                fg_muted: lb_color(0xffffffb3),
                fg_dim: lb_color(0xffffff80),
                hover: lb_color(0xffffff1f),
                active: lb_color(0xffffff2e),
                header_fade: paper.opacity(0.9),
                bar_bg: lb_color(0x1c1c21eb),
                bar_border: lb_color(0xffffff14),
                divider: lb_color(0xffffff24),
                image_shadow: lb_color(0x00000080),
                bar_shadow: lb_color(0x00000066),
            }
        } else {
            Self {
                canvas: paper,
                fg: lb_color(0x18181bf2),
                fg_muted: lb_color(0x3f3f46d9),
                fg_dim: lb_color(0x71717aff),
                hover: lb_color(0x0000000f),
                active: lb_color(0x0000001a),
                header_fade: paper.opacity(0.9),
                bar_bg: lb_color(0xfffffff2),
                bar_border: lb_color(0x00000014),
                divider: lb_color(0x0000001a),
                image_shadow: lb_color(0x0000002e),
                bar_shadow: lb_color(0x0000001f),
            }
        }
    }
}

/// 画布上的图标按钮
pub(super) fn lb_icon_btn(
    id: &'static str,
    icon: &'static str,
    tip: &'static str,
    c: LbColors,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(32.))
        .rounded(px(8.))
        .cursor_pointer()
        .text_color(c.fg_muted)
        .hover(move |s| s.bg(c.hover).text_color(c.fg))
        .active(move |s| s.bg(c.active))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
        .child(Icon::default().path(icon).size(px(16.)))
}

/// 顶部标题栏：浮在画布上沿，底色自上而下渐隐
pub(super) fn lb_header(c: LbColors, radius: f32) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id("img-lb-header")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(56.))
        .px(px(14.))
        .items_center()
        .justify_between()
        .gap(px(12.))
        // 点在标题栏上不算点空白（不关闭、不拖动）
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .rounded_t(px(radius))
        .bg(gpui_kit::linear_gradient(
            180.,
            gpui_kit::linear_color_stop(c.header_fade, 0.),
            gpui_kit::linear_color_stop(c.header_fade.opacity(0.), 1.),
        ))
}

pub(super) fn lb_title(title: impl Into<gpui_kit::SharedString>, c: LbColors) -> gpui_kit::Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(13.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(c.fg)
        .child(title.into())
}

/// 标题栏右边的「全屏」按钮，点击由调用方接
pub(super) fn lb_fullscreen_btn(fullscreen: bool, locale: Locale, c: LbColors) -> gpui_kit::Stateful<gpui_kit::Div> {
    let (icon, tip) = if fullscreen {
        ("icons/minimize-2.svg", locale.text("image_exit_fullscreen"))
    } else {
        ("icons/maximize-2.svg", locale.text("image_fullscreen"))
    };
    lb_icon_btn("img-lb-fullscreen", icon, tip, c)
}

/// 底部居中的一条控件；点在上面不触发拖动和关闭
pub(super) fn lb_bar(c: LbColors, controls: impl IntoElement) -> gpui_kit::Div {
    h_flex().absolute().bottom(px(18.)).left_0().right_0().justify_center().child(
        h_flex()
            .id("img-lb-zoom-bar")
            .items_center()
            .gap(px(2.))
            .p(px(4.))
            .rounded(px(12.))
            .bg(c.bar_bg)
            .border_1()
            .border_color(c.bar_border)
            .shadow(vec![gpui_kit::BoxShadow {
                color: c.bar_shadow,
                offset: point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(0.),
                inset: false,
            }])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(controls),
    )
}

pub(super) fn lb_divider(c: LbColors) -> gpui_kit::Div {
    div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(c.divider)
}

/// 轮播图放大后的「上一张 · 2 / 5 · 下一张」
pub(super) fn lb_deck_nav(
    (current, total): (usize, usize),
    workspace: WeakEntity<MarkdownWorkspace>,
    locale: Locale,
    c: LbColors,
) -> gpui_kit::Div {
    let step = |id, icon, tip, forward: bool, on: bool| {
        let workspace = workspace.clone();
        lb_icon_btn(id, icon, tip, c).when(!on, |d| d.opacity(0.35).cursor_default()).when(on, |d| {
            d.on_click(move |_, window, cx| request_step(&workspace, forward, window, cx))
        })
    };
    h_flex()
        .items_center()
        .gap(px(2.))
        .child(step("img-lb-prev", "icons/chevron-left.svg", locale.text("carousel_prev"), false, current > 0))
        .child(
            div()
                .min_w(px(48.))
                .text_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.fg)
                .child(format!("{} / {total}", current + 1)),
        )
        .child(step("img-lb-next", "icons/chevron-right.svg", locale.text("carousel_next"), true, current + 1 < total))
}

/// 翻页会换掉正在处理事件的视图，等这次事件走完再翻
pub(super) fn request_step(workspace: &WeakEntity<MarkdownWorkspace>, forward: bool, window: &mut Window, cx: &mut gpui_kit::App) {
    let workspace = workspace.clone();
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |ws, cx| ws.step_viewer(forward, window, cx));
    });
}

/// 图片里有没有（明显）透明的像素；BGRA，每像素第 4 字节是 alpha
fn has_transparency(image: &gpui_kit::RenderImage) -> bool {
    image
        .as_bytes(0)
        .is_some_and(|bytes| bytes.as_chunks::<4>().0.iter().any(|p| p[3] < 250))
}

/// 比这还窄的一条是算坐标时的误差，画出来会被取整成一整个像素
const SLIVER: f32 = 0.1;

/// `area` 去掉 `hole` 剩下的几块：上、下、左、右。
fn without(area: Bounds<Pixels>, hole: Option<Bounds<Pixels>>) -> Vec<Bounds<Pixels>> {
    let Some(hole) = hole.map(|hole| hole.intersect(&area)).filter(|hole| hole.size.width > px(0.) && hole.size.height > px(0.)) else {
        return vec![area];
    };
    let block = |left: Pixels, top: Pixels, right: Pixels, bottom: Pixels| Bounds::new(point(left, top), gpui_kit::size(right - left, bottom - top));
    [
        block(area.left(), area.top(), area.right(), hole.top()),
        block(area.left(), hole.bottom(), area.right(), area.bottom()),
        block(area.left(), hole.top(), hole.left(), hole.bottom()),
        block(hole.right(), hole.top(), area.right(), hole.bottom()),
    ]
    .into_iter()
    .filter(|part| part.size.width > px(SLIVER) && part.size.height > px(SLIVER))
    .collect()
}

/// 矢量图里看得见的一块：左上角在图里的位置，图里一个单位占几个屏幕像素，以及这一块有多少像素。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Region {
    origin: (f32, f32),
    scale: f32,
    pixels: (u32, u32),
}

impl Region {
    /// 图片左上角在画布的 (left, top)、缩放 `zoom` 倍时看得见的那一块，边缘落在整像素上。
    /// `stage` 是画布的位置和大小（逻辑像素），`dpr` 是一个逻辑像素占几个屏幕像素。
    fn visible(stage: Bounds<Pixels>, (left, top): (f32, f32), size: (f32, f32), zoom: f32, dpr: f32) -> Option<Self> {
        let scale = zoom * dpr;
        let along = |start: f32, length: f32, offset: f32, extent: f32| {
            let picture = (start + offset) * dpr;
            let from = (start * dpr).max(picture).floor();
            let to = ((start + length) * dpr).min(picture + extent * scale).ceil();
            (to > from).then(|| ((from - picture) / scale, (to - from) as u32))
        };
        let (x, width) = along(f32::from(stage.origin.x), f32::from(stage.size.width), left, size.0)?;
        let (y, height) = along(f32::from(stage.origin.y), f32::from(stage.size.height), top, size.1)?;
        Some(Self { origin: (x, y), scale, pixels: (width, height) })
    }

    /// 图片画在 `rect` 里、缩放 `zoom` 倍时这一块在哪。
    fn placed(&self, rect: Bounds<Pixels>, zoom: f32) -> Bounds<Pixels> {
        let (w, h) = (self.pixels.0 as f32 / self.scale, self.pixels.1 as f32 / self.scale);
        Bounds::new(
            rect.origin + point(px(self.origin.0 * zoom), px(self.origin.1 * zoom)),
            gpui_kit::size(px(w * zoom), px(h * zoom)),
        )
    }
}

/// 把图片画进圆角矩形 `frame` 里：GPUI 只能按矩形裁剪，图片放大盖到画布圆角时会露出直角。
/// 这里中间一段整块画，靠近上下边缘的几行按圆角弧线逐设备像素收窄裁剪区，拼出圆角。
/// 图片自己的四角保持原样：给一个看不出来的圆角，渲染层就不会再按正文大图的规则裁它。
/// `hole` 那一块不画，留给盖在上面的清楚的那张：带透明的图画两遍，半透明的边会变深。
fn paint_image_in_rounded_rect(
    image: &Arc<gpui_kit::RenderImage>,
    rect: Bounds<Pixels>,
    frame: Bounds<Pixels>,
    hole: Option<Bounds<Pixels>>,
    radius: f32,
    window: &mut Window,
) {
    let paint_clip = |clip: Bounds<Pixels>, window: &mut Window| {
        if clip.size.width <= px(0.) || clip.size.height <= px(0.) || clip.intersect(&rect).size.width <= px(0.) {
            return;
        }
        window.with_content_mask(Some(gpui_kit::ContentMask { bounds: clip }), |window| {
            let _ = window.paint_image(rect, rect, gpui_kit::Corners::all(px(0.01)), image.clone(), 0, false);
        });
    };
    let paint = |clip: Bounds<Pixels>, window: &mut Window| {
        for part in without(clip, hole) {
            paint_clip(part, window);
        }
    };
    let (fx, fy) = (f32::from(frame.origin.x), f32::from(frame.origin.y));
    let (fw, fh) = (f32::from(frame.size.width), f32::from(frame.size.height));
    let r = radius.min(fw / 2.0).min(fh / 2.0);
    if r < 0.5 {
        paint(frame, window);
        return;
    }
    let band = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), gpui_kit::size(px(w), px(h)));
    paint(band(fx, fy + r, fw, fh - 2.0 * r), window);
    let row = 1.0 / window.scale_factor().max(1.0);
    let mut dy = 0.0;
    while dy < r - 1e-3 {
        let h = row.min(r - dy);
        // 这一行中线处圆弧往里收多少
        let y = r - (dy + h / 2.0);
        // 多收半个设备像素，藏到画布圆角的抗锯齿边后面，避免弧线上露出图片的锯齿
        let inset = r - (r * r - y * y).max(0.0).sqrt() + row * 0.5;
        let w = fw - 2.0 * inset;
        paint(band(fx + inset, fy + dy, w, h), window);
        paint(band(fx + inset, fy + fh - dy - h, w, h), window);
        dy += h;
    }
}

pub(super) struct ImageLightboxView {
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
    /// 矢量图才有：放大后重画用
    vector: Option<Arc<VectorView>>,
    /// 重画清楚的那一块，盖在全图上面。纹理归查看器所有
    sharp: Option<(Region, Arc<gpui_kit::RenderImage>)>,
    /// 正在等着画、正在画的那一块
    sharpening: Option<Region>,
    sharpen_gen: u64,
    /// 缩放和平移，默认位置是居中、适应画布
    canvas: PanZoom,
    /// 当前帧工作区同步进来的精确画布尺寸（消除全屏/展开时 1 帧滞后造成的图框割裂）
    stage_size_override: Option<gpui_kit::Size<Pixels>>,
    /// 是否全屏（由工作区切换后同步过来，决定按钮图标与 Esc 的行为）
    fullscreen: bool,
    /// 画布圆角（工作区每帧同步：铺满编辑区时与编辑卡片一致，全屏时为 0）。
    /// GPUI 只按矩形裁剪子元素，圆角得画在画布底色和标题栏渐变自己身上
    corner_radius: f32,
    /// 当前显示的图是否带透明像素（按图片指针缓存）：透明图（如 SVG）不画阴影，否则阴影会透出来成一片灰底
    transparency: Option<(usize, bool)>,
    load_gen: u64,
    /// 这张图是轮播图的一页：`(第几页, 共几页)`
    deck: Option<(usize, usize)>,
    /// 翻页进来的：`(第几次翻, 方向)`，按它滑入
    enter: Option<(u64, motion::ViewDirection)>,
}

impl Drop for ImageLightboxView {
    fn drop(&mut self) {
        self.release_sharp();
        if self.owns_full_texture
            && let Some(img) = self.full_image.take()
        {
            image_cache::queue_drop_image(img.render_image.clone());
            // 关弹窗后界面可能一直静止：主动刷新一帧，让 GPU 纹理和像素缓冲马上释放，而不是等下次有输入
            image_cache::notify_ui_refresh();
        }
    }
}

impl ImageLightboxView {
    /// 画布尺寸：优先用工作区当前帧精确同步的容器尺寸，避免全屏/展开动画出现 1 帧滞后割裂
    fn stage_size(&self, viewport: gpui_kit::Size<Pixels>) -> (f32, f32) {
        if let Some(sz) = self.stage_size_override {
            let (w, h) = (f32::from(sz.width), f32::from(sz.height));
            if w > 1.0 && h > 1.0 {
                return (w, h);
            }
        }
        let b = self.canvas.stage_bounds();
        let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
        if w > 1.0 && h > 1.0 { (w, h) } else { (f32::from(viewport.width), f32::from(viewport.height)) }
    }

    fn natural_size(&self) -> (f32, f32) {
        self.current_image()
            .map_or((800.0, 600.0), |i| (i.logical_width.max(1.0), i.logical_height.max(1.0)))
    }

    fn fit_scale_for_stage(nw: f32, nh: f32, sw: f32, sh: f32) -> f32 {
        let avail_w = (sw - FIT_PAD_X * 2.0).max(120.0);
        let avail_h = (sh - FIT_PAD_Y * 2.0).max(90.0);
        // 小图不放大，保持原尺寸清晰
        (avail_w / nw).min(avail_h / nh).min(1.0).clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM)
    }

    fn fit_scale(&self, viewport: gpui_kit::Size<Pixels>) -> f32 {
        let (nw, nh) = self.natural_size();
        let (sw, sh) = self.stage_size(viewport);
        Self::fit_scale_for_stage(nw, nh, sw, sh)
    }

    /// 默认位置：居中，整张图都看得见
    fn fit_pose(&self, viewport: gpui_kit::Size<Pixels>) -> Pose {
        Pose { zoom: self.fit_scale(viewport), pan: (0.0, 0.0) }
    }

    /// 还原适应画布：倍率与偏移同步弹回居中适应状态
    fn reset_fit(&mut self, viewport: gpui_kit::Size<Pixels>, cx: &mut Context<Self>) {
        let fit = self.fit_pose(viewport);
        self.canvas.reset(fit, cx);
        cx.notify();
    }

    /// 丢掉重画的那一块，还在画的也不要了。
    fn release_sharp(&mut self) {
        self.sharpen_gen = self.sharpen_gen.wrapping_add(1);
        self.sharpening = None;
        if let Some((_, image)) = self.sharp.take() {
            image_cache::queue_drop_image(image);
            image_cache::notify_ui_refresh();
        }
    }

    /// 缩放、平移停稳之后调用：全图不够清楚时，在后台把 `wanted` 这一块按屏幕像素重画出来。
    fn sharpen(&mut self, wanted: Region, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(vector), Some(image)) = (self.vector.clone(), self.full_image.as_ref()) else {
            return;
        };
        // 全图的像素已经够多
        if image.width as f32 / image.logical_width.max(1.0) >= wanted.scale * 0.99 {
            if self.sharp.is_some() || self.sharpening.is_some() {
                self.release_sharp();
            }
            return;
        }
        if self.sharpening == Some(wanted) || (self.sharpening.is_none() && self.sharp.as_ref().is_some_and(|(region, _)| *region == wanted)) {
            return;
        }
        self.sharpen_gen = self.sharpen_gen.wrapping_add(1);
        self.sharpening = Some(wanted);
        let seq = self.sharpen_gen;
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(SHARPEN_DELAY).await;
            // 等的时候又动了：让后来的去画
            if !weak.update(cx, |this, _| this.sharpen_gen == seq).unwrap_or(false) {
                return;
            }
            let drawn = cx.background_spawn(async move { vector.region(wanted.origin, wanted.scale, wanted.pixels.0, wanted.pixels.1) }).await;
            let Ok(image) = drawn else { return };
            let late = weak
                .update(cx, |this, cx| {
                    if this.sharpen_gen != seq {
                        return Some(image.clone());
                    }
                    this.sharpening = None;
                    let old = this.sharp.replace((wanted, image.clone()));
                    cx.notify();
                    old.map(|(_, image)| image)
                })
                .unwrap_or(Some(image));
            if let Some(unused) = late {
                image_cache::queue_drop_image(unused);
            }
        })
        .detach();
    }

    /// 释放后台解码的原图（GPU 纹理与像素缓冲），并取消还在进行的加载
    fn release_full_image(&mut self) {
        self.release_sharp();
        self.vector = None;
        self.load_gen = self.load_gen.wrapping_add(1);
        self.loading_full = false;
        if let Some(img) = self.full_image.take()
            && self.owns_full_texture
        {
            image_cache::queue_drop_image(img.render_image.clone());
            image_cache::notify_ui_refresh();
        }
        self.owns_full_texture = false;
    }

    fn current_image(&self) -> Option<Arc<image_cache::CachedImage>> {
        if let Some(full) = &self.full_image {
            return Some(full.clone());
        }
        image_cache::get_cached_image(&self.url, self.base_dir.as_deref())
    }
    /// 没有 URL 可读的图：后台调用 `render` 出图，结果归查看器所有（关掉时释放纹理）。
    fn start_rendered_load<F>(&mut self, render: F, window: &mut Window, cx: &mut Context<Self>)
    where
        F: FnOnce() -> Result<VectorView, String> + Send + 'static,
    {
        self.release_full_image();
        self.load_error = None;
        self.loading_full = true;
        let load_seq = self.load_gen;
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let vector = render()?;
                    Ok::<_, String>((vector.overview()?, vector))
                })
                .await;
            let mut pending = Some(res);
            let _ = weak.update(cx, |this, cx| {
                if this.load_gen != load_seq {
                    return;
                }
                this.loading_full = false;
                if let Some(res) = pending.take() {
                    match res {
                        Ok((img, vector)) => {
                            this.vector = Some(Arc::new(vector));
                            this.full_image = Some(Arc::new(img));
                            this.owns_full_texture = true;
                        }
                        Err(err) => this.load_error = Some(err),
                    }
                }
                cx.notify();
            });
            // 查看器已经关了或换了图：这张没人要，交还纹理
            if let Some(Ok((img, _))) = pending {
                image_cache::queue_drop_image(img.render_image.clone());
            }
        })
        .detach();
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
        self.release_sharp();
        self.vector = None;

        let cached = image_cache::get_cached_image(&self.url, self.base_dir.as_deref());
        // 编辑区缓存的图按 1600px 上限解码，看图时另解一张原图；缓存里那张本来就是原尺寸时直接用。
        // 像素比逻辑尺寸多的是 SVG：编辑区里只画到 760px 宽，看图时要按原尺寸、还要能放大重画
        let is_vector = |c: &image_cache::CachedImage| c.has_embedded_scene || c.width as f32 > c.logical_width + 0.5;
        let needs_full = cached.as_ref().is_none_or(|c| !c.is_original_size() || is_vector(c));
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
                    image_cache::load_image_original(&url_bg, base_bg.as_deref())
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.load_gen != load_seq {
                    if let Ok((img, _)) = res {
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
                    Ok((img, vector)) => {
                        let shared = image_cache::get_cached_image(
                            &this.url,
                            this.base_dir.as_deref(),
                        )
                        .is_some_and(|c| Arc::ptr_eq(&c.render_image, &img.render_image));
                        // 原图的逻辑尺寸可能比缓存那张大：已手动缩放时按比例换算倍率，屏幕上的大小和位置不跳
                        let (old_w, _) = this.natural_size();
                        this.canvas.rescale(old_w / img.logical_width.max(1.0));
                        this.vector = vector.map(Arc::new);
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

    fn request_fullscreen_toggle(&self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = ws.update(cx, |ws, cx| ws.toggle_image_viewer_fullscreen(window, cx));
        });
    }

    /// 动图的播放 / 暂停；不是动图时返回 `false`
    fn toggle_animation(&self, cx: &mut Context<Self>) -> bool {
        let animation = self.current_image().and_then(|img| img.animation.clone());
        let Some(animation) = animation.filter(|animation| animation.playing().is_some()) else {
            return false;
        };
        animation.toggle();
        cx.notify();
        true
    }

    fn copy_image(&self, window: &mut Window, cx: &mut Context<Self>) {
        let vector = self.vector.clone();
        let img = self.current_image();
        let url = self.url.clone();
        let loading_full = self.loading_full;
        let _ = self.workspace.update(cx, |ws, cx| {
            if let Some(vector) = vector {
                ws.copy_vector_to_clipboard(vector, window, cx);
            } else if !url.is_empty() && (loading_full || img.is_none()) {
                ws.copy_image_to_clipboard(url, window, cx);
            } else if let Some(cached) = img {
                ws.copy_cached_image_to_clipboard(cached, window, cx);
            }
        });
    }
}

impl ZoomView for ImageLightboxView {
    fn pan_zoom(&mut self) -> &mut PanZoom {
        &mut self.canvas
    }

    /// 让工作区关闭查看器（带退场动画）
    fn request_close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = ws.update(cx, |ws, cx| ws.close_image_viewer(window, cx));
        });
    }
}

impl Render for ImageLightboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = cx.try_global::<Shell>().map_or(Locale::English, |s| s.locale);
        let c = LbColors::for_theme(cx.theme().mode.is_dark(), theme::palette(cx).paper_bg);
        let viewport = window.viewport_size();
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

        let fit = self.fit_pose(viewport);
        let (sw, sh) = self.stage_size(viewport);
        let natural = self.natural_size();
        let pose = self.canvas.frame(current_img.is_some().then_some(natural), (sw, sh), fit, window);
        let draw_zoom = pose.zoom;
        let is_fit_lock = self.canvas.at_rest() && !self.canvas.moving();
        let dragging = self.canvas.dragging();
        let dims = current_img
            .as_ref()
            .map(|i| format!("{} × {}", i.logical_width.round() as u32, i.logical_height.round() as u32));

        // ── 顶部：标题 + 尺寸 + 操作（浮在画布上沿，自上而下渐隐的暗色底保证在亮色图片上也看得清）
        let header = lb_header(c, self.corner_radius)
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(4.))
                    .child(lb_title(display_title, c))
                    .when_some(dims, |d, dims| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(c.fg_dim)
                                .child(dims),
                        )
                    })
                    .when(self.loading_full && current_img.is_some(), |d| {
                        d.child(
                            div().id(("img-lb-hd-spin", self.load_gen)).flex_none().child(
                                gpui_kit::component::spinner::Spinner::new()
                                    .icon(Icon::default().path("icons/loader-circle.svg"))
                                    .with_size(gpui_kit::component::Size::Size(px(13.)))
                                    .color(c.fg_dim)
                                    .ease(gpui_kit::linear),
                            ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .when(current_img.is_some(), |d| {
                        d.child(
                            lb_icon_btn("img-lb-copy", "icons/copy.svg", locale.text("copy_image"), c).on_click(
                                cx.listener(|this, _, window, cx| this.copy_image(window, cx)),
                            ),
                        )
                    })
                    .child(lb_fullscreen_btn(self.fullscreen, locale, c).on_click(
                        cx.listener(|this, _, window, cx| this.request_fullscreen_toggle(window, cx)),
                    ))
                    .child(
                        lb_icon_btn("img-lb-close", "icons/x.svg", locale.text("tab_close"), c)
                            .on_click(cx.listener(|this, _, window, cx| this.request_close(window, cx))),
                    ),
            );

        // ── 中央：图片 / 加载中 / 失败
        let stage_bounds = self.canvas.stage_bounds();
        let (nw, nh) = natural;
        let (left, top) = pose.origin(natural, (sw, sh));
        let (dw, dh) = ((nw * draw_zoom).max(1.0), (nh * draw_zoom).max(1.0));
        let content: AnyElement = if let Some(cached) = current_img.clone() {
            let radius = self.corner_radius;
            if !self.canvas.moving()
                && !dragging
                && self.vector.is_some()
                && let Some(wanted) = Region::visible(Bounds::new(stage_bounds.origin, gpui_kit::size(px(sw), px(sh))), (left, top), (nw, nh), draw_zoom, window.scale_factor())
            {
                self.sharpen(wanted, window, cx);
            }
            let sharp = self.sharp.clone();
            let image = cached.render_image.clone();
            let key = Arc::as_ptr(&image) as usize;
            let transparent = match self.transparency {
                Some((k, t)) if k == key => t,
                _ => {
                    let t = has_transparency(&image);
                    self.transparency = Some((key, t));
                    t
                }
            };
            div()
                .absolute()
                .inset_0()
                // 阴影单独一层（不画图），图片在上面的画布里按画布圆角裁剪着画；
                // 图片超出画布时不画阴影（阴影是直角的，会从画布圆角外露出来）
                // 带透明的图也不画（阴影会从透明处透出来）
                .when(!transparent && left >= 0.0 && top >= 0.0 && left + dw <= sw && top + dh <= sh, |d| d.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(dw))
                        .h(px(dh))
                        .shadow(vec![gpui_kit::BoxShadow {
                            color: c.image_shadow,
                            offset: point(px(0.), px(12.)),
                            blur_radius: px(36.),
                            spread_radius: px(0.),
                            inset: false,
                        }]),
                ))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |stage, _, window, _| {
                            // 直接按本帧实时 `stage.size` 居中与计算 Fit，确保进入/退出全屏、
                            // 窗口尺寸突变与外框动画完全同帧锁步，杜绝任何 1 帧滞后割裂感
                            let st_w = f32::from(stage.size.width).max(1.0);
                            let st_h = f32::from(stage.size.height).max(1.0);
                            let paint_zoom = if is_fit_lock {
                                Self::fit_scale_for_stage(nw, nh, st_w, st_h)
                            } else {
                                draw_zoom
                            };
                            let (pdw, pdh) = ((nw * paint_zoom).max(1.0), (nh * paint_zoom).max(1.0));
                            let pleft = (st_w - pdw) / 2.0 + pose.pan.0;
                            let ptop = (st_h - pdh) / 2.0 + pose.pan.1;
                            let rect = Bounds::new(
                                stage.origin + point(px(pleft), px(ptop)),
                                gpui_kit::size(px(pdw), px(pdh)),
                            );
                            let sharp = sharp.as_ref().map(|(region, image)| (region.placed(rect, paint_zoom), image));
                            paint_image_in_rounded_rect(&image, rect, stage, sharp.as_ref().map(|(area, _)| *area), radius, window);
                            if let Some((area, image)) = sharp {
                                paint_image_in_rounded_rect(image, area, stage, None, radius, window);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
        } else if self.loading_full {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    gpui_kit::component::spinner::Spinner::new()
                        .icon(Icon::default().path("icons/loader-circle.svg"))
                        .with_size(gpui_kit::component::Size::Size(px(22.)))
                        .color(c.fg_muted)
                        .ease(gpui_kit::linear),
                )
                .into_any_element()
        } else {
            let err_msg = self
                .load_error
                .clone()
                .unwrap_or_else(|| locale.text("image_load_failed").to_string());
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .items_center()
                        .gap(px(14.))
                        .child(
                            Icon::default()
                                .path("icons/image-off.svg")
                                .size(px(28.))
                                .text_color(c.fg_dim),
                        )
                        .child(
                            div()
                                .max_w(px(360.))
                                .text_center()
                                .text_size(px(13.))
                                .text_color(c.fg_muted)
                                .child(err_msg),
                        )
                        // 现场画出来的图（白板）没有地址可重读
                        .when(!self.url.is_empty(), |col| {
                            col.child(
                                Button::new("img-lightbox-retry")
                                    .outline()
                                    .small()
                                    .icon(Icon::default().path("icons/refresh-cw.svg").size(px(13.5)))
                                    .label(locale.text("image_reload"))
                                    .on_click(cx.listener(|this, _, window, cx| this.start_full_load(window, cx))),
                            )
                        }),
                )
                .into_any_element()
        };

        // ── 底部：缩放条（深色毛玻璃胶囊）
        // 适应窗口 ↔ 原始尺寸
        let toggle = if self.canvas.at_rest() && (self.canvas.zoom() - 1.0).abs() >= 0.005 { FitToggle::ToActual } else { FitToggle::ToFit };
        // 动图：播放 / 暂停
        let play_btn = current_img.as_ref().and_then(|img| img.animation.as_ref()?.playing()).map(|playing| {
            let (icon, tip) = if playing {
                ("icons/pause.svg", locale.text("image_anim_pause_space"))
            } else {
                ("icons/play.svg", locale.text("image_anim_play_space"))
            };
            lb_icon_btn("img-lb-play", icon, tip, c).on_click(cx.listener(|this, _, _, cx| {
                this.toggle_animation(cx);
            }))
        });
        let has_image = current_img.is_some();
        let nav = self.deck.map(|deck| lb_deck_nav(deck, self.workspace.clone(), locale, c));
        let zoom_bar = has_image.then(|| {
            zoom_controls(
                self.canvas.percent(),
                toggle,
                locale,
                c,
                (locale.text("image_zoom_reset"), move |this: &mut Self, cx: &mut Context<Self>| this.reset_fit(viewport, cx)),
                move |this, cx| match toggle {
                    FitToggle::ToActual => this.canvas.zoom_to(1.0, None, false, cx),
                    FitToggle::ToFit => this.reset_fit(viewport, cx),
                },
                cx,
            )
        });
        let bar = (has_image || nav.is_some()).then(|| {
            let split = has_image && nav.is_some();
            let controls = h_flex()
                .items_center()
                .gap(px(2.))
                .children(nav)
                .when(split, |bar| bar.child(lb_divider(c)))
                .when_some(play_btn, |bar, play| bar.child(play).child(lb_divider(c)))
                .children(zoom_bar);
            lb_bar(c, controls)
        });

        // ── 画布：接住滚轮、捏合、拖动与点击空白关闭
        let stage_events = stage_events(self, cx);
        let image_rect = current_img.as_ref().map(|_| content_bounds(stage_bounds, (left, top), (dw, dh)));

        div()
            .id("img-lightbox-body")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(self.corner_radius))
            .bg(c.canvas)
            .when(has_image, |d| d.cursor(self.canvas.cursor()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let on_image = image_rect.is_some_and(|r| r.contains(&ev.position));
                    if on_press(this, ev, on_image, cx) {
                        // 双击图片：适应窗口 ↔ 100%（小图适应时已是 100%，改为放大到 2 倍）
                        if this.canvas.at_rest() {
                            let target = if fit.zoom >= 0.995 { 2.0 } else { 1.0 };
                            this.canvas.zoom_to(target, Some(ev.position), false, cx);
                            cx.notify();
                        } else {
                            this.reset_fit(viewport, cx);
                        }
                    }
                }),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                if let Some((dx, dy)) = on_scroll(this, ev, cx)
                    && this.current_image().is_some()
                {
                    let (x, y) = this.canvas.pan();
                    this.canvas.pan_to((x + dx, y + dy), None);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                match key {
                    "escape" => {
                        cx.stop_propagation();
                        if this.fullscreen {
                            this.request_fullscreen_toggle(window, cx);
                        } else {
                            this.request_close(window, cx);
                        }
                    }
                    "f" | "f11" if !ctrl => {
                        cx.stop_propagation();
                        this.request_fullscreen_toggle(window, cx);
                    }
                    "+" | "=" => {
                        cx.stop_propagation();
                        this.canvas.zoom_by(ZOOM_STEP, None, false, cx);
                        cx.notify();
                    }
                    "-" | "_" => {
                        cx.stop_propagation();
                        this.canvas.zoom_by(1.0 / ZOOM_STEP, None, false, cx);
                        cx.notify();
                    }
                    "space" if !ctrl && this.toggle_animation(cx) => cx.stop_propagation(),
                    "left" | "right" if this.deck.is_some() => {
                        cx.stop_propagation();
                        request_step(&this.workspace, key == "right", window, cx);
                    }
                    "0" => {
                        cx.stop_propagation();
                        this.reset_fit(viewport, cx);
                    }
                    "1" => {
                        cx.stop_propagation();
                        this.canvas.zoom_to(1.0, None, false, cx);
                        cx.notify();
                    }
                    "c" if ctrl => {
                        cx.stop_propagation();
                        this.copy_image(window, cx);
                    }
                    _ => {}
                }
            }))
            .child(stage_events)
            .child(match self.enter {
                Some((turn, dir)) => {
                    motion::animate_view_dir(div().absolute().inset_0().child(content), ("img-lb-page", turn), dir).into_any_element()
                }
                None => content,
            })
            .child(header)
            .children(bar)
    }
}

/// 浮层里正在看的东西
pub(super) enum ViewerBody {
    Image(gpui_kit::Entity<ImageLightboxView>),
    Table(gpui_kit::Entity<TableView>),
    /// 轮播图里图文混排的一页
    Page(PageViewer),
    /// 逐步播放时序图
    Player(gpui_kit::Entity<DiagramPlayer>),
}

impl ViewerBody {
    fn focus_handle(&self, cx: &gpui_kit::App) -> FocusHandle {
        match self {
            Self::Image(view) => view.read(cx).focus_handle.clone(),
            Self::Table(view) => view.read(cx).focus.clone(),
            Self::Page(page) => page.focus.clone(),
            Self::Player(player) => player.read(cx).focus().clone(),
        }
    }

    /// 先放掉原图（纹理排进释放队列并刷新一帧），实体随后销毁
    fn release(&self, cx: &mut gpui_kit::App) {
        if let Self::Image(view) = self {
            view.update(cx, |view, _| view.release_full_image());
        }
    }
}

/// 覆盖编辑区的放大查看浮层及其动画状态
pub(in crate::workspace) struct ImageViewer {
    body: ViewerBody,
    /// 从轮播图打开的：各页，以及现在看到第几页
    deck: Option<Deck>,
    /// 0 = 编辑卡片的位置（打开前 / 收起后），1 = 铺满编辑区（盖住侧栏）
    open: motion::Spring,
    /// 0 = 编辑区，1 = 全屏
    full: motion::Spring,
    /// 等待系统窗口切完 OS 全屏（最多 90ms）后再起跳 `full` 弹簧，避免窗口重排吃掉前半段过渡
    full_pending: Option<(bool, std::time::Instant)>,
    closing: bool,
    /// 从哪张图的卡片打开的：关掉时还在写它的源码，光标就回到源码框
    card: Option<u64>,
    /// 打开时所在的标签：切到别的标签或回到主页就直接收掉
    tab: usize,
    /// 窗口全屏是查看器打开的：退出全屏或关闭查看器时还原
    entered_os_fullscreen: bool,
}

impl ImageViewer {
    /// 查看器是否已完全盖住编辑区（可跳过背后正文树渲染，把帧预算全部留给看图缩放与全屏动画）
    pub(in crate::workspace) fn fully_open(&self) -> bool {
        !self.closing && self.open.value() >= 0.995 && !self.open.is_moving()
    }

    pub(super) fn page(&self) -> Option<&PageViewer> {
        match &self.body {
            ViewerBody::Page(page) => Some(page),
            ViewerBody::Image(_) | ViewerBody::Table(_) | ViewerBody::Player(_) => None,
        }
    }

    /// 放大的表格刚被拖动过：松手时不算点了链接
    pub(in crate::workspace) fn dragged(&self, cx: &gpui_kit::App) -> bool {
        matches!(&self.body, ViewerBody::Table(view) if view.read(cx).dragged())
    }

    /// 是不是全屏，或者正要进全屏
    fn is_fullscreen(&self) -> bool {
        self.full_pending.map_or(self.full.target() > 0.5, |(entering, _)| entering)
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>, t: f32) -> Bounds<Pixels> {
    Bounds::new(
        point(
            px(lerp(f32::from(a.origin.x), f32::from(b.origin.x), t)),
            px(lerp(f32::from(a.origin.y), f32::from(b.origin.y), t)),
        ),
        gpui_kit::size(
            px(lerp(f32::from(a.size.width), f32::from(b.size.width), t)),
            px(lerp(f32::from(a.size.height), f32::from(b.size.height), t)),
        ),
    )
}

impl MarkdownWorkspace {
    /// 打开图片查看器：从编辑卡片展开，盖住侧栏铺满编辑区。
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
        let view = self.new_lightbox_view(trimmed, alt, cx);
        view.update(cx, |this, cx| this.start_full_load(window, cx));
        self.show_viewer(ViewerBody::Image(view), None, window, cx);
    }

    /// 打开图片查看器看一张现场画出来的矢量图（如白板）：先显示加载中，`render` 在后台出图后交给查看器，
    /// 纹理归查看器所有，关掉时由它释放。
    pub(in crate::workspace) fn open_rendered_lightbox<F>(
        &mut self,
        title: String,
        render: F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce() -> Result<VectorView, String> + Send + 'static,
    {
        let view = self.new_lightbox_view(String::new(), title, cx);
        view.update(cx, |this, cx| this.start_rendered_load(render, window, cx));
        self.show_viewer(ViewerBody::Image(view), None, window, cx);
    }

    /// 轮播图里只有一张图片（或一张 Mermaid 图）的一页
    pub(super) fn deck_image_body(
        &self,
        picture: SolePicture<'_>,
        deck: (usize, usize),
        enter: Option<(u64, motion::ViewDirection)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ViewerBody {
        let (alt, url) = match picture {
            SolePicture::Image { alt, url } => (alt, url),
            SolePicture::Mermaid(_) => ("Mermaid", ""),
        };
        let view = self.new_lightbox_view(url.to_string(), alt.to_string(), cx);
        let dark = theme::is_dark(cx);
        view.update(cx, |this, cx| {
            this.deck = (deck.1 > 1).then_some(deck);
            this.enter = enter;
            match picture {
                SolePicture::Image { .. } => this.start_full_load(window, cx),
                SolePicture::Mermaid(code) => {
                    let code = code.to_string();
                    this.start_rendered_load(move || mermaid_engine::mermaid_for_viewer(&code, dark), window, cx);
                }
            }
        });
        ViewerBody::Image(view)
    }

    fn new_lightbox_view(
        &self,
        url: String,
        alt: String,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Entity<ImageLightboxView> {
        let base_dir = self.asset_base_dir();
        let weak_ws = cx.entity().downgrade();
        cx.new(|cx| ImageLightboxView {
            workspace: weak_ws,
            base_dir,
            url,
            alt,
            focus_handle: cx.focus_handle(),
            full_image: None,
            owns_full_texture: false,
            loading_full: false,
            load_error: None,
            vector: None,
            sharp: None,
            sharpening: None,
            sharpen_gen: 0,
            canvas: PanZoom::new(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM),
            stage_size_override: None,
            fullscreen: false,
            corner_radius: theme::PANEL_RADIUS,
            transparency: None,
            load_gen: 0,
            deck: None,
            enter: None,
        })
    }

    pub(super) fn show_viewer(&mut self, body: ViewerBody, deck: Option<Deck>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays();
        // 上一个还在收起动画里的直接换掉
        if let Some(old) = self.image_viewer.take() {
            old.body.release(cx);
        }
        window.focus(&body.focus_handle(cx), cx);

        // 弹簧展开：从编辑卡片弹到编辑区，到位前轻轻冲过头再落回
        let mut open = motion::Spring::new(0.0, motion::SPRING_ENTER);
        if cx.reduce_motion() {
            open.jump(1.0);
        } else {
            open.animate_to(1.0);
        }
        self.image_viewer = Some(ImageViewer {
            body,
            deck,
            open,
            full: motion::Spring::new(0.0, motion::SPRING_FULLSCREEN),
            full_pending: None,
            closing: false,
            card: None,
            tab: self.active_tab,
            entered_os_fullscreen: false,
        });
        cx.notify();
    }

    /// 查看器是从这张图的卡片打开的
    pub(in crate::workspace) fn viewer_opened_from(&mut self, block_id: u64) {
        if let Some(v) = self.image_viewer.as_mut() {
            v.card = Some(block_id);
        }
    }

    /// 轮播图放大后翻一页。正文里的卡片跟着翻，关掉后停在同一页
    pub(super) fn step_viewer(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.image_viewer.as_mut().filter(|v| !v.closing) else { return };
        let fullscreen = v.is_fullscreen();
        let Some(deck) = v.deck.as_mut() else { return };
        if !deck.step(forward) {
            return;
        }
        let deck = deck.clone();
        self.turn_carousel(deck.block_id, deck.current, cx);
        let dir = if forward { motion::ViewDirection::Left } else { motion::ViewDirection::Right };
        let body = self.deck_body(&deck, Some((deck.turns, dir)), window, cx);
        if let ViewerBody::Image(view) = &body {
            view.update(cx, |view, _| view.fullscreen = fullscreen);
        }
        window.focus(&body.focus_handle(cx), cx);
        if let Some(v) = self.image_viewer.as_mut() {
            std::mem::replace(&mut v.body, body).release(cx);
        }
        cx.notify();
    }

    /// 收起图片查看器（退场动画结束后在渲染里真正移除并释放原图）
    pub(in crate::workspace) fn close_image_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.image_viewer.as_mut() else { return };
        if v.closing {
            return;
        }
        v.closing = true;
        v.full_pending = None;
        // 收起不回弹：干脆退回卡片
        if cx.reduce_motion() {
            v.open.jump(0.0);
        } else {
            v.open.animate_to_with(0.0, motion::SPRING_LEAVE);
        }
        if v.entered_os_fullscreen {
            v.entered_os_fullscreen = false;
            window.toggle_fullscreen();
        }
        v.full.animate_to_with(0.0, motion::SPRING_LEAVE);
        if v.card.is_some() && v.card == self.editing_mermaid_id {
            self.mermaid_input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    /// 编辑区 ↔ 全屏
    pub(in crate::workspace) fn toggle_image_viewer_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.image_viewer.as_mut() else { return };
        if v.closing {
            return;
        }
        let entering = match v.full_pending {
            Some((pending_enter, _)) => !pending_enter,
            None => v.full.target() < 0.5,
        };
        let mut toggled_os = false;
        if entering {
            if !window.is_fullscreen() {
                window.toggle_fullscreen();
                v.entered_os_fullscreen = true;
                toggled_os = true;
            }
            if cx.reduce_motion() {
                v.full_pending = None;
                v.full.jump(1.0);
            } else if toggled_os {
                v.full_pending = Some((true, std::time::Instant::now()));
            } else {
                v.full_pending = None;
                v.full.animate_to_with(1.0, motion::SPRING_FULLSCREEN);
            }
        } else {
            if v.entered_os_fullscreen {
                v.entered_os_fullscreen = false;
                window.toggle_fullscreen();
                toggled_os = true;
            }
            if cx.reduce_motion() {
                v.full_pending = None;
                v.full.jump(0.0);
            } else if toggled_os {
                v.full_pending = Some((false, std::time::Instant::now()));
            } else {
                v.full_pending = None;
                v.full.animate_to_with(0.0, motion::SPRING_FULLSCREEN);
            }
        }
        if let ViewerBody::Image(view) = &v.body {
            view.update(cx, |view, cx| {
                view.fullscreen = entering;
                cx.notify();
            });
        }
        cx.notify();
    }

    /// 查看器浮层：位置在编辑卡片、编辑区（盖住侧栏）、整个窗口之间插值，坐标相对工作区根节点。
    pub(in crate::workspace) fn render_image_viewer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // D3D 的纹理释放要等后续几次呈现才真正归还显存：收起后再补画几帧，别等用户下次动鼠标
        if self.image_viewer_flush_frames > 0 {
            self.image_viewer_flush_frames -= 1;
            window.request_animation_frame();
        }
        // 专注模式下编辑区铺满窗口，查看器也不要圆角
        let chrome_hidden = self.chrome_hidden();
        let base_radius = if chrome_hidden { 0.0 } else { theme::PANEL_RADIUS };
        let left_doc = self.show_home || self.image_viewer.as_ref().is_some_and(|v| v.tab != self.active_tab);
        // 图画不出来时播放器会自己关掉
        if let Some(ViewerBody::Player(player)) = self.image_viewer.as_ref().map(|v| &v.body)
            && player.read(cx).closing()
        {
            self.close_image_viewer(window, cx);
        }
        let v = self.image_viewer.as_mut()?;
        if left_doc && v.entered_os_fullscreen {
            v.entered_os_fullscreen = false;
            window.toggle_fullscreen();
        }
        if left_doc || (v.closing && !v.open.is_moving()) {
            if let Some(v) = self.image_viewer.take() {
                v.body.release(cx);
                self.image_viewer_flush_frames = 8;
                window.request_animation_frame();
                self.schedule_memory_reclaim(
                    crate::workspace::substates::ReclaimTier::PostTabClose,
                    window,
                    cx,
                );
            }
            return None;
        }
        if let Some((entering, started)) = v.full_pending {
            if window.is_fullscreen() == entering
                || started.elapsed() >= std::time::Duration::from_millis(90)
            {
                v.full_pending = None;
                v.full.animate_to_with(
                    if entering { 1.0 } else { 0.0 },
                    motion::SPRING_FULLSCREEN,
                );
            } else {
                window.request_animation_frame();
            }
        }
        v.open.on_frame_render();
        v.full.on_frame_render();
        let morphing = v.open.is_moving() || v.full.is_moving() || v.full_pending.is_some();
        if morphing {
            window.request_animation_frame();
        }
        let root = self.workspace_root_bounds.get();
        let panel = self.editor_panel_bounds.get();
        let area = self.editor_area_bounds.get();
        let screen = Bounds::new(root.origin, window.viewport_size());
        // 全屏过渡严格贴合窗口边界 [0, 1]，杜绝越出屏幕边缘造成图框割裂；
        // 展开到编辑区时保留轻微果冻弹入张力
        let f = v.full.value().clamp(0.0, 1.0);
        let t_max = if f > 0.01 || chrome_hidden { 1.0 } else { 1.03 };
        let t = v.open.value().clamp(0.0, t_max);
        // 起点比编辑卡片略收一点，展开时有轻微的放大感
        let inset = px(10.0 * (1.0 - t.min(1.0)));
        let start = Bounds::new(
            panel.origin + point(inset, inset),
            gpui_kit::size((panel.size.width - inset * 2.0).max(px(1.)), (panel.size.height - inset * 2.0).max(px(1.))),
        );
        let rect = lerp_bounds(lerp_bounds(start, area, t), screen, f);
        let radius = base_radius * (1.0 - f);
        let v = self.image_viewer.as_ref()?;
        let content = match &v.body {
            ViewerBody::Image(view) => {
                view.update(cx, |view, _| {
                    view.corner_radius = radius;
                    view.stage_size_override = Some(rect.size);
                });
                view.clone().into_any_element()
            }
            ViewerBody::Table(view) => {
                let fullscreen = v.is_fullscreen();
                let settled = if fullscreen { screen.size } else { area.size };
                let view = view.clone();
                let env = self.table_env(cx);
                view.update(cx, |view, _| view.sync(env, rect.size, settled, fullscreen, radius));
                view.into_any_element()
            }
            ViewerBody::Page(page) => {
                // 内容按最后停下来的大小排，展开、收起和进出全屏时不用每帧重排
                let fullscreen = v.is_fullscreen();
                let settled = if fullscreen { screen.size } else { area.size };
                self.render_page_viewer(page, v.deck.as_ref(), rect.size, settled, fullscreen, radius, window, cx)
            }
            ViewerBody::Player(player) => {
                let fullscreen = v.is_fullscreen();
                let settled = if fullscreen { screen.size } else { area.size };
                self.render_player_viewer(player, rect.size, settled, fullscreen, radius, cx)
            }
        };
        Some(
            div()
                .id("image-viewer-layer")
                .absolute()
                .left(rect.origin.x - root.origin.x)
                .top(rect.origin.y - root.origin.y)
                .w(rect.size.width)
                .h(rect.size.height)
                .rounded(px(radius))
                .overflow_hidden()
                .opacity((t / 0.55).clamp(0.0, 1.0))
                .occlude()
                .child(content)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), gpui_kit::size(px(w), px(h)))
    }

    #[test]
    fn only_the_part_on_screen_is_redrawn_and_it_lands_on_whole_pixels() {
        // 8000×400 的图放大 4 倍，左边拖出去 6000：只画画布那么大
        let (stage, zoom, dpr) = (area(10., 40., 1200., 700.), 4., 1.5);
        let picture = (-6000.3, -200.);
        let region = Region::visible(stage, picture, (8000., 400.), zoom, dpr).unwrap();
        assert_eq!(region.scale, 6.);
        assert_eq!(region.pixels, (1800, 1050));
        let rect = Bounds::new(stage.origin + point(px(picture.0), px(picture.1)), gpui_kit::size(px(32000.), px(1600.)));
        let placed = region.placed(rect, zoom);
        for (got, wanted) in [(placed.left(), 10.), (placed.top(), 40.), (placed.right(), 1210.), (placed.bottom(), 740.)] {
            assert!((f32::from(got) - wanted).abs() < 0.02, "{placed:?}");
        }
        // 图比画布小：只画图那么大；整张拖到外面：不画
        let small = Region::visible(stage, (100., 100.), (50., 20.), zoom, dpr).unwrap();
        assert_eq!((small.origin, small.pixels), ((0., 0.), (300, 120)));
        assert!(Region::visible(stage, (5000., 0.), (50., 20.), zoom, dpr).is_none());
    }

    #[test]
    fn the_blurry_picture_leaves_room_for_the_sharp_piece() {
        let size = |parts: &[Bounds<Pixels>]| parts.iter().map(|part| f32::from(part.size.width) * f32::from(part.size.height)).sum::<f32>();
        let whole = area(0., 0., 100., 80.);
        let hole = area(20., 10., 30., 40.);
        let parts = without(whole, Some(hole));
        assert_eq!(size(&parts), 100. * 80. - 30. * 40.);
        assert!(parts.iter().all(|part| {
            let shared = part.intersect(&hole);
            shared.size.width <= px(0.) || shared.size.height <= px(0.)
        }));
        assert_eq!(without(whole, None), vec![whole]);
        assert_eq!(without(whole, Some(area(200., 0., 10., 10.))), vec![whole]);
        assert!(without(whole, Some(area(-5., -5., 200., 200.))).is_empty());
        // 差一点点没盖满时，边上不留一条糊的
        assert!(without(whole, Some(area(0.01, 0.01, 99.98, 79.98))).is_empty());
    }
}
