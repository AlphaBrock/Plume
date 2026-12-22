//! 统一的自绘菜单：右键菜单和各处下拉按钮都用它，外观照 `/` 斜杠菜单
//! （浮动面板 12px 圆角，列表 8px 内边距，行 8×7 内边距、6px 圆角，13px 字，16px 彩色图标，
//! 分组标题 11.5px 灰字，子菜单在所在行右侧展开）。
//!
//! 菜单项在打开时按当时的状态生成（比如有没有选中文字），点外面、按 Esc、滚动编辑区或切走窗口都会关。
//! 焦点不挪到菜单上，方向键和回车在根节点捕获处理，和斜杠菜单一样。

use gpui_kit::{Div, SharedString};

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::{
    Action, Anchor, AnyElement, App, Bounds, Context, Entity, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, Keystroke, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, ScrollHandle,
    StatefulInteractiveElement, Styled, Subscription, Window, anchored, deferred, div, point, px,
};
use gpui_kit::base::{DeferredPopover, GlobalState, POPUP_PRIORITY};
use gpui_kit::component::{ActiveTheme, ElementExt, Icon, Sizable, h_flex, v_flex};
use gpui_kit::component::input::{self, InputState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;

use crate::ui::motion;
use crate::ui::text_field::{self, TextMenuRequest};
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, OverlayKind};

/// 输入框的菜单要盖住它所在的弹窗和组件浮层
const TEXT_MENU_PRIORITY: usize = POPUP_PRIORITY + 1;

pub(in crate::workspace) type MenuAction = Rc<dyn Fn(&mut MarkdownWorkspace, &mut Window, &mut Context<MarkdownWorkspace>)>;

#[derive(Clone, Copy)]
pub(in crate::workspace) struct MenuIcon {
    path: &'static str,
    color: Option<Hsla>,
}

#[derive(Clone)]
pub(in crate::workspace) enum MenuEntry {
    Item {
        icon: Option<MenuIcon>,
        label: SharedString,
        danger: bool,
        disabled: bool,
        checked: bool,
        /// 右侧的快捷键提示
        hint: Option<SharedString>,
        action: MenuAction,
    },
    Submenu {
        icon: Option<MenuIcon>,
        label: SharedString,
        entries: Rc<Vec<MenuEntry>>,
    },
    Label(SharedString),
    Separator,
}

impl MenuEntry {
    pub(in crate::workspace) fn item(
        label: impl Into<SharedString>,
        action: impl Fn(&mut MarkdownWorkspace, &mut Window, &mut Context<MarkdownWorkspace>) + 'static,
    ) -> Self {
        Self::Item {
            icon: None,
            label: label.into(),
            danger: false,
            disabled: false,
            checked: false,
            hint: None,
            action: Rc::new(action),
        }
    }

    pub(in crate::workspace) fn submenu(label: impl Into<SharedString>, entries: Vec<MenuEntry>) -> Self {
        Self::Submenu {
            icon: None,
            label: label.into(),
            entries: Rc::new(entries),
        }
    }

    pub(in crate::workspace) fn label(text: impl Into<SharedString>) -> Self {
        Self::Label(text.into())
    }

    pub(in crate::workspace) fn separator() -> Self {
        Self::Separator
    }

    /// 图标；`color` 为 `None` 时用弱化的文字色。
    pub(in crate::workspace) fn icon(mut self, path: &'static str, color: Option<Hsla>) -> Self {
        let new = Some(MenuIcon { path, color });
        match &mut self {
            Self::Item { icon, .. } | Self::Submenu { icon, .. } => *icon = new,
            _ => {}
        }
        self
    }

    pub(in crate::workspace) fn danger(mut self) -> Self {
        if let Self::Item { danger, .. } = &mut self {
            *danger = true;
        }
        self
    }

    pub(in crate::workspace) fn disabled(mut self, value: bool) -> Self {
        if let Self::Item { disabled, .. } = &mut self {
            *disabled = value;
        }
        self
    }

    pub(in crate::workspace) fn checked(mut self, value: bool) -> Self {
        if let Self::Item { checked, .. } = &mut self {
            *checked = value;
        }
        self
    }

