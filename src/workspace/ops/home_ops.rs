//! 主页的操作：打开文件夹、搜索整个工作区、方向键选择和打开。

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::{App, AppContext, Context, KeyDownEvent, Window, point, px};

use crate::search;
use crate::storage::home::{self, HomeDocItem, HomeFolderItem, HomeSort};
use crate::storage::sidebar;
use crate::ui::theme;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::home_view::layout::{HomeLayout, HomeLayoutInput, HomePage, HomeStep};
use crate::workspace::types::HomeTab;

/// 输入停顿多久后才去读盘搜索；已经在内存里的文档不用等，立即筛出来
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(120);
/// 搜索结果里最多列几个文件夹
const MAX_FOLDER_HITS: usize = 20;

pub(in crate::workspace) const NAV_RAIL_W: f32 = 232.0;
const CONTENT_MAX_W: f32 = 1120.0;
pub(in crate::workspace) const CONTENT_PAD_X: f32 = 28.0;
/// 内容区滚动时第一行上面留的空
pub(in crate::workspace) const CONTENT_PAD_TOP: f32 = 6.0;

/// 主页内容区这一刻要列出的东西，已经筛好、排好
pub(in crate::workspace) struct HomeItems<'a> {
    pub(in crate::workspace) page: HomePage,
    pub(in crate::workspace) folders: Vec<&'a HomeFolderItem>,
    pub(in crate::workspace) docs: Vec<&'a HomeDocItem>,
    /// 文件夹里的文档没有全部列出来
    pub(in crate::workspace) capped: bool,
}

impl HomeItems<'_> {
    pub(in crate::workspace) fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.docs.is_empty()
    }

    fn path(&self, ix: usize) -> Option<&Path> {
        match self.folders.get(ix) {
            Some(f) => Some(&f.path),
            None => self.docs.get(ix - self.folders.len()).map(|d| d.path.as_path()),
        }
    }

    fn index_of(&self, path: &Path) -> Option<usize> {
        self.folders
            .iter()
            .map(|f| f.path.as_path())
            .chain(self.docs.iter().map(|d| d.path.as_path()))
            .position(|p| p == path)
    }
}

impl MarkdownWorkspace {
    /// 搜索框里的词，去掉首尾空白并转成小写
    pub(in crate::workspace) fn home_query(&self, cx: &App) -> String {
        self.home_search_input.read(cx).value().trim().to_lowercase()
    }

