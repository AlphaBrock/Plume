//! 主页右侧文档内容区：页头（位置、搜索、排序、视图）、“继续写”、宫格和列表、空状态。
//! 每一行的位置由 `layout` 算好，这里只画看得见的那些。

use std::path::{Path, PathBuf};

use gpui_kit::{
    AnyElement, Context, Div, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Stateful, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::breadcrumb::{Breadcrumb, BreadcrumbItem};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::empty::{
    Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;

use super::layout::{self, CARD_GAP, CARD_H, CONTINUE_H, HomeLayout, HomePage, HomeRow, RowKind};
use crate::storage;
use crate::storage::home::{self, HomeDocItem, HomeFolderItem, HomeSort, PreviewLine};
use crate::storage::sidebar;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::home_ops::{CONTENT_PAD_BOTTOM, CONTENT_PAD_TOP, CONTENT_PAD_X, HomeItems};
use crate::workspace::types::{HomeTab, action_button, lucide_icon};

/// 按路径生成稳定的 FLIP 卡片标识，保证排序、筛选、快捷键抽屉开关或窗口缩放时同一卡片身份不变。
fn path_key(path: &Path) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 画一行时到处要用的东西
#[derive(Clone, Copy)]
pub(super) struct RowStyle<'a> {
    pub(super) pal: Palette,
    locale: Locale,
    page: HomePage,
    /// 内容窄：列表只留名称和时间
    compact: bool,
    /// 列出的文档不都在同一个文件夹，要写位置
    mixed_folders: bool,
    /// 搜索词（小写），不在搜索时为空
    query: &'a str,
    /// 列表和宫格互相变形时标题由外面单独画，这里只留出位置
    pub(super) hide_title: bool,
}

/// 页头第二行里按钮的外框。边框放在外层，按钮悬停时才不会把它盖掉
fn option_frame(pal: Palette) -> Div {
    h_flex()
        .h(px(OPTION_H))
        .items_center()
        .rounded(px(OPTION_RADIUS))
        .bg(pal.card_surface)
        .border_1()
        .border_color(pal.border)
}

/// 这一行是不是贴着表格底板的上边、下边
#[derive(Clone, Copy)]
pub(super) struct TableEdges {
    pub(super) top: bool,
    pub(super) bottom: bool,
}

pub(super) fn table_edges(layout: &HomeLayout, y: f32, h: f32) -> TableEdges {
    TableEdges {
        top: layout.tables.iter().any(|(ty, _)| (y - ty).abs() < 0.5),
        bottom: layout.tables.iter().any(|(ty, th)| (y + h - ty - th).abs() < 0.5),
    }
}

/// 摘要里的一行，任务项前面画出勾没勾
fn preview_line(text: String, task: Option<bool>, color: Hsla) -> Div {
    h_flex()
        .min_w_0()
        .items_center()
        .gap(px(5.))
        .text_size(px(12.))
        .text_color(color)
        .when_some(task, |d, done| {
            let icon = if done { "icons/square-check.svg" } else { "icons/square.svg" };
            d.child(Icon::default().path(icon).size(px(12.)).flex_shrink_0().text_color(color))
        })
        .child(div().flex_1().min_w_0().truncate().child(text))
}

/// 卡片多高、摘要几行；变形途中标题还要挪到列表行里标题的位置
#[derive(Clone, Copy)]
pub(super) struct CardShape {
    pub(super) height: f32,
    pub(super) lines: usize,
    pub(super) title_shift: (f32, f32),
}

impl CardShape {
    pub(super) const GRID: Self = Self { height: CARD_H, lines: 3, title_shift: (0.0, 0.0) };
    pub(super) const CONTINUE: Self = Self { height: CONTINUE_H, lines: 2, title_shift: (0.0, 0.0) };
}

impl MarkdownWorkspace {
    /// 固定在内容区顶部的两行：在哪和搜索；篇数和列表的选项
    pub(super) fn render_home_header(
        &self,
        pal: Palette,
        locale: Locale,
        items: &HomeItems,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = match items.page {
            HomePage::Recent => Some(self.home.snapshot.recent_page_total()),
            HomePage::Library => self.folder_root.as_ref().map(|_| self.home.snapshot.dir_doc_total),
            HomePage::Search => Some(items.docs.len()),
        };
        let in_folder = items.page == HomePage::Library && self.folder_root.is_some();
        let search = Input::new(&self.home_search_input).text_size(px(13.)).cleanable(true).prefix(
            Icon::default()
                .path("icons/search.svg")
                .size(px(14.))
                .flex_shrink_0()
                .text_color(pal.text_dimmed),
        );
        let title_row = h_flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(
                // 键盘打开当前文件夹的菜单时挂在标题下面
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.menu_trigger(menu_key("home-dir", 0), self.render_home_title(locale, items.page, cx))),
            )
            .child(div().w(px(260.)).flex_shrink_0().child(search));
        // 篇数和只管下面这份列表的选项
        let options_row = h_flex()
            .h(px(OPTION_H))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .text_size(px(12.))
            .text_color(pal.text_dimmed)
            .child(div().children(count.map(|count| locale.format("home_doc_count", "count", &count))))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(10.))
                    .when(in_folder, |d| {
                        d.child(
                            Checkbox::new("home-subfolders")
                                .xsmall()
                                .text_size(px(12.))
                                .label(locale.text("home_include_subfolders"))
                                .checked(self.prefs.home_subfolders)
                                .on_change(cx.listener(|this, on: &bool, _, cx| this.set_home_subfolders(*on, cx))),
                        )
                    })
                    // “最近”固定按打开顺序，搜索结果按匹配程度，都不能改排序
                    .when(in_folder, |d| d.child(self.render_home_sort_button(pal, locale, cx)))
                    .child(self.render_home_view_switch(pal, locale, cx)),
            );
        v_flex()
            .w_full()
            .max_w(px(1120.))
            .mx_auto()
            .flex_shrink_0()
            .gap(px(8.))
            .px(px(CONTENT_PAD_X))
            .pt(px(16.))
            .pb(px(8.))
            .child(title_row)
            .child(options_row)
    }

    /// 写着当前排序方式的按钮，点开是排序菜单
    fn render_home_sort_button(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Div {
        let key = menu_key("home-sort", 0);
        let label = match self.prefs.home_sort {
            HomeSort::Modified => locale.text("home_sort_modified"),
            HomeSort::Name => locale.text("home_sort_name"),
        };
        let button = Button::new("btn-home-sort")
            .ghost()
            .h(px(OPTION_H - 2.))
            .px(px(9.))
            .rounded(px(OPTION_RADIUS - 1.))
            .tooltip(locale.text("tip_home_sort"))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(label)
                    .child(
                        Icon::default()
                            .path(self.home_sort_arrow())
                            .size(px(12.))
                            .flex_shrink_0()
                            .text_color(pal.text_muted),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let entries = this.home_sort_menu(cx);
                this.toggle_trigger_menu(key, gpui_kit::Anchor::TopRight, entries, cx);
            }));
        option_frame(pal).child(self.menu_trigger(key, button))
    }

    /// 列表和宫格并排放，正在用的那个有底色
    fn render_home_view_switch(&self, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> Div {
        const OPTION_W: f32 = 28.0;
        const GAP: f32 = 2.0;
        // 底色跟着内容的过渡一起滑过去
        let at = match self.home.moving_view_morph() {
            Some(morph) => morph.progress(),
            None => f32::from(u8::from(self.prefs.home_grid)),
        };
        let lens = div()
            .absolute()
            .top(px(GAP))
            .left(px(GAP + at * (OPTION_W + GAP)))
            .w(px(OPTION_W))
            .h(px(OPTION_H - 6.))
            .rounded(px(OPTION_RADIUS - 2.))
            .bg(pal.popover_active_bg);
        let option = |id: &'static str, icon: &'static str, tip: &'static str, grid: bool| {
            let active = self.prefs.home_grid == grid;
            Button::new(id)
                .ghost()
                .w(px(OPTION_W))
                .h(px(OPTION_H - 6.))
                .p_0()
                .rounded(px(OPTION_RADIUS - 2.))
                .selected(active)
                .when(active, |b| b.bg(gpui_kit::transparent_black()))
                .tooltip(tip)
                .child(
                    Icon::default()
                        .path(icon)
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(if active { pal.accent } else { pal.text_dimmed }),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.set_home_grid(grid, window, cx)))
        };
        option_frame(pal)
            .relative()
            .gap(px(GAP))
            .px(px(GAP))
            .child(lens)
            .child(option("btn-home-list", "icons/list.svg", locale.text("tip_home_list"), false))
            .child(option("btn-home-grid", "icons/layout-grid.svg", locale.text("tip_home_grid"), true))
    }

    fn home_sort_arrow(&self) -> &'static str {
        if self.prefs.home_sort_desc { "icons/arrow-down.svg" } else { "icons/arrow-up.svg" }
    }

    fn render_home_title(&self, locale: Locale, page: HomePage, cx: &mut Context<Self>) -> Breadcrumb {
        let row = Breadcrumb::new()
            .items_center()
            .flex_wrap()
            .min_w_0()
            .text_size(px(17.))
            .font_weight(FontWeight::SEMIBOLD);
        let root = match page {
            HomePage::Recent => return row.child(BreadcrumbItem::new(locale.text("home_tab_recent"))),
            HomePage::Search => return row.child(BreadcrumbItem::new(locale.text("home_search_results"))),
            HomePage::Library => match &self.folder_root {
                Some(root) => root,
                None => return row.child(BreadcrumbItem::new(locale.text("home_title"))),
            },
        };
        let shown = self.home.shown_dir().filter(|d| sidebar::path_within(d, root)).unwrap_or(root);
        let depth = root.components().count();
        // 从根目录到当前文件夹，每一段都能点
        let mut trail: Vec<PathBuf> = shown
            .ancestors()
            .take_while(|p| p.components().count() >= depth)
            .map(Path::to_path_buf)
            .collect();
        trail.reverse();
        // 每一段左右有 6px 留白，往左挪一点，文字和下面的列表对齐
        trail.into_iter().fold(row.ml(px(-6.)), |row, dir| {
            let name = dir.file_name().unwrap_or(dir.as_os_str()).to_string_lossy().into_owned();
            row.child(
                BreadcrumbItem::new(name)
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.home.shown_dir() != Some(&dir) {
                            this.open_home_dir(dir.clone(), true, window, cx);
                        }
                    })),
            )
        })
    }

    /// 会滚动的部分
    pub(super) fn render_home_doc_area(
        &self,
        pal: Palette,
        locale: Locale,
        query: &str,
        items: &HomeItems,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let content = div()
            .w_full()
            .max_w(px(1120.))
            .mx_auto()
            .px(px(CONTENT_PAD_X))
            .pt(px(CONTENT_PAD_TOP))
            .pb(px(CONTENT_PAD_BOTTOM));
        if items.is_empty() {
            let searching = items.page == HomePage::Search;
            // 还没扫完、还没搜完时不下“没有”的结论
            let settled = self.home.loaded
                && (!searching || self.folder_root.is_none() || self.home.search.answers(query));
            return content.when(settled, |d| d.child(self.render_home_empty(pal, locale, items.page, cx))).when(
                !settled && searching,
                |d| d.child(div().text_xs().text_color(pal.text_dimmed).child(locale.text("home_searching"))),
            );
        }

        // 换页面、换文件夹、切换宫格和列表时重置，避免卡片从别的页面的位置飞过来；
        // 排序、窗口缩放、快捷键抽屉开合时不重置，卡片平滑移到新位置。
        let flip_epoch = self.view_anim_epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.home.tab_anim_epoch.wrapping_mul(0xbf58_476d_1ce4_e5b9)
            ^ u64::from(self.prefs.home_grid);
        let flip = motion::flip_scope("home-cards-flip", flip_epoch, window, cx);
        let (view_w, view_h) = self.home_viewport(window);
        let style = RowStyle {
            pal,
            locale,
            page: items.page,
            compact: layout::is_compact(Self::home_content_width(view_w)),
            mixed_folders: items.page != HomePage::Library || self.home.snapshot.subfolders,
            query,
            hide_title: false,
        };
        if let Some(morph) = self.home.moving_view_morph() {
            return content.child(self.render_home_morph(style, items, morph, &flip, window, cx));
        }
        let layout = self.home_layout(items, self.prefs.home_grid, window);
        let top = (-f32::from(self.home.scroll.offset().y)).clamp(0.0, Self::home_max_scroll(&layout, view_h));

        let mut canvas = div().relative().w_full().h(px(layout.height));
        for (y, h) in &layout.tables {
            canvas = canvas.child(self.home_table_panel(pal, *y, *h, cx));
        }
        for row in layout.visible(top, view_h) {
            let edges = table_edges(&layout, row.y, row.h);
            let el = self.render_home_row(style, items, row, edges, &flip, cx);
            canvas = canvas.child(div().absolute().top(px(row.y)).left_0().right_0().h(px(row.h)).child(el));
        }
        content.child(motion::flip_container(&flip, canvas))
    }

    pub(super) fn render_home_row(
        &self,
        style: RowStyle,
        items: &HomeItems,
        row: &HomeRow,
        edges: TableEdges,
        flip: &motion::FlipScope,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowStyle { pal, locale, .. } = style;
        let heading = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_muted)
                .child(text)
                .into_any_element()
        };
        let folders = items.folders.len();
        match row.kind {
            RowKind::ContinueHeading => heading(locale.text("home_continue_heading")),
            RowKind::PinnedHeading => heading(locale.text("home_pinned_heading")),
            RowKind::RecentHeading => heading(locale.text("home_recent_heading")),
            RowKind::CappedNote => div()
                .text_xs()
                .text_color(pal.text_dimmed)
                .child(locale.format("home_docs_capped", "count", &items.docs.len()))
                .into_any_element(),
            RowKind::TableHead => self.render_home_table_head(style, cx).into_any_element(),
            RowKind::Folder => self.render_home_folder_row(style, items.folders[row.items.start], edges, cx),
            RowKind::Doc => self.render_home_doc_row(style, items.docs[row.items.start - folders], edges, cx),
            RowKind::Cards { columns, continue_writing } => {
                let shape = if continue_writing { CardShape::CONTINUE } else { CardShape::GRID };
                let mut cells = h_flex().size_full().gap(px(CARD_GAP));
                for ix in row.items.clone() {
                    let item = items.docs[ix - folders];
                    let card = self.render_home_card(style, item, shape, cx);
                    cells = cells.child(motion::flip_item(flip, path_key(&item.path), motion::SPRING_MORPH, card));
                }
                // 最后一排不满时补空位，卡片宽度和上面几排一样；“继续写”的卡片平分整行
                let blanks = if continue_writing { 0 } else { columns - row.items.len() };
                cells
                    .children((0..blanks).map(|_| div().flex_1().min_w_0()))
                    .into_any_element()
            }
            RowKind::SearchBodies => self.render_home_search_bodies(style, cx),
        }
    }

    /// 文件库的表头：点名称或时间按它排序，再点一次反向
    fn home_sort_head(&self, pal: Palette, text: &'static str, sort: HomeSort, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.prefs.home_sort == sort;
        let arrow = self.home_sort_arrow();
        h_flex()
            .id(text)
            .h_full()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .when(active, |d| d.text_color(pal.text_muted))
            .hover(move |s| s.text_color(pal.text))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.prefs.sort_home_by(sort);
                storage::save_prefs(&this.prefs);
                cx.notify();
            }))
            .child(text)
            .when(active, |d| {
                d.child(Icon::default().path(arrow).size(px(12.)).flex_shrink_0().text_color(pal.text_muted))
            })
    }

    fn render_home_table_head(&self, style: RowStyle, cx: &mut Context<Self>) -> Div {
        let RowStyle { pal, locale, .. } = style;
        let name = locale.text("home_col_name");
        let (name, time) = match style.page {
            HomePage::Library => (
                self.home_sort_head(pal, name, HomeSort::Name, cx).into_any_element(),
                self.home_sort_head(pal, locale.text("home_col_modified"), HomeSort::Modified, cx).into_any_element(),
            ),
            HomePage::Recent => (name.into_any_element(), locale.text("home_col_opened").into_any_element()),
            HomePage::Search => (name.into_any_element(), locale.text("home_col_modified").into_any_element()),
        };
        h_flex()
            .size_full()
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(pal.text_dimmed)
            .child(h_flex().flex_1().min_w_0().h_full().child(name))
            .when(style.shows_location(), |d| {
                d.child(div().w(px(LOCATION_W)).child(locale.text("home_col_location")))
            })
            .child(h_flex().w(px(TIME_W)).flex_shrink_0().h_full().child(time))
            .when(!style.compact, |d| {
                d.child(div().w(px(SIZE_W)).text_right().child(locale.text("home_col_size")))
            })
    }

    /// 列表里一行的外壳：悬停、按下、选中的底色，首尾两行跟着底板的圆角
    fn home_row_shell(&self, pal: Palette, path: &Path, edges: TableEdges) -> Stateful<Div> {
        let selected = self.home.selected.as_deref() == Some(path);
        h_flex()
            .id(("home-row", path_key(path)))
            // 底板的描边占 1px，底色不盖住它
            .mx(px(1.))
            .h_full()
            .items_center()
            .gap(px(12.))
            .px(px(15.))
            .when(edges.top, |d| d.rounded_t(px(11.)))
            .when(edges.bottom, |d| d.rounded_b(px(11.)))
            .when(!edges.bottom, |d| d.border_b_1().border_color(pal.subtle_border))
            .cursor_pointer()
            .when(selected, |d| d.bg(pal.popover_active_bg))
            .when(!selected, |d| d.hover(move |s| s.bg(pal.hover_bg)))
            .active(move |s| s.bg(pal.popover_active_bg))
    }

    pub(super) fn render_home_folder_row(
        &self,
        style: RowStyle,
        folder: &HomeFolderItem,
        edges: TableEdges,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowStyle { pal, locale, .. } = style;
        let (target, ctx_path) = (folder.path.clone(), folder.path.clone());
        self.home_row_shell(pal, &folder.path, edges)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_home_dir(target.clone(), true, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let entries = this.tree_entry_menu(ctx_path.clone(), true, cx);
                    this.open_context_menu(menu_key("home-folder", path_key(&ctx_path)), ev.position, entries, cx);
                }),
            )
            .child(
                Icon::default()
                    .path("icons/folder.svg")
                    .size(px(15.))
                    .flex_shrink_0()
                    .text_color(pal.accent),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text)
                    .child(folder.name.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .text_color(pal.text_dimmed)
                    .child(locale.format("home_doc_count", "count", &folder.doc_count)),
            )
            .into_any_element()
    }

    /// 图钉：置顶的一直显示，其余的鼠标移到这一行或这张卡片上才出现
    fn home_pin_button(&self, style: RowStyle, path: &Path, cx: &mut Context<Self>) -> Div {
        let RowStyle { pal, locale, .. } = style;
        let pinned = self.prefs.is_pinned(path);
        let target = path.to_path_buf();
        div()
            .flex_shrink_0()
            .when(!pinned, |d| d.invisible().group_hover(HOME_ITEM_GROUP, |s| s.visible()))
            // 按图钉不算按下这一行
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new(("home-pin", path_key(path)))
                    .ghost()
                    .size(px(22.))
                    .p_0()
                    .tooltip(if pinned { locale.text("home_unpin") } else { locale.text("home_pin") })
                    .child(
                        Icon::default()
                            .path("icons/pin.svg")
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(if pinned { pal.accent } else { pal.text_dimmed }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_home_pin(&target, cx);
                    })),
            )
    }

    /// 这一页要写的时间：“最近”写打开时间（旧版本留下的记录没有），其余写修改时间
    fn home_doc_time(&self, style: RowStyle, item: &HomeDocItem) -> Option<String> {
        let secs = match style.page {
            HomePage::Recent => self.prefs.opened_secs(&item.path)?,
            HomePage::Library | HomePage::Search => item.modified_secs,
        };
        Some(home::format_relative_time(secs, style.locale == Locale::Chinese))
    }

    /// 打开和右键菜单，列表行和卡片一样
    fn with_doc_actions(el: Stateful<Div>, path: &Path, cx: &mut Context<Self>) -> Stateful<Div> {
        let (open_path, ctx_path) = (path.to_path_buf(), path.to_path_buf());
        el.group(HOME_ITEM_GROUP).on_click(cx.listener(move |this, _, window, cx| {
            this.open_file_from_path(open_path.clone(), window, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                let entries = this.home_doc_menu(ctx_path.clone(), cx);
                this.open_context_menu(menu_key("home-doc", path_key(&ctx_path)), ev.position, entries, cx);
            }),
        )
    }

    pub(super) fn render_home_doc_row(
        &self,
        style: RowStyle,
        item: &HomeDocItem,
        edges: TableEdges,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = style.pal;
        let row = Self::with_doc_actions(self.home_row_shell(pal, &item.path, edges), &item.path, cx);
        row.child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(12.))
                .child(
                    Icon::default()
                        .path("icons/file-text.svg")
                        .size(px(15.))
                        .flex_shrink_0()
                        .text_color(pal.text_muted),
                )
                .child(
                    // 标题和摘要放在一行：标题优先，剩下的地方给摘要
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(10.))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w_full()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text)
                                .when(style.hide_title, |d| d.invisible())
                                .child(item.title.clone()),
                        )
                        .children(style.snippet(item).map(|line| {
                            preview_line(line.text.clone(), line.task, pal.text_dimmed).flex_1()
                        })),
                )
                .child(self.home_pin_button(style, &item.path, cx)),
        )
        .when(style.shows_location(), |d| {
            d.child(
                div()
                    .w(px(LOCATION_W))
                    .flex_shrink_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(home::location_label(item, &self.prefs.workspaces)),
            )
        })
        .child(
            div()
                .w(px(TIME_W))
                .flex_shrink_0()
                .text_size(px(12.))
                .text_color(pal.text_muted)
                .child(self.home_doc_time(style, item).unwrap_or_else(|| "—".into())),
        )
        .when(!style.compact, |d| {
            d.child(
                div()
                    .w(px(SIZE_W))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(12.))
                    .text_color(pal.text_dimmed)
                    .child(home::format_file_size(item.size_bytes)),
            )
        })
        .into_any_element()
    }

    pub(super) fn render_home_card(
        &self,
        style: RowStyle,
        item: &HomeDocItem,
        shape: CardShape,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let RowStyle { pal, locale, .. } = style;
        // 同一个文件夹里的卡片写文件名；跨文件夹时写文档在哪
        let footer = if style.mixed_folders {
            home::location_label(item, &self.prefs.workspaces)
        } else {
            item.file_name.clone()
        };
        let time = self.home_doc_time(style, item);
        let selected = self.home.selected.as_deref() == Some(item.path.as_path());
        // 卡片变形途中很矮：放不下的行整行裁掉，不压扁
        let line = |text, task, color| preview_line(text, task, color).flex_shrink_0().line_height(px(19.));
        let mut preview = v_flex().min_h_0().gap(px(3.)).overflow_hidden();
        if item.preview_lines.is_empty() {
            preview = preview.child(line(locale.text("home_empty_preview").to_string(), None, pal.text_dimmed));
        } else {
            for PreviewLine { text, task } in item.preview_lines.iter().take(shape.lines) {
                preview = preview.child(line(text.clone(), *task, pal.text_muted));
            }
        }
        let badge = |icon: &'static str, color| {
            Icon::default().path(icon).size(px(12.)).flex_shrink_0().text_color(color)
        };
        let card = v_flex()
            .id(("home-doc-card", path_key(&item.path)))
            .flex_1()
            .min_w_0()
            .h(px(shape.height))
            .rounded(px(14.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(if selected { pal.accent } else { pal.border })
            .shadow(theme::card_shadow(cx))
            .overflow_hidden()
            .cursor_pointer()
            .hover(move |s| s.border_color(pal.accent))
            .active(move |s| s.bg(pal.muted_surface).border_color(pal.accent))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .pl(px(16. + shape.title_shift.0))
                    .pr(px(16.))
                    .pt(px(14. + shape.title_shift.1))
                    .gap(px(7.))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            // 图钉比标题高一点，不把摘要往下推
                            .h(px(20.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .when(style.hide_title, |d| d.invisible())
                                    .child(item.title.clone()),
                            )
                            .child(self.home_pin_button(style, &item.path, cx).mr(px(-6.))),
                    )
                    .child(preview),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(8.))
                    .rounded_b(px(13.))
                    .bg(pal.muted_surface.opacity(0.65))
                    .border_t_1()
                    .border_color(pal.subtle_border)
                    .text_size(px(11.5))
                    .text_color(pal.text_dimmed)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.))
                            .when(item.has_code, |d| d.child(badge("icons/braces.svg", pal.accent)))
                            .when(item.has_table, |d| d.child(badge("icons/table.svg", pal.text_muted)))
                            .when(item.has_image, |d| d.child(badge("icons/image.svg", pal.text_muted)))
                            .child(div().min_w_0().truncate().child(footer)),
                    )
                    .children(time.map(|time| {
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.))
                            .child(Icon::default().path("icons/clock.svg").size(px(11.)).text_color(pal.text_dimmed))
                            .child(time)
                    })),
            );
        Self::with_doc_actions(card, &item.path, cx)
    }

    /// 搜索结果最下面：带着同一个词去搜正文
    fn render_home_search_bodies(&self, style: RowStyle, cx: &mut Context<Self>) -> AnyElement {
        let pal = style.pal;
        let typed = self.home_search_input.read(cx).value().trim().to_string();
        h_flex()
            .id("home-search-bodies")
            .size_full()
            .items_center()
            .gap(px(10.))
            .px(px(16.))
            .rounded(px(10.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(pal.text_muted)
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .active(move |s| s.bg(pal.popover_active_bg))
            .on_click(cx.listener(|this, _, window, cx| this.open_global_search(window, cx)))
            .child(
                Icon::default()
                    .path("icons/search.svg")
                    .size(px(14.))
                    .flex_shrink_0()
                    .text_color(pal.text_dimmed),
            )
            .child(div().min_w_0().truncate().child(style.locale.format("home_search_bodies", "query", &typed)))
            .child(div().flex_shrink_0().text_size(px(11.5)).text_color(pal.text_dimmed).child("Ctrl+Shift+F"))
            .into_any_element()
    }

    fn render_home_empty(&self, pal: Palette, locale: Locale, page: HomePage, cx: &mut Context<Self>) -> AnyElement {
        let searching = page == HomePage::Search;
        let title_text = if searching {
            locale.text("home_no_match")
        } else if self.home.tab == HomeTab::Recent {
            locale.text("home_empty_recent_title")
        } else if self.folder_root.is_none() {
            locale.text("home_empty_folder_title")
        } else {
            locale.text("home_empty_docs_title")
        };
        let can_search_workspace = self.folder_root.is_some();
        let desc_text = if searching && can_search_workspace {
            locale.text("home_no_match_desc")
        } else if searching {
            locale.text("home_no_match_desc_no_folder")
        } else {
            locale.text("home_empty_desc")
        };
        let actions = h_flex().items_center().gap(px(10.));
        let actions = if !searching {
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
            // 主页只搜标题和开头几行：没有结果时可以带着同一个词去搜正文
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
            .shadow(theme::card_shadow(cx))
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
    }
}

/// 鼠标在哪一行、哪张卡片上，决定图钉显不显示
const HOME_ITEM_GROUP: &str = "home-item";
/// 页头第二行里按钮的高度和圆角
const OPTION_H: f32 = 28.0;
const OPTION_RADIUS: f32 = 7.0;
const LOCATION_W: f32 = 170.0;
const TIME_W: f32 = 92.0;
const SIZE_W: f32 = 64.0;

impl RowStyle<'_> {
    fn shows_location(self) -> bool {
        self.mixed_folders && !self.compact
    }

    /// 标题后面的一句摘要；搜索时优先给出命中的那一行
    fn snippet(self, item: &HomeDocItem) -> Option<&PreviewLine> {
        let hit = (!self.query.is_empty())
            .then(|| item.preview_lines.iter().find(|l| l.text.to_lowercase().contains(self.query)))
            .flatten();
        hit.or(item.preview_lines.first())
    }
}
