//! 会话级沉浸式白板编辑浮层（仅在用户打开编辑时实例化，关闭即彻底释放全部位图与显存）：
//! - 挂载在 `MarkdownWorkspace` 顶层，不新建 OS 窗口与第二套 SwapChain，节省 25~50 MB 显存；
//! - 独立 GPUI `Entity` 实现 `EntityInputHandler`（中文 IME 候选框紧随画布光标）；
//! - 双层合成（静态底图层 + 紧贴脏矩形的活动透明层）：拖动元素/选区/闪烁光标/激光笔时底图零重绘、零上传；
//! - 每次替换图层与 `Drop` 时均通过 `image_cache::queue_drop_image` 释放 GPU 纹理；
//! - `Drop` 时关闭 `WHITEBOARD_ACTIVE` 门控，退出后普通 Markdown 编辑零拦截开销。

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
mod comments;
mod export_ui;
mod find_ui;
mod input;
mod mermaid_ui;
mod palette;
mod ui;

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::{DialogDescription, DialogFooter, DialogTitle};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{ActiveTheme, Sizable, WindowExt, v_flex};
use gpui_kit::{
    Bounds, Context, CursorStyle, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, FontWeight, Hsla, MouseButton, Pixels, Point as GpuiPoint, Render, RenderImage,
    Rgba, ScrollHandle, SharedString, Subscription, Task, UTF16Selection, Window, canvas, div, point,
    prelude::*, px, rgba, size,
};
use image::{Frame, RgbaImage};
use tiny_skia::Pixmap;

use crate::Shell;
use crate::media::image_cache;
use crate::ui::{motion, theme};
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::core::model::{
    Color, Element, Handle, Kind, Rect, SELECTION_PADDING, Vec2, handles_beside, vec2,
};
use crate::whiteboard::core::layout;
use crate::whiteboard::core::text_edit;
use crate::whiteboard::interaction::editor::{Editor, Hover, Modifiers, Tool};
use crate::whiteboard::render::cursor::ToolCursor;
use crate::whiteboard::render::glyphs::{self, Glyph};
use crate::whiteboard::render::{Camera, Renderer, View, footprint, measure};
use crate::whiteboard::platform;

pub(super) fn hsla_to_color(c: Hsla) -> Color {
    let rgba = Rgba::from(c);
    Color(
        (rgba.r.clamp(0., 1.) * 255.).round() as u8,
        (rgba.g.clamp(0., 1.) * 255.).round() as u8,
        (rgba.b.clamp(0., 1.) * 255.).round() as u8,
    )
}

/// 编辑层铺在编辑区卡片里（外框 1px 描边）：里面的底色和画布按这个圆角画
pub(super) const INNER_RADIUS: f32 = theme::PANEL_RADIUS - 1.;
/// 激光笔轨迹留多久、多久刷新一次、相邻采样点至少隔多远（屏幕像素）；演示模式的激光笔也用这一套
pub(crate) const LASER_LIFE: Duration = Duration::from_millis(1200);
pub(crate) const LASER_TICK: Duration = Duration::from_millis(16);
pub(crate) const LASER_SPACING: f32 = 1.5;
const ERASE_FADE: f32 = 0.25;
const WHEEL_LINE: f32 = 40.;
const WHEEL_ZOOM: f32 = 1.1;
const BUTTON_ZOOM: f32 = 1.25;
const NUDGE: f32 = 1.;
const NUDGE_FAST: f32 = 10.;
/// 缩放停下来多久后把矢量图和字重画清楚
const SHARPEN_DELAY: Duration = Duration::from_millis(120);
/// 重画之前分几次备好清楚的字：每次最多花多久，两次之间让出多久
const SHARPEN_SLICE: Duration = Duration::from_millis(6);
const SHARPEN_PAUSE: Duration = Duration::from_millis(4);
const NOTICE_TIME: Duration = Duration::from_secs(3);

/// 选了填充方式但还没有背景色时用的颜色，否则点了看不出变化
const DEFAULT_FILL: Color = Color(0xa5, 0xd8, 0xff);

/// 白板会话关闭时的回传结果。
pub struct SessionOutcome {
    /// 若用户修改了内容且确认保存，返回最终元素列表；否则为 `None`。
    pub saved_elements: Option<Vec<Element>>,
    /// 往返保留的未知元素、关联文件与 appState。
    pub extras: SceneExtras,
    /// 用户在属性面板点了「前往设置」去下载手写字体。
    pub open_font_settings: bool,
}

type RequestCloseCallback = Box<dyn FnOnce(&mut Window, &mut gpui_kit::App)>;

fn save_output_hash(elements: &[Element], extras: &SceneExtras) -> u64 {
    let serialized = file::save_compact_with_extras(elements, extras, measure);
    let mut hasher = DefaultHasher::new();
    serialized.hash(&mut hasher);
    hasher.finish()
}

/// 激光笔轨迹上的一个采样点；`start` 表示新的一笔从这里开始
pub(crate) struct LaserPoint {
    pub(crate) at: Vec2,
    pub(crate) born: Instant,
    pub(crate) start: bool,
}

/// 把激光笔轨迹画到位图上：每一笔单独连线，越旧越细，过了 `LASER_LIFE` 的点调用方先删掉
fn draw_laser_trail(renderer: &Renderer, target: &mut Pixmap, points: &[LaserPoint], view: &View, now: Instant) {
    for stroke in laser_strokes(points, now) {
        renderer.draw_laser(target, &stroke, view);
    }
}

/// 激光点按笔分开（每次按下开始新的一笔），每个点带上浓淡：刚画的 1，到 `LASER_LIFE` 时淡到 0
pub(crate) fn laser_strokes(points: &[LaserPoint], now: Instant) -> Vec<Vec<(Vec2, f32)>> {
    let mut strokes: Vec<Vec<(Vec2, f32)>> = Vec::new();
    for pt in points {
        if pt.start || strokes.is_empty() {
            strokes.push(Vec::new());
        }
        let age = now.duration_since(pt.born).as_secs_f32() / LASER_LIFE.as_secs_f32();
        if let Some(stroke) = strokes.last_mut() {
            stroke.push((pt.at, 1. - age));
        }
    }
    strokes
}

