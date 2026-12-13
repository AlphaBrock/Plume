//! 画布上的查找栏（按原版移植）：Ctrl+F 打开，输入时跳到第一个，回车下一个，Shift+回车上一个，Esc 关掉。
//!
//! 找到的字底下铺一层颜色，当前那个是橙色；跳过去时画面平滑地挪过去，放在窗口正中间。
//! 查找栏下面列出全部结果，点一条跳过去。

use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt, AnyElement, Context, ElementId, Entity, Focusable, FontWeight,
    HighlightStyle, MouseButton, ScrollHandle, SharedString, SpringAnimation, SpringConfig,
    StyledText, Window, div, prelude::*, px, sampled_easing,
};

use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{Kind, Vec2, vec2};
use crate::whiteboard::interaction::find;
use crate::whiteboard::render::{Camera, measure};

use super::WhiteboardSession;
use super::comments::{self, PIN};

const BAR_WIDTH: f32 = 360.;
const BAR_HEIGHT: f32 = 40.;
const PANEL_TOP: f32 = 64.;
/// 结果列表最高这么高，再多就滚动
const LIST_MAX_HEIGHT: f32 = 320.;
/// 画面挪过去用多久
/// 镜头滑到找到的元素：比面板慢一点，几乎不回弹（镜头晃会晕）
const GLIDE: SpringConfig = SpringConfig::new(230., 27., 1.);
const GLIDE_TICK: Duration = Duration::from_millis(8);
/// 查找栏落下来以后，结果列表再等这么久展开
const LIST_DELAY: Duration = Duration::from_millis(60);
/// 依次出现时，相邻两个错开这么久；第这么多个以后不再多等
const STAGGER: Duration = Duration::from_millis(30);
const STAGGER_LIMIT: usize = 12;
/// 面板关上后还画多久：弹簧退回去的时间
pub(super) const PANEL_LEAVE: Duration = Duration::from_millis(320);
/// 落位：查找栏、导出弹窗、评论侧栏（临界阻尼 ζ ≈ 1.0，丝滑落位零反向弹回）
pub(super) const SETTLE: SpringConfig = SpringConfig::new(420., 41., 1.);
/// 跟手：让开评论列表（临界阻尼 ζ ≈ 1.0，干脆零回弹）
pub(super) const SNAPPY: SpringConfig = SpringConfig::new(520., 46., 1.);

/// 先等 delay，再沿弹簧的曲线走到 1，会稍微冲过头一点再回来。
pub(super) fn rise(config: SpringConfig, delay: Duration) -> Animation {
    let (settle, easing) = sampled_easing(config, 0.002);
    let total = delay + settle;
    let (wait, settle, total_seconds) = (
        delay.as_secs_f32(),
        settle.as_secs_f32().max(0.001),
        total.as_secs_f32(),
    );
    Animation::new(total).with_easing(move |t| {
        let elapsed = t * total_seconds - wait;
        if elapsed <= 0. {
            0.
        } else {
            easing((elapsed / settle).min(1.))
        }
    })
}

/// 第 index 个依次出现时要等多久。
pub(super) fn stagger(index: usize) -> Duration {
    STAGGER * index.min(STAGGER_LIMIT) as u32
}

#[derive(Default)]
pub(super) struct Find {
    pub open: bool,
    /// 找到的元素，按从上到下、从左到右
    pub matches: Vec<String>,
    /// 当前这一个
    pub current: Option<String>,
    pub query: String,
    /// 结果列表的滚动位置，换了当前那个时滚到它
    scroll: ScrollHandle,
    /// 关上的时候。之后一小会儿还画着，往上收起
    closed: Option<Instant>,
    /// 打开一次加一，结果列表按它重新播一遍依次出现
    opened: usize,
}

/// 画面正在从 from 挪到 to。
pub(super) struct Glide {
    from: Camera,
    to: Camera,
    /// 第一次刷新时才开始计时
    start: Option<Instant>,
    time: Duration,
    /// 时间走到 t（0..1）时画面走到哪
    ease: Box<dyn Fn(f32) -> f32>,
}

/// 结果列表里代表元素类型的图标，和工具栏上的一样。
fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Rectangle => "icons/square.svg",
        Kind::Diamond => "icons/diamond.svg",
        Kind::Ellipse => "icons/circle.svg",
        Kind::Line => "icons/minus.svg",
        Kind::Arrow => "icons/arrow-right.svg",
        Kind::Draw => "icons/pencil.svg",
        Kind::Text => "icons/type.svg",
        Kind::Frame => "icons/frame.svg",
        Kind::Sticky => "icons/sticky-note.svg",
        Kind::Image => "icons/image.svg",
        Kind::Comment => "icons/message-square.svg",
    }
}

