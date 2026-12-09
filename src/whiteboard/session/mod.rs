//! 会话级沉浸式白板编辑浮层（仅在用户打开编辑时实例化，关闭即彻底释放全部位图与显存）：
//! - 挂载在 `MarkdownWorkspace` 顶层，不新建 OS 窗口与第二套 SwapChain，节省 25~50 MB 显存；
//! - 独立 GPUI `Entity` 实现 `EntityInputHandler`（中文 IME 候选框紧随画布光标）；
//! - 帧哈希短路 + 可复用像素缓冲区消除静止帧/每帧整屏 15 MB 堆分配；
//! - 每次替换帧与 `Drop` 时均通过 `image_cache::queue_drop_image` 释放 GPU 纹理；
//! - `Drop` 时关闭 `WHITEBOARD_ACTIVE` 门控，退出后普通 Markdown 编辑零拦截开销。

use std::collections::hash_map::DefaultHasher;
mod input;
mod ui;

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    Bounds, Context, CursorStyle, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, MouseButton, Pixels, Point as GpuiPoint, Render, RenderImage, SharedString,
    Subscription, UTF16Selection, Window, canvas, div, prelude::*, px, rgb,
};
use image::{Frame, RgbaImage};
use tiny_skia::Pixmap;

use crate::Shell;
use crate::media::image_cache;
use crate::ui::theme;
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::core::model::{Color, Element, Handle, Kind, SELECTION_PADDING, Vec2, vec2};
use crate::whiteboard::core::text_edit;
use crate::whiteboard::interaction::editor::{Editor, Hover, Modifiers, Tool};
use crate::whiteboard::interaction::find;
use crate::whiteboard::render::cursor::ToolCursor;
use crate::whiteboard::render::{Renderer, View, measure};
use crate::whiteboard::platform;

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

