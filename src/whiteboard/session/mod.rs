//! 会话级沉浸式白板编辑浮层（仅在用户打开编辑时实例化，关闭即彻底释放全部位图与显存）：
//! - 挂载在 `MarkdownWorkspace` 顶层，不新建 OS 窗口与第二套 SwapChain，节省 25~50 MB 显存；
//! - 独立 GPUI `Entity` 实现 `EntityInputHandler`（中文 IME 候选框紧随画布光标）；
//! - 双层合成（静态底图层 + 紧贴脏矩形的活动透明层）：拖动元素/选区/闪烁光标/激光笔时底图零重绘、零上传；
//! - 每次替换图层与 `Drop` 时均通过 `image_cache::queue_drop_image` 释放 GPU 纹理；
//! - `Drop` 时关闭 `WHITEBOARD_ACTIVE` 门控，退出后普通 Markdown 编辑零拦截开销。

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
mod input;
mod ui;

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::{DialogDescription, DialogFooter, DialogTitle};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Sizable, WindowExt, v_flex};
use gpui_kit::{
    Bounds, Context, CursorStyle, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, FontWeight, Hsla, MouseButton, Pixels, Point as GpuiPoint, Render, RenderImage,
    Rgba, ScrollHandle, SharedString, Subscription, UTF16Selection, Window, canvas, div, point,
    prelude::*, px, rgba, size,
};
use image::{Frame, RgbaImage};
use tiny_skia::Pixmap;

use crate::Shell;
use crate::media::image_cache;
use crate::ui::theme;
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::core::model::{
    Color, Element, Handle, Kind, Rect, SELECTION_PADDING, Vec2, handles_beside, vec2,
};
use crate::whiteboard::core::layout;
use crate::whiteboard::core::text_edit;
use crate::whiteboard::interaction::editor::{Editor, Hover, Modifiers, Tool};
use crate::whiteboard::interaction::find;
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

const LASER_LIFE: Duration = Duration::from_millis(1200);
const LASER_TICK: Duration = Duration::from_millis(16);
const LASER_SPACING: f32 = 1.5;
const ERASE_FADE: f32 = 0.25;
const WHEEL_LINE: f32 = 40.;
const WHEEL_ZOOM: f32 = 1.1;
const BUTTON_ZOOM: f32 = 1.25;
const NUDGE: f32 = 1.;
const NUDGE_FAST: f32 = 10.;
const NOTICE_TIME: Duration = Duration::from_secs(3);

const STROKES: [Color; 6] = [
    Color(0x1e, 0x1e, 0x1e),
    Color(0xe0, 0x31, 0x31),
    Color(0x2f, 0x9e, 0x44),
    Color(0x19, 0x71, 0xc2),
    Color(0xf0, 0x8c, 0x00),
    Color(0x79, 0x50, 0xf2),
];

const BACKGROUNDS: [Option<Color>; 6] = [
    None,
    Some(Color(0xff, 0xc9, 0xc9)),
    Some(Color(0xb2, 0xf2, 0xbb)),
    Some(Color(0xa5, 0xd8, 0xff)),
    Some(Color(0xff, 0xec, 0x99)),
    Some(Color(0xe5, 0xdb, 0xff)),
];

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

struct LaserPoint {
    at: Vec2,
    born: Instant,
    start: bool,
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

#[derive(Default)]
struct FindState {
    open: bool,
    query: String,
    hits: Vec<String>,
    current: usize,
}

impl FindState {
    fn set_query(&mut self, query: String, elements: &[Element]) {
        self.query = query;
        self.refresh(elements);
        self.current = 0;
    }

    fn refresh(&mut self, elements: &[Element]) {
        self.hits = find::matches(elements, &self.query);
        if self.current >= self.hits.len() {
            self.current = 0;
        }
    }

    fn step(&mut self, delta: isize) {
        if self.hits.is_empty() {
            return;
        }
        let n = self.hits.len() as isize;
        self.current = (self.current as isize + delta).rem_euclid(n) as usize;
    }

