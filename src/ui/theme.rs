//! MicaAlt 毛玻璃 + 浮动面板主题系统：
//! - Windows 11 22H2+（build ≥ 22621）默认启用 `MicaAltBackdrop`，窗口底、标题栏、内容画布全透明，
//!   侧栏与主内容以半透明白色叠层 + 1px 高光描边浮于毛玻璃之上
//! - 旧系统或 `--no-glass` 自动降级为同一套布局的克制纯色主题
//! - 强调色固定 `#006CCA`；所有弹窗、输入框与下拉菜单使用不透明 `popover`/`background` 防止透字

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, Colorize, Theme, ThemeMode};
use gpui_kit::{
    App, BoxShadow, Div, Font, FontFallbacks, Hsla, div, font, point, prelude::*, px, rgb, rgba,
    transparent_black,
};

use crate::Shell;
use crate::platform;
use crate::ui::motion;

const HOVER_STEP: f32 = 0.08;
const ACTIVE_STEP: f32 = 0.14;
/// 强调色固定 `#006CCA`，不跟随系统强调色
const ACCENT: u32 = 0x006cca;
const SIDEBAR_ACTIVE_ALPHA: f32 = 0.10;

/// 纯色底色与实心编辑纸面色（编辑框不使用 MicaAlt，保持高对比度与清晰排版）
const LIGHT_CANVAS: u32 = 0xf4f5f7;
const DARK_CANVAS: u32 = 0x121315;
const LIGHT_BACKGROUND: u32 = 0xffffff;
const DARK_BACKGROUND: u32 = 0x191a1c;
const LIGHT_HOME_CANVAS: u32 = 0xf6f7f9;
const DARK_HOME_CANVAS: u32 = 0x191a1c;
const LIGHT_SIDEBAR: u32 = 0xf2f3f5;
const DARK_SIDEBAR: u32 = 0x1e1f22;
const LIGHT_BORDER: u32 = 0xe4e4e7;
const DARK_POPOVER: u32 = 0x25272b;
/// 输入框和描边按钮的边线。组件默认的 `#2f2f2f` 和弹窗底色几乎一样，按钮会看不出边框
const DARK_INPUT: u32 = 0x494b51;

/// 毛玻璃上的侧栏叠白色（只提亮底子、不盖壁纸色相），数值为 (浅色, 深色) 不透明度
const GLASS_BAR_ALPHA: (f32, f32) = (0.40, 0.03);

/// 浮动面板之间及到窗口边缘的间距、大面板圆角
pub const GAP: f32 = 10.;
pub const PANEL_RADIUS: f32 = 16.;
/// 代码块、行内代码和源码模式的等宽字体：内置打包的 JetBrains Mono NL（无连字版，`=>`、`!=` 原样显示）
pub const MONO_FONT: &str = "JetBrains Mono NL";

/// 打包进程序的 JetBrains Mono NL（SIL OFL 1.1，许可证见 assets/fonts/JetBrainsMono-OFL.txt）
const MONO_FONT_FILES: &[&[u8]] = &[
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-Regular.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-Italic.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-Medium.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMonoNL-MediumItalic.ttf"),
];

/// 启动时注册打包的等宽字体；失败时等宽文字回退到系统等宽字体（见 `mono_fallbacks`）
pub fn register_fonts(cx: &mut App) {
    let fonts = MONO_FONT_FILES.iter().map(|b| std::borrow::Cow::Borrowed(*b)).collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        eprintln!("register JetBrains Mono failed: {err}");
    }
}

/// 等宽字体的回退链：先系统等宽字体，中文再落到界面字体（不回落宋体）
pub fn mono_fallbacks() -> FontFallbacks {
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks::from_fonts(vec![
                platform::MONO_FONT.to_string(),
                platform::UI_FONT.to_string(),
                "Segoe UI Emoji".to_string(),
            ])
        })
        .clone()
}

/// 全局统一字体回退链：中文与界面文字始终落在 `platform::UI_FONT`，表情符号落在系统彩色 Emoji 字体。
/// 使用 `OnceLock` 缓存避免每帧渲染重复堆分配。
pub fn ui_fallbacks() -> FontFallbacks {
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks::from_fonts(vec![
                platform::UI_FONT.to_string(),
                "Segoe UI Emoji".to_string(),
            ])
        })
        .clone()
}