    /// 右侧显示快捷键，写法同 `Keystroke::parse`，比如 `"ctrl-shift-v"`
    pub(in crate::workspace) fn shortcut(self, spec: &'static str) -> Self {
        match Keystroke::parse(spec) {
            Ok(key) => self.hint(Kbd::format(&key)),
            Err(_) => self,
        }
    }

    /// 右侧显示一段提示文字（快捷键不是单个按键时用，比如 Ctrl+点击）
    pub(in crate::workspace) fn hint(mut self, text: impl Into<SharedString>) -> Self {
        if let Self::Item { hint, .. } = &mut self {
            *hint = Some(text.into());
        }
        self
    }

    /// 键盘能停在上面的项（可点的菜单项和子菜单）
    fn is_actionable(&self) -> bool {
        match self {
            Self::Item { disabled, .. } => !disabled,
            Self::Submenu { .. } => true,
            _ => false,
        }
    }

    fn has_icon(&self) -> bool {
        matches!(self, Self::Item { icon: Some(_), .. } | Self::Submenu { icon: Some(_), .. })
    }
}

/// 一个打开着的菜单
pub(in crate::workspace) struct AppMenuState {
    /// 打开它的位置（同一个下拉按钮再点一次就是关）
    key: u64,
    anchor: Point<Pixels>,
    corner: Anchor,
    entries: Rc<Vec<MenuEntry>>,
    min_w: Pixels,
    /// 键盘或鼠标停留的主列表项
    selected: Option<usize>,
    open_sub: Option<usize>,
    sub_selected: Option<usize>,
    /// 方向键正在子菜单里移动
    in_sub: bool,
    epoch: usize,
    scroll: ScrollHandle,
    sub_scroll: ScrollHandle,
    /// 输入框的菜单才有
    text_menu: Option<TextMenuHold>,
}

/// 输入框的菜单开着时要一直占着的东西。输入框可能在弹窗或浮层里，焦点不在工作区内：
/// 按键要提前截下来，外层浮层也不能因为点了菜单就当成点到外面而关掉。
struct TextMenuHold {
    _keys: Subscription,
    _popover: DeferredPopover,
}

impl AppMenuState {
    /// 展开第 `ix` 项的子菜单（`None` 为收起）；换了一个就从头显示
    fn set_open_sub(&mut self, ix: Option<usize>) {
        if self.open_sub != ix {
            self.open_sub = ix;
            self.sub_scroll = ScrollHandle::new();
        }
    }

    /// 键盘选中的项滚进可见范围
    fn reveal_selected(&self) {
        let (handle, ix) = if self.in_sub {
            (&self.sub_scroll, self.sub_selected)
        } else {
            (&self.scroll, self.selected)
        };
        if let Some(ix) = ix {
            handle.scroll_to_item(ix);
        }
    }
}

