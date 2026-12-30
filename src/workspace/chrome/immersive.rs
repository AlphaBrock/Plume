//! 沉浸式界面套件：进入后编辑区铺满整个窗口——侧栏、标签栏、格式栏、状态栏、快捷键抽屉都收起，
//! 顶栏浮在最上面、图标全部隐去，鼠标移到顶栏上才浮现；顶栏多出一个退出按钮（只有图标），Esc 也能退出。
//!
//! 只是会话状态，不写进偏好：重启后总是正常界面。侧栏、格式栏的开关偏好也不动，退出时按偏好还原。
//! 用法：专注模式（`Focus`）和演示模式（`Present`，放映状态在 `workspace::present`）。新的模式在 [`ImmersiveKind`]
//! 里加一项、在 [`ImmersiveKind::spec`] 给出配置，即可复用同一套外框收起、顶栏浮现、退出按钮与 Esc 处理。

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, px};
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants};

use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::top_bar::TOP_BAR_HEIGHT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ImmersiveKind {
    /// 专注模式：只留编辑区写作
    Focus,
    /// 演示模式：文档分页全屏放映（`workspace::present`）
    Present,
    /// 会议模式：双轨实时转写 + 左纪要右逐字稿独立页面（`workspace::meeting`）
    Meeting,
}

/// 一种沉浸模式的配置
#[derive(Clone, Copy)]
pub(in crate::workspace) struct ImmersiveSpec {
    /// 同时让窗口进入系统全屏（退出时还原）
    pub os_fullscreen: bool,
    /// 顶栏退出按钮的悬停提示与图标
    pub exit_tip: fn(Locale) -> &'static str,
    pub exit_icon: &'static str,
}

impl ImmersiveKind {
    pub(in crate::workspace) fn spec(self) -> ImmersiveSpec {
        match self {
            Self::Focus => ImmersiveSpec {
                os_fullscreen: false,
                exit_tip: |locale| locale.text("focus_mode_exit_tip"),
                exit_icon: "icons/minimize-2.svg",
            },
            Self::Present => ImmersiveSpec {
                os_fullscreen: true,
                exit_tip: |locale| locale.text("present_exit_tip"),
                exit_icon: "icons/x.svg",
            },
            Self::Meeting => ImmersiveSpec {
                os_fullscreen: false,
                exit_tip: |locale| locale.text("meeting_exit_tip"),
                exit_icon: "icons/x.svg",
            },
        }
    }
}

pub(in crate::workspace) struct Immersive {
    pub kind: ImmersiveKind,
    /// 窗口全屏是这里打开的：退出时还原
    entered_os_fullscreen: bool,
    /// 顶栏图标的显现程度：0 = 隐去，1 = 完全显示
    reveal: motion::Spring,
    /// 鼠标是否在顶栏上
    hovered: bool,
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn immersive_kind(&self) -> Option<ImmersiveKind> {
        self.immersive.as_ref().map(|i| i.kind)
    }

    /// 编辑区以外的外框（侧栏、标签栏、格式栏、状态栏、快捷键抽屉）是否收起
    pub(in crate::workspace) fn chrome_hidden(&self) -> bool {
        self.immersive.is_some()
    }

    /// 侧栏动画该停在的宽度（含间距）：按偏好开合，沉浸模式下收起
    pub(in crate::workspace) fn sidebar_outer_target(&self) -> f32 {
        if self.prefs.sidebar_open && !self.chrome_hidden() {
            self.prefs.sidebar_width.clamp(210.0, 420.0) + crate::ui::theme::GAP
        } else {
            0.0
        }
    }

    /// 格式栏动画该停在的高度：按偏好开合，沉浸模式下收起
    pub(in crate::workspace) fn format_bar_target(&self) -> f32 {
        if self.prefs.format_bar_open && !self.chrome_hidden() {
            crate::workspace::types::FORMAT_BAR_HEIGHT
        } else {
            0.0
        }
    }

    pub(in crate::workspace) fn toggle_immersive(&mut self, kind: ImmersiveKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.immersive_kind() == Some(kind) {
            self.exit_immersive(window, cx);
        } else {
            self.enter_immersive(kind, window, cx);
        }
    }

