//! 顶部透明标题栏（含主页视图/排序与搜索按钮、17px 窗口控制钮）与居中格式工具栏。

use gpui_kit::{
    Anchor, Context, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, TestSupportExt, Window, WindowControlArea, div, px, transparent_black,
};
use gpui_kit::component::{ActiveTheme, GlobalState, Icon, Sizable, h_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::prelude::*;

use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::chrome::menu::{menu_key, tool_cell, tool_tip};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, lucide_icon};

/// 顶栏高度
pub(in crate::workspace) const TOP_BAR_HEIGHT: f32 = 38.0;

impl MarkdownWorkspace {
    /// AI 工具最近一次操作的状态胶囊（设计文档 7.1）：“Claude Code 正在编辑 · notes.md”，
    /// 10 秒后收成一个小圆点，再过一阵消失；专注 / 演示等沉浸模式下不显示
    fn render_agent_pill(&self, pal: Palette, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let activity = self.agent.activity.as_ref()?;
        let now = std::time::Instant::now();
        if self.chrome_hidden() || self.presentation.is_some() || !activity.visible_at(now) {
            return None;
        }
        let locale = Self::locale(cx);
        let progress = activity.progress.as_ref();
        let mut label = if progress.is_some_and(|p| p.done) {
            locale.format("agent_pill_done", "client", &activity.client)
        } else if activity.writing {
            locale.format("agent_pill_writing", "client", &activity.client)
        } else {
            locale.format("agent_pill_reading", "client", &activity.client)
        };
        if let Some(file) = &activity.file {
            label = format!("{label} · {file}");
        }
        // AI 报的进度：“第 2/5 步”和当前在做的事
        if let Some(p) = progress {
            if let Some(step) = p.step {
                let steps = match p.total {
                    Some(total) => locale.text("agent_pill_step_of").replace("{step}", &step.to_string()).replace("{total}", &total.to_string()),
                    None => locale.format("agent_pill_step", "step", &step),
                };
                label = format!("{label} · {steps}");
            }
            if activity.file.is_none() {
                label = format!("{label} · {}", p.message);
            }
        }
        let dot = div().size(px(7.)).flex_shrink_0().rounded_full().bg(pal.accent);
        let pill = if activity.expanded_at(now) {
            h_flex()
                .id("agent-pill")
                .items_center()
                .gap(px(6.))
                .h(px(24.))
                .px(px(9.))
                .max_w(px(320.))
                .rounded_full()
                .bg(pal.accent.opacity(0.12))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.accent)
                .child(dot)
                .child(div().min_w_0().truncate().child(label.clone()))
        } else {
            h_flex().id("agent-pill").items_center().justify_center().size(px(24.)).child(dot)
        };
        let mut tip = label.clone();
        if let Some(p) = progress.filter(|_| activity.file.is_some()) {
            tip = format!("{tip}\n{}", p.message);
        }
        let tip = format!("{tip}\n{}", locale.text("agent_pill_tip"));
        Some(
            pill.cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.open_agent_panel(cx)))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .test_support()
                .into_any_element(),
        )
    }
}

impl MarkdownWorkspace {
    // ---- 顶栏界面渲染 ----