/// 菜单位置的唯一键：按标签和编号（比如块 id）算一个哈希
pub(in crate::workspace) fn menu_key(tag: &str, n: u64) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tag.bytes().chain(n.to_le_bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// 菜单渲染时需要记下的几处边界：下拉按钮、子菜单所在行、子菜单面板
#[derive(Default)]
pub(in crate::workspace) struct MenuGeometry {
    triggers: HashMap<u64, Bounds<Pixels>>,
    sub_rows: HashMap<usize, Bounds<Pixels>>,
    pub(in crate::workspace) sub_panel: Option<Bounds<Pixels>>,
    /// 主菜单面板
    panel: Option<Bounds<Pixels>>,
}

impl MarkdownWorkspace {
    /// 包住一个下拉按钮，记下它的位置，菜单就挂在它下面。
    pub(in crate::workspace) fn menu_trigger(&self, key: u64, trigger: impl IntoElement) -> Div {
        let geometry = self.menu_geometry.clone();
        div()
            .on_prepaint(move |bounds, _, _| {
                geometry.borrow_mut().triggers.insert(key, bounds);
            })
            .child(trigger)
    }

    /// 右键菜单：在鼠标位置打开。
    pub(in crate::workspace) fn open_context_menu(
        &mut self,
        key: u64,
        position: Point<Pixels>,
        entries: Vec<MenuEntry>,
        cx: &mut Context<Self>,
    ) {
        self.show_app_menu(key, position, Anchor::TopLeft, px(196.), entries, cx);
    }

    /// 输入框的右键菜单。源码编辑器多出「粘贴为纯文本」和「切换到预览」
    pub(in crate::workspace) fn open_text_menu(&mut self, request: TextMenuRequest, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let TextMenuRequest { focus, position, can_copy, can_edit } = request;
        let is_source = focus == self.source_editor.focus_handle(cx);
        // 动作会经过根节点的监听，等这次更新结束再派发
        let send = |label: &'static str, action: fn() -> Box<dyn Action>| {
            let focus = focus.clone();
            MenuEntry::item(label, move |_, window, cx| {
                window.focus(&focus, cx);
                let focus = focus.clone();
                window.defer(cx, move |window, cx| focus.dispatch_action(&*action(), window, cx));
            })
        };
        let paste = if is_source {
            let paste = send(locale.text("ctx_paste"), || Box::new(input::Paste));
            MenuEntry::item(locale.text("ctx_paste"), move |this, window, cx| {
                if this.paste_media_into_source(window, cx) {
                    return;
                }
                if let MenuEntry::Item { action, .. } = &paste {
                    action(this, window, cx);
                }
            })
        } else {
            send(locale.text("ctx_paste"), || Box::new(input::Paste))
        };
        let mut entries = vec![
            send(locale.text("ctx_cut"), || Box::new(input::Cut))
                .icon("icons/scissors.svg", None)
                .shortcut("ctrl-x")
                .disabled(!can_copy || !can_edit),
            send(locale.text("ctx_copy"), || Box::new(input::Copy)).icon("icons/copy.svg", None).shortcut("ctrl-c").disabled(!can_copy),
            paste.icon("icons/clipboard-paste.svg", None).shortcut("ctrl-v").disabled(!can_edit),
        ];
        if is_source {
            entries.push(
                MenuEntry::item(locale.text("ctx_paste_plain"), |this, window, cx| this.paste_plain_text(window, cx))
                    .icon("icons/clipboard-paste.svg", None)
                    .shortcut("ctrl-shift-v")
                    .disabled(!can_edit),
            );
        }
        entries.extend([
            MenuEntry::separator(),
            send(locale.text("ctx_select_all"), || Box::new(input::SelectAll)).icon("icons/scan-text.svg", None).shortcut("ctrl-a"),
        ]);
        if is_source {
            entries.extend([
                MenuEntry::separator(),
                MenuEntry::item(locale.text("ctx_switch_preview"), |this, window, cx| {
                    this.set_mode(EditorViewMode::Wysiwyg, window, cx);
                })
                .icon("icons/eye.svg", None)
                .shortcut("ctrl-/"),
            ]);
        }

        // 表情搜索框的菜单不能把选择器自己关掉
        let emoji_picker = self.overlay.emoji_picker.take();
        self.open_context_menu(menu_key("text-field", 0), position, entries, cx);
        self.overlay.emoji_picker = emoji_picker;

        let weak = cx.entity().downgrade();
        let host = window.window_handle().window_id();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != host {
                return;
            }
            let handled = weak.update(cx, |this, cx| {
                this.text_menu_open() && this.handle_app_menu_key(&event.keystroke.key, window, cx)
            });
            if handled.unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        if let Some(menu) = self.app_menu.as_mut() {
            menu.text_menu =
                Some(TextMenuHold { _keys: keys, _popover: GlobalState::register_deferred_popover(cx) });
        }
    }

    fn text_menu_open(&self) -> bool {
        self.app_menu.as_ref().is_some_and(|menu| menu.text_menu.is_some())
    }

    /// 鼠标正按在输入框的菜单上：对菜单所属的浮层来说这不算点到外面
    pub(in crate::workspace) fn pressing_text_menu(&self, window: &Window) -> bool {
        let panel = self.menu_geometry.borrow().panel;
        self.text_menu_open() && panel.is_some_and(|b| b.contains(&window.mouse_position()))
    }

    /// 下拉按钮：在按钮下方打开；菜单开着时再点就是关。
    /// `corner` 为 `TopRight` 时菜单右边和按钮右边对齐（按钮靠窗口右侧时用）。
    pub(in crate::workspace) fn toggle_trigger_menu(
        &mut self,
        key: u64,
        corner: Anchor,
        entries: Vec<MenuEntry>,
        cx: &mut Context<Self>,
    ) {
        if self.app_menu.as_ref().is_some_and(|m| m.key == key) {
            self.close_app_menu(cx);
            return;
        }
        // 同一次点击已经因为“点了外面”把它关了：这次是想关掉
        if self.just_dismissed(OverlayKind::Menu(key)) {
            return;
        }
        let Some(bounds) = self.menu_geometry.borrow().triggers.get(&key).copied() else {
            return;
        };
        let anchor = match corner {
            Anchor::TopRight => point(bounds.right(), bounds.bottom() + px(4.)),
            _ => point(bounds.left(), bounds.bottom() + px(4.)),
        };
        self.show_app_menu(key, anchor, corner, px(176.), entries, cx);
    }

    fn show_app_menu(
        &mut self,
        key: u64,
        anchor: Point<Pixels>,
        corner: Anchor,
        min_w: Pixels,
        entries: Vec<MenuEntry>,
        cx: &mut Context<Self>,
    ) {
        // 菜单和其它自绘浮层同时只开一个
        self.overlay.slash_menu = None;
        self.overlay.fence_menu = None;
        self.overlay.block_menu = None;
        self.overlay.emoji_picker = None;
        self.app_menu_epoch = self.app_menu_epoch.wrapping_add(1);
        self.exiting_app_menu = None;
        self.menu_geometry.borrow_mut().sub_rows.clear();
        self.app_menu = Some(AppMenuState {
            key,
            anchor,
            corner,
            entries: Rc::new(entries),
            min_w,
            selected: None,
            open_sub: None,
            sub_selected: None,
            in_sub: false,
            epoch: self.app_menu_epoch,
            scroll: ScrollHandle::new(),
            sub_scroll: ScrollHandle::new(),
            text_menu: None,
        });
        cx.notify();
    }

    pub(in crate::workspace) fn app_menu_key(&self) -> Option<u64> {
        self.app_menu.as_ref().map(|m| m.key)
    }

    pub(in crate::workspace) fn close_app_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(mut prev) = self.app_menu.take() {
            prev.text_menu = None;
            self.exiting_app_menu = Some(prev);
            let mut geometry = self.menu_geometry.borrow_mut();
            geometry.sub_panel = None;
            geometry.panel = None;
            drop(geometry);
            cx.notify();
        }
    }

    /// 点了菜单项：先关菜单，再执行（执行时可能会打开弹窗或别的浮层）。
    fn run_menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        self.close_app_menu(cx);
        action(self, window, cx);
        cx.notify();
    }

    /// 菜单开着时在根节点先处理方向键、回车和 Esc；处理了返回 true。
    pub(in crate::workspace) fn handle_app_menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.app_menu.as_mut() else {
            return false;
        };
        let sub_entries = menu.open_sub.and_then(|ix| match menu.entries.get(ix) {
            Some(MenuEntry::Submenu { entries, .. }) => Some(entries.clone()),
            _ => None,
        });
        let step = |entries: &[MenuEntry], from: Option<usize>, down: bool| -> Option<usize> {
            let actionable: Vec<usize> = (0..entries.len()).filter(|&i| entries[i].is_actionable()).collect();
            if actionable.is_empty() {
                return None;
            }
            let pos = from.and_then(|f| actionable.iter().position(|&i| i == f));
            Some(match (pos, down) {
                (None, true) => actionable[0],
                (None, false) => actionable[actionable.len() - 1],
                (Some(p), true) => actionable[(p + 1) % actionable.len()],
                (Some(p), false) => actionable[(p + actionable.len() - 1) % actionable.len()],
            })
        };
        match key {
            "escape" => {
                if menu.in_sub {
                    menu.in_sub = false;
                    menu.set_open_sub(None);
                    menu.sub_selected = None;
                    cx.notify();
                } else {
                    self.close_app_menu(cx);
                }
            }
            "down" | "up" => {
                let down = key == "down";
                if menu.in_sub {
                    if let Some(entries) = &sub_entries {
                        menu.sub_selected = step(entries, menu.sub_selected, down);
                    }
                } else {
                    menu.selected = step(&menu.entries, menu.selected, down);
                    menu.set_open_sub(None);
                }
                menu.reveal_selected();
                cx.notify();
            }
            "right" => {
                if !menu.in_sub
                    && let Some(ix) = menu.selected
                    && let Some(MenuEntry::Submenu { entries, .. }) = menu.entries.get(ix)
                {
                    let first = step(entries, None, true);
                    menu.set_open_sub(Some(ix));
                    menu.in_sub = true;
                    menu.sub_selected = first;
                    cx.notify();
                }
            }
            "left" => {
                if menu.in_sub {
                    menu.in_sub = false;
                    menu.sub_selected = None;
                    cx.notify();
                }
            }
            "enter" => {
                let target = if menu.in_sub {
                    sub_entries.as_ref().and_then(|e| menu.sub_selected.and_then(|i| e.get(i).cloned()))
                } else {
                    menu.selected.and_then(|i| menu.entries.get(i).cloned())
                };
                match target {
                    Some(MenuEntry::Item { action, disabled: false, .. }) => {
                        self.run_menu_action(action, window, cx);
                    }
                    Some(MenuEntry::Submenu { entries, .. }) => {
                        let first = step(&entries, None, true);
                        menu.set_open_sub(menu.selected);
                        menu.in_sub = true;
                        menu.sub_selected = first;
                        cx.notify();
                    }
                    _ => {}
                }
            }
            // 打开菜单的键按住不放会连发，菜单已经开着就不理会
            "menu" | "f10" => {}
            // 其它按键：关掉菜单，按键照常交给编辑区
            _ => {
                self.close_app_menu(cx);
                return false;
            }
        }
        true
    }

    /// 在根节点渲染打开着（或正在退场淡出）的菜单（主列表 + 子菜单）。
    pub(in crate::workspace) fn render_app_menu(&mut self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let is_open = self.app_menu.is_some();
        let active_epoch = self
            .app_menu
            .as_ref()
            .or(self.exiting_app_menu.as_ref())
            .map_or(0, |m| m.epoch as u64);
        let presence = motion::overlay_presence_with(
            "app-menu-presence",
            is_open,
            active_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        if !presence.visible() {
            self.exiting_app_menu = None;
            return None;
        }
        let menu = self.app_menu.as_ref().or(self.exiting_app_menu.as_ref())?;
        let viewport = window.viewport_size();
        let max_h = (viewport.height - px(24.)).max(px(120.));
        let key = menu.key;

        let main_list = self.render_menu_list(
            menu.entries.clone(),
            menu.selected,
            menu.open_sub,
            false,
            menu.min_w,
            max_h,
            &menu.scroll,
            pal,
            cx,
        );
        let geometry = self.menu_geometry.clone();
        let panel_bounds = self.menu_geometry.clone();
        let main_dir = match menu.corner {
            Anchor::BottomLeft | Anchor::BottomRight => motion::PopoverDirection::Up(6.0),
            _ => motion::PopoverDirection::Down(6.0),
        };
        let main_panel = presence.apply(
            theme::floating_panel(cx)
                .overflow_hidden()
                .when(presence.open, |d| {
                    d.occlude()
                        .on_prepaint(move |bounds, _, _| panel_bounds.borrow_mut().panel = Some(bounds))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        // 点在主菜单和子菜单以外的地方才关
                        .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            let in_sub = geometry.borrow().sub_panel.is_some_and(|b| b.contains(&ev.position));
                            if !in_sub {
                                this.dismiss_on_outside(OverlayKind::Menu(key), window, cx);
                            }
                        }))
                })
                .child(main_list),
            main_dir,
        );
        let main = deferred(
            anchored()
                .position(menu.anchor)
                .anchor(menu.corner)
                .snap_to_window_with_margin(px(8.))
                .child(main_panel),
        )
        .with_priority(if menu.key == menu_key("text-field", 0) { TEXT_MENU_PRIORITY } else { 4 });

        let sub_entries = menu.open_sub.and_then(|ix| match menu.entries.get(ix) {
            Some(MenuEntry::Submenu { entries, .. }) => Some((ix, entries.clone())),
            _ => None,
        });
        let sub = sub_entries.and_then(|(ix, entries)| {
            let row = self.menu_geometry.borrow().sub_rows.get(&ix).copied()?;
            let sub_w = self
                .menu_geometry
                .borrow()
                .sub_panel
                .map_or(px(200.), |b| b.size.width);
            // 右边放不下就放到左边，同时自动翻转水平推入方向
            let (pos, corner, sub_dir) = if row.right() + px(14.) + sub_w > viewport.width {
                (
                    point(row.left() - px(14.), row.top() - px(9.)),
                    Anchor::TopRight,
                    motion::PopoverDirection::Left(10.0),
                )
            } else {
                (
                    point(row.right() + px(14.), row.top() - px(9.)),
                    Anchor::TopLeft,
                    motion::PopoverDirection::Right(10.0),
                )
            };
            let list = self.render_menu_list(entries, menu.sub_selected, None, true, px(168.), max_h, &menu.sub_scroll, pal, cx);
            let geometry = self.menu_geometry.clone();
            let panel = theme::floating_panel(cx)
                .overflow_hidden()
                .when(presence.open, |d| {
                    d.occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_prepaint(move |bounds, _, _| geometry.borrow_mut().sub_panel = Some(bounds))
                })
                .when(!presence.open, |d| d.opacity(presence.opacity()))
                .child(list);
            Some(
                deferred(
                    anchored()
                        .position(pos)
                        .anchor(corner)
                        .snap_to_window_with_margin(px(8.))
                        .child(motion::animate_menu_dir(panel, ("app-submenu-anim", ix), sub_dir)),
                )
                .with_priority(5),
            )
        });
        if sub.is_none() || !presence.open {
            self.menu_geometry.borrow_mut().sub_panel = None;
        }

        Some(div().child(main).children(sub).into_any_element())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_menu_list(
        &self,
        entries: Rc<Vec<MenuEntry>>,
        selected: Option<usize>,
        open_sub: Option<usize>,
        is_sub: bool,
        min_w: Pixels,
        max_h: Pixels,
        scroll: &ScrollHandle,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let danger_c = cx.theme().danger;
        let reserve_icon = entries.iter().any(MenuEntry::has_icon);
        // 既有快捷键又有打勾项时给勾留出一列，快捷键才能对齐
        let reserve_check = entries.iter().any(|e| matches!(e, MenuEntry::Item { checked: true, .. }))
            && entries.iter().any(|e| matches!(e, MenuEntry::Item { hint: Some(_), .. }));
        // 每一项是滚动区的直接子元素，`scroll_to_item` 按项的下标滚动
        let mut list = v_flex()
            .id(if is_sub { "app-submenu-list" } else { "app-menu-list" })
            .track_scroll(scroll)
            .overflow_y_scroll()
            .min_w(min_w)
            .max_w(px(320.))
            .max_h(max_h)
            .p(px(8.))
            .gap(px(2.));
        for (ix, entry) in entries.iter().enumerate() {
            match entry {
                MenuEntry::Label(text) => {
                    list = list.child(
                        div()
                            .flex_none()
                            .px(px(4.))
                            .pt(px(if ix == 0 { 0. } else { 6. }))
                            .pb(px(4.))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_dimmed)
                            .child(text.clone()),
                    );
                }
                MenuEntry::Separator => {
                    list = list.child(div().flex_none().h(px(1.)).mx(px(4.)).my(px(4.)).bg(pal.subtle_border));
                }
                MenuEntry::Item { icon, label, danger, disabled, checked, hint, action } => {
                    let (danger, disabled, checked) = (*danger, *disabled, *checked);
                    let text_color = if disabled {
                        pal.text_dimmed
                    } else if danger {
                        danger_c
                    } else {
                        pal.text
                    };
                    let icon_color = |c: Option<Hsla>| {
                        if disabled {
                            pal.text_dimmed
                        } else if danger {
                            danger_c
                        } else {
                            c.unwrap_or(pal.text_muted)
                        }
                    };
                    let action = action.clone();
                    let is_sel = selected == Some(ix);
                    list = list.child(
                        h_flex()
                            .id(("app-menu-row", ix + if is_sub { 10_000 } else { 0 }))
                            .flex_none()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(7.))
                            .rounded(px(6.))
                            .text_size(px(13.))
                            .text_color(text_color)
                            .when(is_sel && !disabled, |d| d.bg(pal.muted_surface))
                            .when(!disabled, |d| {
                                d.cursor_pointer()
                                    .hover(move |s| s.bg(pal.hover_bg))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.run_menu_action(action.clone(), window, cx);
                                    }))
                            })
                            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                                if !*hovering {
                                    return;
                                }
                                if let Some(m) = &mut this.app_menu {
                                    let changed = if is_sub {
                                        m.sub_selected != Some(ix)
                                    } else {
                                        m.selected != Some(ix) || m.open_sub.is_some() || m.in_sub
                                    };
                                    if !changed {
                                        return;
                                    }
                                    if is_sub {
                                        m.sub_selected = Some(ix);
                                    } else {
                                        m.selected = Some(ix);
                                        m.set_open_sub(None);
                                        m.in_sub = false;
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .min_w_0()
                                    .when(reserve_icon, |d| {
                                        d.child(match icon {
                                            Some(icon) => Icon::default()
                                                .path(icon.path)
                                                .size(px(16.))
                                                .flex_shrink_0()
                                                .text_color(icon_color(icon.color))
                                                .into_any_element(),
                                            None => div().size(px(16.)).flex_shrink_0().into_any_element(),
                                        })
                                    })
                                    .child(div().truncate().child(label.clone())),
                            )
                            .when(hint.is_some() || checked || reserve_check, |d| {
                                d.child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(8.))
                                        .when_some(hint.clone(), |d, hint| {
                                            d.child(
                                                div()
                                                    .pl(px(12.))
                                                    .text_size(px(11.5))
                                                    .text_color(pal.text_dimmed)
                                                    .child(hint),
                                            )
                                        })
                                        .when(checked, |d| {
                                            d.child(Icon::default().path("icons/check.svg").size(px(14.)).text_color(pal.accent))
                                        })
                                        .when(!checked && reserve_check, |d| d.child(div().size(px(14.)))),
                                )
                            }),
                    );
                }
                MenuEntry::Submenu { icon, label, .. } => {
                    let is_open = open_sub == Some(ix);
                    let is_sel = selected == Some(ix);
                    let geometry = self.menu_geometry.clone();
                    list = list.child(
                        h_flex()
                            .id(("app-menu-sub", ix))
                            .flex_none()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(7.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(pal.text)
                            .when(is_open || is_sel, |d| d.bg(pal.muted_surface))
                            .hover(move |s| s.bg(pal.hover_bg))
                            .on_prepaint(move |bounds, _, _| {
                                geometry.borrow_mut().sub_rows.insert(ix, bounds);
                            })
                            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                                if *hovering
                                    && let Some(m) = &mut this.app_menu
                                    && m.open_sub != Some(ix)
                                {
                                    m.set_open_sub(Some(ix));
                                    m.selected = Some(ix);
                                    m.in_sub = false;
                                    m.sub_selected = None;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(m) = &mut this.app_menu {
                                    m.set_open_sub(Some(ix));
                                    m.selected = Some(ix);
                                    cx.notify();
                                }
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .min_w_0()
                                    .when(reserve_icon, |d| {
                                        d.child(match icon {
                                            Some(icon) => Icon::default()
                                                .path(icon.path)
                                                .size(px(16.))
                                                .flex_shrink_0()
                                                .text_color(icon.color.unwrap_or(pal.text_muted))
                                                .into_any_element(),
                                            None => div().size(px(16.)).flex_shrink_0().into_any_element(),
                                        })
                                    })
                                    .child(div().truncate().child(label.clone())),
                            )
                            .child(
                                Icon::default()
                                    .path("icons/chevron-right.svg")
                                    .size(px(13.5))
                                    .flex_shrink_0()
                                    .text_color(pal.text_dimmed),
                            ),
                    );
                }
            }
        }
        div()
            .relative()
            .child(list)
            .vertical_scrollbar(scroll)
            .into_any_element()
    }
}

