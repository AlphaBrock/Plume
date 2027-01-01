//! 评论：浮在画布上面的一层，不画进画布的位图。一个人用，所以是写给自己的待办，不是聊天。
//!
//! - 画布上每条评论是一个气泡标记，尖角指着被评论的地方，贴着图形的跟着图形走；大小不随缩放变，挨得太近的合成一个。
//! - 鼠标停在标记上，标记展开成预览；点一下打开卡片：看全文、点哪条改哪条、补充、标为已解决、换颜色、删除。
//! - 标记可以拖着换地方，拖到哪个图形上就贴住哪个。
//! - 右上角的按钮打开列表：每行前面的圆圈点一下就解决，点一行就把画面挪过去并打开它。
//! - 评论工具（C）下点画布，先出一个输入框，写了内容才真的留下评论。Shift+C 隐藏全部标记。

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::{Icon, Selectable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, Entity, FontWeight, Hsla, MouseButton, MouseDownEvent, PathBuilder,
    SharedString, Stateful, Window, canvas, div, point, prelude::*, px, relative, rgb, white,
};

use crate::Shell;
use crate::ui::i18n::Locale;
use crate::ui::motion::{self, PopoverDirection};
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::whiteboard::core::model::{COMMENT_COLOR, Color, Element, Kind, Rect, Vec2, vec2};
use crate::whiteboard::core::when;
use crate::whiteboard::interaction::editor::Tool;
use crate::whiteboard::platform;
use crate::whiteboard::render::Camera;

use super::WhiteboardSession;
use super::palette::STROKES;
use super::style_panel::{BOX, BOX_HOVER, Look, SELECTED, to_hsla};

const PANEL_TOP: f32 = 64.;
/// 标记的高度（屏幕像素，宽度随数字变，最少也这么宽）和尖角那一头的圆角
pub(super) const PIN: f32 = 28.;
const PIN_TIP: f32 = 4.;
const PIN_RING: f32 = 2.;
const CARD_WIDTH: f32 = 296.;
const DRAFT_WIDTH: f32 = 264.;
const CARD_GAP: f32 = 8.;
const CARD_MARGIN: f32 = 12.;
const CARD_RADIUS: f32 = 12.;
/// 卡片右上角两个按钮占的宽度，第一条的字让开它
const CARD_BUTTONS: f32 = 60.;
const PREVIEW_WIDTH: f32 = 250.;
/// 预览最高大约这么多，标记上面放不下时往下展开
const PREVIEW_HEIGHT: f32 = 76.;
const MENU_WIDTH: f32 = 176.;
pub(super) const LIST_WIDTH: f32 = 288.;
/// 卡片里各条内容那一段最高多少，再多就滚动
const THREAD_HEIGHT: f32 = 280.;
/// 输入框只有一行时的高度
const COMPOSER_HEIGHT: f32 = 36.;
/// 按下后挪开这么远才算拖动，不然是点击
const DRAG_START: f32 = 4.;
/// 处理完的评论、合在一起的标记的颜色
const RESOLVED_COLOR: u32 = 0x9aa1ac;
const CLUSTER_COLOR: u32 = 0x495057;
const DANGER: (u32, u32) = (0xe03131, 0xff8787);
/// 画面外面这么远以内的标记也画，露出半个的时候不会突然消失
const PIN_OVERSCAN: f32 = 48.;
/// 贴着的图形外面那圈线离图形多远、多粗
const HOST_PAD: f32 = 5.;
const HOST_LINE: f32 = 1.5;
/// 鼠标停这么久才展开预览，划过去的时候不会一路弹
const PREVIEW_DELAY: Duration = Duration::from_millis(150);
/// 点合在一起的标记时最多放大到多少。这样还分不开的，改成打开列表
const SPREAD_ZOOM: f32 = 2.;
/// 列表里写评论贴在哪个图形上时，图形的字最多取这么多个
const HOST_CHARS: usize = 10;

/// 评论能选的颜色，和样式面板的描边一致。
const COLORS: [Color; 4] = [COMMENT_COLOR, STROKES[1], STROKES[2], STROKES[3]];

struct PinDrag {
    id: String,
    /// 按下时鼠标的位置，和尖角相对鼠标的位置
    from: Vec2,
    offset: Vec2,
    moved: bool,
}

/// 标记旁边的卡片：打开的评论，或者写新评论的输入框（指着的位置）。
#[derive(Clone, PartialEq)]
enum Card {
    Thread(String),
    Draft(Vec2),
}

/// 输入框里的字会写到哪儿：新评论指着的位置，或者打开的评论和正在改写的第几条。
#[derive(Clone, PartialEq)]
pub(super) enum InputPlace {
    Draft(Vec2),
    Thread(String, Option<usize>),
}

#[derive(Default)]
pub(super) struct Comments {
    /// 打开着卡片的评论
    open: Option<String>,
    /// 正在写的新评论指着哪里（画布坐标）
    draft: Option<Vec2>,
    /// 鼠标停着的评论（标记上或者列表里），和停够了时间、展开了预览的
    hover: Option<String>,
    peek: Option<String>,
    hover_serial: u64,
    /// 新评论会贴在哪个图形上
    target: Option<String>,
    drag: Option<PinDrag>,
    /// 右边的评论列表开着，显示的是不是已解决的
    list: bool,
    list_done: bool,
    /// 标记都藏起来了。只管这一次，不存
    hidden: bool,
    /// 正在改写打开的评论里的第几条（0 是评论本身）
    editing: Option<usize>,
    /// 卡片的「更多」菜单开着
    menu: bool,
    /// 下一帧把焦点放进输入框、把输入框清空。有些事件里拿不到窗口，只能留到画的时候做
    focus_input: bool,
    clear_input: bool,
    /// 画着的卡片和预览。关掉以后留到退场画完；换了一张就换个序号，重新弹一次
    card: Option<Card>,
    card_epoch: u64,
    preview: Option<String>,
    preview_epoch: u64,
}