pub struct WhiteboardSession {
    editor: Editor,
    renderer: Renderer,
    focus: FocusHandle,
    origin: Vec2,
    size: Vec2,
    mouse: Vec2,
    hover: Hover,
    /// 未处于活动状态的元素合图底图
    base: Option<(u64, Pixmap)>,
    /// 复用叠加帧缓冲，避免每帧 malloc 10~15 MB
    scratch: Vec<u8>,
    /// 上一帧完整画面哈希：静止重绘时直接复用 `shown`，零像素拷贝零 GPU 上传
    last_frame_key: u64,
    shown: Option<Arc<RenderImage>>,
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
    export_menu_open: bool,
    default_dir: PathBuf,
    on_request_close: Option<RequestCloseCallback>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for WhiteboardSession {
    fn drop(&mut self) {
        platform::set_whiteboard_active(false);
        if let Some(img) = self.shown.take() {
            image_cache::queue_drop_image(img);
        }
        self.base = None;
        self.scratch.clear();
        self.scratch.shrink_to_fit();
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
            base: None,
            scratch: Vec::new(),
            last_frame_key: 0,
            shown: None,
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

    // ---- 绘制与帧复用 ----

    fn frame(
        &mut self,
        bounds: Bounds<Pixels>,
        scale: f32,
        dark: bool,
        accent: Color,
    ) -> Option<Arc<RenderImage>> {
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
        let mut base_hasher = DefaultHasher::new();
        (width, height, dark, scale.to_bits(), font_epoch).hash(&mut base_hasher);
        for value in [view.camera.scroll.x, view.camera.scroll.y, view.camera.zoom] {
            value.to_bits().hash(&mut base_hasher);
        }
        for element in editor.elements.iter().filter(|el| !editor.active(&el.id)) {
            element.hash_all(&mut base_hasher);
        }
        let base_key = base_hasher.finish();

        // 计算整帧哈希：静止状态直接复用上一帧 `shown`，零像素拷贝与零 GPU 上传
        let mut frame_hasher = DefaultHasher::new();
        base_key.hash(&mut frame_hasher);
        for element in editor.elements.iter().filter(|el| editor.active(&el.id)) {
            element.hash_all(&mut frame_hasher);
        }
        editor.selected.hash(&mut frame_hasher);
        editor.erasing().hash(&mut frame_hasher);
        editor.marquee().is_some().hash(&mut frame_hasher);
        if let Some(m) = editor.marquee() {
            for v in [m.x, m.y, m.w, m.h] {
                v.to_bits().hash(&mut frame_hasher);
            }
        }
        editor.lasso().map_or(0, |l| l.len()).hash(&mut frame_hasher);
        if let Some(snap) = &editor.snap {
            true.hash(&mut frame_hasher);
            snap.target.hash(&mut frame_hasher);
            if let Some(p) = snap.point {
                (p.x.to_bits(), p.y.to_bits()).hash(&mut frame_hasher);
            }
            if let Some((a, b)) = snap.guide {
                (a.x.to_bits(), a.y.to_bits(), b.x.to_bits(), b.y.to_bits())
                    .hash(&mut frame_hasher);
            }
        } else {
            false.hash(&mut frame_hasher);
        }
        self.caret_key.hash(&mut frame_hasher);
        caret_shown.hash(&mut frame_hasher);
        self.laser.len().hash(&mut frame_hasher);
        marks.len().hash(&mut frame_hasher);
        self.find.open.hash(&mut frame_hasher);
        if self.find.open {
            self.find.query.hash(&mut frame_hasher);
            self.find.current.hash(&mut frame_hasher);
        }
        match self.hover {
            Hover::Nothing => 0u8.hash(&mut frame_hasher),
            Hover::Element => 1u8.hash(&mut frame_hasher),
            Hover::Handle(handle, _) => {
                2u8.hash(&mut frame_hasher);
                handle.hash(&mut frame_hasher);
            }
        }
        let frame_key = frame_hasher.finish();
        if self.laser.is_empty()
            && self.last_frame_key == frame_key
            && let Some(existing) = &self.shown
        {
            return Some(existing.clone());
        }

        if self.base.as_ref().is_none_or(|(cached, _)| *cached != base_key) {
            let mut pixmap = Pixmap::new(width, height)?;
            view.clear(&mut pixmap);
            for element in editor.elements.iter().filter(|el| !editor.active(&el.id)) {
                self.renderer.draw(&mut pixmap, element, &view, 1.);
            }
            self.renderer.trim(&editor.elements);
            self.base = Some((base_key, pixmap));
        }

        let base_data = self.base.as_ref()?.1.data();
        let expected_len = base_data.len();
        if self.scratch.len() != expected_len {
            self.scratch.resize(expected_len, 0);
        }
        self.scratch.copy_from_slice(base_data);
        let mut frame = Pixmap::from_vec(std::mem::take(&mut self.scratch), tiny_skia::IntSize::from_wh(width, height)?)?;

        for (id, quads, current) in &marks {
            if let Some(element) = editor.element(id) {
                self.renderer.draw_highlights(&mut frame, element, quads, &view, *current);
            }
        }
        let erasing = editor.erasing();
        for element in editor.elements.iter().filter(|el| editor.active(&el.id)) {
            let fade = if erasing.contains(&element.id) { ERASE_FADE } else { 1. };
            self.renderer.draw(&mut frame, element, &view, fade);
        }
        if editor.selects() && editor.editing.is_none() {
            let selected: Vec<&Element> = editor.selected_elements().collect();
            let single = selected.len() == 1;
            let hovered = match self.hover {
                Hover::Handle(handle, _) => Some(handle),
                _ => None,
            };
            let (loose, groups) = editor.selection_outlines();
            for element in &loose {
                self.renderer
                    .draw_selection(&mut frame, element, &view, accent, single, hovered);
            }
            if loose.len() + groups.len() > 1 {
                for area in groups {
                    self.renderer.draw_frame(
                        &mut frame,
                        area.expanded(SELECTION_PADDING / view.camera.zoom),
                        &view,
                        accent,
                        false,
                    );
                }
            }
            if let (false, Some(area)) = (single, editor.selection_frame()) {
                let area = area.expanded(SELECTION_PADDING / view.camera.zoom);
                self.renderer.draw_frame(&mut frame, area, &view, accent, false);
            }
        }
        if let Some(area) = editor.marquee() {
            self.renderer.draw_frame(&mut frame, area, &view, accent, true);
        }
        if let Some(outline) = editor.lasso() {
            self.renderer.draw_lasso(&mut frame, outline, &view, accent);
        }
        if let Some(snap) = &editor.snap {
            if let Some(target) = snap.target.as_deref().and_then(|id| editor.element(id)) {
                self.renderer.draw_anchors(&mut frame, target, snap.point, &view, accent);
            }
            if let Some((from, to)) = snap.guide {
                self.renderer.draw_guide(&mut frame, from, to, &view, accent);
            }
        }
        if let Some((element, quads)) = editor.text_selection() {
            self.renderer.draw_text_selection(&mut frame, element, &quads, &view);
        }
        if let Some((top, bottom, color)) = editor.caret().filter(|_| caret_shown) {
            self.renderer.draw_caret(&mut frame, top, bottom, &view, color);
        }
        if !self.laser.is_empty() {
            let now = Instant::now();
            let mut stroke: Vec<(Vec2, f32)> = Vec::new();
            for pt in &self.laser {
                if pt.start {
                    self.renderer.draw_laser(&mut frame, &stroke, &view);
                    stroke.clear();
                }
                let age = now.duration_since(pt.born).as_secs_f32() / LASER_LIFE.as_secs_f32();
                stroke.push((pt.at, 1. - age));
            }
            self.renderer.draw_laser(&mut frame, &stroke, &view);
        }
        let raw_bytes = frame.take();
        // 下次复用的 scratch 保持相同容量，本帧交由 RenderImage 持有
        let image = RgbaImage::from_raw(width, height, raw_bytes)?;
        let image = Arc::new(RenderImage::new(vec![Frame::new(image)]));
        if let Some(old) = self.shown.replace(image.clone()) {
            image_cache::queue_drop_image(old);
        }
        self.last_frame_key = frame_key;
        Some(image)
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
        let accent = Color(0x00, 0x6c, 0xca);
        let scale = window.scale_factor();
        let entity = cx.entity();
        let focus = self.focus.clone();

        platform::set_tool_cursor(window, self.tool_cursor());

        let entity_pre = entity.clone();
        let surface = canvas(
            move |bounds, _, cx| entity_pre.update(cx, |this, _| this.frame(bounds, scale, dark, accent)),
            move |bounds, image, window, cx| {
                if let Some(image) = image {
                    let _ = window.paint_image(bounds, bounds, gpui_kit::Corners::default(), image, 0, false);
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

        let props = self.render_properties_panel(pal, locale, cx);

        div()
            .id("whiteboard-session-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(if dark { rgb(0x121212) } else { rgb(0xffffff) })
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
            .when(self.export_menu_open, |d| {
                d.child(self.render_export_menu(pal, locale, cx))
            })
            .children(props)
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