/// tiny-skia 画好的透明位图交给 GPUI 显示：tiny-skia 是预乘 BGRA，GPUI `RenderImage` 采样要非预乘 BGRA，
/// 原地反预乘，半透明边缘才不发暗
fn overlay_render_image(pixmap: Pixmap) -> Option<Arc<RenderImage>> {
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut raw = pixmap.take();
    for pixel in raw.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a > 0 && a < 255 {
            let a32 = u32::from(a);
            pixel[0] = ((u32::from(pixel[0]) * 255 + a32 / 2) / a32).min(255) as u8;
            pixel[1] = ((u32::from(pixel[1]) * 255 + a32 / 2) / a32).min(255) as u8;
            pixel[2] = ((u32::from(pixel[2]) * 255 + a32 / 2) / a32).min(255) as u8;
        }
    }
    let img = RgbaImage::from_raw(width, height, raw)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(img)])))
}

fn random_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        ^ std::process::id() as u64
}

fn to_modifiers(m: &gpui_kit::Modifiers) -> Modifiers {
    Modifiers { shift: m.shift }
}

struct FrameLayers {
    base: Arc<RenderImage>,
    overlay: Option<(Bounds<Pixels>, Arc<RenderImage>)>,
}

fn expand_rect(slot: &mut Option<Rect>, r: Rect) {
    *slot = Some(match *slot {
        Some(existing) => existing.union(r),
        None => r,
    });
}

fn scene_rect_to_screen(r: Rect, cam: Camera) -> Rect {
    let tl = cam.to_screen(vec2(r.x, r.y));
    let br = cam.to_screen(vec2(r.x + r.w, r.y + r.h));
    Rect {
        x: tl.x.min(br.x),
        y: tl.y.min(br.y),
        w: (br.x - tl.x).abs(),
        h: (br.y - tl.y).abs(),
    }
}

fn scene_pt_to_screen_rect(p: Vec2, cam: Camera, pad_px: f32) -> Rect {
    let s = cam.to_screen(p);
    Rect {
        x: s.x - pad_px,
        y: s.y - pad_px,
        w: pad_px * 2.,
        h: pad_px * 2.,
    }
}