impl Comments {
    /// 有卡片开着：打开的评论或者新评论的输入框。
    pub(super) fn busy(&self) -> bool {
        self.open.is_some() || self.draft.is_some()
    }

    pub(super) fn input_place(&self) -> Option<InputPlace> {
        match self.draft {
            Some(point) => Some(InputPlace::Draft(point)),
            None => self.open.clone().map(|id| InputPlace::Thread(id, self.editing)),
        }
    }

    fn dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.moved)
    }
}

/// 把离得不到 reach 的点合在一起，返回每一堆里各个点的序号，头一个点是这一堆的位置。
fn clusters(points: &[Vec2], reach: f32) -> Vec<Vec<usize>> {
    let mut found: Vec<Vec<usize>> = Vec::new();
    for (index, point) in points.iter().enumerate() {
        match found.iter_mut().find(|cluster| (points[cluster[0]] - *point).length() < reach) {
            Some(cluster) => cluster.push(index),
            None => found.push(vec![index]),
        }
    }
    found
}

/// 缩放到多少，这些点（画布坐标）的标记才互不相叠。有两个点重合时是无穷大。
fn spread_zoom(points: &[Vec2]) -> f32 {
    let mut nearest = f32::MAX;
    for (index, a) in points.iter().enumerate() {
        for b in &points[index + 1..] {
            nearest = nearest.min((*a - *b).length());
        }
    }
    PIN * 1.1 / nearest
}

fn snippet(text: &str) -> SharedString {
    text.split_whitespace().collect::<Vec<_>>().join(" ").into()
}

/// 评论贴着的图形叫什么：便签「周五发布」。
fn host_name(host: &Element, locale: Locale) -> String {
    let t = |key| locale.text(key);
    let kind = match host.kind {
        Kind::Rectangle => t("wb_rectangle"),
        Kind::Diamond => t("wb_diamond"),
        Kind::Ellipse => t("wb_ellipse"),
        Kind::Line => t("wb_line"),
        Kind::Arrow => t("wb_arrow"),
        Kind::Draw => t("wb_draw"),
        Kind::Text => t("wb_text"),
        Kind::Frame => t("wb_frame"),
        Kind::Sticky => t("wb_sticky"),
        Kind::Image => t("wb_picture"),
        Kind::Comment => t("wb_comment"),
    };
    let text = snippet(&host.text);
    if text.is_empty() {
        return kind.to_string();
    }
    let mut short: String = text.chars().take(HOST_CHARS).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    locale.format("wb_named", "kind", &kind).replace("{text}", &short)
}

/// 评论的颜色：处理完的是灰的。
fn tint(comment: &Element) -> Hsla {
    match comment.resolved {
        true => rgb(RESOLVED_COLOR).into(),
        false => to_hsla(comment.style.background.unwrap_or(COMMENT_COLOR)),
    }
}

fn small(text: impl Into<SharedString>, pal: Palette) -> Div {
    div().text_size(px(11.)).line_height(px(16.)).text_color(pal.text_muted).child(text.into())
}

/// 标记里面：处理完的是勾，补充过的写一共几条，只有一句话的是两道短线。
fn pin_face(comment: &Element) -> AnyElement {
    if comment.resolved {
        return Icon::default().path("icons/check.svg").size(px(14.)).text_color(white()).into_any_element();
    }
    match comment.replies.len() {
        0 => lines().into_any_element(),
        more => (more + 1).to_string().into_any_element(),
    }
}

fn lines() -> Div {
    let line = |width: f32| div().w(px(width)).h(px(2.)).rounded(px(1.)).bg(white());
    v_flex().gap(px(3.)).child(line(11.)).child(line(7.))
}

/// 气泡形的标记，左下角是尖的，放在尖角指着的地方。
fn bubble(tip: Vec2, color: Hsla, ring: Hsla) -> Div {
    div()
        .absolute()
        .left(px(tip.x))
        .top(px(tip.y - PIN))
        .h(px(PIN))
        .min_w(px(PIN))
        .px(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(PIN / 2.))
        .rounded_bl(px(PIN_TIP))
        .border(px(PIN_RING))
        .border_color(ring)
        .bg(color)
        .shadow_md()
        .text_color(white())
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
}

