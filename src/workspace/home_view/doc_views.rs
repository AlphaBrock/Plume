//! 主页右侧文档内容区（面包屑页头、子文件夹卡片、空状态 `Empty` 与宫格/列表文档视图）。

use std::path::{Path, PathBuf};

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::breadcrumb::{Breadcrumb, BreadcrumbItem};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::empty::{
    Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
};
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::component::tag::Tag;
use gpui_kit::prelude::*;

use crate::storage::home::{self, HomeDocItem, HomeFolderItem};
use crate::storage::sidebar;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{HomeTab, action_button, lucide_icon};

/// 按路径生成稳定的 FLIP 卡片标识，保证排序、筛选、快捷键抽屉开关或窗口缩放时同一卡片身份不变。
fn flip_path_key(tag: u64, path: &Path) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ tag.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for b in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

const DOCS_HEADING_FLIP_KEY: u64 = 0xD0C5_0001;
const DOCS_TABLE_FLIP_KEY: u64 = 0xD0C5_0002;

impl MarkdownWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_home_doc_area(
        &self,
        pal: Palette,
        locale: Locale,
        is_zh: bool,
        query: &str,
        card_shadow: &[gpui_kit::BoxShadow],
        folders: &[HomeFolderItem],
        docs: Vec<HomeDocItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let card_shadow = card_shadow.to_vec();
        // 切换视图/主页标签/目录/网格与列表模式时重置 FLIP，避免跨视图从旧坐标误飞入；
        // 快捷键抽屉展开收起、窗口缩放、排序、搜索过滤保持同 epoch，使卡片沿弹簧平滑滑入新槽位。
        let flip_epoch = self
            .view_anim_epoch
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.home.tab_anim_epoch.wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ u64::from(self.prefs.home_grid);
        let flip_scope = motion::flip_scope("home-cards-flip", flip_epoch, window, cx);
        // ---- 右侧实心画布页头面包屑（回归 gpui-kit 原生 Breadcrumb / BreadcrumbItem） ----
        let mut crumb_row = Breadcrumb::new()
            .items_center()
            .flex_wrap()
            .min_w_0()
            .text_size(px(17.))
            .font_weight(FontWeight::SEMIBOLD);
        if self.home.tab == HomeTab::AllDocs {
            if let Some(root) = &self.folder_root {
                let root_name = root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| root.to_string_lossy().into_owned());
                let browse = self.home.browse_dir.as_ref().unwrap_or(root);
                let rel_parts: Vec<(String, PathBuf)> = if sidebar::path_within(browse, root) {
                    let mut acc = root.clone();
                    browse
                        .components()
                        .skip(root.components().count())
                        .filter_map(|c| {
                            let name = c.as_os_str().to_str()?.to_string();
                            acc = acc.join(&name);
                            Some((name, acc.clone()))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let root_path = root.clone();
                crumb_row = crumb_row.child(
                    BreadcrumbItem::new(root_name)
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.home.browse_dir.as_ref() != Some(&root_path) {
                                this.home.browse_dir = Some(root_path.clone());
                                this.home.tab_nav_dir = motion::ViewDirection::Right;
                                this.home.tab_anim_epoch = this.home.tab_anim_epoch.wrapping_add(1);
                                this.refresh_home_data(cx);
                                cx.notify();
                            }
                        })),
                );
                for (seg, path) in rel_parts {
                    crumb_row = crumb_row.child(
                        BreadcrumbItem::new(seg)
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.home.browse_dir.as_ref() != Some(&path) {
                                    this.home.browse_dir = Some(path.clone());
                                    this.home.tab_nav_dir = motion::ViewDirection::Right;
                                    this.home.tab_anim_epoch = this.home.tab_anim_epoch.wrapping_add(1);
                                    this.refresh_home_data(cx);
                                    cx.notify();
                                }
                            })),
                    );
                }
            } else {
                crumb_row = crumb_row.child(BreadcrumbItem::new(locale.text("home_title")));
            }
        } else {
            crumb_row = crumb_row.child(BreadcrumbItem::new(locale.text("home_tab_recent")));
        }

        // 没在筛选时写文件夹里的实际篇数；下面的列表最多只列 200 篇
        let listed_total = if self.home.tab == HomeTab::AllDocs && query.is_empty() {
            self.home.snapshot.dir_doc_total
        } else {
            docs.len()
        };
        let list_capped = listed_total > docs.len();
        // 透明页头行（面包屑 + 文档数量徽标），无底色条遮挡右侧大卡片顶部圆角；
        // 搜索、排序与视图切换已统一收进窗口顶栏右侧。
        let header_row = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(crumb_row)
                    .child(
                        Tag::custom(pal.muted_surface, pal.text_muted, pal.subtle_border)
                            .xsmall()
                            .rounded_full()
                            .flex_shrink_0()
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(11.5))
                            .child(locale.format("home_doc_count", "count", &listed_total)),
                    ),
            );

        // 子文件夹卡片区（含新建的空目录）
        let tab_epoch = self.home.tab_anim_epoch;
        let folders_section = (!folders.is_empty()).then(|| {
            let mut wrap = div().w_full().flex().flex_wrap().gap(px(12.));
            for (ix, folder) in folders.iter().enumerate() {
                let target_path = folder.path.clone();
                let ctx_folder_path = folder.path.clone();
                let folder_key = flip_path_key(1, &folder.path);
                let count_label = locale.format("home_doc_count", "count", &folder.doc_count);
                let folder_card = h_flex()
                    .id(("home-folder", folder_key))
                    .w(px(224.))
                    .items_center()
                    .gap(px(11.))
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(px(12.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .shadow(card_shadow.clone())
                    .cursor_pointer()
                    .hover(move |s| s.border_color(pal.accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.home.browse_dir = Some(target_path.clone());
                        this.home.tab_nav_dir = motion::ViewDirection::Left;
                        this.home.tab_anim_epoch = this.home.tab_anim_epoch.wrapping_add(1);
                        this.refresh_home_data(cx);
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let entries = this.tree_entry_menu(ctx_folder_path.clone(), true, cx);
                            this.open_context_menu(menu_key("home-folder", ix as u64), ev.position, entries, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(34.))
                            .rounded(px(8.))
                            .bg(pal.accent.opacity(0.11))
                            .flex_shrink_0()
                            .child(
                                Icon::default()
                                    .path("icons/folder.svg")
                                    .size(px(16.))
                                    .text_color(pal.accent),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(folder.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child(count_label),
                            ),
                    )
                    .child(
                        Icon::default()
                            .path("icons/chevron-right.svg")
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(pal.text_dimmed),
                    );
                wrap = wrap.child(motion::flip_item(
                    &flip_scope,
                    folder_key,
                    motion::SPRING_MORPH,
                    motion::stagger_enter(
                        folder_card,
                        (
                            "home-folder-in",
                            tab_epoch.wrapping_mul(0x9e37_79b9).wrapping_add(folder_key),
                        ),
                        ix,
                        8,
                        8.0,
                    ),
                ));
            }
            v_flex()
                .w_full()
                .gap(px(10.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_muted)
                                .child(locale.text("home_folders_heading")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(pal.text_dimmed)
                                .child(folders.len().to_string()),
                        ),
                )
                .child(wrap)
        });

        // 文档主体：带清晰标题分组与三层投影卡片
        let doc_count = docs.len();
        let docs_body: AnyElement = if docs.is_empty() {
            let title_text = if !query.is_empty() {
                locale.text("home_no_match")
            } else if self.home.tab == HomeTab::Recent {
                locale.text("home_empty_recent_title")
            } else if self.folder_root.is_none() {
                locale.text("home_empty_folder_title")
            } else {
                locale.text("home_empty_docs_title")
            };
            let can_search_workspace = self.folder_root.is_some();
            let desc_text = if !query.is_empty() && can_search_workspace {
                locale.text("home_no_match_desc")
            } else if !query.is_empty() {
                locale.text("home_no_match_desc_no_folder")
            } else {
                locale.text("home_empty_desc")
            };
            let actions = h_flex().items_center().gap(px(10.));
            let actions = if query.is_empty() {
                actions
                    .child(
                        action_button("home-empty-new")
                            .primary()
                            .icon(lucide_icon("icons/file-plus.svg"))
                            .label(locale.text("home_new_doc"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_file_immediate(window, cx);
                            })),
                    )
                    .child(
                        action_button("home-empty-folder")
                            .outline()
                            .icon(lucide_icon("icons/folder-open.svg"))
                            .label(locale.text("open_folder"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_folder_dialog(window, cx);
                            })),
                    )
                    .child(
                        action_button("home-empty-sample")
                            .ghost()
                            .icon(lucide_icon("icons/sparkles.svg"))
                            .label(locale.text("home_try_sample"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_welcome_sample(window, cx);
                            })),
                    )
            } else {
                // 这里只筛选了当前列表：没有结果时可以带着同一个词去搜整个工作区
                actions
                    .when(can_search_workspace, |d| {
                        d.child(
                            action_button("home-search-workspace")
                                .primary()
                                .icon(lucide_icon("icons/search.svg"))
                                .label(locale.text("home_search_workspace"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_global_search(window, cx);
                                })),
                        )
                    })
                    .child(
                        action_button("home-clear-search")
                            .outline()
                            .icon(lucide_icon("icons/x.svg"))
                            .label(locale.text("home_clear_search"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_home_search(window, cx);
                            })),
                    )
            };
            Empty::new()
                .w_full()
                .py(px(60.))
                .px(px(24.))
                .gap(px(14.))
                .rounded(px(14.))
                .bg(pal.card_surface)
                .border_1()
                .border_color(pal.border)
                .shadow(card_shadow.clone())
                .header(
                    EmptyHeader::new()
                        .media(
                            EmptyMedia::new()
                                .with_variant(EmptyMediaVariant::Icon)
                                .size(px(46.))
                                .rounded(px(12.))
                                .bg(pal.muted_surface)
                                .child(
                                    Icon::default()
                                        .path("icons/file-text.svg")
                                        .size(px(20.))
                                        .text_color(pal.text_muted),
                                ),
                        )
                        .title(
                            EmptyTitle::new()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text)
                                .child(title_text),
                        )
                        .description(
                            EmptyDescription::new()
                                .text_size(px(12.5))
                                .text_color(pal.text_muted)
                                .child(desc_text),
                        ),
                )
                .content(
                    EmptyContent::new().pt(px(4.)).child(actions),
                )
                .into_any_element()
        } else if self.prefs.home_grid {
            let mut grid = div().w_full().flex().flex_wrap().gap(px(16.));
            for (ix, item) in docs.into_iter().enumerate() {
                let open_path = item.path.clone();
                let ctx_path = item.path.clone();
                let card_key = flip_path_key(2, &item.path);
                let time_str = home::format_relative_time(item.modified_secs, is_zh);
                // “最近打开”跨工作区，底部写文档在哪；文件夹里的卡片写文件名
                let footer_label = if self.home.tab == HomeTab::Recent {
                    home::location_label(&item, &self.prefs.workspaces)
                } else {
                    item.file_name.clone()
                };
                let mut preview_lines = v_flex().gap(px(4.)).overflow_hidden();
                for line in item.preview_lines.iter().take(4) {
                    preview_lines = preview_lines.child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(19.))
                            .text_color(pal.text_muted)
                            .child(line.clone()),
                    );
                }
                if item.preview_lines.is_empty() {
                    preview_lines = preview_lines.child(
                        div()
                            .text_size(px(12.))
                            .text_color(pal.text_dimmed)
                            .child(locale.text("home_empty_preview")),
                    );
                }
                let card = v_flex()
                    .id(("home-doc-card", card_key))
                    .w(px(248.))
                    .h(px(208.))
                    .rounded(px(14.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .shadow(card_shadow.clone())
                    .overflow_hidden()
                    .cursor_pointer()
                    .hover(move |s| s.border_color(pal.accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let p = open_path.clone();
                        this.open_file_from_path(p.clone(), window, cx);
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .p(px(16.))
                            .gap(px(8.))
                            .overflow_hidden()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(item.title),
                            )
                            .child(preview_lines),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .px(px(16.))
                            .py(px(10.))
                            .rounded_b(px(13.))
                            .bg(pal.muted_surface.opacity(0.65))
                            .border_t_1()
                            .border_color(pal.subtle_border)
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .when(item.has_code, |d| {
                                        d.child(
                                            Icon::default()
                                                .path("icons/braces.svg")
                                                .size(px(12.))
                                                .flex_shrink_0()
                                                .text_color(pal.accent),
                                        )
                                    })
                                    .when(item.has_table, |d| {
                                        d.child(
                                            Icon::default()
                                                .path("icons/table.svg")
                                                .size(px(12.))
                                                .flex_shrink_0()
                                                .text_color(pal.text_muted),
                                        )
                                    })
                                    .when(item.has_image, |d| {
                                        d.child(
                                            Icon::default()
                                                .path("icons/image.svg")
                                                .size(px(12.))
                                                .flex_shrink_0()
                                                .text_color(pal.text_muted),
                                        )
                                    })
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_dimmed)
                                            .child(footer_label),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        Icon::default()
                                            .path("icons/clock.svg")
                                            .size(px(11.))
                                            .text_color(pal.text_dimmed),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_dimmed)
                                            .child(time_str),
                                    ),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            let entries = this.home_doc_menu(ctx_path.clone(), cx);
                            this.open_context_menu(menu_key("home-doc", 0), ev.position, entries, cx);
                        }),
                    );
                grid = grid.child(motion::flip_item(
                    &flip_scope,
                    card_key,
                    motion::SPRING_MORPH,
                    motion::stagger_enter(
                        card,
                        (
                            "home-doc-card-in",
                            tab_epoch.wrapping_mul(0x9e37_79b9).wrapping_add(card_key),
                        ),
                        ix,
                        10,
                        8.0,
                    ),
                ));
            }
            v_flex()
                .w_full()
                .gap(px(12.))
                .child(motion::flip_item(
                    &flip_scope,
                    DOCS_HEADING_FLIP_KEY,
                    motion::SPRING_MORPH,
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text_muted)
                                .child(locale.text("home_docs_heading")),
                        )
                        .child(
                            div().text_xs().text_color(pal.text_dimmed).child(if list_capped {
                                locale.format("home_docs_capped", "count", &doc_count)
                            } else {
                                doc_count.to_string()
                            }),
                        ),
                ))
                .child(grid)
                .into_any_element()
        } else {
            let total_rows = docs.len();
            let mut table = v_flex()
                .w_full()
                .rounded(px(12.))
                .bg(pal.card_surface)
                .border_1()
                .border_color(pal.border)
                .shadow(card_shadow.clone())
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(9.))
                        .rounded_t(px(11.))
                        .bg(pal.muted_surface)
                        .border_b_1()
                        .border_color(pal.border)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text_muted)
                        .child(div().flex_1().min_w_0().child(locale.text("home_col_name")))
                        .child(div().w(px(130.)).child(locale.text("home_col_location")))
                        .child(div().w(px(110.)).child(locale.text("home_col_modified")))
                        .child(
                            div()
                                .w(px(72.))
                                .text_right()
                                .child(locale.text("home_col_size")),
                        ),
                );
            for (ix, item) in docs.into_iter().enumerate() {
                let open_path = item.path.clone();
                let ctx_path = item.path.clone();
                let is_last = ix + 1 == total_rows;
                let time_str = home::format_relative_time(item.modified_secs, is_zh);
                let size_str = home::format_file_size(item.size_bytes);
                let location = if self.home.tab == HomeTab::Recent {
                    home::location_label(&item, &self.prefs.workspaces)
                } else {
                    item.parent_label.clone()
                };
                let first_line = item.preview_lines.first().cloned().unwrap_or_default();
                table = table.child(
                    h_flex()
                        .id(("home-doc-row", ix))
                        .w_full()
                        .items_center()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(11.))
                        .when(!is_last, |d| d.border_b_1().border_color(pal.subtle_border))
                        .when(is_last, |d| d.rounded_b(px(11.)))
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let p = open_path.clone();
                            this.open_file_from_path(p.clone(), window, cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                let entries = this.home_doc_menu(ctx_path.clone(), cx);
                                this.open_context_menu(
                                    menu_key("home-doc-row", ix as u64),
                                    ev.position,
                                    entries,
                                    cx,
                                );
                            }),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    Icon::default()
                                        .path("icons/file-text.svg")
                                        .size(px(15.))
                                        .flex_shrink_0()
                                        .text_color(pal.text_muted),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pal.text)
                                                .child(item.title),
                                        )
                                        .when(!first_line.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(11.5))
                                                    .text_color(pal.text_dimmed)
                                                    .child(first_line),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .w(px(130.))
                                .truncate()
                                .text_size(px(12.))
                                .text_color(pal.text_muted)
                                .child(location),
                        )
                        .child(
                            div()
                                .w(px(110.))
                                .text_size(px(12.))
                                .text_color(pal.text_muted)
                                .child(time_str),
                        )
                        .child(
                            div()
                                .w(px(72.))
                                .text_right()
                                .text_size(px(12.))
                                .text_color(pal.text_dimmed)
                                .child(size_str),
                        ),
                );
            }
            let table = motion::flip_item(&flip_scope, DOCS_TABLE_FLIP_KEY, motion::SPRING_MORPH, table);
            v_flex()
                .w_full()
                .gap(px(10.))
                .when(list_capped, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(pal.text_dimmed)
                            .child(locale.format("home_docs_capped", "count", &doc_count)),
                    )
                })
                .child(table)
                .into_any_element()
        };

        let inner = v_flex()
            .w_full()
            .max_w(px(1120.))
            .mx_auto()
            .px(px(28.))
            .pt(px(22.))
            .pb(px(28.))
            .gap(px(22.))
            .child(header_row)
            .when_some(folders_section, |d, sec| d.child(sec))
            .child(docs_body);

        div()
            .w_full()
            .child(motion::flip_container(&flip_scope, inner))
    }
}