    fn current_id(&self) -> Option<&str> {
        self.hits.get(self.current).map(String::as_str)
    }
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
    /// 活动/浮层（拖拽元素、选框、手柄、套索、吸附、查找高亮、文字选区/光标、激光笔），仅覆盖紧贴脏矩形
    overlay_layer: Option<(u64, Bounds<Pixels>, Arc<RenderImage>)>,
    extras: SceneExtras,
    initial_save_hash: u64,
    outcome_taken: bool,
    open_font_settings: bool,
    discarded: bool,
    initial_fit_done: bool,
    notice: Option<SharedString>,
    notice_serial: u64,
    laser: Vec<LaserPoint>,
    laser_down: bool,
    laser_ticking: bool,
    caret_since: Instant,
    caret_key: Option<(String, usize, usize, usize)>,
    blinking: bool,
    over_text: bool,
    find: FindState,
    find_input: Entity<InputState>,
    props_scroll: ScrollHandle,
    glyph_cache: RefCell<HashMap<(Glyph, u32, Color), Arc<RenderImage>>>,
    export_menu_open: bool,
    default_dir: PathBuf,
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
        let locale = cx.global::<Shell>().locale;
        let find_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("wb_find_placeholder"))
        });
        let sub = cx.subscribe(&find_input, |this, input, ev: &InputEvent, cx| match ev {
            InputEvent::Change => {
                let query = input.read(cx).value().to_string();
                this.find.set_query(query, &this.editor.elements);
                this.jump_to_find_hit();
                cx.notify();
            }
            InputEvent::PressEnter { secondary, .. } => {
                this.find.step(if *secondary { -1 } else { 1 });
                this.jump_to_find_hit();
                cx.notify();
            }
            _ => {}
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);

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
            overlay_layer: None,
            extras,
            initial_save_hash,
            outcome_taken: false,
            open_font_settings: false,
            discarded: false,
            initial_fit_done: false,
            notice: None,
            notice_serial: 0,
            laser: Vec::new(),
            laser_down: false,
            laser_ticking: false,
            caret_since: Instant::now(),
            caret_key: None,
            blinking: false,
            over_text: false,
            find: FindState::default(),
            find_input,
            props_scroll: ScrollHandle::new(),
            glyph_cache: RefCell::new(HashMap::new()),
            export_menu_open: false,
            default_dir,
            on_request_close: Some(on_request_close),
            _subscriptions: vec![sub],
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
    pub fn take_outcome(&mut self) -> Option<SessionOutcome> {
        if self.outcome_taken {
            return None;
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
        self.open_font_settings = open_font_settings;
        if let Some(req) = self.on_request_close.take() {
            cx.defer_in(window, move |_, window, cx| req(window, cx));
        }
    }

    fn local(&self, position: GpuiPoint<Pixels>) -> Vec2 {
        vec2(f32::from(position.x), f32::from(position.y)) - self.origin
    }

    fn center(&self) -> Vec2 {
        self.size * 0.5
    }

    fn after(&mut self, cx: &mut Context<Self>) {
        if self.find.open {
            self.find.refresh(&self.editor.elements);
        }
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

    fn act(&mut self, window: &mut Window, cx: &mut Context<Self>, action: impl FnOnce(&mut Editor)) {
        action(&mut self.editor);
        window.focus(&self.focus, cx);
        self.after(cx);
    }

    fn notify_user(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        self.notice_serial += 1;
        let serial = self.notice_serial;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            let _ = this.update(cx, |this, cx| {
                if this.notice_serial == serial {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn jump_to_find_hit(&mut self) {
        if let Some(id) = self.find.current_id()
            && let Some(element) = self.editor.element(id)
            && let Some(area) = find::area(element)
        {
            self.editor.camera = find::focus(self.editor.camera, area, self.size);
        }
    }

    fn find_marks(&self) -> Vec<(String, Vec<[Vec2; 4]>, bool)> {
        if !self.find.open || self.find.query.trim().is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (idx, id) in self.find.hits.iter().enumerate() {
            if let Some(el) = self.editor.element(id) {
                let quads = find::highlights(el, &self.find.query, measure);
                if !quads.is_empty() {
                    out.push((id.clone(), quads, idx == self.find.current));
                }
            }
        }
        out
    }

    // ---- 双层合成绘制（底图层 + 脏矩形活动层） ----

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

        // 1. 底图层：仅包含非活动元素，拖动/选框/光标闪烁/激光笔均不触发底图重绘与上传
        let mut base_hasher = DefaultHasher::new();
        (width, height, dark, canvas_bg, scale.to_bits(), font_epoch).hash(&mut base_hasher);
        for value in [view.camera.scroll.x, view.camera.scroll.y, view.camera.zoom] {
            value.to_bits().hash(&mut base_hasher);
        }
        for element in editor.elements.iter().filter(|el| !editor.active(&el.id)) {
            element.hash_all(&mut base_hasher);
        }
        let base_key = base_hasher.finish();

        let base_image = if let Some((cached, img)) = &self.base_layer
            && *cached == base_key
        {
            img.clone()
        } else {
            let mut pixmap = Pixmap::new(width, height)?;
            view.clear_color(&mut pixmap, canvas_bg);
            for element in editor.elements.iter().filter(|el| !editor.active(&el.id)) {
                self.renderer.draw(&mut pixmap, element, &view, 1.);
            }
            self.renderer.trim(&editor.elements);
            let img = RgbaImage::from_raw(width, height, pixmap.take())?;
            let img = Arc::new(RenderImage::new(vec![Frame::new(img)]));
            if let Some((_, old)) = self.base_layer.replace((base_key, img.clone())) {
                image_cache::queue_drop_image(old);
            }
            img
        };

        // 2. 活动层：收集本帧需叠加绘制的动态内容并计算紧贴脏矩形
        let has_active = editor.elements.iter().any(|el| editor.active(&el.id));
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
        for element in editor.elements.iter().filter(|el| editor.active(&el.id)) {
            element.hash_all(&mut ov_hasher);
        }
        editor.selected.hash(&mut ov_hasher);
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
        for element in editor.elements.iter().filter(|el| editor.active(&el.id)) {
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
        for element in editor.elements.iter().filter(|el| editor.active(&el.id)) {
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
            let now = Instant::now();
            let mut stroke: Vec<(Vec2, f32)> = Vec::new();
            for pt in &self.laser {
                if pt.start {
                    self.renderer.draw_laser(&mut ov, &stroke, &ov_view);
                    stroke.clear();
                }
                let age = now.duration_since(pt.born).as_secs_f32() / LASER_LIFE.as_secs_f32();
                stroke.push((pt.at, 1. - age));
            }
            self.renderer.draw_laser(&mut ov, &stroke, &ov_view);
        }

        // tiny-skia 透明底为预乘 BGRA，GPUI RenderImage 采样期望非预乘 BGRA，原地反预乘确保半透明边缘和框选不发暗
        let mut raw = ov.take();
        for pixel in raw.as_chunks_mut::<4>().0 {
            let a = pixel[3];
            if a > 0 && a < 255 {
                let a32 = u32::from(a);
                pixel[0] = ((u32::from(pixel[0]) * 255 + a32 / 2) / a32).min(255) as u8;
                pixel[1] = ((u32::from(pixel[1]) * 255 + a32 / 2) / a32).min(255) as u8;
                pixel[2] = ((u32::from(pixel[2]) * 255 + a32 / 2) / a32).min(255) as u8;
            }
        }
        let ov_img = RgbaImage::from_raw(ov_w, ov_h, raw)?;
        let ov_img = Arc::new(RenderImage::new(vec![Frame::new(ov_img)]));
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

        let entity_pre = entity.clone();
        let surface = canvas(
            move |bounds, _, cx| {
                entity_pre.update(cx, |this, _| this.frame(bounds, scale, dark, accent, canvas_bg))
            },
            move |bounds, layers, window, cx| {
                if let Some(layers) = layers {
                    let _ = window.paint_image(
                        bounds,
                        bounds,
                        gpui_kit::Corners::default(),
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
            },
        )
        .size_full();

        let empty_hint = self.editor.elements.is_empty().then(|| {
            div()
                .absolute()
                .bottom(px(56.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(14.))
                        .py(px(7.))
                        .rounded(px(999.))
                        .bg(pal.card_surface.opacity(0.92))
                        .border_1()
                        .border_color(pal.border)
                        .text_size(px(12.))
                        .text_color(pal.text_muted)
                        .child(locale.text("wb_empty_hint")),
                )
        });

        let notice_banner = self.notice.as_ref().map(|msg| {
            div()
                .absolute()
                .bottom(px(16.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(14.))
                        .py(px(7.))
                        .rounded(px(8.))
                        .bg(pal.card_surface)
                        .border_1()
                        .border_color(pal.border)
                        .text_size(px(12.5))
                        .text_color(pal.text)
                        .child(msg.clone()),
                )
        });

        let props = self.render_properties_panel(pal, locale, scale, cx);

        div()
            .id("whiteboard-session-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(pal.paper_bg)
            .track_focus(&self.focus)
            .cursor(self.cursor())
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll))
            .on_pinch(cx.listener(Self::pinch))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_drop(cx.listener(Self::on_drop_paths))
            .child(surface)
            .children(empty_hint)
            .child(self.render_top_toolbar(pal, locale, cx))
            .children(props)
            .when(self.export_menu_open, |d| {
                d.child(self.render_export_menu(pal, locale, cx))
            })
            .when(self.find.open, |d| d.child(self.render_find_bar(pal, locale, cx)))
            .child(self.render_bottom_zoom_bar(pal, locale, cx))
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