/// 全局统一正文与界面字体（避免不同系统/组件混用 Segoe UI、宋体或无回退字体）。
pub fn ui_font() -> Font {
    Font {
        fallbacks: Some(ui_fallbacks()),
        ..font(platform::UI_FONT)
    }
}

/// 等宽字体（中文回退到系统界面字体，代码块与源码模式的中文字体与正文完全统一，绝不回落宋体）。
pub fn mono_font() -> Font {
    Font {
        fallbacks: Some(mono_fallbacks()),
        ..font(MONO_FONT)
    }
}

pub fn is_dark(cx: &App) -> bool {
    cx.global::<Shell>().dark
}

pub fn is_glass(cx: &App) -> bool {
    cx.global::<Shell>().glass
}

fn white_alpha(alpha: f32) -> Hsla {
    Hsla::from(rgb(0xffffff)).opacity(alpha)
}

fn glass_tint(cx: &App, (light, dark): (f32, f32)) -> Hsla {
    white_alpha(if is_dark(cx) { dark } else { light })
}

/// 窗口底色：毛玻璃时透明露出系统 MicaAlt；纯色时为内容区浅灰 / 深灰。
pub fn window(cx: &App) -> Hsla {
    if is_glass(cx) {
        transparent_black()
    } else {
        rgb(if is_dark(cx) { DARK_CANVAS } else { LIGHT_CANVAS }).into()
    }
}

/// 侧栏等浮动面板底色（毛玻璃时白 α0.40 / α0.03）。
pub fn panel(cx: &App) -> Hsla {
    if is_glass(cx) {
        glass_tint(cx, GLASS_BAR_ALPHA)
    } else {
        cx.theme().sidebar
    }
}

/// 导航与列表选中项底色。
pub fn nav_selected(cx: &App) -> Hsla {
    if is_glass(cx) {
        white_alpha(if is_dark(cx) { 0.10 } else { 0.85 })
    } else {
        cx.theme().sidebar_accent
    }
}

fn shades(color: Hsla, dark: bool) -> (Hsla, Hsla) {
    if dark {
        (color.lighten(HOVER_STEP), color.lighten(ACTIVE_STEP))
    } else {
        (color.darken(HOVER_STEP), color.darken(ACTIVE_STEP))
    }
}

fn apply_accent(theme: &mut Theme, accent: Hsla, button: Hsla, dark: bool) {
    let white: Hsla = rgb(0xffffff).into();
    let (hover, active) = shades(accent, dark);
    theme.primary = accent;
    theme.tokens.primary = accent.into();
    theme.primary_hover = hover;
    theme.primary_active = active;
    theme.primary_foreground = if dark { rgb(0x0a0a0a).into() } else { white };
    let (hover, active) = shades(button, dark);
    theme.button_primary = button;
    theme.button_primary_hover = hover;
    theme.button_primary_active = active;
    theme.button_primary_foreground = white;
    theme.sidebar_primary = button;
    theme.sidebar_primary_foreground = white;
    theme.link = accent;
}