    /// 顶栏只有一行（全透明标题栏 + 简洁右侧图标按钮 + 等比例窗口控制按钮）：
    /// 左边主页入口、侧栏开关与当前文档标题；右边仅保留 `+`、`🔍`、`…` 三个极简图标按钮与放大的最小化/最大化/关闭按钮。
    pub(in crate::workspace) fn render_top_bar(
        &self,
        pal: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = Self::locale(cx);
        let title = if self.show_home {
            if self.home.settings_open {
                locale.text("settings_title").to_string()
            } else {
                let folder_suffix = self
                    .home.browse_dir
                    .as_ref()
                    .or(self.folder_root.as_ref())
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str());
                match folder_suffix {
                    Some(name) => format!("{}  ·  {name}", locale.text("home_title")),
                    None => locale.text("home_title").to_string(),
                }
            }
        } else {
            String::new()
        };
        let workspace_name = self
            .folder_root
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let top_icon = |path: &'static str, color: Hsla| {
            Icon::default()
                .path(path)
                .size(px(17.5))
                .flex_shrink_0()
                .text_color(color)
        };

        let left = h_flex()
            .min_w_0()
            .items_center()
            .gap(px(4.))
            .child(
                h_flex().occlude().child(
                    Button::new("btn-toggle-home")
                        .ghost()
                        .w(px(32.))
                        .h(px(30.))
                        .p_0()
                        .tooltip(locale.text("tip_home"))
                        .child(top_icon("icons/house.svg", pal.text))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.show_home && this.home.settings_open {
                                this.close_settings_page(cx);
                            } else {
                                let next = !this.show_home;
                                this.toggle_home_page(next, window, cx);
                            }
                        })),
                ),
            )
            // 侧栏开关固定在主页按钮旁（侧栏顶部只放大纲 / 文件 / 搜索三个标签），图标随开合切换
            .when(!self.show_home, |d| {
                let open = self.prefs.sidebar_open;
                d.child(
                    h_flex().occlude().child(
                        Button::new("btn-toggle-sidebar")
                            .ghost()
                            .w(px(32.))
                            .h(px(30.))
                            .p_0()
                            .tooltip(locale.text("tip_sidebar"))
                            .child(top_icon(
                                if open {
                                    "icons/panel-left-close.svg"
                                } else {
                                    "icons/panel-left-open.svg"
                                },
                                pal.text,
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_sidebar_open(!open, cx);
                            })),
                    ),
                )
            })
            .when(self.show_home, |d| {
                d.child(
                    div()
                        .pl(px(4.))
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text)
                        .child(title),
                )
            })
            .when_some(workspace_name.filter(|_| !self.show_home), |d, name| {
                let key = menu_key("workspace-switch", 0);
                let open = self.app_menu_key() == Some(key);
                d.child(
                    h_flex().occlude().child(self.menu_trigger(
                        key,
                        tool_tip(
                            tool_cell("btn-workspace-switch", pal, open)
                                .gap(px(4.))
                                .px(px(8.))
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text)
                                .child(div().max_w(px(260.)).truncate().child(name))
                                .child(
                                    Icon::default()
                                        .path("icons/chevron-down.svg")
                                        .size(px(13.))
                                        .text_color(pal.text_dimmed),
                                ),
                            locale.text("tab_workspace_tip"),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let entries = this.workspace_switch_menu(cx);
                            this.toggle_trigger_menu(key, Anchor::TopLeft, entries, cx);
                        })),
                    )),
                )
            })
            .when(!self.show_home && self.mode == EditorViewMode::SourceCode, |d| {
                d.child(
                    Tag::custom(pal.accent.opacity(0.12), pal.accent, transparent_black())
                        .xsmall()
                        .rounded_full()
                        .flex_shrink_0()
                        .px(px(7.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(locale.text("source_mode")),
                )
            });

        let more_popover = self.render_more_popover(pal, locale, cx);
        // 沉浸模式（专注模式等）：图标隐去、鼠标移到顶栏上才浮现，并多一个退出按钮
        let reveal = self.top_bar_reveal();
        let exit_button = self.render_immersive_exit_button(pal, cx);

        // 主页顶栏右侧「视图与排序」整合浮层（设置页不显示）
        let home_view_popover = (self.show_home && !self.home.settings_open).then(|| {
            let cur_grid = self.prefs.home_grid;
            self.menu_trigger(
                menu_key("home-view", 0),
                Button::new("btn-home-view")
                .ghost()
                .w(px(32.))
                .h(px(30.))
                .p_0()
                .tooltip(locale.text("tip_home_view"))
                .child(top_icon(
                    if cur_grid {
                        "icons/layout-grid.svg"
                    } else {
                        "icons/list.svg"
                    },
                    pal.text,
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let entries = this.home_view_menu(cx);
                    this.toggle_trigger_menu(menu_key("home-view", 0), Anchor::TopRight, entries, cx);
                })),
            )
        });

        let home_search_active =
            self.home.search_open || !self.home_search_input.read(cx).value().trim().is_empty();

        // 顶部右侧极简图标按钮：主页为 `+` / `⊞` / `🔍` / `…`，文档页为 `+` / `🔍` / `…`
        let right = h_flex()
            .occlude()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .pr(px(8.))
            .when_some(exit_button, |d, btn| d.child(btn))
            .when_some(self.render_agent_pill(pal, cx), |d, pill| d.child(pill))
            .child(
                Button::new("btn-top-new")
                    .ghost()
                    .w(px(32.))
                    .h(px(30.))
                    .p_0()
                    .tooltip(locale.text("tip_new_doc"))
                    .child(top_icon("icons/plus.svg", pal.text))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_file_immediate(window, cx);
                    })),
            )
            // 白板草稿：不属于任何文档的独立白板
            .child(
                Button::new("btn-top-whiteboard")
                    .ghost()
                    .w(px(32.))
                    .h(px(30.))
                    .p_0()
                    .tooltip(locale.text("tip_scratch_board"))
                    .child(top_icon(
                        "icons/shapes.svg",
                        if self.whiteboard_editor.is_some() { pal.accent } else { pal.text },
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_scratch_whiteboard(window, cx);
                    })),
            )
            .when_some(home_view_popover, |d, pop| d.child(pop))
            .when(self.show_home && !self.home.settings_open, |d| {
                d.child(
                    Button::new("btn-home-search")
                        .ghost()
                        .w(px(32.))
                        .h(px(30.))
                        .p_0()
                        .tooltip(locale.text("tip_home_search"))
                        .child(top_icon(
                            "icons/search.svg",
                            if home_search_active {
                                pal.accent
                            } else {
                                pal.text
                            },
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_home_search(window, cx);
                        })),
                )
            })
            .when(!self.show_home, |d| {
                d.child(
                    Button::new("btn-find")
                        .ghost()
                        .w(px(32.))
                        .h(px(30.))
                        .p_0()
                        .tooltip(locale.text("tip_find"))
                        .child(top_icon(
                            "icons/search.svg",
                            if self.find.open { pal.accent } else { pal.text },
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_find_bar(window, cx);
                        })),
                )
            })
            .child(more_popover)
            .child(Separator::vertical().h(px(16.)).ml(px(6.)));

        // 右上角系统窗口控制按钮（最小化 / 最大化-还原 / 关闭）：图标同步放大至 17px，
        // 同时补齐与 gpui-kit TitleBar 对齐的按下态与拖拽抑制选区保护。
        let is_maximized = window.is_maximized();
        let hover_bg = cx.theme().secondary_hover;
        let active_bg = cx.theme().secondary_active;
        let danger_bg = cx.theme().danger;
        let danger_active_bg = cx.theme().danger_active;
        let danger_fg = cx.theme().danger_foreground;
        let win_controls = h_flex()
            .flex_shrink_0()
            .h_full()
            .items_center()
            .opacity(reveal)
            .child(
                div()
                    .id("win-ctl-min")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(44.))
                    .h_full()
                    .text_color(pal.text)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .window_control_area(WindowControlArea::Min)
                    .child(lucide_icon("icons/window-minimize.svg").size(px(17.))),
            )
            .child(
                div()
                    .id("win-ctl-max")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(44.))
                    .h_full()
                    .text_color(pal.text)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .window_control_area(WindowControlArea::Max)
                    .child(
                        lucide_icon(if is_maximized {
                            "icons/window-restore.svg"
                        } else {
                            "icons/window-maximize.svg"
                        })
                        .size(px(17.)),
                    ),
            )
            .child(
                div()
                    .id("win-ctl-close")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(46.))
                    .h_full()
                    .text_color(pal.text)
                    .hover(move |s| s.bg(danger_bg).text_color(danger_fg))
                    .active(move |s| s.bg(danger_active_bg).text_color(danger_fg))
                    .window_control_area(WindowControlArea::Close)
                    .child(lucide_icon("icons/window-close.svg").size(px(17.))),
            );

        let floating = self.chrome_hidden();
        let inner_bar = h_flex()
            .size_full()
            .items_center()
            .justify_between()
            // 沉浸模式：浮在编辑区顶上，浮现时跟着带出纸面底色和分隔线，并随弹簧平滑下移 6px 落位
            .when(floating, |d| {
                d.bg(pal.paper_bg.opacity(0.94 * reveal))
                    .border_b_1()
                    .border_color(pal.panel_border.opacity(reveal))
            })
            .child(
                h_flex()
                    .id("title-bar-drag")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl(px(12.))
                    .items_center()
                    .justify_between()
                    .window_control_area(WindowControlArea::Drag)
                    .child(left.opacity(reveal))
                    .child(right.opacity(reveal)),
            )
            .child(win_controls);

        h_flex()
            .id("custom-title-bar")
            .flex_shrink_0()
            .w_full()
            .h(px(TOP_BAR_HEIGHT))
            .bg(transparent_black())
            .when(floating, |d| d.absolute().top_0().left_0())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                // 对齐 gpui-kit TitleBar：Windows 标题栏命中拖拽会吞掉 mouse_up，必须抑制文本选区
                GlobalState::suppress_text_selection(cx);
            })
            .when(floating, |d| {
                d.on_hover(cx.listener(|this, hovered: &bool, _, cx| this.set_immersive_top_hover(*hovered, cx)))
            })
            .child(if floating {
                motion::offset(0.0, -6.0 * (1.0 - reveal), inner_bar)
            } else {
                inner_bar.into_any_element()
            })
    }

}
