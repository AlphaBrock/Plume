//! 侧边栏视图（`TabBar::segmented()` 大纲 / 文件切换、大纲列表与原生 `Tree` 文件树）。

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window,
    div, px, uniform_list,
};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::empty::{
    Empty, EmptyContent, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
};
use gpui_kit::component::input::Input;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tree::{TreeEntry, tree};
use gpui_kit::prelude::*;

use crate::storage::sidebar;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{
    PANEL_HEADER_BTN_SIZE, PANEL_HEADER_HEIGHT, SidebarTab, action_button, lucide_icon,
};

/// 拖拽文件树条目移动目录时跟随鼠标的浮层预览卡片。
struct DraggedTreeEntry {
    path: PathBuf,
    label: String,
    is_dir: bool,
    pal: Palette,
}

impl Render for DraggedTreeEntry {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::floating_panel(cx)
            .px(px(10.))
            .py(px(5.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(12.5))
            .text_color(self.pal.text)
            .child(
                Icon::default()
                    .path(if self.is_dir {
                        "icons/folder.svg"
                    } else {
                        "icons/file-text.svg"
                    })
                    .size(px(13.))
                    .text_color(self.pal.accent),
            )
            .child(self.label.clone())
    }
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn render_sidebar(&self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Self::locale(cx);
        // 复用 `gpui-kit` 原生 `TabBar::segmented()`（默认 Medium 32px，贴底放置在 35px 顶栏中，
        // 灰色外轨底边与右侧编辑器文档标签严格底对齐）
        let tabs = TabBar::new("sidebar-tabs")
            .segmented()
            .w_full()
            .selected_index(self.sidebar_tab.index())
            .on_click(cx.listener(|this, ix: &usize, window, cx| {
                let tab = match *ix {
                    0 => SidebarTab::Outline,
                    1 => SidebarTab::Files,
                    _ => SidebarTab::Search,
                };
                if this.switch_sidebar_tab(tab) {
                    match tab {
                        SidebarTab::Files => this.ensure_sidebar_tree_for_active_doc(cx),
                        SidebarTab::Search => {
                            this.global_search_input.update(cx, |s, cx| s.focus(window, cx));
                            // 切回来时文件可能已经变了，重新搜一遍
                            this.run_global_search(cx);
                        }
                        SidebarTab::Outline => {}
                    }
                    cx.notify();
                }
            }))
            .child(Tab::new().flex_1().label(locale.text("sidebar_outline")))
            .child(Tab::new().flex_1().label(locale.text("sidebar_files")))
            .child(Tab::new().flex_1().label(locale.text("sidebar_search")));

        let body: AnyElement = match self.sidebar_tab {
            SidebarTab::Outline => self.render_outline_list(pal, window, cx).into_any_element(),
            SidebarTab::Files => self.render_file_tree(pal, cx).into_any_element(),
            SidebarTab::Search => self.render_global_search(pal, window, cx).into_any_element(),
        };

        v_flex()
            .id("sidebar-panel")
            .size_full()
            .min_w_0()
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
                h_flex()
                    .w_full()
                    .flex_none()
                    // 与右侧编辑器标签栏共用 PANEL_HEADER_HEIGHT（35px）和 1px 底部分隔线；
                    // 内部 32px 行贴底放置，令左侧分段控件灰色底框与右侧编辑器标签严格底对齐
                    .h(px(PANEL_HEADER_HEIGHT))
                    .items_end()
                    .px(px(8.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(32.))
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().child(tabs))
                            .child(
                                // 与标签栏右侧下拉按钮统一为 PANEL_HEADER_BTN_SIZE（26px）
                                Button::new("btn-sidebar-close")
                                    .ghost()
                                    .w(px(PANEL_HEADER_BTN_SIZE))
                                    .h(px(PANEL_HEADER_BTN_SIZE))
                                    .rounded(px(6.))
                                    .p_0()
                                    .child(
                                        Icon::default()
                                            .path("icons/panel-left-close.svg")
                                            .size(px(16.))
                                            .text_color(pal.text_muted),
                                    )
                                    .tooltip(locale.text("tip_sidebar"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_sidebar_open(false, cx);
                                    })),
                            ),
                    ),
            )
            .child(motion::animate_view_dir(
                div().flex_1().min_h_0().w_full().flex().flex_col().child(body),
                ("sidebar-tab-anim", self.sidebar_tab_anim_epoch),
                self.sidebar_tab_anim_dir,
            ))
    }

    pub(in crate::workspace) fn render_outline_list(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = Self::locale(cx);
        let outline = self.doc_outline();
        let active_section_block = self.active_outline_block(cx);

        if outline.is_empty() {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(12.))
                .child(
                    Empty::new().header(
                        EmptyHeader::new()
                            .media(
                                EmptyMedia::new()
                                    .with_variant(EmptyMediaVariant::Icon)
                                    .child(lucide_icon("icons/list-tree.svg")),
                            )
                            .title(EmptyTitle::new().child(locale.text("outline_empty_title"))),
                    ),
                )
                .into_any_element();
        }

        enum OutlineRows {
            Full(Arc<Vec<crate::markdown::OutlineItem>>),
            Filtered(Vec<crate::markdown::OutlineItem>),
        }
        impl OutlineRows {
            fn as_slice(&self) -> &[crate::markdown::OutlineItem] {
                match self {
                    Self::Full(v) => v.as_slice(),
                    Self::Filtered(v) => v.as_slice(),
                }
            }
        }

        let filter_q = self
            .outline_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        // 无搜索过滤时零拷贝直接复用缓存的 `Arc<Vec<OutlineItem>>`，
        // 避免千级/万级标题大文档每帧深拷贝全篇标题字符串。
        let rows: Rc<OutlineRows> = Rc::new(if filter_q.is_empty() {
            OutlineRows::Full(outline)
        } else {
            OutlineRows::Filtered(
                outline
                    .iter()
                    .filter(|item| item.title.to_lowercase().contains(&filter_q))
                    .cloned()
                    .collect(),
            )
        });
        let row_slice = rows.as_slice();
        let row_count = row_slice.len();

        // 计算最小标题层级做相对缩进（全篇从 H2 开始时不浪费多余左缩进）
        let min_level = row_slice.iter().map(|i| i.level).min().unwrap_or(1);

        let list: AnyElement = if row_count == 0 {
            div()
                .size_full()
                .p(px(8.))
                .child(
                    div()
                        .px(px(10.))
                        .py(px(16.))
                        .text_xs()
                        .text_center()
                        .text_color(pal.text_dimmed)
                        .child(locale.text("outline_no_match")),
                )
                .into_any_element()
        } else {
            let untitled = locale.text("untitled_heading");
            // 编辑器滚到另一个章节时，让大纲里对应的标题平滑滚到中间（已在可见范围内就不动）
            let active_row_pos = active_section_block.and_then(|b| {
                row_slice
                    .binary_search_by_key(&b, |item| item.block_index)
                    .ok()
            });
            if self.outline_followed.get() != active_section_block {
                self.outline_followed.set(active_section_block);
                if let Some(pos) = active_row_pos {
                    self.follow_outline_row(pos, row_count, window);
                }
            }
            self.tick_outline_scroll(window);
            // 大纲 Scroll-Spy 滑动高亮指示竖条：按内容坐标系弹簧跟随活跃章节，手动滚动大纲时零延迟锁定
            let (outline_row_h, outline_scroll_y) = {
                let state = self.outline_scroll.0.borrow();
                let content_h = state
                    .last_item_size
                    .map(|s| f32::from(s.contents.height))
                    .unwrap_or(0.0);
                let row_h = if row_count > 0 {
                    content_h / row_count as f32
                } else {
                    0.0
                };
                (row_h, f32::from(state.base_handle.offset().y))
            };
            let has_gliding_spy = outline_row_h > 1.0 && active_row_pos.is_some();
            let spy_bar = (outline_row_h > 1.0).then(|| {
                let target_y = active_row_pos.map_or(0.0, |p| 8.0 + p as f32 * outline_row_h);
                let anim_y = motion::spring_px("outline-spy-y", target_y, motion::LENS_SPRING, window, cx);
                let alpha = motion::spring_px(
                    "outline-spy-alpha",
                    if active_row_pos.is_some() { 1.0 } else { 0.0 },
                    if active_row_pos.is_some() {
                        motion::REVEAL_OPEN_SPRING
                    } else {
                        motion::REVEAL_CLOSE_SPRING
                    },
                    window,
                    cx,
                )
                .clamp(0.0, 1.0);
                let bar_h = (outline_row_h - 12.0).clamp(14.0, 22.0);
                let screen_y = anim_y + outline_scroll_y + (outline_row_h - 2.0 - bar_h) * 0.5;
                div()
                    .absolute()
                    .left(px(8.))
                    .top(px(screen_y))
                    .w(px(3.))
                    .h(px(bar_h))
                    .rounded_full()
                    .bg(pal.accent)
                    .opacity(alpha)
            });
            let weak = cx.entity().downgrade();
            let ul = uniform_list("outline-list", row_count, move |range, _window, _cx| {
                let slice = rows.as_slice();
                range
                    .map(|ix| {
                        let item = &slice[ix];
                        let (target_idx, level) = (item.block_index, item.level);
                        let title = if item.title.is_empty() {
                            untitled.to_string()
                        } else {
                            item.title.clone()
                        };
                        let indent = (level.saturating_sub(min_level) as f32) * 14.0;
                        let is_active = active_section_block == Some(target_idx);
                        let weak = weak.clone();
                        div().pb(px(2.)).child(
                            h_flex()
                                .id(("outline-item", target_idx))
                                .items_center()
                                .gap(px(6.))
                                .pl(px(10. + indent))
                                .pr(px(8.))
                                .py(px(6.))
                                .rounded(px(7.))
                                .cursor_pointer()
                                .text_size(if level == min_level { px(13.) } else { px(12.5) })
                                .font_weight(if is_active {
                                    FontWeight::SEMIBOLD
                                } else if level == min_level {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    pal.text
                                } else {
                                    pal.text_muted
                                })
                                .when(is_active, |d| {
                                    d.bg(pal.active_bg).when(!has_gliding_spy, |d| {
                                        d.border_l_2().border_color(pal.accent)
                                    })
                                })
                                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.jump_to_outline_block(target_idx, window, cx);
                                    });
                                })
                                .child(div().flex_1().min_w_0().truncate().child(title)),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .track_scroll(&self.outline_scroll)
            .size_full()
            .p(px(8.));
            div()
                .relative()
                .size_full()
                .overflow_hidden()
                .child(ul)
                .children(spy_bar)
                .into_any_element()
        };

        // 侧边栏筛选框：实心不透明圆角框 + 精细 1px 描边 + 居中弱化搜索图标
        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .child(
                        div()
                            .w_full()
                            .rounded(px(8.))
                            .bg(pal.card_surface)
                            .border_1()
                            .border_color(pal.border)
                            .px(px(2.))
                            .child(
                                Input::new(&self.outline_filter_input)
                                    .small()
                                    .appearance(false)
                                    .bordered(false)
                                    .cleanable(true)
                                    .prefix(
                                        Icon::default()
                                            .path("icons/search.svg")
                                            .size(px(13.5))
                                            .text_color(pal.text_dimmed),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(list)
                    .vertical_scrollbar(&self.outline_scroll),
            )
            .into_any_element()
    }

    pub(in crate::workspace) fn render_file_tree(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Self::locale(cx);
        let current_path_id = self
            .doc
            .file_path
            .as_ref()
            .map(|p| format!("file:{}", p.to_string_lossy()));

        let folder_name = self
            .folder_root
            .as_ref()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .unwrap_or_default();

        let active_in_workspace = self.doc.file_path.as_ref().and_then(|p| {
            self.folder_root
                .as_deref()
                .is_some_and(|r| sidebar::path_within(p, r))
                .then(|| p.clone())
        });

        let folder_header = h_flex()
            .id("sidebar-folder-header")
            .items_center()
            .justify_between()
            .gap(px(4.))
            .pl(px(12.))
            .pr(px(8.))
            .py(px(6.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .when_some(self.folder_root.clone(), |d, root| {
                let root_drop = root.clone();
                let root_menu = root;
                d.drag_over::<DraggedTreeEntry>(move |s, _, _, _| {
                    s.bg(pal.accent.opacity(0.12))
                })
                .on_drop(cx.listener(move |this, dragged: &DraggedTreeEntry, window, cx| {
                    this.move_tree_entry(dragged.path.clone(), root_drop.clone(), window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let entries = this.tree_root_menu(root_menu.clone(), cx);
                        this.open_context_menu(menu_key("tree-root", 0), ev.position, entries, cx);
                    }),
                )
            })
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        Icon::default()
                            .path("icons/folder.svg")
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(pal.text_muted),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_muted)
                            .truncate()
                            .child(folder_name),
                    ),
            )
            // 文件树顶栏：单点直达新建文件、新建文件夹、定位当前文档、折叠全部与切换目录
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(1.))
                    .when(self.folder_root.is_some(), |d| {
                        d.child(
                            Button::new("btn-tree-new-file")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/file-plus.svg"))
                                .tooltip(locale.text("tree_new_file"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(dir) = this.selected_tree_target_dir(cx) {
                                        this.new_file_in(dir, window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("btn-tree-new-folder")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/folder-plus.svg"))
                                .tooltip(locale.text("tree_new_folder"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(dir) = this.selected_tree_target_dir(cx) {
                                        this.new_folder_in(dir, window, cx);
                                    }
                                })),
                        )
                    })
                    .when_some(active_in_workspace, |d, active_path| {
                        d.child(
                            Button::new("btn-tree-locate")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/locate-fixed.svg"))
                                .tooltip(locale.text("tree_locate_active"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.locate_path_in_sidebar(&active_path, cx);
                                })),
                        )
                    })
                    .when(!self.file_entries.is_empty(), |d| {
                        d.child(
                            Button::new("btn-tree-collapse-all")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/chevrons-down-up.svg"))
                                .tooltip(locale.text("tree_collapse_all"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.collapse_all_tree_folders(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("btn-open-folder")
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(lucide_icon("icons/folder-open.svg"))
                            .tooltip(locale.text("open_folder"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_folder_dialog(window, cx);
                            })),
                    ),
            );

        let weak_tree = cx.entity().downgrade();
        let tree_body: AnyElement = if self.folder_root.is_none() || self.file_entries.is_empty() {
            let no_folder = self.folder_root.is_none();
            let empty = Empty::new().header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .child(lucide_icon("icons/folder-open.svg")),
                    )
                    .title(EmptyTitle::new().child(if no_folder {
                        locale.text("folder_empty_title")
                    } else {
                        locale.text("folder_no_markdown")
                    })),
            );
            let empty = if no_folder {
                empty.content(
                    EmptyContent::new().items_center().child(
                        action_button("btn-open-folder-empty")
                            .outline()
                            .label(locale.text("open_folder"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_folder_dialog(window, cx);
                            })),
                    ),
                )
            } else {
                empty
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(12.))
                .child(empty)
                .into_any_element()
        } else {
            tree(
                &self.file_tree_state,
                move |ix: usize, entry: &TreeEntry, selected: bool, _window, _cx| {
                    let item = entry.item();
                    let is_dir = item.id.starts_with("dir:");
                    let is_current = current_path_id.as_deref() == Some(item.id.as_ref());
                    let icon_path = if is_dir {
                        if entry.is_expanded() {
                            "icons/chevron-down.svg"
                        } else {
                            "icons/chevron-right.svg"
                        }
                    } else {
                        "icons/file-text.svg"
                    };
                    let file_path = item
                        .id
                        .strip_prefix("file:")
                        .map(PathBuf::from);
                    let weak = weak_tree.clone();
                    let weak_menu = weak_tree.clone();
                    let weak_drop = weak_tree.clone();
                    let entry_path = item
                        .id
                        .strip_prefix("file:")
                        .or_else(|| item.id.strip_prefix("dir:"))
                        .map(PathBuf::from);
                    let drag_label = item.label.to_string();
                    ListItem::new(ix)
                        .when_some(entry_path, |li, path| {
                            let drop_dir = if is_dir {
                                path.clone()
                            } else {
                                path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone())
                            };
                            let drag_path = path.clone();
                            let drag_lbl = drag_label.clone();
                            li.on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                                cx.stop_propagation();
                                let _ = weak_menu.update(cx, |this, cx| {
                                    let entries = this.tree_entry_menu(path.clone(), is_dir, cx);
                                    this.open_context_menu(menu_key("tree-entry", 0), ev.position, entries, cx);
                                });
                            })
                            .on_drag(
                                DraggedTreeEntry {
                                    path: drag_path,
                                    label: drag_lbl,
                                    is_dir,
                                    pal,
                                },
                                |dragged, _, _, cx| {
                                    let (path, label, is_dir, pal) = (
                                        dragged.path.clone(),
                                        dragged.label.clone(),
                                        dragged.is_dir,
                                        dragged.pal,
                                    );
                                    cx.new(move |_| DraggedTreeEntry {
                                        path,
                                        label,
                                        is_dir,
                                        pal,
                                    })
                                },
                            )
                            .drag_over::<DraggedTreeEntry>(move |s, _, _, _| {
                                s.bg(pal.accent.opacity(0.14))
                            })
                            .on_drop(move |dragged: &DraggedTreeEntry, window, cx| {
                                let src = dragged.path.clone();
                                let dst = drop_dir.clone();
                                let _ = weak_drop.update(cx, |this, cx| {
                                    this.move_tree_entry(src, dst, window, cx);
                                });
                            })
                        })
                        .pl(px(8. + entry.depth() as f32 * 14.))
                        .pr(px(8.))
                        .py(px(4.))
                        .rounded(px(7.))
                        .selected(selected || is_current)
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .w_full()
                                .min_w_0()
                                .child(
                                    Icon::default()
                                        .path(icon_path)
                                        .size(px(13.))
                                        .flex_shrink_0()
                                        .text_color(if is_current {
                                            pal.accent
                                        } else {
                                            pal.text_muted
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(if is_current { pal.accent } else { pal.text })
                                        .child(item.label.clone()),
                                ),
                        )
                        .when_some(file_path, |li, p| {
                            li.on_click(move |ev: &gpui_kit::ClickEvent, window, cx| {
                                let p = p.clone();
                                let pin = ev.click_count() >= 2;
                                let _ = weak.update(cx, |this, cx| {
                                    this.open_file_from_tree(p.clone(), pin, window, cx);
                                });
                            })
                        })
                },
            )
            .into_any_element()
        };

        let tree_container = v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .px(px(8.))
            .pt(px(4.))
            .when(!self.file_entries.is_empty(), |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.file_tree_state.update(cx, |s, cx| s.focus(window, cx));
                    }),
                )
                // 仅当文件树本身获得焦点时响应 F2（重命名）、Delete（移到系统回收站）、Enter（打开文件/展开目录）与 Esc（回编辑区）
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if window.has_active_dialog(cx)
                        || this.overlay.command_palette.is_some()
                        || this.app_menu.is_some()
                    {
                        return;
                    }
                    let mods = event.keystroke.modifiers;
                    if mods.control || mods.platform || mods.alt || mods.shift {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "f2" => {
                            if let Some((path, _)) = this.selected_tree_entry(cx) {
                                this.rename_tree_entry(path, window, cx);
                                cx.stop_propagation();
                            }
                        }
                        "delete" => {
                            if let Some((path, _)) = this.selected_tree_entry(cx) {
                                this.delete_tree_entry(path, window, cx);
                                cx.stop_propagation();
                            }
                        }
                        "enter" => {
                            if let Some((path, is_dir)) = this.selected_tree_entry(cx) {
                                if is_dir {
                                    window.dispatch_action(
                                        Box::new(gpui_kit::base::actions::Confirm {
                                            secondary: false,
                                        }),
                                        cx,
                                    );
                                } else {
                                    this.open_file_from_tree(path, true, window, cx);
                                }
                                cx.stop_propagation();
                            }
                        }
                        "escape" if !this.find.open => {
                            this.focus_active_editor(window, cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }))
            })
            .when_some(self.folder_root.clone(), |d, root| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        let entries = this.tree_root_menu(root.clone(), cx);
                        this.open_context_menu(menu_key("tree-root", 0), ev.position, entries, cx);
                    }),
                )
            })
            .child(tree_body);

        let recent_section = (!self.prefs.recent_files.is_empty()).then(|| {
            let mut box_el = v_flex()
                .flex_shrink_0()
                .px(px(8.))
                .pb(px(8.))
                .pt(px(4.))
                .gap(px(2.))
                .border_t_1()
                .border_color(pal.subtle_border)
                .child(
                    div()
                        .px(px(6.))
                        .py(px(4.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.text_dimmed)
                        .child(locale.text("recent_files")),
                );
            for (idx, recent) in self.prefs.recent_files.iter().take(5).enumerate() {
                let p = PathBuf::from(recent);
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(recent)
                    .to_string();
                box_el = box_el.child(
                    h_flex()
                        .id(("recent-file", idx))
                        .items_center()
                        .gap(px(6.))
                        .px(px(6.))
                        .py(px(4.))
                        .rounded(cx.theme().radius)
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(pal.text_muted)
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let p = p.clone();
                            this.open_file_from_path(p.clone(), window, cx);
                        }))
                        .child(
                            Icon::default()
                                .path("icons/file-text.svg")
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(pal.text_dimmed),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(name)),
                );
            }
            box_el
        });

        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .when(self.folder_root.is_some(), |d| d.child(folder_header))
            .child(tree_container)
            .when_some(recent_section, |d, sec| d.child(sec))
    }

}