pub fn apply(cx: &mut App) {
    let Shell { dark, glass, .. } = *cx.global::<Shell>();
    let mode = if dark { ThemeMode::Dark } else { ThemeMode::Light };
    Theme::change(mode, None, cx);
    let button: Hsla = rgb(ACCENT).into();
    let accent: Hsla = if dark { button.lighten(0.3) } else { button };
    Theme::update(cx, |theme| {
        theme.font_family = platform::UI_FONT.into();
        theme.mono_font_family = MONO_FONT.into();
        theme.radius = px(8.);
        theme.radius_lg = px(12.);
        theme.ring = rgba(if dark { 0xffffff52 } else { 0xa7b1beff }).into();
        // 统一注入 Plume 灵动果冻感语义动效令牌：gpui-kit 内置 Switch / TabBar / Checkbox / Dialog 自动同步手感
        theme.motion.duration_fast = motion::FADE_FAST;
        theme.motion.duration_normal = Duration::from_millis(180);
        theme.motion.duration_slow = Duration::from_millis(260);
        theme.motion.distance_short = gpui_kit::rems(0.625);
        theme.motion.spring_control = motion::CONTROL_SPRING;
        theme.motion.spring_move = motion::MOVE_SPRING;
        // 不要输入框聚焦时外圈那层灰色光晕，聚焦只靠边框变色
        theme.focus_ring = false;
        apply_accent(theme, accent, button, dark);
        if dark {
            let background: Hsla = rgb(DARK_BACKGROUND).into();
            theme.background = background;
            theme.tokens.background = background.into();
            theme.table = background;
            theme.popover = rgb(DARK_POPOVER).into();
            theme.tokens.popover = theme.popover.into();
            theme.input = rgb(DARK_INPUT).into();
            theme.sidebar = rgb(DARK_SIDEBAR).into();
            // 分段控件与静音面：深色下给凹槽稍深的半透明底，让浮起卡片与原色板保持清晰层次
            let seg_track: Hsla = rgba(0x00000038).into();
            theme.tab_bar_segmented = seg_track;
            theme.tokens.tab_bar_segmented = seg_track.into();
            let muted: Hsla = rgba(0xffffff0f).into();
            theme.muted = muted;
            theme.tokens.muted = muted.into();
            theme.skeleton = rgba(0xffffff14).into();
            theme.secondary_hover = rgba(0xffffff16).into();
            // 开关：深色下默认滑块是黑的，叠在深底上看不清，改成白色滑块，
            // 关闭时的槽提亮一档，让白点在深色浮层上也有边界
            let thumb: Hsla = rgb(0xffffff).into();
            let track: Hsla = rgba(0xffffff2e).into();
            theme.switch_thumb = thumb;
            theme.tokens.switch_thumb = thumb.into();
            theme.switch = track;
            theme.tokens.switch = track.into();
        } else {
            let background: Hsla = rgb(LIGHT_BACKGROUND).into();
            theme.background = background;
            theme.tokens.background = background.into();
            theme.border = rgb(LIGHT_BORDER).into();
            theme.sidebar = rgb(LIGHT_SIDEBAR).into();
            let seg_track: Hsla = rgba(0x0f172a0d).into();
            theme.tab_bar_segmented = seg_track;
            theme.tokens.tab_bar_segmented = seg_track.into();
            let muted: Hsla = rgba(0x0f172a0a).into();
            theme.muted = muted;
            theme.tokens.muted = muted.into();
            theme.skeleton = rgb(0xf0f1f4).into();
            theme.secondary_hover = rgba(0x0f172a12).into();
        }
        theme.tab_bar = theme.sidebar;
        theme.tokens.tab_bar = theme.sidebar.into();
        theme.tab_active = theme.background;
        theme.tokens.tab_active = theme.background.into();
        theme.tab_active_foreground = theme.foreground;
        theme.tab_foreground = theme.muted_foreground;
        // 让源码模式行号槽与编辑器底色严丝合缝，定制清晰克制的当前行底色，并同步代码高亮调色板
        let editor_bg = theme.background;
        let mut hl = (*theme.highlight_theme).clone();
        hl.style.editor_background = Some(editor_bg);
        hl.style.editor_gutter_background = Some(editor_bg);
        hl.style.editor_active_line = Some(if dark {
            Hsla::from(rgb(0xffffff)).opacity(0.055)
        } else {
            Hsla::from(rgb(ACCENT)).opacity(0.055)
        });
        crate::markdown::highlight::apply_to_highlight_theme(&mut hl, dark);
        theme.highlight_theme = Arc::new(hl);

        theme.title_bar = theme.background;
        theme.title_bar_border = theme.border;
        theme.sidebar_border = theme.border;
        theme.sidebar_accent = accent.opacity(if dark { 0.18 } else { SIDEBAR_ACTIVE_ALPHA });
        theme.sidebar_accent_foreground = theme.foreground;
        if glass {
            theme.title_bar = transparent_black();
            theme.sidebar = transparent_black();
            theme.border = if dark {
                Hsla::from(rgb(0xffffff)).opacity(0.09)
            } else {
                Hsla::from(rgb(0x0f172a)).opacity(0.09)
            };
            theme.sidebar_border = theme.border;
        }
    });
}

/// 首页文档卡片的克制抬升阴影。
pub fn card_shadow(cx: &App) -> Vec<BoxShadow> {
    let dark = is_dark(cx);
    vec![
        BoxShadow {
            color: rgba(if dark { 0x00000038 } else { 0x0f172a0b }).into(),
            offset: point(px(0.), px(2.)),
            blur_radius: px(8.),
            spread_radius: px(-1.),
            inset: false,
        },
        BoxShadow {
            color: rgba(if dark { 0x00000024 } else { 0x0f172a06 }).into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        },
    ]
}

