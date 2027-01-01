//! 时序图的应用内播放器：一步一步讲清楚一段流程（方案见 `docs/design/SEQUENCE_PLAYBACK_DESIGN.md`）。
//!
//! 走哪些步骤、数据是多少由 [`Playback`]、[`Selection`] 算好，图由 [`StepLayers`] 拆成底图和每一步的小图，
//! 这里只负责摆放、动画和自动播放。图按看得见的部分在后台画，滚远了就丢掉。
//! 空白处不接鼠标，单击翻页、画笔等由外面处理；只有按钮自己响应。

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, FocusHandle, FontWeight, Hsla, ImageSource, IntoElement, MouseButton, ParentElement, Render, RenderImage,
    Rgba, ScrollDelta, SharedString, Styled, Window, canvas, div, img, px,
};

use crate::media::image_cache;
use crate::media::mermaid_engine::{Area, HotColors, Playback, Selection, StepLayers, Tint, data_at};
use crate::ui::i18n::Locale;
use crate::ui::motion::{self, Spring};
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editor_view::media_cards::diagram::{LabelStyle, paint_label};

/// 图放大到多少（图里的字是 12 号）：太小投影上看不清，宁可横着移动；太大一屏放不下几步
const MIN_ZOOM: f32 = 1.2;
const MAX_ZOOM: f32 = 1.8;
/// 还没播到的、这种情况不走的步骤有多淡
const AHEAD: f32 = 0.22;
const SKIPPED: f32 = 0.07;
/// 标题一行的高度
const TITLE_H: f32 = 42.0;
/// 滚轮一行滚多远
const LINE: f32 = 30.0;
/// 左右留白
const SIDE: f32 = 48.0;
/// 底图一条多高（像素）；看得见的部分上下再多画这么多屏
const STRIP_PX: f32 = 512.0;
const MARGIN: f32 = 0.5;
/// 位图最多占多少，超出就画得糊一点
const MAX_BYTES: f32 = 64.0 * 1024.0 * 1024.0;
/// 自动播放每步停多久，字多的多停一会儿
const STEP_TIME: f32 = 1.5;
const CHAR_TIME: f32 = 0.06;
/// 小圆点走完一条箭头的时间
const DOT_TIME: f32 = 0.9;
/// 慢速、正常、快速各是多少倍时间
const SPEEDS: [f32; 3] = [1.7, 1.0, 0.55];

/// 一张小图是哪一部分
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    /// 底图的第几条
    Base(u32),
    Step(usize, Tint),
}

#[derive(Clone)]
struct Pic {
    image: Arc<RenderImage>,
    area: Area,
}

/// 按同一个清晰度画好的小图；`None` 是画过了、没有东西
#[derive(Default)]
struct Pics {
    scale: f32,
    parts: HashMap<Part, Option<Pic>>,
}

impl Pics {
    fn get(&self, part: Part) -> Option<&Pic> {
        self.parts.get(&part).and_then(Option::as_ref)
    }

    fn clear(&mut self) {
        for pic in self.parts.drain().filter_map(|(_, pic)| pic) {
            image_cache::queue_drop_image(pic.image);
        }
    }
}

/// 外面给的摆放参数
#[derive(Clone, Copy, PartialEq)]
pub(in crate::workspace) struct PlayerLayout {
    /// 一个设计单位多少逻辑像素
    pub(in crate::workspace) scale: f32,
    /// 标题这一行的中线离顶边多远，右边要给别的按钮让出多宽
    pub(in crate::workspace) title_mid: f32,
    pub(in crate::workspace) title_right: f32,
    /// 控制条一行的高度，和离底边多远
    pub(in crate::workspace) bar_h: f32,
    pub(in crate::workspace) bottom: f32,
    /// 正在放映：要盖住下面的页面，控制条给左下角的工具栏、右下角的页码让位
    pub(in crate::workspace) presenting: bool,
}

pub(in crate::workspace) struct DiagramPlayer {
    source: String,
    title: SharedString,
    playback: Arc<Playback>,
    selection: Selection,
    at: usize,
    playing: bool,
    speed: usize,
    /// 定时器编号，换了就是旧的作废
    ticket: u64,
    /// 画面换过几次（换步骤、换情况），外面据此清掉笔迹
    turns: u64,
    dark: bool,
    layers: Option<Arc<StepLayers>>,
    /// 正在按哪个主题拆图
    loading: u64,
    pics: Pics,
    /// 换清晰度时，新的没画齐之前先用旧的
    stale: Pics,
    drawing: bool,
    layout: PlayerLayout,
    /// 放图的区域多大，排版时量出来
    stage: Rc<Cell<(f32, f32)>>,
    /// 上次滚动位置对应的区域大小和倍率；变了就直接跳过去
    placed: (f32, f32, f32),
    scroll: [Spring; 2],
    /// 用滚轮看别处时停在哪，换步骤就回到跟着步骤走
    looking: Option<(f32, f32)>,
    /// 各步骤的不透明度从 `faded` 变到现在该有的样子
    faded: Vec<f32>,
    fade: Spring,
    dot_since: Option<Instant>,
    /// 整个播放器淡入淡出
    shown: Spring,
    opened: bool,
    closing: bool,
    /// 点过按钮后焦点还给它
    focus: FocusHandle,
}