impl WhiteboardSession {
    /// 面板关上以后还在退场。
    pub(super) fn leaving_since(closed: Option<Instant>, cx: &gpui_kit::App) -> bool {
        !cx.reduce_motion() && closed.is_some_and(|at| at.elapsed() < PANEL_LEAVE)
    }

    /// 面板（查找栏、评论列表）关上了：过一会儿再刷新一次，让退场画完的面板不再画。
    pub(super) fn linger(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(PANEL_LEAVE + Duration::from_millis(20))
                .await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    /// 用户自己动了画面（按下、滚动、缩放）：停下正在走的镜头。
    pub(super) fn stop_glide(&mut self) {
        self.glide = None;
    }

    /// 画面平滑地挪到 to。已经在走的接着用同一个定时器，换成新的起点和终点。
    fn glide_to(&mut self, to: Camera, time: Duration, ease: Box<dyn Fn(f32) -> f32>, cx: &mut Context<Self>) {
        let from = self.editor.camera;
        if to == from {
            return;
        }
        if cx.reduce_motion() {
            self.editor.camera = to;
            self.glide = None;
            cx.notify();
            return;
        }
        let ticking = self.glide.is_some();
        self.glide = Some(Glide {
            from,
            to,
            start: None,
            time,
            ease,
        });
        if ticking {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(GLIDE_TICK).await;
                let going = this.update(cx, |this, cx| {
                    let size = this.size;
                    let Some(glide) = &mut this.glide else {
                        return false;
                    };
                    let start = *glide.start.get_or_insert_with(Instant::now);
                    let t = (start.elapsed().as_secs_f32() / glide.time.as_secs_f32()).min(1.);
                    this.editor.camera = find::between(glide.from, glide.to, (glide.ease)(t), size);
                    if t >= 1. {
                        this.editor.camera = glide.to;
                        this.glide = None;
                    }
                    cx.notify();
                    this.glide.is_some()
                });
                if !going.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Ctrl+F 或者点了查找按钮：打开查找栏，上次找的字全选上，直接打字就是重新找。
    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.editing.is_some() {
            self.editor.commit_text();
        }
        let opening = !self.find.open;
        if opening {
            self.find.opened += 1;
        }
        self.find.open = true;
        self.find.closed = None;
        self.find_input.update(cx, |input, cx| input.select_all(window, cx));
        let focus = self.find_input.focus_handle(cx);
        window.focus(&focus, cx);
        self.find.query = self.find_input.read(cx).value().to_string();
        self.refresh_find();
        // 刚打开时，输入框里还留着上次找的字，直接跳到第一个
        if opening {
            self.jump_to_current(cx);
        }
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.open {
            self.find.closed = Some(Instant::now());
            self.linger(cx);
        }
        self.find.open = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.open {
            self.close_find(window, cx);
        } else {
            self.open_find(window, cx);
        }
    }

    pub(super) fn find_input_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.find_input.focus_handle(cx).is_focused(window)
    }

    pub(super) fn find_typed(&mut self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                self.find.query = self.find_input.read(cx).value().to_string();
                self.find.current = None;
                self.refresh_find();
                // 一边打字一边跳到第一个
                self.find.current = self.find.matches.first().cloned();
                self.jump_to_current(cx);
            }
            InputEvent::PressEnter { shift, .. } => self.step_find(if *shift { -1 } else { 1 }, cx),
            InputEvent::Focus | InputEvent::Blur => {}
        }
        cx.notify();
    }

    /// 内容改了（编辑、撤销）以后重新找一遍。当前那个还在就不动，不在了换成同一位置上的那个，画面不跟着跳。
    pub(super) fn refresh_find(&mut self) {
        if !self.find.open {
            return;
        }
        let previous = std::mem::take(&mut self.find.matches);
        self.find.matches = find::matches(&self.editor.elements, &self.find.query);
        let current = self.find.current.as_ref();
        if current.is_some_and(|id| self.find.matches.contains(id)) {
            return;
        }
        let index = current
            .and_then(|id| previous.iter().position(|other| other == id))
            .unwrap_or(0);
        self.find.current = self
            .find
            .matches
            .get(index.min(self.find.matches.len().saturating_sub(1)))
            .cloned();
    }

    /// 下一个（step 是 1）或者上一个（-1），到头了从另一头接着来。
    pub(super) fn step_find(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.find.matches.len();
        if count == 0 {
            return;
        }
        let index = self
            .find
            .current
            .as_ref()
            .and_then(|id| self.find.matches.iter().position(|other| other == id));
        let next = match index {
            Some(index) => (index as isize + step).rem_euclid(count as isize) as usize,
            None if step < 0 => count - 1,
            None => 0,
        };
        self.find.current = Some(self.find.matches[next].clone());
        self.jump_to_current(cx);
        cx.notify();
    }

    /// 把当前那个挪到窗口正中间，结果列表也滚到它。
    fn jump_to_current(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self
            .find
            .current
            .as_ref()
            .and_then(|id| self.find.matches.iter().position(|other| other == id))
        {
            self.find.scroll.scroll_to_item(index);
        }
        let Some(area) = self
            .find
            .current
            .as_ref()
            .and_then(|id| self.editor.element(id))
            .and_then(find::area)
        else {
            return;
        };
        let to = find::focus(self.editor.camera, area, self.size);
        // 沿弹簧滑过去，到位时轻轻收住
        let (time, ease) = sampled_easing(GLIDE, 0.002);
        self.glide_to(to, time, Box::new(ease), cx);
    }

    /// 找到的每个元素上要铺底色的地方（画布坐标的四个角），最后一项说是不是当前那一个。
    pub(super) fn find_marks(&self) -> Vec<(String, Vec<[Vec2; 4]>, bool)> {
        if !self.find.open {
            return Vec::new();
        }
        let zoom = self.editor.camera.zoom;
        let mut marks = Vec::new();
        for id in &self.find.matches {
            let Some(element) = self.editor.element(id) else {
                continue;
            };
            let current = self.find.current.as_ref() == Some(id);
            match element.kind {
                // 评论的字不在画布上：在标记底下铺一块。标记浮在尖角的右上方，大小不随缩放变
                Kind::Comment => {
                    let (tip, pin, pad) = (element.tip(), PIN / zoom, 4. / zoom);
                    let (left, top) = (tip.x - pad, tip.y - pin - pad);
                    let (right, bottom) = (tip.x + pin + pad, tip.y + pad);
                    let quad = [vec2(left, top), vec2(right, top), vec2(right, bottom), vec2(left, bottom)];
                    marks.push((id.clone(), vec![quad], current));
                }
                _ => marks.push((id.clone(), find::highlights(element, &self.find.query, measure), current)),
            }
        }
        marks
    }

    /// 小号的图标按钮，查找栏和评论卡片里用。点它不算点到下面的东西。
    pub(super) fn mini_button(
        id: impl Into<ElementId>,
        icon: &'static str,
        tooltip: impl Into<SharedString>,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .icon(Icon::default().path(icon))
            .tooltip(tooltip)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                action(this, window, cx);
            }))
    }

    pub(super) fn render_find_bar(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.find.open;
        if !open && !Self::leaving_since(self.find.closed, cx) {
            return None;
        }
        let t = |key| locale.text(key);
        let muted = pal.text_muted;
        let count = self.find.matches.len();
        let searching = !self.find.query.trim().is_empty();
        let position = self
            .find
            .current
            .as_ref()
            .and_then(|id| self.find.matches.iter().position(|other| other == id));
        let status = match (searching, count, position) {
            (false, _, _) => String::new(),
            (true, 0, _) => t("wb_find_none").to_string(),
            (true, _, Some(index)) => format!("{}/{count}", index + 1),
            (true, _, None) => format!("0/{count}"),
        };
        // 评论列表开着时让开它
        let right = if self.comment_list_open() {
            12. + comments::LIST_WIDTH + 8.
        } else {
            12.
        };
        let focus_input = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let focus = this.find_input.focus_handle(cx);
            window.focus(&focus, cx);
        };
        let previous = Self::mini_button(
            "wb-find-previous",
            "icons/chevron-up.svg",
            format!("{} (Shift+Enter)", t("wb_find_previous")),
            cx,
            move |this, window, cx| {
                this.step_find(-1, cx);
                focus_input(this, window, cx);
            },
        )
        .disabled(count == 0);
        let next = Self::mini_button(
            "wb-find-next",
            "icons/chevron-down.svg",
            format!("{} (Enter)", t("wb_find_next")),
            cx,
            move |this, window, cx| {
                this.step_find(1, cx);
                focus_input(this, window, cx);
            },
        )
        .disabled(count == 0);
        let close = Self::mini_button(
            "wb-find-close",
            "icons/x.svg",
            format!("{} (Esc)", t("wb_close_find")),
            cx,
            |this, window, cx| this.close_find(window, cx),
        );
        let header = h_flex()
            .h(px(BAR_HEIGHT))
            .flex_none()
            .pl(px(10.))
            .pr(px(4.))
            .items_center()
            .gap(px(4.))
            .child(Icon::default().path("icons/search.svg").size(px(15.)).text_color(muted))
            .child(div().flex_1().min_w_0().child(Input::new(&self.find_input).appearance(false)))
            .child(div().flex_none().px(px(4.)).text_xs().text_color(muted).child(status))
            .child(previous)
            .child(next)
            .child(div().w(px(1.)).h(px(18.)).mx(px(2.)).bg(pal.border))
            .child(close);
        let opened = self.find.opened;
        let results = self.find_results(pal, cx).map(|rows| {
            // 窗口矮的时候列表跟着变矮，不伸出窗口
            let room = (self.size.y - PANEL_TOP - BAR_HEIGHT - 32.).clamp(80., LIST_MAX_HEIGHT);
            // 打开时列表从上往下展开
            let reveal = (SharedString::from(format!("wb-find-list-{opened}")), 0usize);
            div()
                .flex_none()
                .overflow_hidden()
                .border_t_1()
                .border_color(pal.border)
                .p(px(4.))
                .child(
                    v_flex()
                        .id("wb-find-rows")
                        .max_h(px(room))
                        .overflow_y_scroll()
                        .track_scroll(&self.find.scroll)
                        .gap(px(2.))
                        .children(rows),
                )
                .with_animation(reveal, rise(SETTLE, LIST_DELAY), move |list, t| {
                    list.max_h(px((room + 12.) * t.max(0.)))
                })
        });
        let bar = theme::floating_panel(cx)
            .id("wb-find-bar")
            .when(open, |bar| bar.occlude())
            .relative()
            .w(px(BAR_WIDTH))
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(header)
            .children(results)
            // 从上面落下来，关上时收回去；中途反悔也接着当前的速度走
            .with_spring(
                "wb-find-shown",
                SpringAnimation::new(SETTLE).to(if open { 1. } else { 0. }).from(0.),
                |bar, shown| bar.top(px(-12. * (1. - shown))).opacity(shown.clamp(0., 1.)),
            );
        // 评论列表开关时跟着滑开、滑回来
        let holder = div()
            .absolute()
            .top(px(PANEL_TOP))
            .w(px(BAR_WIDTH))
            .with_spring("wb-find-right", SpringAnimation::new(SNAPPY).to(right), |holder, right| {
                holder.right(px(right))
            })
            .child(bar);
        Some(holder.into_any_element())
    }

    /// 结果列表的每一行：元素类型的小图标，加上找到的那一段字，找的字加粗。点一行跳过去。
    /// 什么也没找到时没有列表，查找栏里写着“无结果”。
    fn find_results(&self, pal: Palette, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let (muted, foreground, hover, accent) = (pal.text_muted, pal.text, pal.hover_bg, pal.accent);
        let dark = theme::is_dark(cx);
        let rows: Vec<AnyElement> = self
            .find
            .matches
            .iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let element = self.editor.element(id)?;
                let (text, bold) = find::snippet(element, &self.find.query);
                let strong = HighlightStyle {
                    color: Some(foreground),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                };
                let label = StyledText::new(text).with_highlights(bold.map(|range| (range, strong)));
                let current = self.find.current.as_ref() == Some(id);
                let id = id.clone();
                let appear = (SharedString::from(format!("wb-find-row-in-{}", self.find.opened)), index);
                Some(
                    h_flex()
                        .id(("wb-find-row", index))
                        .relative()
                        .h(px(32.))
                        .flex_none()
                        .px(px(8.))
                        .gap(px(8.))
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .map(|row| match current {
                            true => row.bg(accent.opacity(if dark { 0.3 } else { 0.12 })),
                            false => row.hover(move |style| style.bg(hover)),
                        })
                        .child(
                            Icon::default()
                                .path(kind_icon(element.kind))
                                .size(px(14.))
                                .flex_none()
                                .text_color(muted),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_sm().text_color(muted).child(label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.find.current = Some(id.clone());
                            this.jump_to_current(cx);
                            let focus = this.find_input.focus_handle(cx);
                            window.focus(&focus, cx);
                            cx.notify();
                        }))
                        // 一行接一行地出现
                        .with_animation(appear, rise(SETTLE, LIST_DELAY + stagger(index)), |row, t| {
                            row.left(px(-8. * (1. - t))).opacity(t.clamp(0., 1.))
                        })
                        .into_any_element(),
                )
            })
            .collect();
        (!rows.is_empty()).then_some(rows)
    }
}
