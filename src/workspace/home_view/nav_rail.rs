//! 主页左侧 MicaAlt 毛玻璃导航栏（新建文档、最近/文件库、工作区与文件夹树）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui_kit::{TestSupportExt, 
    Anchor, AnyElement, Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
    transparent_black, uniform_list,
};
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::prelude::*;

use crate::storage::home::HomeFolderItem;
use crate::storage::sidebar;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::home_ops::NAV_RAIL_W;
use crate::workspace::types::{HomeTab, SettingsPage, action_button, lucide_icon};

/// 左栏“工作区”下面的一行
#[derive(Clone)]
enum NavRow {
    Workspace(PathBuf),
    /// 当前工作区 `HomeSnapshot::tree` 里的第几个文件夹
    Folder(usize),
}

/// 展开状态下看得见的文件夹。`tree` 里父文件夹在前、子文件夹紧随其后
fn visible_folders(tree: &[HomeFolderItem], expanded: &HashSet<PathBuf>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut closed_at: Option<usize> = None;
    for (ix, folder) in tree.iter().enumerate() {
        if closed_at.is_some_and(|depth| folder.depth > depth) {
            continue;
        }
        out.push(ix);
        closed_at = (!expanded.contains(&folder.path)).then_some(folder.depth);
    }
    out
}

