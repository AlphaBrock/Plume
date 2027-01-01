//! 会话级沉浸式白板编辑浮层（仅在用户打开编辑时实例化，关闭即彻底释放全部位图与显存）：
//! - 挂载在 `MarkdownWorkspace` 顶层，不新建 OS 窗口与第二套 SwapChain，节省 25~50 MB 显存；
//! - 独立 GPUI `Entity` 实现 `EntityInputHandler`（中文 IME 候选框紧随画布光标）；
//! - 双层合成（静态底图层 + 紧贴脏矩形的活动透明层）：拖动元素/选区/闪烁光标/激光笔时底图零重绘、零上传；
//! - 每次替换图层与 `Drop` 时均通过 `image_cache::queue_drop_image` 释放 GPU 纹理；
//! - `Drop` 时关闭 `WHITEBOARD_ACTIVE` 门控，退出后普通 Markdown 编辑零拦截开销。

mod agent;
mod base;
mod comments;
mod export_ui;
mod find_ui;
mod formula_ui;
mod frame;
mod input;
mod mermaid_ui;
mod palette;
pub mod previews;
mod style_panel;
mod ui;
mod voice;

use std::collections::hash_map::DefaultHasher;

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::dialog::{DialogFooter, DialogTitle};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{WindowExt, v_flex};
use gpui_kit::{
    Bounds, Context, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable,
    FontWeight, Hsla, MouseButton, Pixels, Point as GpuiPoint, Render, RenderImage, Rgba,
    ScrollHandle, SharedString, Subscription, UTF16Selection, Window, canvas, div, fill, prelude::*,
    px,
};

use crate::Shell;
use crate::media::image_cache;
use crate::ui::{motion, theme};
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::core::model::{Color, Element, Rect, Vec2, vec2};
use crate::whiteboard::core::text_edit;
use crate::whiteboard::figure::Untouched;
use crate::whiteboard::figure::paper;
use crate::whiteboard::interaction::editor::{Editor, Hover, Modifiers, shared_style};
use crate::whiteboard::render::{Renderer, measure};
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
/// 激光笔轨迹留多久、相邻采样点至少隔多远（屏幕像素）；演示模式的激光笔也用这一套
pub(crate) const LASER_LIFE: Duration = Duration::from_millis(1200);
pub(crate) const LASER_SPACING: f32 = 1.5;

const WHEEL_LINE: f32 = 40.;
const WHEEL_ZOOM: f32 = 1.1;
const BUTTON_ZOOM: f32 = 1.25;
const NUDGE: f32 = 1.;
const NUDGE_FAST: f32 = 10.;

const NOTICE_TIME: Duration = Duration::from_secs(3);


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

fn random_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        ^ std::process::id() as u64
}

fn to_modifiers(m: &gpui_kit::Modifiers) -> Modifiers {
    Modifiers { shift: m.shift, ctrl: m.control || m.platform }
}

struct FrameLayers {
    base: Arc<RenderImage>,
    /// 底图贴在哪里：镜头正在动时和画布不重合
    base_area: Bounds<Pixels>,
    overlay: Option<(Bounds<Pixels>, Arc<RenderImage>)>,
    /// 对齐的参考线。都是横平竖直的细线，窗口直接画；放进活动层的话，一条线就能把那张位图撑到整个画布大
    guides: Vec<Bounds<Pixels>>,
}