pub struct WhiteboardSession {
    editor: Editor,
    renderer: Renderer,
    focus: FocusHandle,
    origin: Vec2,
    size: Vec2,
    mouse: Vec2,
    hover: Hover,
    /// 底图层（静态非活动元素），仅当底图元素或镜头变化时重画并上传 GPU
    base_layer: Option<(u64, Arc<RenderImage>)>,
    /// 底图里有矢量图或者字是缩放途中拉伸的，停下来要重画清楚
    base_stretched: bool,
    /// 清楚的字备好了，下一帧可以重画
    sharp_ready: bool,
    last_zoom: Option<f32>,
    sharpen: Option<Task<()>>,
    /// 活动/浮层（拖拽元素、选框、手柄、套索、吸附、查找高亮、文字选区/光标、激光笔），仅覆盖紧贴脏矩形
    overlay_layer: Option<(u64, Bounds<Pixels>, Arc<RenderImage>)>,
    extras: SceneExtras,
    initial_save_hash: u64,
    /// 最近一次交给崩溃恢复的画布内容
    autosaved: Vec<Element>,
    outcome_taken: bool,
    open_font_settings: bool,
    discarded: bool,
    initial_fit_done: bool,
    notice: Option<SharedString>,
    /// 底部的提示是不是还该显示；不该显示了 `notice` 仍留着，退场时接着画
    notice_open: bool,
    notice_serial: u64,
    laser: Vec<LaserPoint>,
    laser_down: bool,
    laser_ticking: bool,
    caret_since: Instant,
    caret_key: Option<(String, usize, usize, usize)>,
    blinking: bool,
    over_text: bool,
    find: find_ui::Find,
    /// 镜头正在平滑移动
    glide: Option<find_ui::Glide>,
    /// 画着的属性面板和旁边的弹层，收起以后留到退场画完
    panel_shown: Option<ui::PanelState>,
    popover_shown: Option<ui::StylePopover>,
    find_input: Entity<InputState>,
    comments: comments::Comments,
    comment_input: Entity<TextareaState>,
    props_scroll: ScrollHandle,
    /// 打开着的色板（改哪个颜色）；点画布、按 Esc 收起
    picker: Option<palette::ColorTarget>,
    /// 打开着的端点弹层：`true` 终点、`false` 起点
    heads_picker: Option<bool>,
    opacity_slider: Entity<SliderState>,
    opacity_input: Entity<InputState>,
    hex_input: Entity<InputState>,
    glyph_cache: RefCell<HashMap<(Glyph, u32, Color), Arc<RenderImage>>>,
    /// 打开着的导出对话框
    export: Option<export_ui::ExportDialog>,
    /// 打开着的导入 Mermaid 对话框和它的输入框
    mermaid: Option<mermaid_ui::MermaidDialog>,
    mermaid_input: Entity<TextareaState>,
    default_dir: PathBuf,
    /// 从画布上按下、还没松开的鼠标键
    pressed: Option<MouseButton>,
    /// 还在后台读、没加到画布上的东西，一批一个
    importing: Vec<Arc<input::Import>>,
    /// 要求完成并保存时还有东西没读完：等它们加上来再收尾
    finish_when_imported: Option<bool>,
    on_request_close: Option<RequestCloseCallback>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for WhiteboardSession {
    fn drop(&mut self) {
        platform::set_whiteboard_active(false);
        if let Some((_, img)) = self.base_layer.take() {
            image_cache::queue_drop_image(img);
        }
        if let Some((_, _, img)) = self.overlay_layer.take() {
            image_cache::queue_drop_image(img);
        }
        if let Some(mut dialog) = self.export.take() {
            dialog.release();
        }
        if let Some(mut dialog) = self.mermaid.take() {
            dialog.release();
        }
        for (_, img) in self.glyph_cache.borrow_mut().drain() {
            image_cache::queue_drop_image(img);
        }
    }
}

impl Focusable for WhiteboardSession {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl WhiteboardSession {
    pub fn new(
        initial_elements: Vec<Element>,
        extras: SceneExtras,
        default_dir: PathBuf,
        on_request_close: RequestCloseCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        platform::set_whiteboard_active(true);
        let mut editor = Editor::new(measure, random_seed());
        editor.today = platform::today();
        if !initial_elements.is_empty() {
            editor.restore(initial_elements);
        }
        // 在 editor.restore() 规范化之后按实际保存字符串算哈希，确保打开不改直接关闭判定为未修改，
        // 且覆盖 frame / start_bind / end_bind / passthrough / appState 全部持久化字段
        let initial_save_hash = save_output_hash(&editor.elements, &extras);
        let autosaved = editor.elements.clone();
        let locale = cx.global::<Shell>().locale;
        let find_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("wb_find_placeholder"))
        });
        let comment_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
        });
        let opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(editor.shown_style().opacity as f32)
        });
        let mermaid_input = cx.new(|cx| TextareaState::new(window, cx));
        let opacity_input = cx.new(|cx| InputState::new(window, cx));
        let hex_input = cx.new(|cx| InputState::new(window, cx));
        let mut subs = vec![
            cx.subscribe(&find_input, Self::find_typed),
            cx.subscribe(&comment_input, Self::comment_typed),
            cx.subscribe(&mermaid_input, Self::mermaid_typed),
            cx.subscribe(&opacity_slider, Self::opacity_dragged),
            cx.subscribe(&opacity_input, Self::opacity_typed),
            cx.subscribe(&hex_input, Self::hex_typed),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        subs.push(cx.on_blur(&focus, window, |this, _, cx| this.keys_lost(cx)));
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.keys_lost(cx);
            }
        }));

        if let Some(mut gestures) = platform::touch_gestures(window) {
            cx.spawn(async move |this, cx| {
                while let Some(gesture) = gestures.next().await {
                    if this.update(cx, |this, cx| this.touch_gesture(gesture, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        Self {
            editor,
            renderer: Renderer::default(),
            focus,
            origin: Vec2::default(),
            size: vec2(1000., 680.),
            mouse: Vec2::default(),
            hover: Hover::Nothing,
            base_layer: None,
            base_stretched: false,
            sharp_ready: false,
            last_zoom: None,
            sharpen: None,
            overlay_layer: None,
            extras,
            initial_save_hash,
            autosaved,
            outcome_taken: false,
            open_font_settings: false,
            discarded: false,
            initial_fit_done: false,
            notice: None,
            notice_open: false,
            notice_serial: 0,
            laser: Vec::new(),
            laser_down: false,
            laser_ticking: false,
            caret_since: Instant::now(),
            caret_key: None,
            blinking: false,
            over_text: false,
            find: find_ui::Find::default(),
            glide: None,
            panel_shown: None,
            popover_shown: None,
            find_input,
            comments: comments::Comments::default(),
            comment_input,
            props_scroll: ScrollHandle::new(),
            picker: None,
            heads_picker: None,
            opacity_slider,
            opacity_input,
            hex_input,
            glyph_cache: RefCell::new(HashMap::new()),
            export: None,
            mermaid: None,
            mermaid_input,
            default_dir,
            pressed: None,
            importing: Vec::new(),
            finish_when_imported: None,
            on_request_close: Some(on_request_close),
            _subscriptions: subs,
        }
    }

    /// 是否有相对打开时的未保存修改（基于实际序列化输出哈希判断）。
    pub fn has_changes(&mut self) -> bool {
        self.editor.commit_text();
        save_output_hash(&self.editor.elements, &self.extras) != self.initial_save_hash
    }

    /// 获取或渲染缓存的属性面板矢量小图标（按 `(Glyph, scale_pct, ink)` 缓存，关闭会话时统一回收 GPU 纹理）。
    pub(super) fn glyph_image(&self, glyph: Glyph, scale: f32, ink: Color) -> Option<Arc<RenderImage>> {
        let scale_q = (scale.clamp(1.0, 4.0) * 100.0).round() as u32;
        let key = (glyph, scale_q, ink);
        if let Some(hit) = self.glyph_cache.borrow().get(&key) {
            return Some(hit.clone());
        }
        let img = glyphs::render_image(glyph, scale_q as f32 / 100.0, ink)?;
        self.glyph_cache.borrow_mut().insert(key, img.clone());
        Some(img)
    }

    /// 右上角 X 按钮「放弃修改」：无修改直接关闭；有修改时弹确认弹窗，确认后置 `discarded = true` 丢弃改动关闭。
    pub(super) fn request_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_changes() {
            self.discarded = true;
            self.finish_session(false, window, cx);
            return;
        }
        let locale = cx.global::<Shell>().locale;
        let title = locale.text("wb_discard").to_string();
        let desc = locale.text("wb_discard_confirm");
        let cancel_label = locale.text("cancel");
        let discard_label = locale.text("wb_discard");
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _window, cx| {
            let dark = theme::is_dark(cx);
            let border_c = rgba(if dark { 0xffffff1a } else { 0x0f172a14 });
            let weak_ok = weak.clone();
            let title = title.clone();
            let footer = DialogFooter::new()
                .font(theme::ui_font())
                .w_full()
                .items_center()
                .justify_end()
                .gap_2()
                .px(px(24.))
                .pt(px(20.))
                .pb(px(24.))
                .child(
                    Button::new("wb-discard-cancel")
                        .outline()
                        .small()
                        .label(cancel_label)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("wb-discard-ok")
                        .danger()
                        .small()
                        .label(discard_label)
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = weak_ok.update(cx, |this, cx| {
                                this.discarded = true;
                                this.finish_session(false, window, cx);
                            });
                        }),
                );
            alert
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .close_button(false)
                .keyboard(true)
                .centered()
                .width(px(420.))
                .p_0()
                .gap_0()
                .rounded(px(12.))
                .bg(cx.theme().popover)
                .border_color(border_c)
                .overflow_hidden()
                .content(move |content, _, cx| {
                    let pal = theme::palette(cx);
                    content.child(
                        v_flex()
                            .font(theme::ui_font())
                            .w_full()
                            .gap(px(8.))
                            .px(px(24.))
                            .pt(px(24.))
                            .child(
                                DialogTitle::new()
                                    .text_size(px(16.))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(title.clone()),
                            )
                            .child(
                                DialogDescription::new()
                                    .text_size(px(13.5))
                                    .line_height(px(21.))
                                    .text_color(pal.text_muted)
                                    .child(desc),
                            ),
                    )
                })
                .footer(footer)
        });
    }

    /// 同步收尾入口：取出最终结果（幂等，只产出一次），供工作区立即写回文档后再释放会话。
    /// 第一帧画布已经画好（首帧要整张光栅化，较慢）：宿主据此再开始进场动画，免得动画被首帧吞掉
    pub fn first_frame_ready(&self) -> bool {
        self.base_layer.is_some()
    }

    /// 供崩溃恢复用：画布从上次取过之后又变了，就给出当前内容。正在输入的文字不打断，落笔后才算
    pub fn autosave_snapshot(&mut self) -> Option<(Vec<Element>, SceneExtras)> {
        if self.outcome_taken || self.discarded || self.autosaved == self.editor.elements {
            return None;
        }
        self.autosaved.clone_from(&self.editor.elements);
        Some((self.autosaved.clone(), self.extras.clone()))
    }

    pub fn take_outcome(&mut self, cx: &mut Context<Self>) -> Option<SessionOutcome> {
        if self.outcome_taken {
            return None;
        }
        // 切标签、关窗也走这里：写了一半的评论或回复先发出去
        self.settle_comments(cx);
        if !self.discarded {
            self.settle_imports(cx);
        }
        self.outcome_taken = true;
        self.on_request_close = None;
        self.editor.commit_text();
        platform::set_whiteboard_active(false);
        let saved_elements = if self.discarded {
            None
        } else {
            let current_hash = save_output_hash(&self.editor.elements, &self.extras);
            (current_hash != self.initial_save_hash).then(|| self.editor.elements.clone())
        };
        Some(SessionOutcome {
            saved_elements,
            extras: std::mem::take(&mut self.extras),
            open_font_settings: self.open_font_settings,
        })
    }

    pub(super) fn finish_session(
        &mut self,
        open_font_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.importing.is_empty() && !self.discarded {
            // 刚贴的图、刚拖进来的文件还在后台读：读完加上画布再收尾，不能丢下
            self.finish_when_imported = Some(open_font_settings);
            return;
        }
        self.open_font_settings = open_font_settings;
        // 写了一半的评论或回复也算内容：收尾前发出去，和点别处落笔一致
        self.settle_comments(cx);
        if let Some(req) = self.on_request_close.take() {
            // 必须用窗口级 defer：`cx.defer_in` 执行回调时仍借用着本会话实体，
            // 而工作区收尾要 `session.update(take_outcome)`，重入更新会 panic（Windows 上表现为 0xc0000409 闪退）
            window.defer(cx, move |window, cx| req(window, cx));
        }
    }

    fn local(&self, position: GpuiPoint<Pixels>) -> Vec2 {
        vec2(f32::from(position.x), f32::from(position.y)) - self.origin
    }

    fn after(&mut self, cx: &mut Context<Self>) {
        self.refresh_find();
        self.keep_blinking(cx);
        cx.notify();
    }

    fn caret_shown(&self) -> bool {
        platform::caret_blink().is_none_or(|period| {
            (self.caret_since.elapsed().as_millis() / period.as_millis().max(1)).is_multiple_of(2)
        })
    }

    fn keep_blinking(&mut self, cx: &mut Context<Self>) {
        let Some(period) = platform::caret_blink() else {
            return;
        };
        if self.blinking || self.editor.editing.is_none() {
            return;
        }
        self.blinking = true;
        let until_toggle = move |since: Instant| {
            period - Duration::from_millis((since.elapsed().as_millis() % period.as_millis().max(1)) as u64)
        };
        let mut wait = until_toggle(self.caret_since);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |this, cx| {
                    if this.editor.editing.is_none() {
                        this.blinking = false;
                        return None;
                    }
                    cx.notify();
                    Some(until_toggle(this.caret_since))
                });
                match next {
                    Ok(Some(next)) => wait = next,
                    _ => break,
                }
            }
        })
        .detach();
    }

    // ---- 面板上的滑块和输入框 ----

    fn opacity_dragged(&mut self, _: Entity<SliderState>, event: &SliderEvent, cx: &mut Context<Self>) {
        match event {
            SliderEvent::Change(value) => {
                let opacity = value.end().round().clamp(0., 100.) as u8;
                // 拖动过程中的每一步不单独记撤销
                self.editor.begin_adjusting();
                self.editor.set_style(|style| style.opacity = opacity);
                cx.notify();
            }
            SliderEvent::Release(_) => {
                self.editor.end_adjusting();
                self.after(cx);
            }
        }
    }

    fn opacity_typed(&mut self, input: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                if let Ok(value) = input.read(cx).value().trim().parse::<f32>() {
                    let opacity = value.round().clamp(0., 100.) as u8;
                    self.editor.begin_adjusting();
                    self.editor.set_style(|style| style.opacity = opacity);
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } | InputEvent::Blur => {
                self.editor.end_adjusting();
                self.after(cx);
            }
            InputEvent::Focus => {}
        }
    }

    fn hex_typed(&mut self, input: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                let typed = input.read(cx).value();
                let color = Color::parse(&format!("#{}", typed.trim().trim_start_matches('#')));
                if let (Some(color), Some(target)) = (color, self.picker) {
                    self.editor.begin_adjusting();
                    target.set(&mut self.editor, Some(color));
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } | InputEvent::Blur => {
                self.editor.end_adjusting();
                self.after(cx);
            }
            InputEvent::Focus => {}
        }
    }

    /// 选中的元素变了，面板上的滑块和输入框跟着显示它的值。正在输入的框不动。
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let style = self.editor.shown_style();
        let opacity = style.opacity as f32;
        if self.opacity_slider.read(cx).value().end() != opacity {
            self.opacity_slider
                .update(cx, |slider, cx| slider.set_value(opacity, window, cx));
        }
        let show = |input: &Entity<InputState>, text: String, window: &mut Window, cx: &mut Context<Self>| {
            let focused = input.focus_handle(cx).is_focused(window);
            if !focused && input.read(cx).value().as_ref() != text.as_str() {
                input.update(cx, |input, cx| input.set_value(SharedString::from(text), window, cx));
            }
        };
        show(&self.opacity_input, style.opacity.to_string(), window, cx);
        if let Some(target) = self.picker {
            let hex = target
                .get(&self.editor)
                .map_or(String::new(), |color| color.hex()[1..].to_string());
            show(&self.hex_input, hex, window, cx);
        }
    }

    /// 收起色板与端点弹层（点画布、按 Esc、点工具栏时）。
    fn close_popovers(&mut self) -> bool {
        let open = self.picker.is_some() || self.heads_picker.is_some();
        self.picker = None;
        self.heads_picker = None;
        open
    }

    fn act(&mut self, window: &mut Window, cx: &mut Context<Self>, action: impl FnOnce(&mut Editor)) {
        action(&mut self.editor);
        window.focus(&self.focus, cx);
        self.after(cx);
    }

    fn notify_user(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        self.notice_open = true;
        self.notice_serial += 1;
        let serial = self.notice_serial;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            let _ = this.update(cx, |this, cx| {
                if this.notice_serial == serial {
                    this.notice_open = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ---- 双层合成绘制（底图层 + 脏矩形活动层） ----

    /// 等缩放停稳，一小段一小段地备好清楚的字，再重画。
    fn sharpen_later(scale: f32, dark: bool, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHARPEN_DELAY).await;
            let mut next = Some(0);
            while let Some(from) = next {
                let Ok(rest) = this.update(cx, |this, _| {
                    let view = View { camera: this.editor.camera, scale, dark, bgra: true };
                    let area = ((this.size.x * scale).round() as u32, (this.size.y * scale).round() as u32);
                    this.renderer.prepare_texts(&this.editor.elements, from, &view, area, SHARPEN_SLICE)
                }) else {
                    return;
                };
                next = rest;
                if next.is_some() {
                    cx.background_executor().timer(SHARPEN_PAUSE).await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.sharp_ready = true;
                cx.notify();
            });
        })
    }

    fn frame(
        &mut self,
        bounds: Bounds<Pixels>,
        scale: f32,
        dark: bool,
        accent: Color,
        canvas_bg: Color,
    ) -> Option<FrameLayers> {
        self.origin = vec2(f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        self.size = vec2(f32::from(bounds.size.width), f32::from(bounds.size.height));
        if !self.initial_fit_done && self.size.x > 64. && self.size.y > 64. {
            self.initial_fit_done = true;
            if !self.editor.elements.is_empty() {
                self.editor.fit(self.size);
            }
        }
        let marks = self.find_marks();
        let caret_key = self
            .editor
            .editing_text()
            .map(|(content, edit)| (edit.id.clone(), edit.cursor, edit.anchor, content.len()));
        if caret_key != self.caret_key {
            self.caret_key = caret_key;
            self.caret_since = Instant::now();
        }
        let caret_shown = self.caret_shown();
        let width = (self.size.x * scale).round().max(1.) as u32;
        let height = (self.size.y * scale).round().max(1.) as u32;
        let editor = &self.editor;
        let view = View {
            camera: editor.camera,
            scale,
            dark,
            bgra: true,
        };
        let font_epoch = platform::hand_font_epoch();
        let active = editor.active();
        let zooming = self.last_zoom.replace(view.camera.zoom).is_some_and(|zoom| zoom != view.camera.zoom);
        if zooming {
            self.sharp_ready = false;
        }
        // 停下来到备好清楚的字之前也先用拉伸的，不然鼠标一动就会提前重画全部的字
        let hurry = zooming || (self.base_stretched && !self.sharp_ready);
        self.renderer.begin_frame(hurry);

        // 1. 底图层：仅包含非活动元素，拖动/选框/光标闪烁/激光笔均不触发底图重绘与上传
        let mut base_hasher = DefaultHasher::new();
        (width, height, dark, canvas_bg, scale.to_bits(), font_epoch).hash(&mut base_hasher);
        for value in [view.camera.scroll.x, view.camera.scroll.y, view.camera.zoom] {
            value.to_bits().hash(&mut base_hasher);
        }
        for element in editor.elements.iter().filter(|el| !active.contains(el.id.as_str())) {
            element.hash_all(&mut base_hasher);
        }
        let base_key = base_hasher.finish();

        let base_image = if let Some((cached, img)) = &self.base_layer
            && *cached == base_key
            && (hurry || !self.base_stretched)
        {
            img.clone()
        } else {
            let mut pixmap = Pixmap::new(width, height)?;
            view.clear_color(&mut pixmap, canvas_bg);
            for element in editor.elements.iter().filter(|el| !active.contains(el.id.as_str())) {
                self.renderer.draw(&mut pixmap, element, &view, 1.);
            }
            self.renderer.trim(&editor.elements);
            self.base_stretched = self.renderer.stretched;
            let img = RgbaImage::from_raw(width, height, pixmap.take())?;
            let img = Arc::new(RenderImage::new(vec![Frame::new(img)]));
            if let Some((_, old)) = self.base_layer.replace((base_key, img.clone())) {
                image_cache::queue_drop_image(old);
            }
            img
        };
        if !self.base_stretched || zooming {
            // 不缺清楚的字了，或者又开始缩放，之前备的不算
            self.sharpen = None;
        }
        // 活动层只有正在改的几个元素，直接画清楚；导出预览也用同一个 renderer
        self.renderer.hurry = false;

        // 2. 活动层：收集本帧需叠加绘制的动态内容并计算紧贴脏矩形
        let has_active = !active.is_empty();
        let show_selection = editor.selects() && editor.editing.is_none() && !editor.selected.is_empty();
        let text_sel = editor.text_selection();
        let caret = editor.caret().filter(|_| caret_shown);
        let has_overlay = has_active
            || !marks.is_empty()
            || show_selection
            || editor.marquee().is_some()
            || editor.lasso().is_some()
            || editor.snap.is_some()
            || text_sel.is_some()
            || caret.is_some()
            || !self.laser.is_empty();

        if !has_overlay {
            if let Some((_, _, old)) = self.overlay_layer.take() {
                image_cache::queue_drop_image(old);
            }
            return Some(FrameLayers {
                base: base_image,
                overlay: None,
            });
        }

        let mut ov_hasher = DefaultHasher::new();
        (
            width,
            height,
            dark,
            scale.to_bits(),
            font_epoch,
            accent,
            f32::from(bounds.origin.x).to_bits(),
            f32::from(bounds.origin.y).to_bits(),
        )
            .hash(&mut ov_hasher);
        for value in [view.camera.scroll.x, view.camera.scroll.y, view.camera.zoom] {
            value.to_bits().hash(&mut ov_hasher);
        }
        for element in editor.elements.iter().filter(|el| active.contains(el.id.as_str())) {
            element.hash_all(&mut ov_hasher);
        }
        editor.selected.hash(&mut ov_hasher);
        // 选中框/手柄与查找高亮都画在活动层：它们所依附元素的几何（方向键微移、撤销、改描边等不经拖拽的修改）
        // 也必须进入缓存键，否则底图已更新而活动层仍复用旧位置的选中框
        show_selection.hash(&mut ov_hasher);
        if show_selection {
            let (loose, groups) = editor.selection_outlines();
            for element in &loose {
                element.hash_all(&mut ov_hasher);
            }
            for area in groups.iter().chain(editor.selection_frame().as_ref()) {
                for v in [area.x, area.y, area.w, area.h] {
                    v.to_bits().hash(&mut ov_hasher);
                }
            }
        }
        for (id, quads, current) in &marks {
            id.hash(&mut ov_hasher);
            current.hash(&mut ov_hasher);
            if let Some(el) = editor.element(id) {
                el.hash_all(&mut ov_hasher);
            }
            for corner in quads.iter().flatten() {
                (corner.x.to_bits(), corner.y.to_bits()).hash(&mut ov_hasher);
            }
        }
        editor.erasing().hash(&mut ov_hasher);
        editor.marquee().is_some().hash(&mut ov_hasher);
        if let Some(m) = editor.marquee() {
            for v in [m.x, m.y, m.w, m.h] {
                v.to_bits().hash(&mut ov_hasher);
            }
        }
        if let Some(lasso) = editor.lasso() {
            lasso.len().hash(&mut ov_hasher);
            for pt in lasso {
                (pt.x.to_bits(), pt.y.to_bits()).hash(&mut ov_hasher);
            }
        } else {
            0usize.hash(&mut ov_hasher);
        }
        if let Some(snap) = &editor.snap {
            true.hash(&mut ov_hasher);
            snap.target.hash(&mut ov_hasher);
            if let Some(p) = snap.point {
                (p.x.to_bits(), p.y.to_bits()).hash(&mut ov_hasher);
            }
            if let Some((a, b)) = snap.guide {
                (a.x.to_bits(), a.y.to_bits(), b.x.to_bits(), b.y.to_bits()).hash(&mut ov_hasher);
            }
        } else {
            false.hash(&mut ov_hasher);
        }
        self.caret_key.hash(&mut ov_hasher);
        caret_shown.hash(&mut ov_hasher);
        self.laser.len().hash(&mut ov_hasher);
        marks.len().hash(&mut ov_hasher);
        self.find.open.hash(&mut ov_hasher);
        if self.find.open {
            self.find.query.hash(&mut ov_hasher);
            self.find.current.hash(&mut ov_hasher);
        }
        match self.hover {
            Hover::Nothing => 0u8.hash(&mut ov_hasher),
            Hover::Element => 1u8.hash(&mut ov_hasher),
            Hover::Handle(handle, _) => {
                2u8.hash(&mut ov_hasher);
                handle.hash(&mut ov_hasher);
            }
        }
        let ov_key = ov_hasher.finish();

        if self.laser.is_empty()
            && let Some((cached, ov_bounds, img)) = &self.overlay_layer
            && *cached == ov_key
        {
            return Some(FrameLayers {
                base: base_image,
                overlay: Some((*ov_bounds, img.clone())),
            });
        }

        // 计算覆盖全部活动内容的屏幕逻辑脏矩形（预留足够外边距覆盖手柄/描边/光晕/箭头）
        let cam = view.camera;
        let mut dirty: Option<Rect> = None;
        for (id, quads, _) in &marks {
            if let Some(el) = editor.element(id) {
                expand_rect(&mut dirty, scene_rect_to_screen(footprint(el), cam).expanded(8.));
            }
            for quad in quads {
                for corner in quad {
                    expand_rect(&mut dirty, scene_pt_to_screen_rect(*corner, cam, 8.));
                }
            }
        }
        for element in editor.elements.iter().filter(|el| active.contains(el.id.as_str())) {
            expand_rect(&mut dirty, scene_rect_to_screen(footprint(element), cam).expanded(24.));
        }
        let mut single_sel = false;
        let mut loose_sel: Vec<&Element> = Vec::new();
        let mut group_sel: Vec<Rect> = Vec::new();
        if show_selection {
            single_sel = editor.selected.len() == 1;
            let (loose, groups) = editor.selection_outlines();
            for element in &loose {
                expand_rect(
                    &mut dirty,
                    scene_rect_to_screen(element.aabb(), cam).expanded(SELECTION_PADDING + 18.),
                );
                if single_sel {
                    let label = (element.kind.is_linear() && !element.text.is_empty()).then(|| {
                        layout::label_box(element, &layout::layout(element, measure), measure)
                    });
                    for (_, pos) in handles_beside(element, cam.zoom, label) {
                        expand_rect(&mut dirty, scene_pt_to_screen_rect(pos, cam, 18.));
                    }
                }
            }
            for area in &groups {
                expand_rect(
                    &mut dirty,
                    scene_rect_to_screen(*area, cam).expanded(SELECTION_PADDING + 10.),
                );
            }
            if !single_sel
                && let Some(area) = editor.selection_frame()
            {
                expand_rect(
                    &mut dirty,
                    scene_rect_to_screen(area, cam).expanded(SELECTION_PADDING + 10.),
                );
            }
            loose_sel = loose;
            group_sel = groups;
        }
        if let Some(area) = editor.marquee() {
            expand_rect(&mut dirty, scene_rect_to_screen(area, cam).expanded(6.));
        }
        if let Some(outline) = editor.lasso() {
            for pt in outline {
                expand_rect(&mut dirty, scene_pt_to_screen_rect(*pt, cam, 8.));
            }
        }
        if let Some(snap) = &editor.snap {
            if let Some(target) = snap.target.as_deref().and_then(|id| editor.element(id)) {
                expand_rect(&mut dirty, scene_rect_to_screen(target.aabb(), cam).expanded(18.));
            }
            if let Some(pt) = snap.point {
                expand_rect(&mut dirty, scene_pt_to_screen_rect(pt, cam, 14.));
            }
            if let Some((from, to)) = snap.guide {
                expand_rect(&mut dirty, scene_pt_to_screen_rect(from, cam, 6.));
                expand_rect(&mut dirty, scene_pt_to_screen_rect(to, cam, 6.));
            }
        }
        if let Some((_, quads)) = &text_sel {
            for quad in quads {
                for corner in quad {
                    expand_rect(&mut dirty, scene_pt_to_screen_rect(*corner, cam, 8.));
                }
            }
        }
        if let Some((top, bottom, _)) = caret {
            expand_rect(&mut dirty, scene_pt_to_screen_rect(top, cam, 8.));
            expand_rect(&mut dirty, scene_pt_to_screen_rect(bottom, cam, 8.));
        }
        for pt in &self.laser {
            expand_rect(&mut dirty, scene_pt_to_screen_rect(pt.at, cam, 14.));
        }

        let Some(dirty) = dirty else {
            if let Some((_, _, old)) = self.overlay_layer.take() {
                image_cache::queue_drop_image(old);
            }
            return Some(FrameLayers {
                base: base_image,
                overlay: None,
            });
        };

        let px_x0 = (dirty.x * scale).floor().clamp(0., width as f32) as u32;
        let px_y0 = (dirty.y * scale).floor().clamp(0., height as f32) as u32;
        let px_x1 = ((dirty.x + dirty.w) * scale).ceil().clamp(0., width as f32) as u32;
        let px_y1 = ((dirty.y + dirty.h) * scale).ceil().clamp(0., height as f32) as u32;
        if px_x1 <= px_x0 || px_y1 <= px_y0 {
            if let Some((_, _, old)) = self.overlay_layer.take() {
                image_cache::queue_drop_image(old);
            }
            return Some(FrameLayers {
                base: base_image,
                overlay: None,
            });
        }

        let ov_w = px_x1 - px_x0;
        let ov_h = px_y1 - px_y0;
        let off_x = px_x0 as f32 / scale;
        let off_y = px_y0 as f32 / scale;
        let ov_bounds = Bounds::new(
            point(bounds.origin.x + px(off_x), bounds.origin.y + px(off_y)),
            size(px(ov_w as f32 / scale), px(ov_h as f32 / scale)),
        );
        let ov_view = View {
            camera: Camera {
                scroll: cam.scroll - vec2(off_x, off_y) * (1. / cam.zoom),
                zoom: cam.zoom,
            },
            scale,
            dark,
            bgra: true,
        };

        let mut ov = Pixmap::new(ov_w, ov_h)?;
        for (id, quads, current) in &marks {
            if let Some(element) = editor.element(id) {
                self.renderer
                    .draw_highlights(&mut ov, element, quads, &ov_view, *current);
            }
        }
        let erasing = editor.erasing();
        for element in editor.elements.iter().filter(|el| active.contains(el.id.as_str())) {
            let fade = if erasing.contains(&element.id) { ERASE_FADE } else { 1. };
            self.renderer.draw(&mut ov, element, &ov_view, fade);
        }
        if show_selection {
            let hovered = match self.hover {
                Hover::Handle(handle, _) => Some(handle),
                _ => None,
            };
            for element in &loose_sel {
                self.renderer
                    .draw_selection(&mut ov, element, &ov_view, accent, single_sel, hovered);
            }
            if loose_sel.len() + group_sel.len() > 1 {
                for area in &group_sel {
                    self.renderer.draw_frame(
                        &mut ov,
                        area.expanded(SELECTION_PADDING / ov_view.camera.zoom),
                        &ov_view,
                        accent,
                        false,
                    );
                }
            }
            if let (false, Some(area)) = (single_sel, editor.selection_frame()) {
                let area = area.expanded(SELECTION_PADDING / ov_view.camera.zoom);
                self.renderer.draw_frame(&mut ov, area, &ov_view, accent, false);
            }
        }
        if let Some(area) = editor.marquee() {
            self.renderer.draw_frame(&mut ov, area, &ov_view, accent, true);
        }
        if let Some(outline) = editor.lasso() {
            self.renderer.draw_lasso(&mut ov, outline, &ov_view, accent);
        }
        if let Some(snap) = &editor.snap {
            if let Some(target) = snap.target.as_deref().and_then(|id| editor.element(id)) {
                self.renderer
                    .draw_anchors(&mut ov, target, snap.point, &ov_view, accent);
            }
            if let Some((from, to)) = snap.guide {
                self.renderer.draw_guide(&mut ov, from, to, &ov_view, accent);
            }
        }
        if let Some((element, quads)) = &text_sel {
            self.renderer.draw_text_selection(&mut ov, element, quads, &ov_view);
        }
        if let Some((top, bottom, color)) = caret {
            self.renderer.draw_caret(&mut ov, top, bottom, &ov_view, color);
        }
        if !self.laser.is_empty() {
            draw_laser_trail(&self.renderer, &mut ov, &self.laser, &ov_view, Instant::now());
        }

        let ov_img = overlay_render_image(ov)?;
        if let Some((_, _, old)) = self.overlay_layer.replace((ov_key, ov_bounds, ov_img.clone())) {
            image_cache::queue_drop_image(old);
        }

        Some(FrameLayers {
            base: base_image,
            overlay: Some((ov_bounds, ov_img)),
        })
    }

    fn tool_cursor(&self) -> Option<ToolCursor> {
        if self.cursor() != CursorStyle::Crosshair {
            return None;
        }
        match self.editor.tool {
            Tool::Create(Kind::Draw) => Some(ToolCursor::Pencil),
            Tool::Bucket => Some(ToolCursor::Bucket),
            Tool::Laser => Some(ToolCursor::Laser),
            Tool::Eraser => Some(ToolCursor::Eraser),
            _ => None,
        }
    }

    fn cursor(&self) -> CursorStyle {
        if self.editor.is_panning() {
            return CursorStyle::ClosedHand;
        }
        if self.editor.space || self.editor.tool == Tool::Hand {
            return CursorStyle::OpenHand;
        }
        if self.over_text || self.editor.selecting_text() {
            return CursorStyle::IBeam;
        }
        match (self.editor.tool, self.hover) {
            (Tool::Create(Kind::Text), _) => CursorStyle::IBeam,
            (Tool::Create(_) | Tool::Eraser | Tool::Bucket | Tool::Laser, _) => {
                CursorStyle::Crosshair
            }
            (Tool::Lasso, Hover::Nothing) => CursorStyle::Crosshair,
            (_, Hover::Handle(Handle::Resize(horizontal, vertical), angle)) => {
                let direction = (vertical as f32).atan2(horizontal as f32) + angle;
                match (direction / std::f32::consts::FRAC_PI_4).round().rem_euclid(4.) as u8 {
                    0 => CursorStyle::ResizeLeftRight,
                    1 => CursorStyle::ResizeUpLeftDownRight,
                    2 => CursorStyle::ResizeUpDown,
                    _ => CursorStyle::ResizeUpRightDownLeft,
                }
            }
            (_, Hover::Handle(Handle::Segment(_, true), _)) => CursorStyle::ResizeUpDown,
            (_, Hover::Handle(Handle::Segment(_, false), _)) => CursorStyle::ResizeLeftRight,
            (_, Hover::Handle(..)) => CursorStyle::PointingHand,
            (_, Hover::Element) => CursorStyle::OpenHand,
            _ => CursorStyle::Arrow,
        }
    }

}

impl Render for WhiteboardSession {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = cx.global::<Shell>().locale;
        let dark = theme::is_dark(cx);
        let pal = theme::palette(cx);
        let accent = hsla_to_color(pal.accent);
        let canvas_bg = hsla_to_color(pal.paper_bg);
        let scale = window.scale_factor();
        let entity = cx.entity();
        let focus = self.focus.clone();

        platform::set_tool_cursor(window, self.tool_cursor());
        self.step_glide(window);
        if self.importing.is_empty()
            && let Some(open_font_settings) = self.finish_when_imported.take()
        {
            self.finish_session(open_font_settings, window, cx);
        }

        let entity_pre = entity.clone();
        let surface = canvas(
            move |bounds, _, cx| {
                entity_pre.update(cx, |this, cx| {
                    let layers = this.frame(bounds, scale, dark, accent, canvas_bg);
                    // 缩放停下来一会儿后再画一遍清楚的；还在缩放时这个计时每帧重新开始
                    if this.base_stretched && this.sharpen.is_none() {
                        this.sharpen = Some(Self::sharpen_later(scale, dark, cx));
                    }
                    layers
                })
            },
            move |bounds, layers, window, cx| {
                if let Some(layers) = layers {
                    // 外层只按矩形裁剪：底图自己带上编辑区卡片的圆角，四角才不会露出尖角
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        gpui_kit::Corners::all(px(INNER_RADIUS)),
                        layers.base,
                        0,
                        false,
                    );
                    if let Some((ov_bounds, ov_img)) = layers.overlay {
                        let _ = window.paint_image(
                            ov_bounds,
                            ov_bounds,
                            gpui_kit::Corners::default(),
                            ov_img,
                            0,
                            false,
                        );
                    }
                }
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                Self::track_drag(entity, window);
            },
        )
        .size_full();

        // 底部居中的提示：从下面浮上来，收起时沉下去
        let bottom_hint = |bottom: f32, pill: gpui_kit::Div, presence: motion::OverlayPresence| {
            presence.visible().then(|| {
                div()
                    .absolute()
                    .bottom(px(bottom))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(presence.apply(pill, motion::PopoverDirection::Up(8.)))
            })
        };
        let pill = || div().px(px(14.)).py(px(7.)).border_1().border_color(pal.border);
        let presence = motion::overlay_presence("wb-empty-presence", self.editor.elements.is_empty(), window, cx);
        let empty_hint = bottom_hint(
            56.,
            pill()
                .rounded(px(999.))
                .bg(pal.card_surface.opacity(0.92))
                .text_size(px(12.))
                .text_color(pal.text_muted)
                .child(locale.text("wb_empty_hint")),
            presence,
        );
        let presence =
            motion::overlay_presence_epoch("wb-notice-presence", self.notice_open, self.notice_serial, window, cx);
        let notice_banner = bottom_hint(
            16.,
            pill()
                .rounded(px(8.))
                .bg(pal.card_surface)
                .text_size(px(12.5))
                .text_color(pal.text)
                .children(self.notice.clone()),
            presence,
        );

        self.sync_inputs(window, cx);
        self.sync_comments(window, cx);
        self.sync_mermaid(window, cx);
        let comment_layer = self.render_comment_layer(pal, locale, window, cx);
        let props = self.render_style_panel(pal, locale, scale, dark, window, cx);
        let popover = self.render_style_popover(pal, locale, scale, dark, window, cx);
        let export = self.render_export_dialog(pal, locale, window, cx);
        let mermaid = self.render_mermaid_dialog(pal, locale, window, cx);

        div()
            .id("whiteboard-session-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .rounded(px(INNER_RADIUS))
            .bg(pal.paper_bg)
            .track_focus(&self.focus)
            .cursor(self.cursor())
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::scroll))
            .on_pinch(cx.listener(Self::pinch))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_drop(cx.listener(Self::on_drop_paths))
            .child(surface)
            .children(empty_hint)
            .children(comment_layer)
            .child(self.render_top_bars(pal, locale, window, cx))
            .child(self.render_comment_button(locale, cx))
            .children(props)
            .children(popover)
            .children(self.render_find_bar(pal, locale, window, cx))
            .children(self.render_comment_list(pal, locale, window, cx))
            .child(self.render_view_bar(locale, cx))
            .children(export)
            .children(mermaid)
            .children(notice_banner)
    }
}

