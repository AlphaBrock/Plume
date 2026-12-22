//! 评论（按原版移植）：浮在画布上面的一层，不画进画布的位图。
//!
//! - 画布上每条评论是一个水滴形的标记，尖角指着被评论的地方，里面是序号；大小不随缩放变。
//! - 鼠标停在标记上预览内容，点一下在旁边打开对话卡片：看全文、回复、改写、标为已解决、删除。
//! - 标记可以拖着换地方。
//! - 右上角的按钮打开评论列表，点一条就把画面挪过去并打开它。
//! - 评论工具（C）下点画布，先出一个输入框，写了内容才真的留下评论。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, Hsla, MouseButton, MouseDownEvent, SharedString, Stateful,
    Window, div, prelude::*, px, rgb, rgba, white,
};

use crate::Shell;
use crate::ui::i18n::Locale;
use crate::ui::motion::{self, PopoverDirection};
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{COMMENT_COLOR, Color, Element, Kind, Vec2, vec2};
use crate::whiteboard::core::when;
use crate::whiteboard::interaction::editor::Tool;
use crate::whiteboard::platform;

use super::WhiteboardSession;

const PANEL_TOP: f32 = 64.;
/// 标记的边长（屏幕像素）和尖角那一头的圆角
pub(super) const PIN: f32 = 30.;
const PIN_TIP: f32 = 3.;
const PIN_RING: f32 = 2.;
/// 列表里的小标记
const BADGE: f32 = 22.;
const CARD_WIDTH: f32 = 320.;
const CARD_GAP: f32 = 10.;
const CARD_MARGIN: f32 = 12.;
const PREVIEW_WIDTH: f32 = 248.;
pub(super) const LIST_WIDTH: f32 = 300.;
/// 对话卡片里消息那一段最高多少，再多就滚动
const THREAD_HEIGHT: f32 = 280.;
/// 按下后挪开这么远才算拖动，不然是点击
const DRAG_START: f32 = 4.;
/// 处理完的评论的标记颜色
const RESOLVED_COLOR: u32 = 0x9aa1ac;
/// 画面外面这么远以内的标记也画，露出半个的时候不会突然消失
const PIN_OVERSCAN: f32 = 48.;

struct PinDrag {
    id: String,
    /// 按下时鼠标的位置，和尖角相对鼠标的位置
    from: Vec2,
    offset: Vec2,
    moved: bool,
}

/// 标记旁边的卡片：对话，或者写新评论的输入框（指着的位置）。
#[derive(Clone, PartialEq)]
enum Card {
    Thread(String),
    Draft(Vec2),
}

#[derive(Default)]
pub(super) struct Comments {
    /// 打开着对话卡片的评论
    open: Option<String>,
    /// 正在写的新评论指着哪里（画布坐标）
    draft: Option<Vec2>,
    hover: Option<String>,
    drag: Option<PinDrag>,
    /// 右边的评论列表开着
    list: bool,
    show_resolved: bool,
    /// 正在改写打开的评论里的第几条（0 是评论本身）
    editing: Option<usize>,
    /// 点了删除，等着确认
    deleting: bool,
    /// 下一帧把焦点放进输入框、把输入框清空。有些事件里拿不到窗口，只能留到画的时候做
    focus_input: bool,
    clear_input: bool,
    /// 输入框有焦点，边框加深一点
    input_focused: bool,
    /// 画着的卡片和预览。关掉以后留到退场画完；换了一张就换个序号，重新弹一次
    card: Option<Card>,
    card_epoch: u64,
    preview: Option<String>,
    preview_epoch: u64,
}

impl Comments {
    /// 有卡片开着：对话卡片或者新评论的输入框。
    pub(super) fn busy(&self) -> bool {
        self.open.is_some() || self.draft.is_some()
    }
}

fn snippet(text: &str) -> SharedString {
    text.split_whitespace().collect::<Vec<_>>().join(" ").into()
}

fn to_hsla(color: Color) -> Hsla {
    rgb(((color.0 as u32) << 16) | ((color.1 as u32) << 8) | color.2 as u32).into()
}