impl Drop for DiagramPlayer {
    fn drop(&mut self) {
        self.pics.clear();
        self.stale.clear();
    }
}

impl DiagramPlayer {
    /// `at_end`：从后面往回翻进来，停在最后一步
    pub(in crate::workspace) fn new(
        source: String,
        title: String,
        playback: Playback,
        at_end: bool,
        layout: PlayerLayout,
        focus: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let selection = Selection::new(&playback);
        let at = if at_end { selection.route().len() - 1 } else { 0 };
        let mut this = Self {
            source,
            title: playback.title.clone().unwrap_or(title).into(),
            at,
            playing: false,
            speed: 1,
            ticket: 0,
            turns: 0,
            dark: theme::is_dark(cx),
            layers: None,
            loading: 0,
            pics: Pics::default(),
            stale: Pics::default(),
            drawing: false,
            layout,
            stage: Rc::default(),
            placed: (0.0, 0.0, 0.0),
            scroll: [Spring::new(0.0, motion::SPRING_SCROLL).with_rest(motion::PIXEL_REST); 2],
            looking: None,
            faded: vec![AHEAD; playback.steps.len()],
            fade: Spring::new(1.0, motion::SPRING_POPOVER),
            dot_since: None,
            shown: Spring::new(0.0, motion::SPRING_VIEW),
            opened: false,
            closing: false,
            focus,
            selection,
            playback: Arc::new(playback),
        };
        this.load(cx);
        this
    }

    pub(in crate::workspace) fn set_layout(&mut self, layout: PlayerLayout) {
        self.layout = layout;
    }

    pub(in crate::workspace) fn focus(&self) -> &FocusHandle {
        &self.focus
    }

    pub(in crate::workspace) fn turns(&self) -> u64 {
        self.turns
    }

    pub(in crate::workspace) fn closing(&self) -> bool {
        self.closing
    }

    /// 关闭动画也放完了
    pub(in crate::workspace) fn gone(&self) -> bool {
        self.closing && !self.shown.is_moving()
    }

    pub(in crate::workspace) fn close(&mut self, cx: &mut Context<Self>) {
        self.pause();
        self.closing = true;
        if cx.reduce_motion() || !self.opened {
            self.shown.jump(0.0);
        } else {
            self.shown.animate_to_with(0.0, motion::SPRING_LEAVE);
        }
        cx.notify();
    }

    /// 走一步；已经到头了返回 `false`
    pub(in crate::workspace) fn step(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let next = if forward { Some(self.at + 1).filter(|n| *n < self.route_len()) } else { self.at.checked_sub(1) };
        // 到头了也停下自动播放
        self.pause();
        if let Some(n) = next {
            self.show(n, cx);
        }
        cx.notify();
        next.is_some()
    }

    pub(in crate::workspace) fn go_to(&mut self, n: usize, cx: &mut Context<Self>) {
        self.pause();
        self.show(n.min(self.route_len() - 1), cx);
    }

    pub(in crate::workspace) fn go_to_end(&mut self, cx: &mut Context<Self>) {
        self.go_to(usize::MAX, cx);
    }

