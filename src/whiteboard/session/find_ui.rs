//! 画布上的查找栏（按原版移植）：Ctrl+F 打开，输入时跳到第一个，回车下一个，Shift+回车上一个，Esc 关掉。
//!
//! 找到的字底下铺一层颜色，当前那个是橙色；跳过去时画面平滑地挪过去，放在窗口正中间。
//! 查找栏下面列出全部结果，点一条跳过去。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, ElementId, Entity, Focusable, FontWeight, HighlightStyle, ScrollHandle,
    SharedString, StyledText, Window, div, prelude::*, px,
};

use crate::ui::i18n::Locale;
use crate::ui::motion::{self, PopoverDirection, Spring, SpringParams};
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{Kind, Vec2, vec2};
use crate::whiteboard::interaction::editor::Editor;
use crate::whiteboard::interaction::find;
use crate::whiteboard::render::{Camera, measure};

use super::WhiteboardSession;
use super::comments::{self, PIN};

const BAR_WIDTH: f32 = 360.;
const BAR_HEIGHT: f32 = 40.;
const PANEL_TOP: f32 = 64.;
/// 结果列表最高这么高，再多就滚动
const LIST_MAX_HEIGHT: f32 = 320.;
/// 依次出现时，第这么多个以后不再多等
const STAGGER_LIMIT: usize = 12;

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
    /// 打开一次加一，结果列表按它重新播一遍依次出现
    opened: usize,
}

/// 画面正在从 from 挪到 to，沿全局的弹簧走。
pub(super) struct Glide {
    from: Camera,
    to: Camera,
    progress: Spring,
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
    /// 用户自己动了画面（按下、滚动、缩放）：停下正在走的镜头。
    pub(super) fn stop_glide(&mut self) {
        self.glide = None;
    }

    /// 画面平滑地挪到 to。已经在走的从现在的位置接着走向新的终点。
    fn glide_to(&mut self, to: Camera, params: SpringParams, cx: &mut Context<Self>) {
        let from = self.editor.camera;
        self.glide = None;
        if to == from {
            return;
        }
        if cx.reduce_motion() {
            self.editor.camera = to;
        } else {
            let mut progress = Spring::new(0., params);
            progress.animate_to(1.);
            self.glide = Some(Glide { from, to, progress });
        }
        cx.notify();
    }

    /// 会挪动画面的操作（缩放按钮、适应窗口、插入内容、跳到评论）：操作按镜头要去的地方算，画面滑过去。
    pub(super) fn glide_change(&mut self, cx: &mut Context<Self>, action: impl FnOnce(&mut Editor, Vec2)) {
        let shown = self.editor.camera;
        if let Some(glide) = &self.glide {
            self.editor.camera = glide.to;
        }
        action(&mut self.editor, self.size);
        let to = std::mem::replace(&mut self.editor.camera, shown);
        self.glide_to(to, motion::SPRING_VIEW, cx);
    }

    /// 每一帧开头：镜头还在走就往前走一步。
    pub(super) fn step_glide(&mut self, window: &mut Window) {
        let Some(glide) = &mut self.glide else {
            return;
        };
        glide.progress.on_frame_render();
        if glide.progress.is_moving() {
            self.editor.camera = find::between(glide.from, glide.to, glide.progress.value(), self.size);
            window.request_animation_frame();
        } else {
            self.editor.camera = glide.to;
            self.glide = None;
        }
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
        self.glide_to(to, motion::SPRING_SCROLL, cx);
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
                    let (tip, pin, pad) = (self.editor.comment_tip(element), PIN / zoom, 4. / zoom);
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

    pub(super) fn render_find_bar(
        &self,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("wb-find-presence", self.find.open, window, cx);
        // 评论列表开着时让开它，列表开关时跟着滑开、滑回来
        let right = if self.comment_list_open() { 12. + comments::LIST_WIDTH + 8. } else { 12. };
        let right = motion::spring_px("wb-find-right", right, motion::MOVE_SPRING, window, cx);
        if !presence.visible() {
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
            .child(div().flex_1().min_w_0().child(text_field::input(&self.find_input).appearance(false)))
            .child(div().flex_none().px(px(4.)).text_xs().text_color(muted).child(status))
            .child(previous)
            .child(next)
            .child(div().w(px(1.)).h(px(18.)).mx(px(2.)).bg(pal.border))
            .child(close);
        let rows = self.find_results(pal, cx);
        // 窗口矮的时候列表跟着变矮，不伸出窗口
        let room = (self.size.y - PANEL_TOP - BAR_HEIGHT - 32.).clamp(80., LIST_MAX_HEIGHT);
        let found = !rows.is_empty();
        let list = div().border_t_1().border_color(pal.border).p(px(4.)).child(
            v_flex()
                .id("wb-find-rows")
                .max_h(px(room))
                .overflow_y_scroll()
                .track_scroll(&self.find.scroll)
                .gap(px(2.))
                .children(rows),
        );
        let bar = theme::floating_panel(cx)
            .id("wb-find-bar")
            .w(px(BAR_WIDTH))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(motion::reveal_vertical("wb-find-list", found, list, window, cx));
        Some(
            div()
                .absolute()
                .top(px(PANEL_TOP))
                .right(px(right))
                .w(px(BAR_WIDTH))
                .child(presence.apply(Self::shielded(bar, presence.open), PopoverDirection::Down(12.)))
                .into_any_element(),
        )
    }

    /// 结果列表的每一行：元素类型的小图标，加上找到的那一段字，找的字加粗。点一行跳过去。
    /// 什么也没找到时是空的，列表收起，查找栏里写着“无结果”。
    fn find_results(&self, pal: Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (muted, foreground, hover, accent) = (pal.text_muted, pal.text, pal.hover_bg, pal.accent);
        let dark = theme::is_dark(cx);
        self.find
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
                let row = h_flex()
                        .id(("wb-find-row", index))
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
                        }));
                // 一行接一行地出现
                Some(motion::stagger_enter(row, appear, index, STAGGER_LIMIT, 8.).into_any_element())
            })
            .collect()
    }
}