/// 浮层弹窗/菜单底板：始终使用不透明 `theme.popover`，叠在玻璃上不会透出后面的字。
/// 居中大浮层（命令面板、全局搜索）的外框：按 `docs/DESIGN.md` 用 11px 圆角、一道细边，不加阴影
pub fn overlay_card(cx: &App) -> Div {
    let theme = cx.theme();
    let dark = theme.mode.is_dark();
    div()
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .border_1()
        .border_color(rgba(if dark { 0xffffff1f } else { 0x0f172a18 }))
        .rounded(px(11.))
}

/// 对话框统一的底色和边线。组件默认用页面底色，深色下和背后的页面分不开
pub fn dialog_surface<T: Styled>(dialog: T, cx: &App) -> T {
    let border = rgba(if is_dark(cx) { 0xffffff1a } else { 0x0f172a14 });
    dialog.bg(cx.theme().popover).border_color(border)
}

/// 标准操作按钮（弹窗保存/确认、主页主要操作按钮共用：34px 高、16px 横向内边距、7px 圆角、14px 字号）。
pub fn action_button(id: impl Into<gpui_kit::ElementId>) -> Button {
    Button::new(id)
        .h(px(34.))
        .px(px(16.))
        .rounded(px(7.))
        .text_size(px(14.))
}

pub fn floating_panel(cx: &App) -> Div {
    let theme = cx.theme();
    let dark = theme.mode.is_dark();
    div()
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .border_1()
        .border_color(rgba(if dark { 0xffffff1f } else { 0x0f172a18 }))
        .rounded(px(12.))
        .shadow(vec![
            BoxShadow {
                color: rgba(if dark { 0x00000066 } else { 0x0f172a14 }).into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(-4.),
                inset: false,
            },
            BoxShadow {
                color: rgba(if dark { 0x00000038 } else { 0x0f172a0a }).into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(-1.),
                inset: false,
            },
        ])
}

/// 编辑器工作区语义调色板：
/// - 外层画布与侧栏保留 MicaAlt 毛玻璃层次
/// - 编辑纸面（`paper_bg`）始终为高对比度实心不透明表面（不使用 MicaAlt）
/// - 主页使用“毛玻璃导航栏 → 中性浅灰画布 → 纯白卡片投影”三层层次
#[derive(Clone, Copy)]
pub struct Palette {
    pub canvas_bg: Hsla,
    pub sidebar_bg: Hsla,
    pub paper_bg: Hsla,
    pub tab_strip_bg: Hsla,
    pub tab_active_bg: Hsla,
    pub tab_active_border: Hsla,
    pub tab_hover_bg: Hsla,
    pub home_canvas_bg: Hsla,
    pub card_surface: Hsla,
    pub muted_surface: Hsla,
    pub panel_border: Hsla,
    pub border: Hsla,
    pub subtle_border: Hsla,
    /// 引用块左侧竖线：比分隔线深一档，一眼能看出是引用
    pub quote_bar: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_dimmed: Hsla,
    pub accent: Hsla,
    pub active_bg: Hsla,
    /// 不透明浮层（工具栏、补全列表）里的选中底色：`active_bg` 在玻璃上是一层白，叠在白色浮层上看不见
    pub popover_active_bg: Hsla,
    pub hover_bg: Hsla,
    pub code_bg: Hsla,
    pub code_header_bg: Hsla,
    /// 代码块外框：浅色主题一圈细灰边，深色主题几乎看不见
    pub code_border: Hsla,
    pub match_bg: Hsla,
    pub active_match_bg: Hsla,
    /// 前后对比里新加的内容：左侧细条和 `+n` 计数。`docs/DESIGN.md` 的单一强调色只有这一处例外：对比标记用红绿，
    /// 色值照搬 VS Code 默认主题（2026 Light / Dark）的 `diffEditor.*` 和 `editorGutter.*`；
    /// 只有浅色的红行底从 20% 降到 14%，铺在大段正文上才不刺眼
    pub diff_added: Hsla,
    /// 新加（改过）的行整行的底色
    pub diff_added_line: Hsla,
    /// 行里新加的字，叠在行底色上
    pub diff_added_word: Hsla,
    /// 前后对比里删去的内容：左侧细条和 `−n` 计数
    pub diff_removed: Hsla,
    pub diff_removed_line: Hsla,
    pub diff_removed_word: Hsla,
}