    pub(in crate::workspace) fn home_items(&self, cx: &App) -> HomeItems<'_> {
        let query = self.home_query(cx);
        let snapshot = &self.home.snapshot;
        if !query.is_empty() {
            // 后台结果没到之前先用手头的文档，到了以后再补上；两次用同一种排法，已有的结果不会乱跳
            let mut seen = HashSet::new();
            let mut hits: Vec<(u8, &HomeDocItem)> = self
                .home
                .search
                .docs()
                .iter()
                .chain(&snapshot.recent_docs)
                .chain(&snapshot.docs)
                .filter_map(|d| Some((home::match_rank(d, &query)?, d)))
                .filter(|(_, d)| seen.insert(d.path.as_path()))
                .collect();
            hits.sort_by_key(|(rank, d)| (*rank, Reverse(d.modified_secs)));
            return HomeItems {
                page: HomePage::Search,
                folders: snapshot
                    .tree
                    .iter()
                    .filter(|f| f.name.to_lowercase().contains(&query))
                    .take(MAX_FOLDER_HITS)
                    .collect(),
                docs: hits.into_iter().map(|(_, d)| d).collect(),
                capped: false,
            };
        }
        if self.home.tab == HomeTab::Recent {
            return HomeItems {
                page: HomePage::Recent,
                folders: Vec::new(),
                docs: snapshot.recent_docs.iter().collect(),
                capped: false,
            };
        }
        let mut docs: Vec<&HomeDocItem> = snapshot.docs.iter().collect();
        match self.prefs.home_sort {
            HomeSort::Modified => docs.sort_by_key(|d| d.modified_secs),
            HomeSort::Name => docs.sort_by_cached_key(|d| d.title.to_lowercase()),
        }
        if self.prefs.home_sort_desc {
            docs.reverse();
        }
        HomeItems {
            page: HomePage::Library,
            folders: snapshot.folders.iter().collect(),
            capped: snapshot.dir_doc_total > docs.len(),
            docs,
        }
    }

    pub(in crate::workspace) fn home_layout(&self, items: &HomeItems, window: &Window) -> HomeLayout {
        HomeLayout::new(HomeLayoutInput {
            page: items.page,
            grid: self.prefs.home_grid,
            width: Self::home_content_width(self.home_viewport(window).0),
            folders: items.folders.len(),
            docs: items.docs.len(),
            capped: items.capped,
            can_search_bodies: self.folder_root.is_some(),
        })
    }

    /// 内容区滚动视口的宽高：用上一帧量到的，还没画过时按窗口估算
    pub(in crate::workspace) fn home_viewport(&self, window: &Window) -> (f32, f32) {
        let size = self.home.scroll.bounds().size;
        if size.width > px(0.) {
            return (f32::from(size.width), f32::from(size.height));
        }
        let win = window.viewport_size();
        (f32::from(win.width) - NAV_RAIL_W - theme::GAP * 3.0, f32::from(win.height))
    }

    /// 内容本身的宽度（不含两侧留白）
    pub(in crate::workspace) fn home_content_width(viewport_w: f32) -> f32 {
        (viewport_w.min(CONTENT_MAX_W) - CONTENT_PAD_X * 2.0).max(0.0)
    }

    /// 在主页打开当前工作区里的一个文件夹
    pub(in crate::workspace) fn open_home_dir(&mut self, dir: PathBuf, animate: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_home_query(window, cx);
        self.home.go_to_dir(dir, animate);
        self.refresh_home_data(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn open_home_tab(&mut self, tab: HomeTab, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_home_query(window, cx);
        self.home.select_tab(tab);
        self.refresh_home_data(cx);
        cx.notify();
    }

    fn clear_home_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home_search_input.read(cx).value().is_empty() {
            return;
        }
        self.home_search_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.home_query_changed(cx);
    }

    /// Ctrl+F：焦点放到主页的搜索框
    pub(in crate::workspace) fn focus_home_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.home_search_input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    /// 清空搜索，焦点还给主页
    pub(in crate::workspace) fn close_home_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_home_query(window, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn home_query_changed(&mut self, cx: &mut Context<Self>) {
        self.home.content_replaced();
        self.run_home_search(SEARCH_DEBOUNCE, cx);
        cx.notify();
    }

    /// 在后台按搜索框里的词找整个工作区；没有词或没有工作区时只清掉旧结果
    pub(in crate::workspace) fn run_home_search(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let query = self.home_query(cx);
        let seq = self.home.search.begin(&query);
        let Some(root) = self.folder_root.clone().filter(|_| !query.is_empty()) else {
            return;
        };
        let cancelled = self.home.search.cancel_check(seq);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let (query, docs) = cx
                .background_spawn(async move {
                    let files = search::collect_markdown_files(&root, &cancelled);
                    let docs = home::find_docs(&files, &query, &cancelled);
                    (query, docs)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.home.search.accept(seq, query, docs) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 主页的方向键、回车、退格和 Esc。返回是否处理了；正在搜索框里改字时，左右和退格留给搜索框
    pub(in crate::workspace) fn handle_home_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = &ev.keystroke.modifiers;
        if !self.show_home || self.home.settings_open || m.control || m.platform || m.alt || m.shift {
            return false;
        }
        let editing_text = !self.home_search_input.read(cx).value().is_empty()
            && gpui_kit::Focusable::focus_handle(self.home_search_input.read(cx), cx).is_focused(window);
        let step = match ev.keystroke.key.as_str() {
            "up" => HomeStep::Up,
            "down" => HomeStep::Down,
            "left" if !editing_text => HomeStep::Left,
            "right" if !editing_text => HomeStep::Right,
            "home" if !editing_text => HomeStep::First,
            "end" if !editing_text => HomeStep::Last,
            "enter" => return self.open_home_selection(window, cx),
            // 按住退格删字时，删完了不接着往上级跳
            "backspace" if !editing_text => return !ev.is_held && self.home_go_up(window, cx),
            "escape" if self.home.selected.is_some() && !editing_text => {
                self.home.selected = None;
                cx.notify();
                return true;
            }
            _ => return false,
        };
        self.move_home_selection(step, window, cx);
        true
    }

    fn move_home_selection(&mut self, step: HomeStep, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.home_items(cx);
        let layout = self.home_layout(&items, window);
        let from = self.home.selected.as_deref().and_then(|p| items.index_of(p));
        let Some(to) = layout.step(from, step) else {
            return;
        };
        let selected = items.path(to).map(Path::to_path_buf);
        let span = layout.span_of(to);
        self.home.selected = selected;
        if let Some((top, bottom)) = span {
            self.scroll_home_to(top, bottom, to == 0, window);
        }
        cx.notify();
    }

    /// 滚动到能看见内容里 `top..bottom` 这一段；已经看得见就不动
    fn scroll_home_to(&self, top: f32, bottom: f32, first: bool, window: &Window) {
        const MARGIN: f32 = 12.0;
        let view_h = self.home_viewport(window).1;
        let offset = self.home.scroll.offset();
        let cur = -f32::from(offset.y);
        // 选中第一项时把它上面的标题也露出来
        let top = if first { 0.0 } else { top + CONTENT_PAD_TOP - MARGIN };
        let bottom = bottom + CONTENT_PAD_TOP + MARGIN;
        let next = if top < cur {
            top
        } else if bottom > cur + view_h {
            bottom - view_h
        } else {
            return;
        };
        self.home.scroll.set_offset(point(offset.x, px(-next.max(0.0))));
    }

    /// 回车：打开选中的；没有选中时，“最近”和搜索结果里打开第一项
    fn open_home_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let items = self.home_items(cx);
        let selected = self.home.selected.as_deref().and_then(|p| items.index_of(p));
        let Some(ix) = selected.or((items.page != HomePage::Library).then_some(0)) else {
            return false;
        };
        let is_folder = ix < items.folders.len();
        let Some(path) = items.path(ix).map(Path::to_path_buf) else {
            return false;
        };
        if is_folder {
            self.open_home_dir(path, false, window, cx);
        } else {
            self.open_file_from_path(path, window, cx);
        }
        true
    }

    /// 退格：回上级文件夹，到工作区根目录为止
    fn home_go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.home.nav_tab() != HomeTab::AllDocs || !self.home_query(cx).is_empty() {
            return false;
        }
        let (Some(root), Some(dir)) = (self.folder_root.as_deref(), self.home.browse_dir.as_deref()) else {
            return false;
        };
        let Some(parent) = dir.parent().filter(|p| sidebar::path_within(p, root)).map(Path::to_path_buf) else {
            return false;
        };
        self.open_home_dir(parent, false, window, cx);
        true
    }
}