impl MarkdownWorkspace {
    /// 已登记的工作区；当前工作区下面接着它的文件夹树
    fn render_home_workspace_nav(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> AnyElement {
        let mut workspaces: Vec<PathBuf> = self.prefs.workspaces.iter().map(PathBuf::from).collect();
        if let Some(root) = &self.folder_root
            && !workspaces.iter().any(|w| sidebar::same_path(w, root))
        {
            workspaces.insert(0, root.clone());
        }
        if workspaces.is_empty() {
            return v_flex()
                .flex_1()
                .min_h_0()
                .px(px(10.))
                .child(
                    h_flex()
                        .id("home-side-add-ws")
                        .w_full()
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(pal.text_dimmed)
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_folder_dialog(window, cx);
                        }))
                        .child(
                            Icon::default()
                                .path("icons/folder-plus.svg")
                                .size(px(14.))
                                .flex_shrink_0()
                                .text_color(pal.text_dimmed),
                        )
                        .child(locale.text("home_add_workspace")),
                )
                .into_any_element();
        }

        let mut rows = Vec::new();
        for ws in workspaces {
            let is_active = self.is_active_workspace(&ws);
            rows.push(NavRow::Workspace(ws));
            if is_active && !self.home.tree_collapsed {
                rows.extend(visible_folders(&self.home.snapshot.tree, &self.home.expanded).into_iter().map(NavRow::Folder));
            }
        }
        // 当前文件夹在收起的文件夹里时，高亮看得见的那一层
        let current = (self.home.nav_tab() == HomeTab::AllDocs)
            .then(|| self.home.browse_dir.as_deref().or(self.folder_root.as_deref()))
            .flatten()
            .and_then(|dir| {
                rows.iter().rposition(|row| match row {
                    NavRow::Workspace(ws) => self.is_active_workspace(ws),
                    NavRow::Folder(ix) => sidebar::path_within(dir, &self.home.snapshot.tree[*ix].path),
                })
            });
        let count = rows.len();
        let list = uniform_list(
            "home-workspace-nav",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|ix| this.render_home_nav_row(pal, ix, rows.get(ix)?, current == Some(ix), cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.home.nav_scroll)
        .size_full()
        .px(px(10.));
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(list)
            .vertical_scrollbar(&self.home.nav_scroll)
            .into_any_element()
    }

    fn is_active_workspace(&self, path: &Path) -> bool {
        self.folder_root.as_deref().is_some_and(|root| sidebar::same_path(root, path))
    }

    fn render_home_nav_row(
        &self,
        pal: Palette,
        ix: usize,
        row: &NavRow,
        current: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (path, name, indent, open, count) = match row {
            NavRow::Workspace(path) => {
                let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
                let active = self.is_active_workspace(path);
                // 空的当前工作区没有可展开的；别的工作区点开才知道
                let open = (!active || !self.home.snapshot.tree.is_empty()).then_some(active && !self.home.tree_collapsed);
                (path.clone(), name, 0.0, open, None)
            }
            NavRow::Folder(folder_ix) => {
                let folder = self.home.snapshot.tree.get(*folder_ix)?;
                let open = folder.has_children.then(|| self.home.expanded.contains(&folder.path));
                (folder.path.clone(), folder.name.clone(), 14.0 * (folder.depth + 1) as f32, open, Some(folder.doc_count))
            }
        };
        let is_workspace = matches!(row, NavRow::Workspace(_));
        let highlight_icon = is_workspace && self.is_active_workspace(&path);
        let (go_path, toggle_path, ctx_path) = (path.clone(), path.clone(), path);
        let chevron = div()
            .id(("home-nav-toggle", ix))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(18.))
            .rounded(px(5.))
            .when_some(open, |d, open| {
                d.hover(move |s| s.bg(pal.popover_active_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_home_nav(&toggle_path, is_workspace, cx);
                    }))
                    .child(
                        Icon::default()
                            .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                            .size(px(12.))
                            .text_color(pal.text_dimmed),
                    )
            });
        let el = h_flex()
            .id(("home-nav-row", ix))
            .w_full()
            .h(px(30.))
            .pl(px(4. + indent))
            .pr(px(10.))
            .rounded(px(7.))
            .items_center()
            .gap(px(5.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(if current { pal.text } else { pal.text_muted })
            .when(current, |d| d.bg(pal.active_bg).font_weight(FontWeight::MEDIUM))
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .on_click(cx.listener(move |this, _, window, cx| {
                if is_workspace && !this.is_active_workspace(&go_path) {
                    this.close_home_search(window, cx);
                    this.switch_workspace(go_path.clone(), cx);
                } else {
                    this.open_home_dir(go_path.clone(), true, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let entries = if is_workspace {
                        this.home_workspace_menu(ctx_path.clone(), ctx_path.to_string_lossy().into_owned(), cx)
                    } else {
                        this.tree_entry_menu(ctx_path.clone(), true, cx)
                    };
                    this.open_context_menu(menu_key("home-nav", ix as u64), ev.position, entries, cx);
                }),
            )
            .child(chevron)
            .child(
                Icon::default()
                    .path("icons/folder.svg")
                    .size(px(14.))
                    .flex_shrink_0()
                    .text_color(if highlight_icon { pal.accent } else { pal.text_dimmed }),
            )
            .child(div().flex_1().min_w_0().truncate().child(name))
            .when_some(count, |d, count| {
                d.child(div().flex_shrink_0().text_size(px(11.)).text_color(pal.text_dimmed).child(count.to_string()))
            });
        Some(div().pb(px(2.)).child(el).into_any_element())
    }

    /// 展开或收起左栏里的一行；没有打开的工作区点箭头就是切过去
    fn toggle_home_nav(&mut self, path: &Path, is_workspace: bool, cx: &mut Context<Self>) {
        if is_workspace && !self.is_active_workspace(path) {
            self.switch_workspace(path.to_path_buf(), cx);
        } else if is_workspace {
            self.home.tree_collapsed = !self.home.tree_collapsed;
        } else if !self.home.expanded.remove(path) {
            self.home.expanded.insert(path.to_path_buf());
        }
        cx.notify();
    }

    pub(super) fn render_home_nav_rail(
        &self,
        pal: Palette,
        locale: Locale,
        has_active_doc: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.home.settings_open {
            return self.render_settings_nav_rail(pal, locale, has_active_doc, window, cx);
        }

        // ---- 左侧 MicaAlt 毛玻璃导航栏 ----
        let nav_item = |id: &'static str,
                        icon_path: &'static str,
                        label: &'static str,
                        count: usize,
                        active: bool,
                        target: HomeTab,
                        cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .w_full()
                .h(px(34.))
                .px(px(10.))
                .rounded(px(8.))
                .items_center()
                .justify_between()
                .gap(px(8.))
                .cursor_pointer()
                .text_size(px(13.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { pal.text } else { pal.text_muted })
                .when(!active, |d| {
                    d.hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_home_tab(target, window, cx);
                }))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(
                            Icon::default()
                                .path(icon_path)
                                .size(px(15.))
                                .flex_shrink_0()
                                .text_color(if active { pal.accent } else { pal.text_muted }),
                        )
                        .child(div().truncate().child(label)),
                )
                .child(
                    Tag::custom(pal.muted_surface, pal.text_dimmed, transparent_black())
                        .xsmall()
                        .rounded_full()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .child(count.to_string()),
                )
        };

        let workspace_nav = self.render_home_workspace_nav(pal, locale, cx);
        let add_key = menu_key("home-workspace-add", 0);
        let current_doc_title = self.document_title(locale);
        let left_rail = v_flex()
            .id("home-nav-rail")
            .flex_none()
            .w(px(NAV_RAIL_W))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.sidebar_bg)
            .border_1()
            .border_color(pal.panel_border)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_color(pal.accent)
            })
            .child(
                v_flex()
                    .p(px(12.))
                    .gap(px(8.))
                    .child(
                        action_button("home-new-doc")
                            .primary()
                            .w_full()
                            .icon(lucide_icon("icons/file-plus.svg"))
                            .label(locale.text("home_new_doc"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_file_immediate(window, cx);
                            })),
                    ),
            )
            .child({
                let nav_tab = self.home.nav_tab();
                let active_tab_ix = match nav_tab {
                    HomeTab::Recent => 0usize,
                    HomeTab::AllDocs => 1usize,
                };
                // 主页「最近 / 文件库」Traveling Lens 滑动选区胶囊
                let lens_y = motion::spring_px(
                    "home-tab-lens-y",
                    active_tab_ix as f32 * motion::lens_pitch(34.0, 2.0, window),
                    motion::LENS_SPRING,
                    window,
                    cx,
                );
                div().px(px(10.)).pb(px(10.)).child(
                    v_flex()
                        .relative()
                        .w_full()
                        .gap(px(2.))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(lens_y))
                                .h(px(34.))
                                .rounded(px(8.))
                                .bg(pal.active_bg)
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(2.))
                                        .top(px(9.))
                                        .w(px(3.))
                                        .h(px(16.))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        )
                        .child(nav_item(
                            "home-tab-recent",
                            "icons/clock.svg",
                            locale.text("home_tab_recent"),
                            self.home.snapshot.recent_page_total(),
                            nav_tab == HomeTab::Recent,
                            HomeTab::Recent,
                            cx,
                        ))
                        .child(nav_item(
                            "home-tab-all",
                            "icons/file-text.svg",
                            locale.text("home_tab_all"),
                            self.home.snapshot.workspace_doc_total,
                            nav_tab == HomeTab::AllDocs,
                            HomeTab::AllDocs,
                            cx,
                        )),
                )
            })
            .child(Separator::horizontal().mx(px(12.)))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(6.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_dimmed)
                            .child(locale.text("home_workspace_heading")),
                    )
                    .child(
                        self.menu_trigger(
                            add_key,
                            Button::new("home-workspace-add")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/plus.svg"))
                                .tooltip(locale.text("home_add_tip"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let entries = this.home_add_menu(cx);
                                    this.toggle_trigger_menu(add_key, Anchor::TopLeft, entries, cx);
                                })),
                        ),
                    ),
            )
            .child(workspace_nav)
            .when(has_active_doc, |d| {
                d.child(self.render_resume_doc_card(pal, locale, current_doc_title, cx))
            })
            .child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(pal.subtle_border)
                    .child(
                        h_flex()
                            .id("home-open-settings")
                            .w_full()
                            .h(px(34.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(pal.text_muted)
                            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings_page(None, window, cx);
                            }))
                            .child(
                                Icon::default()
                                    .path("icons/settings.svg")
                                    .size(px(15.))
                                    .flex_shrink_0()
                                    .text_color(pal.text_muted),
                            )
                            .child(div().truncate().child(locale.text("settings_title"))),
                    ),
            );

        left_rail.into_any_element()
    }

    fn render_resume_doc_card(
        &self,
        pal: Palette,
        locale: Locale,
        current_doc_title: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .p(px(10.))
            .border_t_1()
            .border_color(pal.subtle_border)
            .child(
                h_flex()
                    .id("home-back-editor")
                    .w_full()
                    .items_center()
                    .gap(px(9.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(9.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(pal.accent))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_home_page(false, window, cx);
                    }))
                    .child(
                        Icon::default()
                            .path("icons/pen-line.svg")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(pal.accent),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(pal.text_dimmed)
                                    .child(locale.text("home_resume_doc")),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(current_doc_title),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_settings_nav_rail(
        &self,
        pal: Palette,
        locale: Locale,
        has_active_doc: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nav_row = |id: &'static str,
                       icon_path: &'static str,
                       label: &'static str,
                       page: SettingsPage,
                       cx: &mut Context<Self>| {
            let active = self.home.settings_page == page;
            h_flex()
                .id(id)
                .w_full()
                .h(px(34.))
                .px(px(10.))
                .rounded(px(8.))
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .text_size(px(13.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { pal.text } else { pal.text_muted })
                .when(!active, |d| {
                    d.hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.home.switch_settings_page(page) {
                        this.home.reset_settings_scroll();
                        cx.notify();
                    }
                }))
                .child(
                    Icon::default()
                        .path(icon_path)
                        .size(px(15.))
                        .flex_shrink_0()
                        .text_color(if active { pal.accent } else { pal.text_muted }),
                )
                .child(div().truncate().child(label))
                .test_support()
        };

        let active_page_ix = match self.home.settings_page {
            SettingsPage::General => 0usize,
            SettingsPage::Editor => 1usize,
            SettingsPage::Image => 2usize,
            SettingsPage::Agent => 3usize,
            SettingsPage::Voice => 4usize,
            SettingsPage::Shortcuts => 5usize,
            SettingsPage::Storage => 6usize,
            SettingsPage::About => 7usize,
        };
        // 设置分类左侧导航 Traveling Lens 滑动选区胶囊
        let settings_lens_y = motion::spring_px(
            "settings-nav-lens-y",
            active_page_ix as f32 * motion::lens_pitch(34.0, 2.0, window),
            motion::LENS_SPRING,
            window,
            cx,
        );

        let current_doc_title = self.document_title(locale);
        v_flex()
            .id("home-settings-rail")
            .flex_none()
            .w(px(NAV_RAIL_W))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.sidebar_bg)
            .border_1()
            .border_color(pal.panel_border)
            .child(
                div().px(px(10.)).pt(px(12.)).pb(px(6.)).child(
                    h_flex()
                        .id("settings-back-home")
                        .w_full()
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_settings_page(cx);
                        }))
                        .child(
                            Icon::default()
                                .path("icons/arrow-left.svg")
                                .size(px(14.5))
                                .flex_shrink_0()
                                .text_color(pal.text_muted),
                        )
                        .child(locale.text("settings_back")),
                ),
            )
            .child(Separator::horizontal().mx(px(12.)))
            .child(
                div()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_dimmed)
                    .child(locale.text("settings_title")),
            )
            .child(
                div().flex_1().min_h_0().px(px(10.)).child(
                    v_flex()
                        .relative()
                        .w_full()
                        .gap(px(2.))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(settings_lens_y))
                                .h(px(34.))
                                .rounded(px(8.))
                                .bg(pal.active_bg)
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(2.))
                                        .top(px(9.))
                                        .w(px(3.))
                                        .h(px(16.))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        )
                        .child(nav_row(
                            "settings-nav-general",
                            "icons/sliders-horizontal.svg",
                            locale.text("settings_nav_general"),
                            SettingsPage::General,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-editor",
                            "icons/pen-line.svg",
                            locale.text("settings_nav_editor"),
                            SettingsPage::Editor,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-image",
                            "icons/image.svg",
                            locale.text("settings_nav_image"),
                            SettingsPage::Image,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-agent",
                            "icons/sparkles.svg",
                            locale.text("settings_nav_agent"),
                            SettingsPage::Agent,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-voice",
                            "icons/mic.svg",
                            locale.text("settings_nav_voice"),
                            SettingsPage::Voice,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-shortcuts",
                            "icons/keyboard.svg",
                            locale.text("settings_nav_shortcuts"),
                            SettingsPage::Shortcuts,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-storage",
                            "icons/hard-drive.svg",
                            locale.text("settings_nav_storage"),
                            SettingsPage::Storage,
                            cx,
                        ))
                        .child(nav_row(
                            "settings-nav-about",
                            "icons/info.svg",
                            locale.text("settings_nav_about"),
                            SettingsPage::About,
                            cx,
                        )),
                ),
            )
            .when(has_active_doc, |d| {
                d.child(self.render_resume_doc_card(pal, locale, current_doc_title, cx))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_folders_hide_everything_below_them() {
        let tree: Vec<HomeFolderItem> = [("a", 0), ("a/b", 1), ("a/b/c", 2), ("d", 0), ("d/e", 1)]
            .into_iter()
            .map(|(path, depth)| HomeFolderItem {
                path: path.into(),
                name: path.into(),
                doc_count: 0,
                depth,
                has_children: false,
            })
            .collect();
        let visible = |open: &[&str]| visible_folders(&tree, &open.iter().map(PathBuf::from).collect());
        assert_eq!(visible(&[]), vec![0, 3]);
        assert_eq!(visible(&["a", "d"]), vec![0, 1, 3, 4]);
        assert_eq!(visible(&["a", "a/b"]), vec![0, 1, 2, 3]);
        assert_eq!(visible(&["a/b"]), vec![0, 3], "上级收起时，下级展开过也不显示");
    }
}