    /// 自动播放 / 暂停；放完了再按是从头放
    pub(in crate::workspace) fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.playing {
            self.pause();
        } else {
            self.playing = true;
            if self.at + 1 == self.route_len() {
                self.show(0, cx);
            }
            self.wait_for_next(cx);
        }
        cx.notify();
    }

    /// 点第 `n` 个情况（情况太多时是第 `n` 个分支框，换下一种走法）
    pub(in crate::workspace) fn press_case(&mut self, n: usize, cx: &mut Context<Self>) {
        let before = self.opacities();
        let Some(at) = self.selection.press(&self.playback, n, self.at) else { return };
        self.pause();
        self.faded = before;
        self.at = at;
        self.turned(cx);
    }

    /// 查看器里的按键；没用上的返回 `false`。放映时翻页键还要管换页，由放映自己处理
    pub(in crate::workspace) fn on_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match key {
            "space" | "r" => self.toggle(cx),
            "right" | "down" | "pagedown" => {
                self.step(true, cx);
            }
            "left" | "up" | "pageup" => {
                self.step(false, cx);
            }
            "home" => self.go_to(0, cx),
            "end" => self.go_to_end(cx),
            key => match key.parse::<usize>() {
                Ok(n @ 1..=9) => self.press_case(n - 1, cx),
                _ => return false,
            },
        }
        true
    }

    /// 滚轮、触控板：暂时离开当前步骤，看看图的别处
    pub(in crate::workspace) fn scroll_by(&mut self, delta: ScrollDelta, cx: &mut Context<Self>) {
        let Some(layers) = self.layers.clone() else { return };
        let (stage_w, stage_h, zoom) = self.placed;
        let from = self.looking.unwrap_or_else(|| self.scroll_target(&layers, (stage_w, stage_h), zoom));
        // 触控板跟手，滚轮一格一格地平滑过去
        let (dx, dy, smooth) = match delta {
            ScrollDelta::Pixels(d) => (f32::from(d.x), f32::from(d.y), false),
            ScrollDelta::Lines(l) => (l.x * LINE, l.y * LINE, true),
        };
        let along = |from: f32, by: f32, content: f32, stage: f32| {
            if content <= stage { from } else { (from - by).clamp(0.0, content - stage) }
        };
        let to = (
            along(from.0, dx, layers.size.0 * zoom, stage_w),
            along(from.1, dy, layers.size.1 * zoom, stage_h),
        );
        self.looking = Some(to);
        if !smooth {
            self.scroll[0].jump(to.0);
            self.scroll[1].jump(to.1);
        }
        cx.notify();
    }

    fn route_len(&self) -> usize {
        self.selection.route().len()
    }

    /// 现在是图里的第几步
    fn current(&self) -> usize {
        self.selection.route()[self.at]
    }

    fn pause(&mut self) {
        self.playing = false;
        self.ticket += 1;
    }

    fn show(&mut self, n: usize, cx: &mut Context<Self>) {
        self.faded = self.opacities();
        self.at = n;
        self.turned(cx);
    }

    fn turned(&mut self, cx: &mut Context<Self>) {
        self.turns += 1;
        self.looking = None;
        self.fade.jump(0.0);
        if cx.reduce_motion() {
            self.fade.jump(1.0);
            self.dot_since = None;
        } else {
            self.fade.animate_to(1.0);
            self.dot_since = Some(Instant::now());
        }
        cx.notify();
    }

    fn wait_for_next(&mut self, cx: &mut Context<Self>) {
        self.ticket += 1;
        let ticket = self.ticket;
        let chars = self.playback.steps[self.current()].text.chars().count() as f32;
        let wait = Duration::from_secs_f32((STEP_TIME + CHAR_TIME * chars) * SPEEDS[self.speed]);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if this.ticket != ticket {
                    return;
                }
                if this.at + 1 < this.route_len() {
                    this.show(this.at + 1, cx);
                    this.wait_for_next(cx);
                } else {
                    this.pause();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn next_speed(&mut self, cx: &mut Context<Self>) {
        self.speed = (self.speed + 1) % SPEEDS.len();
        if self.playing {
            self.wait_for_next(cx);
        }
        cx.notify();
    }

    /// 每一步现在多不透明
    fn opacities(&self) -> Vec<f32> {
        let mut to = vec![SKIPPED; self.playback.steps.len()];
        for (i, &s) in self.selection.route().iter().enumerate() {
            to[s] = if i <= self.at { 1.0 } else { AHEAD };
        }
        let t = self.fade.value().clamp(0.0, 1.0);
        to.iter().zip(&self.faded).map(|(to, from)| from + (to - from) * t).collect()
    }

    /// 在后台把图拆开
    fn load(&mut self, cx: &mut Context<Self>) {
        self.loading += 1;
        let job = self.loading;
        let (source, dark, playback) = (self.source.clone(), self.dark, self.playback.clone());
        let pal = theme::palette(cx);
        let hot = [pal.accent, cx.theme().danger].map(|c| HotColors {
            line: hex(c),
            soft: hex(pal.paper_bg.blend(c.opacity(0.16))),
        });
        cx.spawn(async move |this, cx| {
            let layers = cx.background_spawn(async move { StepLayers::new(&source, dark, &playback, hot) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.loading != job {
                    return;
                }
                match layers {
                    Some(layers) => {
                        this.pics.clear();
                        this.stale.clear();
                        this.layers = Some(Arc::new(layers));
                        cx.notify();
                    }
                    // 画不出来就退回页面上的静态图
                    None => this.close(cx),
                }
            });
        })
        .detach();
    }

    /// 缺的小图放到后台一次画完
    fn draw(&mut self, layers: &Arc<StepLayers>, parts: Vec<Part>, cx: &mut Context<Self>) {
        self.drawing = true;
        let (layers, scale, job) = (layers.clone(), self.pics.scale, self.loading);
        cx.spawn(async move |this, cx| {
            let drawn: Vec<(Part, Option<Pic>)> = cx
                .background_spawn(async move {
                    parts
                        .into_iter()
                        .map(|part| {
                            let pic = match part {
                                Part::Base(n) => {
                                    let top = n as f32 * STRIP_PX / scale;
                                    layers.base_strip(top, (STRIP_PX / scale).min(layers.size.1 - top), scale)
                                }
                                Part::Step(i, tint) => layers.step(i, tint, scale),
                            };
                            (part, pic.map(|(image, area)| Pic { image, area }))
                        })
                        .collect()
                })
                .await;
            let mut drawn = Some(drawn);
            let _ = this.update(cx, |this, cx| {
                this.drawing = false;
                if this.pics.scale == scale && this.loading == job {
                    this.pics.parts.extend(drawn.take().into_iter().flatten());
                }
                cx.notify();
            });
            // 播放器关了，或者画的时候倍率、主题变了
            for pic in drawn.into_iter().flatten().filter_map(|(_, pic)| pic) {
                image_cache::queue_drop_image(pic.image);
            }
        })
        .detach();
    }

    /// 图的显示倍率：字够大的前提下整张放下；做不到就按宽度放下、上下滚动；还太小就保持字号、横着移动
    fn zoom(&self, layers: &StepLayers, stage: (f32, f32)) -> f32 {
        let (min, max) = (MIN_ZOOM * self.layout.scale, MAX_ZOOM * self.layout.scale);
        let wide = (stage.0 * 0.94 / layers.size.0.max(1.0)).clamp(min, max);
        let whole = stage.1 / layers.size.1.max(1.0);
        if whole >= min { wide.min(whole) } else { wide }
    }

    /// 让当前步骤在中间；整张放得下的方向居中不动
    fn scroll_target(&self, layers: &StepLayers, stage: (f32, f32), zoom: f32) -> (f32, f32) {
        let area = layers.steps[self.current()].area;
        let axis = |mid: f32, content: f32, stage: f32| {
            if content <= stage { (content - stage) / 2.0 } else { (mid - stage / 2.0).clamp(0.0, content - stage) }
        };
        (
            axis(area.mid_x() * zoom, layers.size.0 * zoom, stage.0),
            axis(area.mid_y() * zoom, layers.size.1 * zoom, stage.1),
        )
    }

    fn render_stage(&mut self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let measure = {
            let stage = self.stage.clone();
            canvas(
                move |bounds, window, _| {
                    let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    if stage.replace(size) != size {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };
        let frame = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .rounded(px(14.0 * self.layout.scale))
            .border_1()
            .border_color(pal.subtle_border)
            .bg(pal.card_surface)
            .child(measure);
        let stage = self.stage.get();
        let Some(layers) = self.layers.clone().filter(|_| stage.0 > 1.0 && stage.1 > 1.0) else {
            return frame.into_any_element();
        };
        let dpr = window.scale_factor();
        let zoom = self.zoom(&layers, stage);

        // 滚动：换步骤时平滑过去；刚打开、区域大小变了、或者要跨过两屏时直接到位
        let place = (stage.0, stage.1, zoom);
        if self.placed != place {
            self.looking = None;
        }
        let (tx, ty) = self.looking.unwrap_or_else(|| self.scroll_target(&layers, stage, zoom));
        let far = (ty - self.scroll[1].value()).abs() > stage.1 * 2.0;
        let jump = self.placed != place || far || cx.reduce_motion();
        self.placed = place;
        for (spring, to) in self.scroll.iter_mut().zip([tx, ty]) {
            if jump {
                spring.jump(to);
            } else if (spring.target() - to).abs() > 0.01 {
                spring.animate_to(to);
            }
            spring.on_frame_render();
        }
        let at = |s: &Spring| if s.is_moving() { s.value() } else { (s.value() * dpr).round() / dpr };
        let (sx, sy) = (at(&self.scroll[0]), at(&self.scroll[1]));

        let wanted = self.sync_pics(&layers, zoom, dpr, stage.1, [sy, ty], cx);
        let base_ready = wanted.iter().filter(|p| matches!(p, Part::Base(_))).all(|p| self.pics.parts.contains_key(p));
        if base_ready && !self.opened && !self.closing {
            self.opened = true;
            if cx.reduce_motion() {
                self.shown.jump(1.0);
            } else {
                self.shown.animate_to(1.0);
                self.dot_since = Some(Instant::now());
            }
        }

        let opacity = self.opacities();
        let current = self.current();
        let place = |pic: &Pic, opacity: f32| {
            img(ImageSource::Render(pic.image.clone()))
                .absolute()
                .left(px(pic.area.x * zoom))
                .top(px(pic.area.y * zoom))
                .w(px(pic.area.w * zoom))
                .h(px(pic.area.h * zoom))
                .when(opacity < 1.0, |d| d.opacity(opacity))
        };
        // 底图新的没画齐就整套用旧的，不混着画
        let base_from = if base_ready || self.stale.parts.is_empty() { &self.pics } else { &self.stale };
        let base = base_from.parts.iter().filter(|(p, _)| matches!(p, Part::Base(_))).filter_map(|(_, pic)| pic.as_ref());
        let mut pictures: Vec<AnyElement> = base.map(|pic| place(pic, 1.0).into_any_element()).collect();

        let playback = self.playback.clone();
        let step = &playback.steps[current];
        let mut ends: Vec<usize> = step.from.iter().copied().chain(step.to).collect();
        ends.sort_unstable();
        ends.dedup();
        pictures.extend(ends.iter().filter_map(|&i| layers.actors.get(i)).flatten().map(|a| {
            div()
                .absolute()
                .left(px((a.x - 2.0) * zoom))
                .top(px((a.y - 2.0) * zoom))
                .w(px((a.w + 4.0) * zoom))
                .h(px((a.h + 4.0) * zoom))
                .rounded(px(5.0 * zoom))
                .border(px((1.5 * zoom).round().max(1.0)))
                .border_color(pal.accent)
                .bg(pal.accent.opacity(0.12))
                .into_any_element()
        }));
        for (i, &opacity) in opacity.iter().enumerate() {
            let find = |tint| self.pics.get(Part::Step(i, tint)).or_else(|| self.stale.get(Part::Step(i, tint)));
            let hot = (i == current).then(|| find(Tint::Hot)).flatten();
            if let Some(pic) = hot.or_else(|| find(Tint::Plain)) {
                pictures.push(place(pic, opacity).into_any_element());
            }
        }

        let labels = {
            let layers = layers.clone();
            let visible = ((sy - 40.0) / zoom, (sy + stage.1 + 40.0) / zoom);
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let origin = (f32::from(bounds.left()), f32::from(bounds.top()));
                    let steps = layers.steps.iter().zip(&opacity).enumerate();
                    let all = std::iter::once((&layers.base_labels, 1.0, false))
                        .chain(steps.map(|(i, (s, &o))| (&s.labels, o, i == current)));
                    for (labels, opacity, bold) in all {
                        for label in labels.iter().filter(|l| l.baseline > visible.0 && l.baseline < visible.1) {
                            let style = LabelStyle { size: label.size * zoom, opacity, bold };
                            paint_label(label, origin, zoom, style, window, cx);
                        }
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };

        // 小圆点沿箭头从发送方走到接收方
        let dot = self.dot(&layers, zoom).map(|(x, y, opacity)| {
            let r = (5.5 * zoom).round();
            div()
                .absolute()
                .left(px(x - r))
                .top(px(y - r))
                .size(px(r * 2.0))
                .rounded_full()
                .opacity(opacity)
                .bg(if step.failed { cx.theme().danger } else { pal.accent })
        });

        let content = div()
            .absolute()
            .top_0()
            .left_0()
            .w(px(layers.size.0 * zoom))
            .h(px(layers.size.1 * zoom))
            .children(pictures)
            .child(labels)
            .children(dot);
        frame
            .child(motion::offset(-sx, -sy, content))
            .children(self.render_heads(&layers, zoom, (sx, sy), stage.0, &ends, pal))
            .into_any_element()
    }

    /// 算出该有哪些小图：缺的去画，滚远的丢掉
    fn sync_pics(&mut self, layers: &Arc<StepLayers>, zoom: f32, dpr: f32, stage_h: f32, tops: [f32; 2], cx: &mut Context<Self>) -> Vec<Part> {
        let (w, h) = layers.size;
        let full = zoom * dpr;
        // 看得见的底图，加上步骤的小图（大约再多三成）
        let rows = (stage_h * (1.0 + 2.0 * MARGIN) * dpr + STRIP_PX).min(h * full);
        let bytes = w * full * rows * 4.0 * 1.3;
        let scale = full * (MAX_BYTES / bytes).sqrt().min(1.0);
        if self.pics.scale != scale {
            let fresh = Pics { scale, parts: HashMap::new() };
            let old = std::mem::replace(&mut self.pics, fresh);
            // 连着变（拖动窗口）时留着最近一套画齐了的
            if old.parts.is_empty() {
                drop(old);
            } else {
                self.stale.clear();
                self.stale = old;
            }
        }

        let ranges = tops.map(|top| ((top - stage_h * MARGIN) / zoom, (top + stage_h * (1.0 + MARGIN)) / zoom));
        let near = |from: f32, to: f32| ranges.iter().any(|r| to > r.0 && from < r.1);
        let strip = STRIP_PX / scale;
        let mut wanted: Vec<Part> = (0..(h / strip).ceil().max(1.0) as u32)
            .filter(|n| near(*n as f32 * strip, (*n + 1) as f32 * strip))
            .map(Part::Base)
            .collect();
        // 前后各一步的强调色也先备好，翻的时候不会先闪一下原色
        let route = self.selection.route();
        let hot = route[self.at.saturating_sub(1)..(self.at + 2).min(route.len())].iter().copied();
        wanted.extend(hot.map(|i| Part::Step(i, Tint::Hot)));
        let steps = layers.steps.iter().enumerate().filter(|(_, s)| near(s.area.y, s.area.bottom()));
        wanted.extend(steps.map(|(i, _)| Part::Step(i, Tint::Plain)));

        let keep: HashSet<Part> = wanted.iter().copied().collect();
        self.pics.parts.retain(|part, pic| {
            let kept = keep.contains(part);
            if !kept && let Some(pic) = pic.take() {
                image_cache::queue_drop_image(pic.image);
            }
            kept
        });
        let missing: Vec<Part> = wanted.iter().copied().filter(|p| !self.pics.parts.contains_key(p)).collect();
        if missing.is_empty() {
            self.stale.clear();
        } else if !self.drawing {
            self.draw(layers, missing, cx);
        }
        wanted
    }

    /// 小圆点的位置和不透明度；走完了、没有箭头时没有
    fn dot(&mut self, layers: &StepLayers, zoom: f32) -> Option<(f32, f32, f32)> {
        let t = self.dot_since?.elapsed().as_secs_f32() / (DOT_TIME * SPEEDS[self.speed]);
        if t >= 1.0 {
            self.dot_since = None;
            return None;
        }
        let current = self.current();
        let step = &self.playback.steps[current];
        let mid = |i: usize| layers.actors.get(i).and_then(|a| a.first()).map(|a| a.mid_x());
        let y = layers.steps[current].arrow_y?;
        let (from, to) = (mid(*step.from.first()?)?, mid(step.to?)?);
        // 前 92% 走路，最后淡出
        let way = (t / 0.92).min(1.0);
        let eased = way * way * (3.0 - 2.0 * way);
        Some(((from + (to - from) * eased) * zoom, y * zoom, ((1.0 - t) / 0.08).min(1.0)))
    }

    /// 参与者的框滚出去以后，名字固定在顶上
    fn render_heads(
        &self,
        layers: &StepLayers,
        zoom: f32,
        scroll: (f32, f32),
        stage_w: f32,
        ends: &[usize],
        pal: Palette,
    ) -> Option<AnyElement> {
        let boxes: Vec<Area> = layers.actors.iter().map(|a| a.first().copied().unwrap_or_default()).collect();
        let top = boxes.iter().filter(|a| a.h > 0.0).map(|a| a.y).fold(f32::INFINITY, f32::min);
        let bottom = boxes.iter().filter(|a| a.y < top + 1.0).map(|a| a.bottom()).fold(0.0, f32::max);
        let scale = self.layout.scale;
        // 框中间的名字滚出去就出现，并且盖住框剩下的部分，不让两层叠在一起
        let opacity = ((scroll.1 - (top + bottom) / 2.0 * zoom) / (4.0 * scale)).clamp(0.0, 1.0);
        let bar_h = (42.0 * scale).max((bottom + 3.0) * zoom - scroll.1);
        if opacity <= 0.0 {
            return None;
        }
        let mids: Vec<f32> = boxes.iter().map(|a| a.mid_x() * zoom).collect();
        let names = self.playback.actors.iter().enumerate().map(|(i, name)| {
            let others = mids.iter().enumerate().filter(|(n, _)| *n != i).map(|(_, x)| (x - mids[i]).abs());
            let width = (others.fold(stage_w, f32::min) - 8.0).max(24.0);
            let on = ends.contains(&i);
            h_flex()
                .absolute()
                .top_0()
                .h_full()
                .left(px(mids[i] - scroll.0 - width / 2.0))
                .w(px(width))
                .justify_center()
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .px(px(10.0 * scale))
                        .py(px(3.0 * scale))
                        .rounded(px(7.0 * scale))
                        .border_1()
                        .border_color(if on { pal.accent } else { pal.subtle_border })
                        .bg(if on { pal.accent.opacity(0.14) } else { pal.muted_surface })
                        .text_size(px(14.0 * scale))
                        .when(on, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .child(SharedString::from(name.clone())),
                )
        });
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(bar_h))
                .bg(pal.card_surface)
                .border_b_1()
                .border_color(pal.subtle_border)
                .opacity(opacity)
                .children(names)
                .into_any_element(),
        )
    }

    fn render_cases(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let buttons = self.selection.buttons(&self.playback, locale);
        if buttons.is_empty() {
            return None;
        }
        let scale = self.layout.scale;
        let by_fork = buttons.iter().any(|b| b.options.is_some());
        let items = buttons.into_iter().enumerate().map(|(i, b)| {
            let tip = match &b.options {
                Some(options) => locale.format("playback_switch", "options", options),
                None => format!("{} ({})", b.label, i + 1),
            };
            h_flex()
                .id(("player-case", i))
                .occlude()
                .gap(px(6.0 * scale))
                .px(px(14.0 * scale))
                .py(px(6.0 * scale))
                .rounded(px(8.0 * scale))
                .cursor_pointer()
                .text_color(if b.on || by_fork { pal.text } else { pal.text_muted })
                .when(b.on, |d| d.bg(pal.card_surface).shadow(theme::card_shadow(cx)).font_weight(FontWeight::SEMIBOLD))
                .when(by_fork, |d| d.bg(pal.card_surface).border_1().border_color(pal.subtle_border))
                .hover(move |s| s.text_color(pal.text))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.press_case(i, cx);
                }))
                .child(SharedString::from(b.label))
                .when(by_fork, |d| {
                    d.child(Icon::default().path("icons/refresh-ccw.svg").size(px(13.0 * scale)).text_color(pal.text_dimmed))
                })
        });
        Some(
            h_flex()
                .flex_wrap()
                .gap(px(3.0 * scale))
                .text_size(px(16.0 * scale))
                .when(!by_fork, |d| d.p(px(3.0 * scale)).rounded(px(11.0 * scale)).bg(pal.muted_surface))
                .children(items)
                .into_any_element(),
        )
    }

    /// 当前这一步在说什么，以及各项数据的值。高度固定，换步骤时图不会跳
    fn render_caption(&self, pal: Palette, locale: Locale, cx: &App) -> AnyElement {
        let scale = self.layout.scale;
        let step = &self.playback.steps[self.current()];
        let name = |i: &usize| self.playback.actors.get(*i).map(String::as_str).unwrap_or_default();
        let mut who = step.from.iter().map(name).collect::<Vec<_>>().join("、");
        if let Some(to) = step.to.filter(|to| step.from.first() != Some(to)) {
            who = format!("{who} → {}", name(&to));
        }
        let danger = cx.theme().danger;
        let chips = data_at(&self.playback, self.selection.route(), self.at).into_iter().map(|v| {
            h_flex()
                .gap(px(8.0 * scale))
                .px(px(14.0 * scale))
                .py(px(8.0 * scale))
                .rounded(px(10.0 * scale))
                .border_1()
                .border_color(if v.changed { pal.accent } else { pal.subtle_border })
                .bg(if v.changed { pal.accent.opacity(0.12) } else { pal.card_surface })
                .text_size(px(15.0 * scale))
                .text_color(pal.text_muted)
                .child(SharedString::from(v.name))
                .child(
                    div().text_size(px(20.0 * scale)).font_weight(FontWeight::BOLD).text_color(pal.text).child(SharedString::from(v.value)),
                )
        });
        h_flex()
            .w_full()
            .h(px(92.0 * scale))
            .flex_none()
            .gap(px(24.0 * scale))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0 * scale))
                    .child(
                        h_flex()
                            .gap(px(10.0 * scale))
                            .text_size(px(16.0 * scale))
                            .text_color(pal.text_muted)
                            .child(SharedString::from(who))
                            .children(step.hint.as_ref().map(|hint| {
                                div()
                                    .px(px(8.0 * scale))
                                    .rounded(px(6.0 * scale))
                                    .bg(pal.muted_surface)
                                    .child(SharedString::from(hint.text(locale)))
                            })),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(if step.text.chars().count() > 40 { 22.0 } else { 30.0 } * scale))
                            .line_height(px(if step.text.chars().count() > 40 { 30.0 } else { 42.0 } * scale))
                            .line_clamp(2)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if step.failed { danger } else { pal.text })
                            .child(SharedString::from(step.text.clone())),
                    ),
            )
            .child(h_flex().flex_none().max_w(px(560.0 * scale)).flex_wrap().justify_end().gap(px(8.0 * scale)).children(chips))
            .into_any_element()
    }

    /// 可以点的进度条，一步一格
    fn render_progress(&self, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let scale = self.layout.scale;
        let route = self.selection.route();
        let gap = if route.len() > 40 { 0.0 } else { 4.0 * scale };
        let danger = cx.theme().danger;
        let cells: Vec<AnyElement> = route
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let color = match i <= self.at {
                    true if self.playback.steps[s].failed => danger,
                    true => pal.accent,
                    false => pal.muted_surface,
                };
                div()
                    .id(("player-seek", i))
                    .occlude()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.go_to(i, cx);
                    }))
                    .child(
                        div()
                            .w_full()
                            .h(px(if i == self.at { 8.0 } else { 6.0 } * scale))
                            .when(gap > 0.0, |d| d.rounded_full())
                            .bg(color.opacity(if i < self.at { 0.55 } else { 1.0 })),
                    )
                    .into_any_element()
            })
            .collect();
        h_flex().w_full().flex_none().h(px(20.0 * scale)).gap(px(gap)).children(cells).into_any_element()
    }

    fn render_controls(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let last = self.at + 1 == self.route_len();
        let (icon, tip) = match (self.playing, last) {
            (true, _) => ("icons/pause.svg", locale.text("playback_pause")),
            (false, true) => ("icons/rotate-ccw.svg", locale.text("playback_replay")),
            (false, false) => ("icons/play.svg", locale.text("playback_play")),
        };
        let button = |id: &'static str, icon: &'static str, tip: String| {
            Button::new(id).ghost().w(px(36.)).h(px(32.)).p_0().icon(Icon::default().path(icon)).tooltip(tip)
        };
        let count = locale
            .text("playback_count")
            .replace("{n}", &(self.at + 1).to_string())
            .replace("{total}", &self.route_len().to_string());
        // 放映的屏幕窄时靠右放，给左下角展开的工具栏让位；右边留出页码
        let narrow = self.layout.presenting && self.stage.get().0 + 2.0 * SIDE * self.layout.scale < 1100.0;
        h_flex()
            .w_full()
            .flex_none()
            .h(px(self.layout.bar_h))
            .justify_center()
            .when(narrow, |d| d.justify_end().pr(px(56.0)))
            .child(
                h_flex()
                    .id("player-controls")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .gap(px(4.))
                    .child(button("player-prev", "icons/chevron-left.svg", locale.text("playback_prev").to_string()).disabled(self.at == 0).on_click(
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.step(false, cx);
                        }),
                    ))
                    .child(button("player-toggle", icon, format!("{tip} ({})", if self.layout.presenting { "R" } else { "Space" })).primary().on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.toggle(cx);
                    })))
                    .child(button("player-next", "icons/chevron-right.svg", locale.text("playback_next").to_string()).disabled(last).on_click(
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.step(true, cx);
                        }),
                    ))
                    .child(
                        Button::new("player-speed")
                            .ghost()
                            .h(px(32.))
                            .label(locale.format("playback_speed", "name", &speed_name(self.speed, locale)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.focus, cx);
                                this.next_speed(cx);
                            })),
                    )
                    .child(div().pl(px(8.)).text_size(px(13.)).text_color(pal.text_muted).child(count)),
            )
            .into_any_element()
    }
}