impl WhiteboardSession {
    /// 换输入框里的字和提示，把焦点放进去。
    fn set_comment_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        let placeholder = match self.comments.draft {
            Some(_) => locale.text("wb_comment_placeholder"),
            None => locale.text("wb_reply_placeholder"),
        };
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
        let point = self.editor.camera.to_scene(position);
        self.comments.draft = Some(point);
        self.comments.target = self.editor.comment_host(point).map(|host| host.id.clone());
        self.set_comment_input("", window, cx);
        // 这次按下鼠标还会让画布拿走焦点，所以下一帧再把焦点放回输入框
        self.comments.focus_input = true;
        window.prevent_default();
        cx.notify();
    }

    fn open_comment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_comments(cx);
        self.comments.open = Some(id.to_string());
        self.hover_comment(None, cx);
        self.set_comment_input("", window, cx);
        cx.notify();
    }

    fn put_away(&mut self, cx: &mut Context<Self>) {
        let comments = &mut self.comments;
        (comments.open, comments.draft, comments.editing) = (None, None, None);
        comments.menu = false;
        comments.target = None;
        cx.notify();
    }

    /// 点到别处了：写了一半的新评论、补充和改动都存下，卡片收起来。和文字工具点别处就落笔是一个道理。
    pub(super) fn settle_comments(&mut self, cx: &mut Context<Self>) {
        if self.comments.busy() {
            self.send_comment(cx);
            self.put_away(cx);
        }
    }

    /// 按了 Esc：写到一半的不要了。开着菜单先收菜单，正在改写先退出改写，卡片还开着。
    pub(super) fn close_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.comments.menu) {
            cx.notify();
            return;
        }
        if self.comments.editing.take().is_some() {
            self.set_comment_input("", window, cx);
            cx.notify();
            return;
        }
        self.put_away(cx);
        window.focus(&self.focus, cx);
    }

    /// 把输入框里的内容存下：新评论、补充，或者改写的结果。返回有没有存下东西。
    fn send_comment(&mut self, cx: &mut Context<Self>) -> bool {
        let mut text = self.comment_input.read(cx).value().to_string();
        let spoken = self.take_unsent_voice();
        if !spoken.is_empty() {
            let at = self.comment_input.read(cx).cursor().min(text.len());
            let at = if text.is_char_boundary(at) { at } else { text.len() };
            text.insert_str(at, &spoken);
        }
        let now = platform::now();
        let comments = &mut self.comments;
        match (comments.draft, comments.open.clone(), comments.editing.take()) {
            // 改成空的也要交给编辑器：补充清空了就是删掉
            (None, Some(id), Some(index)) => {
                let kept = self.editor.element(&id).is_some_and(|comment| match index {
                    0 => comment.text == text.trim(),
                    _ => comment.replies.get(index - 1).is_none_or(|reply| reply.text == text.trim()),
                });
                if !kept {
                    self.editor.edit_comment(&id, index, &text);
                }
            }
            _ if text.trim().is_empty() => return false,
            (Some(point), _, _) => {
                self.comments.draft = None;
                self.comments.target = None;
                self.editor.add_comment(point, &text, &now);
            }
            (None, Some(id), None) => self.editor.reply_to_comment(&id, &text, &now),
            (None, None, _) => return false,
        }
        self.after(cx);
        true
    }

    /// 点了发送按钮，或者在输入框里按了 Enter。输入框的事件里拿不到窗口，清空和焦点留到下一帧。
    /// 新评论发出去以后卡片收起，工具还在，可以接着点下一处。
    fn submit_comment(&mut self, cx: &mut Context<Self>) {
        if self.send_comment(cx) {
            self.comments.clear_input = true;
            cx.notify();
        }
    }

    pub(super) fn comment_typed(&mut self, _: Entity<TextareaState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            // 发送按钮跟着有没有内容变
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { shift: false, .. } => self.submit_comment(cx),
            _ => {}
        }
    }

    /// 点了卡片里的一条：在原地改它。手上写了一半的先存下。
    fn edit_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.comments.editing == Some(index) {
            return;
        }
        let count = |this: &Self| this.opened().map_or(0, |comment| comment.replies.len());
        let before = count(self);
        self.send_comment(cx);
        // 刚才在改的那条清空了，后面的往前挪了一位
        let index = if count(self) < before && index > 0 { index - 1 } else { index };
        let Some(comment) = self.opened() else {
            return;
        };
        let text = match index {
            0 => comment.text.clone(),
            _ => comment.replies.get(index - 1).map_or(String::new(), |reply| reply.text.clone()),
        };
        self.comments.editing = Some(index);
        self.comments.menu = false;
        self.set_comment_input(&text, window, cx);
        cx.notify();
    }

    fn opened(&self) -> Option<&Element> {
        self.editor.element(self.comments.open.as_deref()?)
    }

    fn resolve(&mut self, id: &str, resolved: bool, cx: &mut Context<Self>) {
        // 标为已解决就是看完了，卡片收起来
        if self.comments.open.as_deref() == Some(id) {
            self.settle_comments(cx);
        }
        self.editor.resolve_comment(id, resolved);
        self.after(cx);
    }

    /// 每一帧开头：评论被撤销掉了就把它的卡片收起来，处理上一帧留下的焦点。
    pub(super) fn sync_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gone = |id: &Option<String>| id.as_ref().is_some_and(|id| self.editor.element(id).is_none());
        let (closed, left) = (gone(&self.comments.open), gone(&self.comments.hover));
        if closed {
            self.put_away(cx);
        }
        if left {
            (self.comments.hover, self.comments.peek) = (None, None);
        }
        if std::mem::take(&mut self.comments.clear_input) {
            if self.comments.busy() {
                self.set_comment_input("", window, cx);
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

    /// Shift+C 和列表上的眼睛：藏起全部标记，再来一次又显示。
    pub(super) fn toggle_comment_pins(&mut self, cx: &mut Context<Self>) {
        self.settle_comments(cx);
        self.comments.hidden = !self.comments.hidden;
        let notice = cx.global::<Shell>().locale.text("wb_comments_hidden");
        if !self.comments.hidden {
            self.dismiss_notice(notice);
        } else if self.editor.comments().next().is_some() {
            self.notify_user(notice, cx);
        }
        cx.notify();
    }

    // ---- 停在标记上 ----

    /// 鼠标停到了一条评论上（标记或者列表里的一行），或者离开了。停一会儿才展开预览。
    fn hover_comment(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let comments = &mut self.comments;
        if comments.hover == id {
            return;
        }
        comments.hover_serial += 1;
        comments.peek = None;
        comments.hover = id;
        cx.notify();
        if self.comments.hover.is_none() {
            return;
        }
        let serial = self.comments.hover_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.comments.hover_serial == serial {
                    this.comments.peek = this.comments.hover.clone();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn hovering(id: String, cx: &mut Context<Self>) -> impl Fn(&bool, &mut Window, &mut gpui_kit::App) + 'static {
        cx.listener(move |this, inside: &bool, _, cx| {
            // 离开的是别的标记时不清掉当前的
            if *inside {
                this.hover_comment(Some(id.clone()), cx);
            } else if this.comments.hover.as_ref() == Some(&id) {
                this.hover_comment(None, cx);
            }
        })
    }

    /// 评论工具选着、鼠标在画布上移动：找出点下去会贴在哪个图形上。
    pub(super) fn aim_comment(&mut self, position: Vec2, cx: &mut Context<Self>) {
        if self.comments.busy() {
            return;
        }
        let aiming = self.editor.tool == Tool::Create(Kind::Comment);
        let point = self.editor.camera.to_scene(position);
        let target = aiming.then(|| self.editor.comment_host(point).map(|host| host.id.clone())).flatten();
        if self.comments.target != target {
            self.comments.target = target;
            cx.notify();
        }
    }

    // ---- 拖动标记 ----

    fn pin_down(&mut self, id: &str, event: &MouseDownEvent) {
        let mouse = self.local(event.position);
        let Some(comment) = self.editor.element(id) else {
            return;
        };
        let tip = self.editor.camera.to_screen(self.editor.comment_tip(comment));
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
        self.hover_comment(None, cx);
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
            self.hover_comment(None, cx);
            self.comments.clear_input = true;
        }
        cx.notify();
        true
    }

    /// 从列表里点了一条：把它挪到画面中间偏左（右边是列表），再打开。
    fn show_comment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tip) = self.editor.element(id).map(|comment| self.editor.comment_tip(comment)) else {
            return;
        };
        let room = self.size.x - LIST_WIDTH - CARD_MARGIN;
        let shown = self.editor.camera.to_screen(tip);
        let visible = shown.x > CARD_MARGIN
            && shown.x < room - CARD_WIDTH
            && shown.y > PANEL_TOP + PIN
            && shown.y < self.size.y - PANEL_TOP;
        if !visible {
            self.glide_change(cx, |editor, viewport| {
                editor.bring_to(tip, vec2((room - CARD_WIDTH) * 0.5, viewport.y * 0.45));
            });
        }
        self.open_comment(id, window, cx);
    }

    /// 点了合在一起的标记：放大到刚好分开；挨得太近、放大也分不开的，到列表里看。
    fn spread_cluster(&mut self, points: &[Vec2], cx: &mut Context<Self>) {
        self.settle_comments(cx);
        let zoom = spread_zoom(points);
        let Some(area) = Rect::around(points.iter().copied()).filter(|_| zoom <= SPREAD_ZOOM) else {
            (self.comments.list, self.comments.list_done) = (true, false);
            cx.notify();
            return;
        };
        self.glide_change(cx, |editor, viewport| {
            editor.camera = Camera { scroll: viewport * (0.5 / zoom) - area.center(), zoom };
        });
    }

    // ---- 画布上的标记 ----

    fn when(stamp: &str, locale: Locale) -> String {
        let words = when::Words {
            just_now: locale.text("wb_just_now"),
            minutes_ago: locale.text("wb_minutes_ago"),
            today: locale.text("wb_today"),
            yesterday: locale.text("wb_yesterday"),
        };
        when::friendly(stamp, &platform::now(), &words)
    }

    /// 时间和补充了几条，前面可以加上贴在哪个图形上。
    fn details(&self, comment: &Element, with_host: bool, locale: Locale) -> String {
        let host = comment.on.as_ref().filter(|_| with_host).and_then(|on| self.editor.element(&on.id));
        let replies = comment.replies.len();
        let parts = [
            host.map(|host| host_name(host, locale)),
            Some(Self::when(&comment.date, locale)).filter(|when| !when.is_empty()),
            (replies > 0).then(|| locale.format("wb_reply_count", "count", &replies)),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    fn pin(&self, comment: &Element, tip: Vec2, look: Look, cx: &mut Context<Self>) -> AnyElement {
        let tip = self.editor.camera.to_screen(tip);
        let open = self.comments.open.as_deref() == Some(comment.id.as_str());
        let pressed = comment.id.clone();
        bubble(tip, tint(comment), if open { look.pal.accent } else { white() })
            .id(SharedString::from(format!("wb-comment-pin-{}", comment.id)))
            .occlude()
            .cursor_pointer()
            .child(pin_face(comment))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    this.pin_down(&pressed, event);
                }),
            )
            .on_hover(Self::hovering(comment.id.clone(), cx))
            .into_any_element()
    }

    /// 挨得太近的几条合成的标记，写着一共几条。
    fn cluster_pin(&self, points: Vec<Vec2>, index: usize, cx: &mut Context<Self>) -> AnyElement {
        bubble(self.editor.camera.to_screen(points[0]), rgb(CLUSTER_COLOR).into(), white())
            .id(("wb-comment-cluster", index))
            .occlude()
            .cursor_pointer()
            .child(points.len().to_string())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.spread_cluster(&points, cx);
            }))
            .into_any_element()
    }

    /// 现在要圈出来的图形：打开的、停着的、正在拖的评论贴着的，或者新评论会贴上的。
    fn outlined_host(&self) -> Option<&Element> {
        let comments = &self.comments;
        let dragged = comments.drag.as_ref().filter(|drag| drag.moved).map(|drag| &drag.id);
        let peeked = comments.peek.as_ref().filter(|_| comments.draft.is_none());
        let shown = dragged.or(comments.open.as_ref()).or(peeked);
        let host = match shown.and_then(|id| self.editor.element(id)) {
            Some(comment) => comment.on.as_ref().map(|on| &on.id),
            None => comments.target.as_ref(),
        };
        self.editor.element(host?)
    }

    fn host_outline(&self, color: Hsla) -> Option<AnyElement> {
        let host = self.outlined_host()?;
        let camera = self.editor.camera;
        let corners = host.bounds().expanded(HOST_PAD / camera.zoom).corners();
        let corners = corners.map(|corner| camera.to_screen(corner.rotated_around(host.center(), host.angle)));
        let outline = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let at = |corner: Vec2| bounds.origin + point(px(corner.x), px(corner.y));
                let mut path = PathBuilder::stroke(px(HOST_LINE));
                path.move_to(at(corners[0]));
                for corner in &corners[1..] {
                    path.line_to(at(*corner));
                }
                path.close();
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            },
        );
        Some(outline.absolute().top_0().left_0().size_full().into_any_element())
    }

    /// 画布上面的评论层：标记、预览、卡片、新评论的输入框。
    pub(super) fn render_comment_layer(
        &mut self,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let look = Look { pal, locale, dark: theme::is_dark(cx) };
        let comments = &self.comments;
        // 换了工具，之前瞄着的图形不再圈
        let aiming = self.editor.tool == Tool::Create(Kind::Comment);
        if !aiming && comments.draft.is_none() {
            self.comments.target = None;
        }
        let comments = &self.comments;
        let mut layer: Vec<AnyElement> = self.host_outline(pal.accent).into_iter().collect();

        let dragged = comments.drag.as_ref().map(|drag| drag.id.as_str());
        let alone = |comment: &Element| {
            let id = Some(comment.id.as_str());
            id == comments.open.as_deref() || id == dragged
        };
        // 藏起来以后，打开的那条还在；正拿着评论工具时也都看得见
        let hidden = comments.hidden && !aiming;
        let shown: Vec<&Element> =
            self.editor.comments().filter(|comment| alone(comment) || !(comment.resolved || hidden)).collect();
        let (single, together): (Vec<&Element>, Vec<&Element>) = shown.into_iter().partition(|comment| alone(comment));
        let tips = self.editor.comment_tips(&together);
        let camera = self.editor.camera;
        let inside = |tip: Vec2| {
            let tip = camera.to_screen(tip);
            let (w, h) = (self.size.x + PIN_OVERSCAN, self.size.y + PIN_OVERSCAN);
            tip.x > -PIN_OVERSCAN && tip.y > -PIN_OVERSCAN && tip.x < w && tip.y < h
        };
        for (index, members) in clusters(&tips, PIN / camera.zoom).into_iter().enumerate() {
            if !inside(tips[members[0]]) {
                continue;
            }
            layer.push(match members.as_slice() {
                [only] => self.pin(together[*only], tips[*only], look, cx),
                _ => self.cluster_pin(members.iter().map(|member| tips[*member]).collect(), index, cx),
            });
        }
        for comment in single {
            let tip = self.editor.comment_tip(comment);
            if inside(tip) {
                layer.push(self.pin(comment, tip, look, cx));
            }
        }
        self.render_comment_cards(&mut layer, look, window, cx);
        // 评论工具选着、还没点的时候，提示一下怎么用
        let hint = aiming && !self.comments.busy();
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
    fn render_comment_cards(&mut self, layer: &mut Vec<AnyElement>, look: Look, window: &mut Window, cx: &mut Context<Self>) {
        let slide = PopoverDirection::Up(4.);
        let dragging = self.comments.dragging();

        // 开着卡片、正在拖的时候不出预览；列表里停着的那条在画面外面时也不出
        let on_screen = |id: &String| {
            let tip = self.editor.element(id).map(|comment| self.editor.camera.to_screen(self.editor.comment_tip(comment)));
            tip.is_some_and(|tip| tip.x >= 0. && tip.y >= 0. && tip.x < self.size.x && tip.y < self.size.y)
        };
        let peeked = self.comments.peek.clone().filter(|id| !self.comments.busy() && !dragging && on_screen(id));
        let comments = &mut self.comments;
        let shown = peeked.is_some();
        if shown && comments.preview != peeked {
            comments.preview = peeked;
            comments.preview_epoch += 1;
        }
        let presence = motion::overlay_presence_epoch("wb-comment-preview-presence", shown, comments.preview_epoch, window, cx);
        if !presence.visible() {
            self.comments.preview = None;
        }
        if let Some(comment) = self.comments.preview.as_deref().and_then(|id| self.editor.element(id)) {
            layer.push(presence.apply(self.preview(comment, look, cx), slide));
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
                    let card = Self::shielded(self.thread(comment, look, cx), presence.open);
                    layer.push(presence.apply(card, slide));
                }
            }
            Some(Card::Draft(point)) => {
                let tip = self.editor.camera.to_screen(*point);
                let ghost = bubble(tip, to_hsla(COMMENT_COLOR), white()).child(lines());
                layer.push(ghost.opacity(presence.opacity()).into_any_element());
                let (card, _) = self.beside(tip, DRAFT_WIDTH, cx);
                let card = card.id("wb-comment-draft").p(px(5.)).child(self.composer(look, cx));
                layer.push(presence.apply(Self::shielded(card, presence.open), slide));
            }
            None => {}
        }
    }

    /// 贴着标记放一块面板：右边放得下就放右边，否则放左边；标记在下半边时面板往上长（返回的第二项）。
    fn beside(&self, tip: Vec2, width: f32, cx: &Context<Self>) -> (Div, bool) {
        let tip = vec2(tip.x.clamp(0., self.size.x), tip.y.clamp(PIN, self.size.y));
        let reserved = if self.comments.list { LIST_WIDTH + CARD_MARGIN } else { 0. };
        let right = tip.x + PIN + CARD_GAP;
        let left = match right + width + CARD_MARGIN <= self.size.x - reserved {
            true => right,
            false => (tip.x - CARD_GAP - width).max(CARD_MARGIN),
        };
        let panel = theme::floating_panel(cx).absolute().w(px(width)).left(px(left)).text_size(px(13.)).line_height(px(20.));
        let up = tip.y > self.size.y * 0.55;
        let panel = match up {
            true => panel.bottom(px((self.size.y - tip.y).max(CARD_MARGIN))),
            false => panel.top(px((tip.y - PIN).max(CARD_MARGIN))),
        };
        (panel, up)
    }

    /// 停在标记上时，标记原地展开成的预览：尖角还指着同一个地方。它不接鼠标，挡不住下面的标记。
    fn preview(&self, comment: &Element, look: Look, cx: &Context<Self>) -> Div {
        let tip = self.editor.camera.to_screen(self.editor.comment_tip(comment));
        let left = tip.x.min(self.size.x - PREVIEW_WIDTH - CARD_MARGIN).max(CARD_MARGIN);
        let down = tip.y - PREVIEW_HEIGHT < PANEL_TOP;
        let dot = div().flex_none().size(px(8.)).mt(px(6.)).rounded_full().bg(tint(comment));
        div()
            .absolute()
            .left(px(left))
            .map(|preview| match down {
                true => preview.top(px((tip.y - PIN).max(PANEL_TOP))),
                false => preview.bottom(px(self.size.y - tip.y)),
            })
            .w(px(PREVIEW_WIDTH))
            .flex()
            .child(
                theme::floating_panel(cx)
                    .rounded(px(CARD_RADIUS))
                    .map(|bubble| if down { bubble.rounded_tl(px(PIN_TIP)) } else { bubble.rounded_bl(px(PIN_TIP)) })
                    .max_w_full()
                    .flex()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(dot)
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_size(px(13.)).line_height(px(20.)).line_clamp(2).child(snippet(&comment.text)))
                            .child(small(self.details(comment, false, look.locale), look.pal)),
                    ),
            )
    }

    // ---- 卡片 ----

    /// 输入框。写了字才出现发送按钮。
    fn composer(&self, look: Look, cx: &mut Context<Self>) -> AnyElement {
        let editing = self.comments.editing;
        let empty = self.comment_input.read(cx).value().trim().is_empty();
        let send = (!empty).then(|| {
            Self::mini_button("wb-comment-send", "icons/corner-down-left.svg", look.text("wb_save"), cx, |this, _, cx| this.submit_comment(cx))
                .text_color(look.pal.accent)
        });
        // 改补充的时候可以把它删掉；评论本身在「更多」里删
        let delete = editing.filter(|index| *index > 0).map(|index| {
            Self::mini_button("wb-comment-delete-reply", "icons/trash.svg", look.text("wb_delete"), cx, move |this, _, cx| {
                if let Some(id) = this.comments.open.clone() {
                    this.comments.editing = None;
                    this.comments.clear_input = true;
                    this.editor.delete_reply(&id, index);
                    this.after(cx);
                }
            })
        });
        let boxed = self.comments.draft.is_none();
        let field = text_field::textarea(&self.comment_input).appearance(false).text_size(px(13.)).line_height(px(20.));
        // 原地改时字还在原来的位置，不左右跳：输入框自己带了 8 的内边距
        let inset = if editing.is_some() { -2. } else { 2. };
        h_flex()
            .min_h(px(COMPOSER_HEIGHT))
            .pr(px(4.))
            .gap(px(2.))
            .items_end()
            .rounded(px(8.))
            .when(boxed, |field| field.bg(look.pick(BOX)))
            // 不用输入框自带的外观：它聚焦时有一圈蓝色光圈
            .child(div().flex_1().min_w_0().ml(px(inset)).child(field))
            .children(delete.map(|button| div().pb(px(6.)).child(button)))
            .children(send.map(|button| div().pb(px(6.)).child(button)))
            .into_any_element()
    }

    /// 卡片里的一条，点一下就在原地改。index 是 0 时是评论本身。
    fn entry(&self, index: usize, text: &str, date: &str, look: Look, cx: &mut Context<Self>) -> AnyElement {
        // 头一条的右边是卡片的按钮
        let clear = if index == 0 { CARD_BUTTONS } else { 0. };
        if self.comments.editing == Some(index) {
            return div().pr(px(clear)).child(self.composer(look, cx)).into_any_element();
        }
        let hover = look.pick(BOX);
        let lines = text.lines().map(|line| div().min_h(px(20.)).child(line.to_string()));
        div()
            .pr(px(clear))
            .child(
                v_flex()
                    .id(("wb-comment-entry", index))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_text()
                    .hover(move |style| style.bg(hover))
                    .children(lines)
                    .child(small(Self::when(date, look.locale), look.pal))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.edit_entry(index, window, cx);
                    })),
            )
            .into_any_element()
    }

    /// 打开的评论旁边的卡片：直接从内容开始，右上角是解决和更多，最下面补充一句。
    fn thread(&self, comment: &Element, look: Look, cx: &mut Context<Self>) -> Stateful<Div> {
        let (resolved, id) = (comment.resolved, comment.id.clone());
        let (icon, tip) = match resolved {
            true => ("icons/rotate-ccw.svg", look.text("wb_reopen")),
            false => ("icons/circle-check.svg", look.text("wb_resolve")),
        };
        let resolve = Self::mini_button("wb-comment-resolve", icon, tip, cx, move |this, window, cx| {
            this.resolve(&id, !resolved, cx);
            window.focus(&this.focus, cx);
        });
        let more = Self::mini_button("wb-comment-more", "icons/ellipsis.svg", look.text("wb_more"), cx, |this, _, cx| {
            this.comments.menu = !this.comments.menu;
            cx.notify();
        })
        .selected(self.comments.menu);
        let mut entries = vec![self.entry(0, &comment.text, &comment.date, look, cx)];
        for (index, reply) in comment.replies.iter().enumerate() {
            entries.push(self.entry(index + 1, &reply.text, &reply.date, look, cx));
        }
        // 正在改某一条时输入框在那一条的位置，下面的留个样子，点它就去补充
        let add = match self.comments.editing {
            None => self.composer(look, cx),
            Some(_) => div()
                .id("wb-comment-add")
                .h(px(COMPOSER_HEIGHT))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(8.))
                .bg(look.pick(BOX))
                .text_color(look.pal.text_muted)
                .cursor_text()
                .child(look.text("wb_reply_placeholder"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.send_comment(cx);
                    this.set_comment_input("", window, cx);
                }))
                .into_any_element(),
        };
        let tip = self.editor.camera.to_screen(self.editor.comment_tip(comment));
        let (card, up) = self.beside(tip, CARD_WIDTH, cx);
        card.id("wb-comment-thread")
            .p(px(7.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                v_flex()
                    .id("wb-comment-entries")
                    .max_h(px(THREAD_HEIGHT))
                    .overflow_y_scroll()
                    .gap(px(2.))
                    .children(entries),
            )
            .child(add)
            .child(h_flex().absolute().top(px(7.)).right(px(7.)).gap(px(2.)).child(resolve).child(more))
            .when(self.comments.menu, |card| card.child(self.comment_menu(comment, up, look, cx)))
    }

    /// 卡片的「更多」：颜色、复制文字、删除。卡片靠着底部时往上弹。
    fn comment_menu(&self, comment: &Element, up: bool, look: Look, cx: &mut Context<Self>) -> Stateful<Div> {
        let current = comment.style.background.unwrap_or(COMMENT_COLOR);
        let swatches = COLORS.into_iter().enumerate().map(|(index, color)| {
            let id = comment.id.clone();
            let ring = if color == current { look.pal.accent } else { gpui_kit::transparent_black() };
            div()
                .id(("wb-comment-color", index))
                .p(px(2.))
                .rounded(px(9.))
                .border(px(1.5))
                .border_color(ring)
                .cursor_pointer()
                .child(div().size(px(20.)).rounded(px(6.)).bg(to_hsla(color)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.editor.color_comment(&id, color);
                    this.after(cx);
                }))
                .into_any_element()
        });
        let swatches = h_flex().px(px(4.)).py(px(4.)).gap(px(5.)).children(swatches.collect::<Vec<_>>());
        let hover = look.pick(BOX_HOVER);
        let row = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .h(px(30.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(7.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(label)
        };
        let copied = std::iter::once(&comment.text).chain(comment.replies.iter().map(|reply| &reply.text));
        let copied = copied.cloned().collect::<Vec<_>>().join("\n");
        let doomed = comment.id.clone();
        let menu = theme::floating_panel(cx)
            .id("wb-comment-menu")
            .absolute()
            .right(px(7.))
            .w(px(MENU_WIDTH))
            .p(px(5.))
            .flex()
            .flex_col()
            .child(swatches)
            .child(row("wb-comment-copy", look.text("wb_comment_copy")).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                this.comments.menu = false;
                cx.notify();
            })))
            .child(
                row("wb-comment-delete", look.text("wb_delete"))
                    .text_color(look.pick(DANGER))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.put_away(cx);
                        this.editor.delete_comment(&doomed);
                        window.focus(&this.focus, cx);
                        this.after(cx);
                    })),
            );
        let menu = if up { menu.bottom(relative(1.)).mb(px(6.)) } else { menu.top(px(36.)) };
        Self::shielded(menu, true)
    }

    // ---- 列表 ----

    /// 右上角的按钮：开关评论列表，旁边写着还有几条没处理。
    pub(super) fn render_comment_button(&self, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let pending = self.editor.comments().filter(|comment| !comment.resolved).count();
        let button = Button::new("wb-comment-list")
            .ghost()
            .icon(Icon::default().path("icons/message-square.svg"))
            .when(pending > 0, |button| button.label(pending.to_string()))
            .tooltip(locale.text("wb_comments"))
            .selected(self.comments.list)
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.comments.list = !this.comments.list;
                cx.notify();
            }));
        theme::floating_panel(cx)
            .occlude()
            .absolute()
            .top(px(12.))
            .right(px(12.))
            .p(px(4.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button)
            .into_any_element()
    }

    /// 列表里的一行：圆圈点一下就解决或重新打开，点别处就把画面挪过去打开它。
    fn list_row(&self, index: usize, comment: &Element, look: Look, cx: &mut Context<Self>) -> AnyElement {
        let id = Some(comment.id.as_str());
        let current = id == self.comments.open.as_deref() || id == self.comments.hover.as_deref();
        let (color, resolved) = (tint(comment), comment.resolved);
        let group = SharedString::from(format!("wb-comment-check-{index}"));
        let check = Icon::default().path("icons/check.svg").size(px(12.));
        let (toggled, shown) = (comment.id.clone(), comment.id.clone());
        let circle = div()
            .id(("wb-comment-check", index))
            .group(group.clone())
            .flex_none()
            .size(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_2()
            .border_color(color)
            .map(|circle| match resolved {
                true => circle.bg(color).child(check.text_color(white())),
                false => circle
                    .hover(move |style| style.bg(color.opacity(0.18)))
                    .child(div().invisible().group_hover(group, |style| style.visible()).child(check.text_color(color))),
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.resolve(&toggled, !resolved, cx);
            }));
        let ink = if resolved { look.pal.text_muted } else { look.pal.text };
        h_flex()
            .id(("wb-comment-row", index))
            .flex_none()
            .gap(px(10.))
            .items_start()
            .p(px(8.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(current, |row| row.bg(look.pick(BOX)))
            .child(circle)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_size(px(13.)).line_height(px(20.)).line_clamp(2).text_color(ink).child(snippet(&comment.text)))
                    .child(small(self.details(comment, true, look.locale), look.pal)),
            )
            .on_hover(Self::hovering(comment.id.clone(), cx))
            .on_click(cx.listener(move |this, _, window, cx| this.show_comment(&shown, window, cx)))
            .into_any_element()
    }

    fn list_tab(&self, done: bool, label: &'static str, count: usize, look: Look, cx: &mut Context<Self>) -> AnyElement {
        let current = self.comments.list_done == done;
        let hover = look.pick(BOX_HOVER);
        div()
            .id(("wb-comment-tab", done as usize))
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(px(13.))
            .map(|tab| match current {
                true => tab.bg(look.pick(SELECTED)).text_color(look.ink(true)).font_weight(FontWeight::SEMIBOLD),
                false => tab.text_color(look.pal.text_muted).hover(move |style| style.bg(hover)),
            })
            .child(format!("{label} {count}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.comments.list_done = done;
                cx.notify();
            }))
            .into_any_element()
    }

    /// 右边的评论列表，高度跟着内容走，放不下才滚动。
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
        let look = Look { pal, locale, dark: theme::is_dark(cx) };
        let (done, pending): (Vec<&Element>, Vec<&Element>) = self.editor.comments().partition(|comment| comment.resolved);
        let (hidden, showing_done) = (self.comments.hidden, self.comments.list_done);
        let eye = Self::mini_button(
            "wb-comment-hide",
            if hidden { "icons/eye-off.svg" } else { "icons/eye.svg" },
            format!("{} (Shift+C)", if hidden { look.text("wb_show_comments") } else { look.text("wb_hide_comments") }),
            cx,
            |this, _, cx| this.toggle_comment_pins(cx),
        )
        .selected(hidden);
        let header = h_flex()
            .flex_none()
            .gap(px(4.))
            .items_center()
            .child(self.list_tab(false, look.text("wb_pending"), pending.len(), look, cx))
            .child(self.list_tab(true, look.text("wb_resolved"), done.len(), look, cx))
            .child(div().flex_1())
            .child(eye);
        let nothing = match (showing_done, done.is_empty()) {
            (true, _) => look.text("wb_none_resolved"),
            (false, false) => look.text("wb_all_resolved"),
            (false, true) => look.text("wb_no_comments_hint"),
        };
        // 新的在上面
        let listed = if showing_done { done } else { pending };
        let rows: Vec<AnyElement> =
            listed.into_iter().rev().enumerate().map(|(index, comment)| self.list_row(index, comment, look, cx)).collect();
        let body = match rows.is_empty() {
            true => div()
                .px(px(16.))
                .py(px(18.))
                .text_center()
                .text_size(px(13.))
                .text_color(pal.text_muted)
                .child(nothing)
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
            .right(px(12.))
            .w(px(LIST_WIDTH))
            .max_h(px((self.size.y - PANEL_TOP - 12.).max(120.)))
            .p(px(7.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(header)
            .child(body);
        // 从右边滑进来，关上时滑出去
        Some(presence.apply(Self::shielded(panel, presence.open), PopoverDirection::Left(16.)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_pins_merge_and_zooming_in_takes_them_apart() {
        let points = [vec2(0., 0.), vec2(20., 0.), vec2(100., 0.), vec2(0., 27.)];
        assert_eq!(clusters(&points, PIN), [vec![0, 1, 3], vec![2]]);
        let together = [points[0], points[1], points[3]];
        let zoom = spread_zoom(&together);
        assert!(zoom > 1. && zoom < SPREAD_ZOOM);
        assert_eq!(clusters(&together, PIN / zoom).len(), 3);
        // 重合的放多大都分不开
        assert!(spread_zoom(&[points[0], points[0]]) > SPREAD_ZOOM);
    }

    #[test]
    fn hosts_are_named_by_kind_and_a_bit_of_their_text() {
        let mut host = Element::new(Kind::Sticky, "a".into(), 1, Default::default(), vec2(0., 0.));
        assert_eq!(host_name(&host, Locale::Chinese), "便签");
        host.text = "周五发布\n新的样式面板和评论".into();
        assert_eq!(host_name(&host, Locale::Chinese), "便签「周五发布 新的样式面…」");
    }
}