    /// 进入沉浸模式（只在打开着文档时可用）；已在另一种沉浸模式里就直接换过去
    pub(in crate::workspace) fn enter_immersive(&mut self, kind: ImmersiveKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_home || self.tabs.is_empty() {
            return;
        }
        if self.immersive.is_some() {
            self.exit_immersive(window, cx);
        }
        self.close_transient_overlays();
        if self.shortcuts_open {
            self.set_shortcuts_open(false, window, cx);
        }
        let mut entered_os_fullscreen = false;
        if kind.spec().os_fullscreen && !window.is_fullscreen() {
            window.toggle_fullscreen();
            entered_os_fullscreen = true;
        }
        // 一进来图标就隐去；从顶栏菜单进入、指针还停在顶栏上时保持显示
        let hovered = crate::platform::cursor_in_top_strip(window, TOP_BAR_HEIGHT);
        let reveal = motion::Spring::new(if hovered { 1.0 } else { 0.0 }, motion::SPRING_LEAVE);
        self.immersive = Some(Immersive { kind, entered_os_fullscreen, reveal, hovered });
        self.sidebar_tween.animate_to(self.sidebar_outer_target());
        self.format_bar_tween.animate_to(self.format_bar_target());
        self.focus_active_editor(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn exit_immersive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.immersive.take() else { return };
        if state.entered_os_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        if state.kind == ImmersiveKind::Present {
            self.end_presentation(window, cx);
        } else if state.kind == ImmersiveKind::Meeting {
            self.finish_meeting_mode(window, cx);
        }
        self.sidebar_tween.animate_to(self.sidebar_outer_target());
        self.format_bar_tween.animate_to(self.format_bar_target());
        cx.notify();
    }

    /// 每帧渲染前调用：离开文档（回主页、关掉最后一个标签）时自动退出；顶栏菜单开合时跟着浮现 / 隐去
    pub(in crate::workspace) fn sync_immersive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.immersive.is_none() {
            return;
        }
        if self.show_home || self.tabs.is_empty() {
            self.exit_immersive(window, cx);
            return;
        }
        // 指针从窗口边缘移出去时顶栏收不到鼠标移动，只有窗口级的「鼠标离开」（gpui 随之重绘一帧）。
        // 但 Windows 在客户区和标题栏之间切换时也会误发离开，所以这时直接问系统指针还在不在顶栏条里
        if !window.is_window_hovered() {
            let inside = crate::platform::cursor_in_top_strip(window, TOP_BAR_HEIGHT);
            if let Some(state) = self.immersive.as_mut() {
                state.hovered = inside;
            }
        }
        self.retarget_immersive_reveal(cx);
        if self.immersive.as_ref().is_some_and(|i| i.reveal.is_moving()) {
            window.request_animation_frame();
        }
    }

    /// 鼠标在窗口里移动（含标题栏这类非客户区）：指针是否落在顶栏那一条里
    pub(in crate::workspace) fn track_immersive_pointer(&mut self, y: gpui_kit::Pixels, cx: &mut Context<Self>) {
        if self.immersive.is_some() {
            self.set_immersive_top_hover(y < px(TOP_BAR_HEIGHT), cx);
        }
    }

    /// 顶栏的鼠标悬停变化
    pub(in crate::workspace) fn set_immersive_top_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        let Some(state) = self.immersive.as_mut() else { return };
        if state.hovered == hovered {
            return;
        }
        state.hovered = hovered;
        self.sync_immersive_reveal(cx);
    }

    /// 按悬停和顶栏菜单是否开着，让图标浮现或隐去
    fn sync_immersive_reveal(&mut self, cx: &mut Context<Self>) {
        if self.retarget_immersive_reveal(cx) {
            cx.notify();
        }
    }

    /// 改顶栏图标显现的目标值；返回是否变了
    fn retarget_immersive_reveal(&mut self, cx: &mut Context<Self>) -> bool {
        let menu_open = self.app_menu.is_some() || self.more_menu_open;
        let reduce = cx.reduce_motion();
        let Some(state) = self.immersive.as_mut() else { return false };
        let target = if state.hovered || menu_open { 1.0 } else { 0.0 };
        if (state.reveal.target() - target).abs() <= f32::EPSILON {
            return false;
        }
        if reduce {
            state.reveal.jump(target);
        } else if target > 0.5 {
            state.reveal.animate_to_with(target, motion::SPRING_POPOVER);
        } else {
            state.reveal.animate_to_with(target, motion::SPRING_LEAVE);
        }
        true
    }

    /// 顶栏图标此刻的不透明度：正常界面为 1
    pub(in crate::workspace) fn top_bar_reveal(&self) -> f32 {
        self.immersive.as_ref().map_or(1.0, |i| i.reveal.value().clamp(0.0, 1.0))
    }

    /// 顶栏上的退出按钮：和其他顶栏图标一样只有图标，文字放进悬停提示
    pub(in crate::workspace) fn render_immersive_exit_button(&self, pal: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let spec = self.immersive_kind()?.spec();
        let locale = Self::locale(cx);
        Some(
            Button::new("btn-immersive-exit")
                .ghost()
                .w(px(32.))
                .h(px(30.))
                .p_0()
                .tooltip((spec.exit_tip)(locale))
                .child(Icon::default().path(spec.exit_icon).size(px(17.5)).flex_shrink_0().text_color(pal.text))
                .on_click(cx.listener(|this, _, window, cx| this.exit_immersive(window, cx)))
                .into_any_element(),
        )
    }
}