impl Render for DiagramPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let dark = theme::is_dark(cx);
        if dark != self.dark {
            self.dark = dark;
            self.load(cx);
        }
        let locale = MarkdownWorkspace::locale(cx);
        self.shown.on_frame_render();
        self.fade.on_frame_render();
        let stage = self.render_stage(pal, window, cx);
        let moving = self.shown.is_moving()
            || self.fade.is_moving()
            || self.dot_since.is_some()
            || self.scroll.iter().any(Spring::is_moving);
        if moving {
            window.request_animation_frame();
        }

        let scale = self.layout.scale;
        v_flex()
            .size_full()
            .when(self.layout.presenting, |d| d.bg(pal.paper_bg))
            .text_color(pal.text)
            .font(theme::ui_font())
            .opacity(self.shown.value().clamp(0.0, 1.0))
            .px(px(SIDE * scale))
            .pt(px((self.layout.title_mid - TITLE_H / 2.0 * scale).max(0.0)))
            .pb(px(self.layout.bottom))
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .min_h(px(TITLE_H * scale))
                    .mb(px(12.0 * scale))
                    .pr(px((self.layout.title_right - SIDE * scale).max(0.0)))
                    .gap(px(20.0 * scale))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(420.0 * scale))
                            .truncate()
                            .text_size(px(22.0 * scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .children(self.render_cases(pal, locale, cx)),
            )
            .child(stage)
            .child(self.render_caption(pal, locale, cx))
            .child(self.render_progress(pal, cx))
            .child(self.render_controls(pal, locale, cx))
    }
}

fn speed_name(speed: usize, locale: Locale) -> &'static str {
    match speed {
        0 => locale.text("playback_slow"),
        1 => locale.text("playback_speed_normal"),
        _ => locale.text("playback_fast"),
    }
}

fn hex(color: Hsla) -> String {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}