/// 所有编辑器浮动/行内工具条（格式栏、表格栏、选区条、图片属性条、链接条）共用的底板。
/// `inline = true` 时使用轻一档的 `card_shadow`，避免在文档流或格式栏裁剪区里阴影被切。
pub(in crate::workspace) fn floating_toolbar(cx: &App, inline: bool) -> Div {
    let mut panel = theme::floating_panel(cx)
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(4.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if inline {
        panel = panel.shadow(theme::card_shadow(cx));
    }
    panel
}

/// 工具栏内嵌输入框容器：与 `tool_cell` 保持完全一致的 30px 高度与 7px 圆角，内部复用 gpui-kit 原生 `Input`。
pub(in crate::workspace) fn toolbar_input_box(
    pal: Palette,
    input: &Entity<InputState>,
    prefix_icon: Option<&'static str>,
) -> Div {
    let mut field = text_field::input(input)
        .small()
        .appearance(false)
        .bordered(false)
        .cleanable(true);
    if let Some(path) = prefix_icon {
        field = field.prefix(
            Icon::default()
                .path(path)
                .size(px(14.))
                .text_color(pal.text_dimmed),
        );
    }
    h_flex()
        .h(px(30.))
        .items_center()
        .rounded(px(7.))
        .bg(pal.muted_surface)
        .border_1()
        .border_color(pal.subtle_border)
        .px(px(2.))
        .text_size(px(13.))
        // 输入框有自己的右键菜单，不再冒泡到编辑区打开另一份
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(div().flex_1().min_w_0().child(field))
}

/// 浮动工具栏（格式栏、表格栏、选区条、图片属性条、链接条）的按钮格子，和 / 菜单顶部的图标格同一套：
/// 圆角 7、图标 16px 弱化色，悬停 `hover_bg`，选中时 `muted_surface` 底 + 细描边。
pub(in crate::workspace) fn tool_cell(
    id: impl Into<gpui_kit::ElementId>,
    pal: Palette,
    active: bool,
) -> gpui_kit::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .h(px(30.))
        .min_w(px(32.))
        .px(px(7.))
        .rounded(px(7.))
        .border_1()
        .text_size(px(13.))
        .cursor_pointer()
        .when(active, |d| d.bg(pal.muted_surface).border_color(pal.border).text_color(pal.text))
        .when(!active, |d| d.border_color(gpui_kit::transparent_black()).text_color(pal.text_muted))
        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
}