impl EntityInputHandler for WhiteboardSession {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (content, _) = self.editor.editing_text()?;
        let range = text_edit::byte_range(content, &range);
        adjusted_range.replace(text_edit::utf16_range(content, &range));
        Some(content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (content, edit) = self.editor.editing_text()?;
        Some(UTF16Selection {
            range: text_edit::utf16_range(content, &edit.selection()),
            reversed: edit.cursor < edit.anchor,
        })
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        let (content, edit) = self.editor.editing_text()?;
        edit.marked
            .as_ref()
            .map(|range| text_edit::utf16_range(content, range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.editor.unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.editor.editing_text().and_then(|(content, _)| {
            range.map(|r| text_edit::byte_range(content, &r))
        });
        self.editor.replace_text(range, new_text, false);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.editor.editing_text().and_then(|(content, _)| {
            range.map(|r| text_edit::byte_range(content, &r))
        });
        self.editor.replace_text(range, new_text, true);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (top, bottom, _) = self.editor.caret()?;
        let camera = self.editor.camera;
        let (top, bottom) = (
            camera.to_screen(top) + self.origin,
            camera.to_screen(bottom) + self.origin,
        );
        Some(Bounds::from_corners(
            gpui_kit::point(px(top.x.min(bottom.x)), px(top.y.min(bottom.y))),
            gpui_kit::point(px(top.x.max(bottom.x) + 2.), px(top.y.max(bottom.y))),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: GpuiPoint<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.editor.text_index_at(self.local(point))?;
        let (content, _) = self.editor.editing_text()?;
        Some(text_edit::utf16_offset(content, index))
    }
}