impl WhiteboardSession {
    fn comment_number(&self, id: &str) -> usize {
        self.editor
            .comments()
            .position(|comment| comment.id == id)
            .map_or(0, |index| index + 1)
    }

    fn pin_color(comment: &Element) -> Hsla {
        match comment.resolved {
            true => rgb(RESOLVED_COLOR).into(),
            false => to_hsla(comment.style.background.unwrap_or(COMMENT_COLOR)),
        }
    }

    fn set_comment_input(&mut self, text: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let text = SharedString::from(text.to_string());
        self.comment_input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_placeholder(placeholder, window, cx);
            input.focus(window, cx);
        });
    }

    // ---- 打开、关闭、发送 ----

    pub(super) fn comment_list_open(&self) -> bool {
        self.comments.list
    }

    /// 评论工具点在了画布上：在这里开一个新评论的输入框。之前没发出去的先发掉。
    pub(super) fn start_comment(&mut self, position: Vec2, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_comments(cx);
        let locale = cx.global::<Shell>().locale;
        self.comments.draft = Some(self.editor.camera.to_scene(position));
        self.set_comment_input("", locale.text("wb_comment_placeholder"), window, cx);
        // 这次按下鼠标还会让画布拿走焦点，所以下一帧再把焦点放回输入框
        self.comments.focus_input = true;
        window.prevent_default();
        cx.notify();
    }

    fn open_comment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_comments(cx);
        let locale = cx.global::<Shell>().locale;
        self.comments.open = Some(id.to_string());
        self.comments.hover = None;
        self.set_comment_input("", locale.text("wb_reply_placeholder"), window, cx);
        cx.notify();
    }

    /// 点到别处了：写了一半的新评论和回复发出去，卡片收起来。和文字工具点别处就落笔是一个道理。
    pub(super) fn settle_comments(&mut self, cx: &mut Context<Self>) {
        if !self.comments.busy() {
            return;
        }
        self.send_comment(cx);
        self.comments.open = None;
        self.comments.draft = None;
        self.comments.editing = None;
        self.comments.deleting = false;
        cx.notify();
    }

    /// 按了 Esc 或者点了关闭：不发，直接收起来。
    pub(super) fn close_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 正在改写时 Esc 只是不改了，卡片还开着
        if self.comments.editing.take().is_some() {
            let locale = cx.global::<Shell>().locale;
            self.set_comment_input("", locale.text("wb_reply_placeholder"), window, cx);
            cx.notify();
            return;
        }
        self.comments.open = None;
        self.comments.draft = None;
        self.comments.deleting = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 把输入框里的内容发出去：新评论、回复，或者改写的结果。返回有没有发出东西。
    fn send_comment(&mut self, cx: &mut Context<Self>) -> bool {
        let text = self.comment_input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return false;
        }
        let now = platform::now();
        let comments = &mut self.comments;
        match (comments.draft.take(), comments.open.clone(), comments.editing.take()) {
            (Some(point), _, _) => {
                self.editor.add_comment(point, &text, &now);
            }
            (None, Some(id), Some(index)) => self.editor.edit_comment(&id, index, &text),
            (None, Some(id), None) => self.editor.reply_to_comment(&id, &text, &now),
            (None, None, _) => return false,
        }
        self.after(cx);
        true
    }

    /// 输入框里按了发送。
    fn submit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drafting = self.comments.draft.is_some();
        if !self.send_comment(cx) {
            return;
        }
        if drafting {
            // 新评论发出去以后卡片收起，标记留在画布上，可以接着点下一处
            self.comment_input
                .update(cx, |input, cx| input.set_value(SharedString::default(), window, cx));
            window.focus(&self.focus, cx);
        } else {
            let locale = cx.global::<Shell>().locale;
            self.set_comment_input("", locale.text("wb_reply_placeholder"), window, cx);
        }
        cx.notify();
    }

    pub(super) fn comment_typed(&mut self, _: Entity<TextareaState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            // 发送按钮跟着有没有内容变
            InputEvent::Change => cx.notify(),
            InputEvent::Focus | InputEvent::Blur => {
                self.comments.input_focused = matches!(event, InputEvent::Focus);
                cx.notify();
            }
            InputEvent::PressEnter { shift: false, .. } => {
                // 这里拿不到窗口，发完以后的焦点留到下一帧处理
                let drafting = self.comments.draft.is_some();
                if self.send_comment(cx) {
                    self.comments.focus_input = !drafting;
                    self.comments.clear_input = true;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// 每一帧开头：评论被撤销掉了就把它的卡片收起来，处理上一帧留下的焦点。
    pub(super) fn sync_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = |id: &String| {
            self.editor
                .element(id)
                .is_none_or(|element| element.kind != Kind::Comment)
        };
        if self.comments.open.as_ref().is_some_and(gone) {
            self.comments.open = None;
            self.comments.editing = None;
            self.comments.deleting = false;
        }
        if self.comments.hover.as_ref().is_some_and(gone) {
            self.comments.hover = None;
        }
        if std::mem::take(&mut self.comments.clear_input) {
            let locale = cx.global::<Shell>().locale;
            if self.comments.busy() {
                self.set_comment_input("", locale.text("wb_reply_placeholder"), window, cx);
            } else {
                self.comment_input
                    .update(cx, |input, cx| input.set_value(SharedString::default(), window, cx));
                window.focus(&self.focus, cx);
            }
        }
        if std::mem::take(&mut self.comments.focus_input) && self.comments.busy() {
            self.comment_input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    // ---- 拖动标记 ----

    fn pin_down(&mut self, id: &str, event: &MouseDownEvent) {
        let mouse = self.local(event.position);
        let Some(comment) = self.editor.element(id) else {
            return;
        };
        let tip = self.editor.camera.to_screen(comment.tip());
        self.pressed = Some(MouseButton::Left);
        self.comments.drag = Some(PinDrag {
            id: id.to_string(),
            from: mouse,
            offset: tip - mouse,
            moved: false,
        });
    }

    /// 鼠标动了。正在拖标记时返回 true，画布不用再管这次移动。
    pub(super) fn pin_moved(&mut self, mouse: Vec2, cx: &mut Context<Self>) -> bool {
        let Some(drag) = &mut self.comments.drag else {
            return false;
        };
        if !drag.moved && (mouse - drag.from).length() < DRAG_START {
            return true;
        }
        drag.moved = true;
        let tip = self.editor.camera.to_scene(mouse + drag.offset);
        self.editor.drag_comment(&drag.id, tip);
        self.comments.hover = None;
        cx.notify();
        true
    }

    /// 松开鼠标：拖过就落下，没拖就是点击，打开或收起这条评论。返回这次松开是不是落在标记上。
    pub(super) fn pin_up(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.comments.drag.take() else {
            return false;
        };
        if drag.moved {
            self.editor.drop_comment();
            self.after(cx);
            return true;
        }
        let reopen = self.comments.open.as_deref() != Some(drag.id.as_str());
        self.settle_comments(cx);
        if reopen {
            self.comments.open = Some(drag.id);
            self.comments.hover = None;
            self.comments.clear_input = true;
            self.comments.focus_input = true;
        }
        cx.notify();
        true
    }

    /// 从列表里点了一条：把它挪到画面中间偏左（右边是列表），再打开。
    fn show_comment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tip) = self.editor.element(id).map(Element::tip) else {
            return;
        };
        let room = self.size.x - LIST_WIDTH - CARD_MARGIN;
        let shown = self.editor.camera.to_screen(tip);
        let visible = shown.x > CARD_MARGIN
            && shown.x < room - CARD_WIDTH
            && shown.y > PANEL_TOP
            && shown.y < self.size.y - PANEL_TOP;
        if !visible {
            self.glide_change(cx, |editor, viewport| {
                editor.bring_to(tip, vec2((room - CARD_WIDTH) * 0.5, viewport.y * 0.45));
            });
        }
        self.open_comment(id, window, cx);
    }

    // ---- 界面 ----

    fn when(stamp: &str, locale: Locale) -> SharedString {
        let words = when::Words {
            just_now: locale.text("wb_just_now"),
            minutes_ago: locale.text("wb_minutes_ago"),
            today: locale.text("wb_today"),
            yesterday: locale.text("wb_yesterday"),
        };
        when::friendly(stamp, &platform::now(), &words).into()
    }

    /// 水滴形的标记：三个角是圆的，左下角是尖的。
    fn drop_shape(size: f32, color: Hsla) -> Div {
        div()
            .w(px(size))
            .h(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_tl(px(size / 2.))
            .rounded_tr(px(size / 2.))
            .rounded_br(px(size / 2.))
            .rounded_bl(px(PIN_TIP))
            .bg(color)
            .text_color(white())
            .font_weight(FontWeight::SEMIBOLD)
    }

    fn pin_label(comment: &Element, number: usize, size: f32) -> AnyElement {
        match comment.resolved {
            true => Icon::default()
                .path("icons/check.svg")
                .size(px(size))
                .text_color(white())
                .into_any_element(),
            false => div().text_size(px(size)).child(number.to_string()).into_any_element(),
        }
    }

    fn pin(&self, number: usize, comment: &Element, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let tip = self.editor.camera.to_screen(comment.tip());
        let open = self.comments.open.as_deref() == Some(comment.id.as_str());
        let (pressed, hovered) = (comment.id.clone(), comment.id.clone());
        Self::drop_shape(PIN, Self::pin_color(comment))
            .id(("wb-comment-pin", number))
            .occlude()
            .absolute()
            .left(px(tip.x))
            .top(px(tip.y - PIN))
            .border(px(PIN_RING))
            .border_color(if open { pal.accent } else { white() })
            .shadow_md()
            .cursor_pointer()
            .child(Self::pin_label(comment, number, 12.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    this.pin_down(&pressed, event);
                }),
            )
            .on_hover(cx.listener(move |this, inside: &bool, _, cx| {
                let now = inside.then(|| hovered.clone());
                // 离开的是别的标记时不清掉当前的
                if *inside || this.comments.hover.as_deref() == Some(hovered.as_str()) {
                    this.comments.hover = now;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    /// 贴着标记放一块面板：右边放得下就放右边，否则放左边；标记在下半边时面板往上长。
    fn beside(&self, tip: Vec2, width: f32, cx: &Context<Self>) -> Div {
        let tip = vec2(tip.x.clamp(0., self.size.x), tip.y.clamp(PIN, self.size.y));
        let reserved = if self.comments.list { LIST_WIDTH + CARD_MARGIN } else { 0. };
        let right = tip.x + PIN + CARD_GAP;
        let left = match right + width + CARD_MARGIN <= self.size.x - reserved {
            true => right,
            false => (tip.x - CARD_GAP - width).max(CARD_MARGIN),
        };
        let panel = theme::floating_panel(cx).absolute().w(px(width)).left(px(left));
        match tip.y > self.size.y * 0.55 {
            true => panel.bottom(px((self.size.y - tip.y).max(CARD_MARGIN))),
            false => panel.top(px((tip.y - PIN).max(CARD_MARGIN))),
        }
    }

    fn reply_count(comment: &Element, locale: Locale) -> Option<String> {
        (!comment.replies.is_empty())
            .then(|| locale.format("wb_reply_count", "count", &comment.replies.len()))
    }

    /// 鼠标停在标记上时的预览。
    fn preview(&self, comment: &Element, pal: Palette, locale: Locale, cx: &Context<Self>) -> Div {
        let mut meta = vec![Self::when(&comment.date, locale).to_string()];
        meta.extend(Self::reply_count(comment, locale));
        if comment.resolved {
            meta.push(locale.text("wb_resolved").to_string());
        }
        self.beside(self.editor.camera.to_screen(comment.tip()), PREVIEW_WIDTH, cx)
            .px(px(12.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_sm().line_clamp(3).child(snippet(&comment.text)))
            .child(div().text_xs().text_color(pal.text_muted).child(meta.join(" · ")))
    }

    /// 输入框和发送按钮。
    fn composer(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let t = |key| locale.text(key);
        let dark = theme::is_dark(cx);
        let edge = match (self.comments.input_focused, dark) {
            (true, false) => 0xa7b1beff,
            (true, true) => 0xffffff52,
            (false, false) => 0xe2e8f0ff,
            (false, true) => 0xffffff1f,
        };
        // 不用输入框自带的外观：它聚焦时有一圈蓝色光圈
        let field = div()
            .flex_1()
            .min_w_0()
            .px(px(4.))
            .py(px(2.))
            .rounded(px(8.))
            .bg(rgb(if dark { 0x2b2b2b } else { 0xffffff }))
            .border_1()
            .border_color(rgba(edge))
            .child(text_field::textarea(&self.comment_input).appearance(false));
        let empty = self.comment_input.read(cx).value().trim().is_empty();
        let editing = self.comments.editing.is_some();
        let send = Button::new("wb-comment-send")
            .primary()
            .small()
            .icon(Icon::default().path(if editing { "icons/check.svg" } else { "icons/arrow-up.svg" }))
            .tooltip(if editing { t("wb_save") } else { t("wb_send") })
            .disabled(empty)
            .on_click(cx.listener(|this, _, window, cx| this.submit_comment(window, cx)));
        v_flex()
            .gap(px(6.))
            .when(editing, |composer| {
                composer.child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .text_xs()
                        .text_color(pal.accent)
                        .child(Icon::default().path("icons/pencil.svg").size(px(12.)))
                        .child(t("wb_comment_editing")),
                )
            })
            .child(h_flex().gap(px(8.)).items_end().child(field).child(send))
            .child(div().text_xs().text_color(pal.text_muted).child(t("wb_comment_hint")))
            .into_any_element()
    }

    /// 对话里的一条。index 是 0 时是评论本身。
    fn message(&self, index: usize, text: &str, date: &str, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let t = |key| locale.text(key);
        let editing = self.comments.editing == Some(index);
        let group = SharedString::from(format!("wb-comment-message-{index}"));
        let content = text.to_string();
        let edit = Self::mini_button(("wb-comment-edit", index), "icons/pencil.svg", t("wb_comment_edit"), cx, move |this, window, cx| {
            let locale = cx.global::<Shell>().locale;
            this.comments.editing = Some(index);
            this.comments.deleting = false;
            this.set_comment_input(&content, locale.text("wb_reply_placeholder"), window, cx);
        });
        // 评论本身从卡片顶上的按钮删，那会连回复一起删掉
        let delete = (index > 0).then(|| {
            Self::mini_button(("wb-comment-delete-reply", index), "icons/trash.svg", t("wb_delete"), cx, move |this, _, cx| {
                if let Some(id) = this.comments.open.clone() {
                    this.editor.delete_reply(&id, index);
                    this.comments.editing = None;
                    this.after(cx);
                }
            })
        });
        let actions = h_flex()
            .invisible()
            .group_hover(group.clone(), |style| style.visible())
            .child(edit)
            .children(delete);
        let lines = text.lines().map(|line| div().min_h(px(20.)).child(line.to_string()));
        v_flex()
            .group(group)
            .py(px(6.))
            .pl(px(10.))
            .border_l_2()
            .border_color(if editing { pal.accent } else { pal.border })
            .child(
                h_flex()
                    .h(px(24.))
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(pal.text_muted).child(Self::when(date, locale)))
                    .child(actions),
            )
            .child(v_flex().text_sm().children(lines))
            .into_any_element()
    }

    /// 打开的评论旁边的对话卡片。
    fn thread(&self, comment: &Element, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = |key| locale.text(key);
        let number = self.comment_number(&comment.id);
        let (resolved, id) = (comment.resolved, comment.id.clone());
        let (muted, soft) = (pal.text_muted, pal.hover_bg);
        let resolve = Self::mini_button(
            "wb-comment-resolve",
            if resolved { "icons/rotate-ccw.svg" } else { "icons/circle-check.svg" },
            if resolved { t("wb_reopen") } else { t("wb_resolve") },
            cx,
            move |this, window, cx| {
                this.editor.resolve_comment(&id, !resolved);
                this.after(cx);
                // 标为已解决就是看完了，卡片收起来
                if !resolved {
                    this.close_comments(window, cx);
                }
            },
        );
        let delete = Self::mini_button("wb-comment-delete", "icons/trash.svg", t("wb_delete_comment"), cx, |this, _, cx| {
            this.comments.deleting = !this.comments.deleting;
            cx.notify();
        })
        .selected(self.comments.deleting);
        let close = Self::mini_button("wb-comment-close", "icons/x.svg", t("wb_close"), cx, |this, window, cx| {
            this.comments.editing = None;
            this.close_comments(window, cx);
        });
        let header = h_flex()
            .gap(px(8.))
            .items_center()
            .child(Self::drop_shape(BADGE, Self::pin_color(comment)).child(Self::pin_label(comment, number, 11.)))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t("wb_comment")))
            .when(resolved, |header| {
                header.child(
                    div()
                        .px(px(6.))
                        .rounded(px(4.))
                        .bg(soft)
                        .text_xs()
                        .text_color(muted)
                        .child(t("wb_resolved")),
                )
            })
            .child(div().flex_1())
            .child(resolve)
            .child(delete)
            .child(close);
        let confirm = self.comments.deleting.then(|| {
            let doomed = comment.id.clone();
            h_flex()
                .gap(px(8.))
                .items_center()
                .p(px(8.))
                .rounded(px(6.))
                .bg(soft)
                .child(div().flex_1().text_xs().child(t("wb_delete_comment_hint")))
                .child(
                    Button::new("wb-comment-delete-no")
                        .ghost()
                        .small()
                        .label(t("cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.comments.deleting = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("wb-comment-delete-yes")
                        .danger()
                        .small()
                        .label(t("wb_delete"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.editor.delete_comment(&doomed);
                            this.comments.editing = None;
                            this.close_comments(window, cx);
                            this.after(cx);
                        })),
                )
        });
        let mut messages = vec![self.message(0, &comment.text, &comment.date, pal, locale, cx)];
        for (index, reply) in comment.replies.iter().enumerate() {
            messages.push(self.message(index + 1, &reply.text, &reply.date, pal, locale, cx));
        }
        self.beside(self.editor.camera.to_screen(comment.tip()), CARD_WIDTH, cx)
            .id("wb-comment-thread")
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(header)
            .children(confirm)
            .child(
                v_flex()
                    .id("wb-comment-messages")
                    .max_h(px(THREAD_HEIGHT))
                    .overflow_y_scroll()
                    .gap(px(6.))
                    .children(messages),
            )
            .child(div().h(px(1.)).bg(pal.border))
            .child(self.composer(pal, locale, cx))
    }

    /// 新评论：先在点的位置放一个虚的标记，旁边是输入框。
    fn draft(&self, point: Vec2, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> (Div, Stateful<Div>) {
        let t = |key| locale.text(key);
        let tip = self.editor.camera.to_screen(point);
        let ghost = Self::drop_shape(PIN, to_hsla(COMMENT_COLOR))
            .absolute()
            .left(px(tip.x))
            .top(px(tip.y - PIN))
            .border(px(PIN_RING))
            .border_color(white())
            .shadow_md()
            .child(Icon::default().path("icons/plus.svg").size(px(14.)).text_color(white()));
        let close = Self::mini_button("wb-comment-draft-close", "icons/x.svg", t("wb_close"), cx, |this, window, cx| {
            this.close_comments(window, cx)
        });
        let card = self
            .beside(tip, CARD_WIDTH, cx)
            .id("wb-comment-draft")
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t("wb_comment_new")))
                    .child(close),
            )
            .child(self.composer(pal, locale, cx));
        (ghost, card)
    }

    /// 画布上面的评论层：标记、预览、对话卡片、新评论的输入框。
    pub(super) fn render_comment_layer(
        &mut self,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let comments = &self.comments;
        let shown: Vec<(usize, Element)> = self
            .editor
            .comments()
            .enumerate()
            .filter(|(_, comment)| {
                !comment.resolved
                    || comments.show_resolved
                    || comments.open.as_deref() == Some(comment.id.as_str())
            })
            .map(|(index, comment)| (index + 1, comment.clone()))
            .collect();
        let mut layer = Vec::new();
        for (number, comment) in &shown {
            let tip = self.editor.camera.to_screen(comment.tip());
            let inside = tip.x > -PIN_OVERSCAN
                && tip.y > -PIN_OVERSCAN
                && tip.x < self.size.x + PIN_OVERSCAN
                && tip.y < self.size.y + PIN_OVERSCAN;
            if inside {
                layer.push(self.pin(*number, comment, pal, cx));
            }
        }
        self.render_comment_cards(&mut layer, pal, locale, window, cx);
        // 评论工具选着、还没点的时候，提示一下怎么用
        let hint = self.editor.tool == Tool::Create(Kind::Comment) && !self.comments.busy();
        let presence = motion::overlay_presence("wb-comment-hint-presence", hint, window, cx);
        if presence.visible() {
            let hint = theme::floating_panel(cx)
                .px(px(12.))
                .py(px(4.))
                .text_xs()
                .text_color(pal.text_muted)
                .child(locale.text("wb_comment_tool_hint"));
            layer.push(
                div()
                    .absolute()
                    .top(px(PANEL_TOP))
                    .left_0()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(presence.apply(hint, PopoverDirection::Down(6.)))
                    .into_any_element(),
            );
        }
        layer
    }

    /// 标记旁边的预览和卡片，从标记那一侧弹出来，关掉时收回去。
    fn render_comment_cards(
        &mut self,
        layer: &mut Vec<AnyElement>,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slide = PopoverDirection::Up(6.);
        let comments = &mut self.comments;
        let dragging = comments.drag.as_ref().is_some_and(|drag| drag.moved);

        let hovered = comments.hover.clone().filter(|_| !comments.busy() && !dragging);
        let shown = hovered.is_some();
        if shown && comments.preview != hovered {
            comments.preview = hovered;
            comments.preview_epoch += 1;
        }
        let presence = motion::overlay_presence_epoch("wb-comment-preview-presence", shown, comments.preview_epoch, window, cx);
        if !presence.visible() {
            self.comments.preview = None;
        }
        if let Some(comment) = self.comments.preview.as_deref().and_then(|id| self.editor.element(id)) {
            layer.push(presence.apply(self.preview(comment, pal, locale, cx), slide));
        }

        let comments = &mut self.comments;
        let card = match (&comments.open, comments.draft) {
            _ if dragging => None,
            (Some(id), _) => Some(Card::Thread(id.clone())),
            (None, Some(point)) => Some(Card::Draft(point)),
            (None, None) => None,
        };
        let shown = card.is_some();
        if shown && comments.card != card {
            comments.card = card;
            comments.card_epoch += 1;
        }
        let presence = motion::overlay_presence_epoch("wb-comment-card-presence", shown, comments.card_epoch, window, cx);
        if !presence.visible() {
            self.comments.card = None;
        }
        match &self.comments.card {
            Some(Card::Thread(id)) => {
                if let Some(comment) = self.editor.element(id) {
                    let card = Self::shielded(self.thread(comment, pal, locale, cx), presence.open);
                    layer.push(presence.apply(card, slide));
                }
            }
            Some(Card::Draft(point)) => {
                let (ghost, card) = self.draft(*point, pal, locale, cx);
                layer.push(ghost.opacity(presence.opacity()).into_any_element());
                layer.push(presence.apply(Self::shielded(card, presence.open), slide));
            }
            None => {}
        }
    }

    /// 右上角的按钮：开关评论列表，上面写着还有几条没处理。
    pub(super) fn render_comment_button(&self, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let pending = self.editor.comments().filter(|comment| !comment.resolved).count();
        let button = Button::new("wb-comment-list")
            .ghost()
            .icon(Icon::default().path("icons/messages-square.svg"))
            .tooltip(locale.text("wb_comments"))
            .selected(self.comments.list)
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                let open = !this.comments.list;
                this.show_comment_list(open, cx);
            }));
        let badge = (pending > 0).then(|| {
            div()
                .absolute()
                .top(px(-5.))
                .right(px(-5.))
                .min_w(px(18.))
                .h(px(18.))
                .px(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(to_hsla(COMMENT_COLOR))
                .text_color(white())
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(pending.to_string())
        });
        theme::floating_panel(cx)
            .occlude()
            .absolute()
            .top(px(12.))
            .right(px(12.))
            .p(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().relative().child(button).children(badge))
            .into_any_element()
    }

    /// 开关评论列表。
    fn show_comment_list(&mut self, open: bool, cx: &mut Context<Self>) {
        self.comments.list = open;
        cx.notify();
    }

    /// 右边的评论列表。
    pub(super) fn render_comment_list(
        &self,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("wb-comment-list-presence", self.comments.list, window, cx);
        if !presence.visible() {
            return None;
        }
        let t = |key| locale.text(key);
        let (muted, hover, accent) = (pal.text_muted, pal.hover_bg, pal.accent);
        let dark = theme::is_dark(cx);
        let all: Vec<(usize, Element)> = self
            .editor
            .comments()
            .enumerate()
            .map(|(index, comment)| (index + 1, comment.clone()))
            .collect();
        let done = all.iter().filter(|(_, comment)| comment.resolved).count();
        let show_resolved = self.comments.show_resolved;
        let rows: Vec<AnyElement> = all
            .iter()
            .filter(|(_, comment)| show_resolved || !comment.resolved)
            // 新的在上面
            .rev()
            .map(|(number, comment)| {
                let open = self.comments.open.as_deref() == Some(comment.id.as_str());
                let id = comment.id.clone();
                let mut meta = vec![Self::when(&comment.date, locale).to_string()];
                meta.extend(Self::reply_count(comment, locale));
                h_flex()
                    .id(("wb-comment-row", *number))
                    .gap(px(10.))
                    .items_start()
                    .p(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .map(|row| match open {
                        true => row.bg(accent.opacity(if dark { 0.3 } else { 0.12 })),
                        false => row.hover(move |style| style.bg(hover)),
                    })
                    .child(
                        Self::drop_shape(BADGE, Self::pin_color(comment))
                            .mt(px(2.))
                            .child(Self::pin_label(comment, *number, 11.)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_sm()
                                    .line_clamp(2)
                                    .when(comment.resolved, |text| text.text_color(muted))
                                    .child(snippet(&comment.text)),
                            )
                            .child(div().text_xs().text_color(muted).child(meta.join(" · "))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.show_comment(&id, window, cx)))
                    .into_any_element()
            })
            .collect();
        let toggle = (done > 0).then(|| {
            div()
                .id("wb-comment-show-resolved")
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_xs()
                .map(|chip| match show_resolved {
                    true => chip.bg(accent.opacity(if dark { 0.3 } else { 0.14 })).text_color(accent),
                    false => chip.bg(hover).text_color(muted),
                })
                .child(locale.format("wb_show_resolved", "count", &done))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.comments.show_resolved = !this.comments.show_resolved;
                    cx.notify();
                }))
        });
        let close = Self::mini_button("wb-comment-list-close", "icons/x.svg", t("wb_close"), cx, |this, _, cx| {
            this.show_comment_list(false, cx)
        });
        let body = match rows.is_empty() {
            true => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .px(px(16.))
                .child(
                    div()
                        .size(px(48.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(to_hsla(COMMENT_COLOR).opacity(0.14))
                        .child(
                            Icon::default()
                                .path("icons/message-square.svg")
                                .size(px(22.))
                                .text_color(to_hsla(COMMENT_COLOR)),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if all.is_empty() { t("wb_no_comments") } else { t("wb_all_resolved") }),
                )
                .child(div().text_xs().text_center().text_color(muted).child(t("wb_no_comments_hint")))
                .into_any_element(),
            false => v_flex()
                .id("wb-comment-rows")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap(px(2.))
                .children(rows)
                .into_any_element(),
        };
        let panel = theme::floating_panel(cx)
                .id("wb-comment-list-panel")
                .absolute()
                .top(px(PANEL_TOP))
                .bottom(px(12.))
                .right(px(12.))
                .w(px(LIST_WIDTH))
                .p(px(8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    h_flex()
                        .pl(px(6.))
                        .gap(px(8.))
                        .items_center()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t("wb_comments")))
                        .child(div().text_xs().text_color(muted).child((all.len() - done).to_string()))
                        .child(div().flex_1())
                        .children(toggle)
                        .child(close),
                )
                .child(body);
        // 从右边滑进来，关上时滑出去
        Some(presence.apply(Self::shielded(panel, presence.open), PopoverDirection::Left(16.)))
    }
}