/// 工具栏纯图标按钮（32×30，16px 图标 + 悬停提示），供所有浮动工具条复用。
pub(in crate::workspace) fn tool_icon_btn(
    id: impl Into<gpui_kit::ElementId>,
    pal: Palette,
    active: bool,
    icon: &'static str,
    tip: &'static str,
) -> gpui_kit::Stateful<Div> {
    tool_tip(tool_cell(id, pal, active).w(px(32.)).px_0().child(tool_icon(icon)), tip)
}

/// 工具栏格子里的 16px 图标（颜色跟随格子的文字色）。
pub(in crate::workspace) fn tool_icon(path: &'static str) -> Icon {
    Icon::default().path(path).size(px(16.)).flex_shrink_0()
}

/// 工具栏格子的悬停提示。
pub(in crate::workspace) fn tool_tip(cell: gpui_kit::Stateful<Div>, tip: &'static str) -> gpui_kit::Stateful<Div> {
    cell.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
}

/// 工具栏分组之间的竖线（委托给 `gpui-kit` 原生 `Separator::vertical()`）。
pub(in crate::workspace) fn tool_divider(pal: Palette) -> gpui_kit::component::separator::Separator {
    gpui_kit::component::separator::Separator::vertical()
        .h(px(18.))
        .mx(px(4.))
        .color(pal.subtle_border)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint_of(entry: &MenuEntry) -> Option<&str> {
        match entry {
            MenuEntry::Item { hint, .. } => hint.as_ref().map(|h| h.as_ref()),
            _ => None,
        }
    }

    #[test]
    fn shortcut_is_shown_the_way_the_platform_writes_it() {
        let entry = MenuEntry::item("x", |_, _, _| {}).shortcut("ctrl-shift-v");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(hint_of(&entry), Some("Ctrl+Shift+V"));
        assert_eq!(hint_of(&MenuEntry::item("x", |_, _, _| {})), None);
    }

    #[test]
    fn another_submenu_starts_from_the_top() {
        let mut menu = AppMenuState {
            key: 0,
            anchor: Point::default(),
            corner: Anchor::TopLeft,
            entries: Rc::new(Vec::new()),
            min_w: px(0.),
            selected: None,
            open_sub: Some(1),
            sub_selected: None,
            in_sub: false,
            epoch: 0,
            scroll: ScrollHandle::new(),
            sub_scroll: ScrollHandle::new(),
            text_menu: None,
        };
        menu.sub_scroll.set_offset(point(px(0.), px(-40.)));
        menu.set_open_sub(Some(1));
        assert_eq!(menu.sub_scroll.offset().y, px(-40.));
        menu.set_open_sub(Some(2));
        assert_eq!(menu.sub_scroll.offset().y, px(0.));
    }
}
