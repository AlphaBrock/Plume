//! 应用里所有输入框的统一入口：右键时打开 Plume 自己的菜单，不用组件自带的英文原生菜单。
//!
//! 菜单由工作区画。这里只经 [`TextMenuHost`] 把「在哪个输入框、哪个位置点的」交出去，
//! 所以白板这类不认识工作区的模块也能直接用。

use std::rc::Rc;

use gpui_kit::component::input::{Editor, EditorState, Input, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{App, Div, Entity, FocusHandle, Focusable, Global, MouseButton, Pixels, Point, Window, div};

/// 在输入框里点了右键
pub struct TextMenuRequest {
    pub focus: FocusHandle,
    pub position: Point<Pixels>,
    /// 有选中的文字，而且允许复制出去
    pub can_copy: bool,
    pub can_edit: bool,
}

type OpenMenu = Rc<dyn Fn(TextMenuRequest, &mut Window, &mut App)>;

/// 负责画菜单的一方，窗口建好时登记
pub struct TextMenuHost(pub OpenMenu);

impl Global for TextMenuHost {}

/// 组件的右键回调拿不到位置，用鼠标当前的位置：回调紧跟在松开右键之后
macro_rules! open_menu {
    ($state:expr, $window:expr, $cx:expr) => {{
        let state = $state.read($cx);
        let caps = state.context_menu_capabilities();
        let request = TextMenuRequest {
            focus: state.focus_handle($cx),
            position: $window.mouse_position(),
            can_copy: caps.is_copyable(),
            can_edit: caps.is_editable(),
        };
        if let Some(open) = $cx.try_global::<TextMenuHost>().map(|host| host.0.clone()) {
            open(request, $window, $cx);
        }
    }};
}

/// 单行输入框
pub fn input(state: &Entity<InputState>) -> Input {
    let target = state.clone();
    // 交回空的原生菜单，系统那份就不会弹出来（下面两个一样）
    Input::new(state).context_menu(move |native, window, cx| {
        open_menu!(target, window, cx);
        native
    })
}

/// 多行输入框
pub fn textarea(state: &Entity<TextareaState>) -> Textarea {
    let target = state.clone();
    Textarea::new(state).context_menu(move |native, window, cx| {
        open_menu!(target, window, cx);
        native
    })
}

/// 源码编辑框
pub fn editor(state: &Entity<EditorState>) -> Editor {
    let target = state.clone();
    Editor::new(state).context_menu(move |native, window, cx| {
        open_menu!(target, window, cx);
        native
    })
}

/// 放在 `Popover` 里的单行输入框外面再包这一层：`Popover` 开着时组件不理会右键，由这里打开菜单。
pub fn popover_field(state: &Entity<InputState>, field: Input) -> Div {
    let target = state.clone();
    div()
        .on_mouse_up(MouseButton::Right, move |_, window, cx| {
            let target = target.clone();
            window.defer(cx, move |window, cx| open_menu!(target, window, cx));
        })
        .child(field)
}