/// 引用块左侧竖线的颜色（单段引用由 gpui-base 画，多段引用由块外框画，两边共用）
pub fn quote_bar(dark: bool) -> Hsla {
    if dark {
        white_alpha(0.24)
    } else {
        rgb(0xcfd3da).into()
    }
}

pub fn palette(cx: &App) -> Palette {
    let theme = cx.theme();
    let dark = is_dark(cx);
    let glass = is_glass(cx);
    let accent = theme.primary;
    let border = theme.border;

    if dark {
        Palette {
            canvas_bg: window(cx),
            sidebar_bg: panel(cx),
            paper_bg: rgb(DARK_BACKGROUND).into(),
            tab_strip_bg: rgb(DARK_SIDEBAR).into(),
            tab_active_bg: rgb(0x1f2836).into(),
            tab_active_border: rgba(0x4c9aff36).into(),
            tab_hover_bg: white_alpha(0.06),
            home_canvas_bg: rgb(DARK_HOME_CANVAS).into(),
            card_surface: rgb(0x222428).into(),
            muted_surface: white_alpha(0.06),
            panel_border: if glass {
                white_alpha(0.08)
            } else {
                border
            },
            border,
            subtle_border: rgba(0xffffff12).into(),
            quote_bar: quote_bar(true),
            text: theme.foreground,
            text_muted: theme.muted_foreground,
            text_dimmed: rgb(0x717886).into(),
            accent,
            active_bg: nav_selected(cx),
            popover_active_bg: accent.opacity(0.3),
            hover_bg: white_alpha(0.06),
            // 代码块用暖灰底（与语法色板配套），比 #191A1C 纸面亮一档，深色下边界清楚
            code_bg: rgb(crate::markdown::highlight::DARK_CODE_BG).into(),
            code_header_bg: rgb(crate::markdown::highlight::DARK_CODE_BG).into(),
            code_border: white_alpha(0.07),
            match_bg: rgba(0xfacc1544).into(),
            active_match_bg: rgba(0xf9731688).into(),
            diff_added: rgb(0x72C892).into(),
            diff_added_line: rgba(0x347D3926).into(),
            diff_added_word: rgba(0x57AB5A4D).into(),
            diff_removed: rgb(0xF28772).into(),
            diff_removed_line: rgba(0xC93C3726).into(),
            diff_removed_word: rgba(0xF470674D).into(),
        }
    } else {
        Palette {
            canvas_bg: window(cx),
            sidebar_bg: panel(cx),
            paper_bg: rgb(LIGHT_BACKGROUND).into(),
            tab_strip_bg: rgb(0xf5f6f8).into(),
            tab_active_bg: rgb(0xedf5fe).into(),
            tab_active_border: rgba(0x006cca26).into(),
            tab_hover_bg: rgba(0x0f172a09).into(),
            home_canvas_bg: rgb(LIGHT_HOME_CANVAS).into(),
            card_surface: rgb(0xffffff).into(),
            muted_surface: rgb(0xf4f4f5).into(),
            panel_border: if glass {
                Hsla::from(rgb(0x0f172a)).opacity(0.08)
            } else {
                rgb(LIGHT_BORDER).into()
            },
            border,
            subtle_border: rgb(0xededf0).into(),
            quote_bar: quote_bar(false),
            text: theme.foreground,
            text_muted: theme.muted_foreground,
            text_dimmed: rgb(0x71717a).into(),
            accent,
            active_bg: nav_selected(cx),
            popover_active_bg: accent.opacity(0.14),
            hover_bg: rgb(0xf4f4f5).into(),
            // 很浅的暖白 + 一圈细边（与语法色板配套）：比整块灰底干净，白纸上也分得清
            code_bg: rgb(crate::markdown::highlight::LIGHT_CODE_BG).into(),
            code_header_bg: rgb(crate::markdown::highlight::LIGHT_CODE_BG).into(),
            code_border: rgb(0xece5e2).into(),
            match_bg: rgba(0xfef08acc).into(),
            active_match_bg: rgba(0xfb923c99).into(),
            diff_added: rgb(0x587C0C).into(),
            diff_added_line: rgba(0x9BB95533).into(),
            diff_added_word: rgba(0x587C0C26).into(),
            diff_removed: rgb(0xAD0707).into(),
            diff_removed_line: rgba(0xFF000024).into(),
            diff_removed_word: rgba(0xAD070726).into(),
        }
    }
}