pub struct WhiteboardSession {
    editor: Editor,
    /// 底图可能正在后台线程上画，用之前先锁
    renderer: Arc<Mutex<Renderer>>,
    /// 后台画底图时，活动层用这个，不用等
    spare_renderer: Renderer,
    focus: FocusHandle,
    origin: Vec2,
    size: Vec2,
    mouse: Vec2,
    hover: Hover,
    /// 底图层（静态非活动元素），元素变了才在界面线程重画；镜头动了先挪动，后台重画好再换
    base: Option<base::Base>,
    base_job: Option<base::BaseJob>,
    /// 垫在底图下面的草图，只在有内容超出画面时才有
    sketch: Option<base::Sketch>,
    /// 底图里全部内容的范围，和对应的内容
    extent: Option<(u64, Option<Rect>)>,
    /// 交给后台画的元素，停下来就放掉
    base_elements: Option<Arc<Vec<Element>>>,
    base_drawn: Instant,
    /// 活动/浮层（拖拽元素、选框、手柄、套索、吸附、查找高亮、文字选区/光标、激光笔），仅覆盖紧贴脏矩形
    overlay_layer: Option<(u64, Bounds<Pixels>, Arc<RenderImage>)>,
    extras: SceneExtras,
    /// AI 画的、还没被用户改过的图，见 [`Untouched`]：打开时的，和打开以后 AI 每次改完的
    untouched: Vec<Untouched>,
    initial_save_hash: u64,
    /// 最近一次 AI 改完（没改过就是打开时）的内容，用来看用户自己有没有动过
    agent_hash: u64,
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
    caret_since: Instant,
    caret_key: Option<(String, usize, usize, usize)>,
    blinking: bool,
    over_text: bool,
    find: find_ui::Find,
    /// 镜头正在平滑移动
    glide: Option<find_ui::Glide>,
    /// 画着的属性面板和旁边的弹层，收起以后留到退场画完
    panel_shown: Option<style_panel::PanelState>,
    popover_shown: Option<style_panel::StylePopover>,
    find_input: Entity<InputState>,
    comments: comments::Comments,
    comment_input: Entity<TextareaState>,
    voice: voice::Voice,
    props_scroll: ScrollHandle,
    /// 打开着的色板（改哪个颜色）；点画布、按 Esc 收起
    picker: Option<palette::ColorTarget>,
    /// 打开着的端点弹层：`true` 终点、`false` 起点
    heads_picker: Option<bool>,
    opacity_slider: Entity<SliderState>,
    opacity_input: Entity<InputState>,
    hex_input: Entity<InputState>,
    /// 画框的印刷宽度
    print_input: Entity<InputState>,
    /// 打开着的导出对话框
    export: Option<export_ui::ExportDialog>,
    /// 打开着的导入 Mermaid 对话框和它的输入框
    mermaid: Option<mermaid_ui::MermaidDialog>,
    mermaid_input: Entity<TextareaState>,
    /// 打开着的公式对话框、它的输入框，和窗口的缩放倍率（预览按它画）
    formula: Option<formula_ui::FormulaDialog>,
    formula_input: Entity<TextareaState>,
    formula_scale: f32,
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
        self.base_job = None;
        if let Some(base) = self.base.take() {
            image_cache::queue_drop_image(base.image);
        }
        if let Some(sketch) = self.sketch.take() {
            image_cache::queue_drop_image(sketch.image);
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
        if let Some(mut dialog) = self.formula.take() {
            dialog.release();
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
        let untouched = Vec::from_iter(Untouched::of(&initial_elements, &extras));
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
        let formula_input = cx.new(|cx| TextareaState::new(window, cx));
        let opacity_input = cx.new(|cx| InputState::new(window, cx).placeholder("–"));
        let hex_input = cx.new(|cx| InputState::new(window, cx));
        let print_input = cx.new(|cx| InputState::new(window, cx).placeholder("–"));
        let mut subs = vec![
            cx.subscribe(&find_input, Self::find_typed),
            cx.subscribe(&comment_input, Self::comment_typed),
            cx.subscribe(&mermaid_input, Self::mermaid_typed),
            cx.subscribe(&formula_input, Self::formula_typed),
            cx.subscribe(&opacity_slider, Self::opacity_dragged),
            cx.subscribe(&opacity_input, Self::opacity_typed),
            cx.subscribe(&hex_input, Self::hex_typed),
            cx.subscribe(&print_input, Self::print_typed),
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
            renderer: Arc::default(),
            spare_renderer: Renderer::default(),
            focus,
            origin: Vec2::default(),
            size: vec2(1000., 680.),
            mouse: Vec2::default(),
            hover: Hover::Nothing,
            base: None,
            base_job: None,
            sketch: None,
            extent: None,
            base_elements: None,
            base_drawn: Instant::now(),
            overlay_layer: None,
            extras,
            untouched,
            initial_save_hash,
            agent_hash: initial_save_hash,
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
            voice: voice::Voice::default(),
            props_scroll: ScrollHandle::new(),
            picker: None,
            heads_picker: None,
            opacity_slider,
            opacity_input,
            hex_input,
            print_input,
            export: None,
            mermaid: None,
            mermaid_input,
            formula: None,
            formula_input,
            formula_scale: window.scale_factor(),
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

    /// 右上角 X 按钮「放弃修改」：无修改直接关闭；有修改时弹确认弹窗，确认后置 `discarded = true` 丢弃改动关闭。
    pub(super) fn request_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_changes() {
            self.discarded = true;
            self.finish_session(false, window, cx);
            return;
        }
        let locale = cx.global::<Shell>().locale;
        let title = locale.text("wb_discard_confirm");
        let cancel_label = locale.text("cancel");
        let discard_label = locale.text("wb_discard");
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _window, cx| {
            let weak_ok = weak.clone();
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
                    theme::action_button("wb-discard-cancel")
                        .outline()
                        .label(cancel_label)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    theme::action_button("wb-discard-ok")
                        .danger()
                        .label(discard_label)
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = weak_ok.update(cx, |this, cx| {
                                this.discarded = true;
                                this.finish_session(false, window, cx);
                            });
                        }),
                );
            theme::dialog_surface(alert, cx)
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .close_button(false)
                .keyboard(true)
                .centered()
                .width(px(420.))
                .p_0()
                .gap_0()
                .rounded(px(12.))
                .overflow_hidden()
                .content(move |content, _, cx| {
                    let pal = theme::palette(cx);
                    content.child(
                        v_flex()
                            .font(theme::ui_font())
                            .w_full()
                            .px(px(24.))
                            .pt(px(24.))
                            .child(
                                DialogTitle::new()
                                    .text_size(px(16.))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(title),
                            ),
                    )
                })
                .footer(footer)
        });
    }

    /// 同步收尾入口：取出最终结果（幂等，只产出一次），供工作区立即写回文档后再释放会话。
    /// 第一帧画布已经画好（首帧要整张光栅化，较慢）：宿主据此再开始进场动画，免得动画被首帧吞掉
    pub fn first_frame_ready(&self) -> bool {
        self.base.is_some()
    }

    /// 供崩溃恢复用：画布从上次取过之后又变了，就给出当前内容。正在输入的文字不打断，落笔后才算
    pub fn autosave_snapshot(&mut self) -> Option<(Vec<Element>, SceneExtras)> {
        if self.outcome_taken || self.discarded || self.autosaved == self.editor.elements {
            return None;
        }
        self.autosaved.clone_from(&self.editor.elements);
        let mut extras = self.extras.clone();
        self.keep_stamp(&self.autosaved, &mut extras);
        Some((self.autosaved.clone(), extras))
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
        let mut extras = std::mem::take(&mut self.extras);
        if let Some(elements) = &saved_elements {
            self.keep_stamp(elements, &mut extras);
        }
        Some(SessionOutcome {
            saved_elements,
            extras,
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

    fn print_typed(&mut self, input: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                let typed = input.read(cx).value();
                let width = paper::parse_width(&typed);
                // 删空了是不定宽度；打到一半的数字先不管
                if self.editor.printed().is_some() && (width.is_some() || typed.trim().is_empty()) {
                    self.editor.begin_adjusting();
                    self.editor.set_print_width(width);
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
        // 选中的几个元素不一样时不写数字，滑块停在第一个的位置
        let opacity = match shared_style(&self.editor.subjects(), |_| true, |style| style.opacity) {
            Some(None) => String::new(),
            _ => style.opacity.to_string(),
        };
        show(&self.opacity_input, opacity, window, cx);
        if let Some(printed) = self.editor.printed() {
            let width = printed.width.flatten().map_or(String::new(), |mm| mm.to_string());
            show(&self.print_input, width, window, cx);
        }
        if let Some(target) = self.picker {
            let hex = target
                .get(&self.editor)
                .flatten()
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

    /// 底部正显示着这条提示就马上收起，别的提示不动。
    fn dismiss_notice(&mut self, text: &str) {
        if self.notice.as_ref().is_some_and(|notice| notice.as_ref() == text) {
            self.notice_open = false;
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
        self.step_laser(window);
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
                    this.follow_camera(this.base_look(scale, dark, canvas_bg), cx);
                    layers.map(|layers| {
                        let backdrop = this.backdrop(bounds, layers.base_area);
                        (layers, backdrop)
                    })
                })
            },
            move |bounds, layers, window, cx| {
                if let Some((layers, backdrop)) = layers {
                    // 外层只按矩形裁剪：底图自己带上编辑区卡片的圆角，四角才不会露出尖角
                    let radius = px(INNER_RADIUS);
                    if let Some((image, area)) = backdrop {
                        base::paint_sketch(bounds, area, radius, image, window);
                    }
                    base::paint_base(bounds, layers.base_area, radius, layers.base, window);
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
                    for line in layers.guides {
                        window.paint_quad(fill(line, pal.accent));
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
        // 语音浮条开着时占着底部中间
        let lift = if self.voice.bar_open { 52. } else { 0. };
        let empty_hint = bottom_hint(
            56. + lift,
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
            16. + lift * 1.5,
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
        self.sync_formula(window, cx);
        let comment_layer = self.render_comment_layer(pal, locale, window, cx);
        let props = self.render_style_panel(pal, locale, dark, window, cx);
        let popover = self.render_style_popover(pal, locale, dark, window, cx);
        let export = self.render_export_dialog(pal, locale, window, cx);
        let mermaid = self.render_mermaid_dialog(pal, locale, window, cx);
        let formula = self.render_formula_dialog(pal, locale, window, cx);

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
            .children(formula)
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
