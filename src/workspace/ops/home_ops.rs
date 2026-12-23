//! 主页的操作：打开文件夹、搜索整个工作区、方向键选择和打开。

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::{Anchor, App, AppContext, Context, KeyDownEvent, Window, point, px};

use crate::search;
use crate::storage::home::{self, HomeDocItem, HomeFolderItem, HomeSort};
use crate::storage::{self, sidebar};
use crate::ui::theme;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::home_view::layout::{self, HomeLayout, HomeLayoutInput, HomePage, HomeStep};
use crate::workspace::home_view::morph::{ViewMorph, anchored_scroll};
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
/// 滚到底时最后一行下面留的空
pub(in crate::workspace) const CONTENT_PAD_BOTTOM: f32 = 28.0;

/// 主页内容区这一刻要列出的东西，已经筛好、排好
pub(in crate::workspace) struct HomeItems<'a> {
    pub(in crate::workspace) page: HomePage,
    pub(in crate::workspace) folders: Vec<&'a HomeFolderItem>,
    pub(in crate::workspace) docs: Vec<&'a HomeDocItem>,
    /// “最近”页：`docs` 开头这么多篇放在“继续写”，接着这么多篇是置顶的
    pub(in crate::workspace) lead: usize,
    pub(in crate::workspace) pinned: usize,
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

/// “最近”页的文档：“继续写”、置顶、其余最近打开的。每篇只出现一次（选中和动画都按路径认），
/// 在“继续写”里的置顶文档不再重复列在置顶区。返回文档和前两段各有几篇
fn arrange_recent<'a>(
    recent: &'a [HomeDocItem],
    pinned: &'a [HomeDocItem],
    lead: usize,
) -> (Vec<&'a HomeDocItem>, usize, usize) {
    let is_in = |list: &[HomeDocItem], doc: &HomeDocItem| list.iter().any(|d| sidebar::same_path(&d.path, &doc.path));
    let (first, rest) = recent.split_at(lead.min(recent.len()));
    let mut docs: Vec<&HomeDocItem> = first.iter().collect();
    docs.extend(pinned.iter().filter(|d| !is_in(first, d)));
    let pinned_shown = docs.len() - first.len();
    docs.extend(rest.iter().filter(|d| !is_in(pinned, d)));
    (docs, first.len(), pinned_shown)
}

impl MarkdownWorkspace {
    /// 搜索框里的词，去掉首尾空白并转成小写
    pub(in crate::workspace) fn home_query(&self, cx: &App) -> String {
        self.home_search_input.read(cx).value().trim().to_lowercase()
    }

    pub(in crate::workspace) fn home_items(&self, window: &Window, cx: &App) -> HomeItems<'_> {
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
                .chain(&snapshot.pinned_docs)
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
                lead: 0,
                pinned: 0,
                capped: false,
            };
        }
        if self.home.tab == HomeTab::Recent {
            let width = Self::home_content_width(self.home_viewport(window).0);
            let lead = layout::lead_count(width, snapshot.recent_docs.len());
            let (docs, lead, pinned) = arrange_recent(&snapshot.recent_docs, &snapshot.pinned_docs, lead);
            return HomeItems {
                page: HomePage::Recent,
                folders: Vec::new(),
                docs,
                lead,
                pinned,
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
            // 子文件夹里的文档已经列在下面了
            folders: if snapshot.subfolders { Vec::new() } else { snapshot.folders.iter().collect() },
            lead: 0,
            pinned: 0,
            capped: snapshot.dir_doc_total > docs.len(),
            docs,
        }
    }

    pub(in crate::workspace) fn home_layout(&self, items: &HomeItems, grid: bool, window: &Window) -> HomeLayout {
        HomeLayout::new(HomeLayoutInput {
            page: items.page,
            grid,
            width: Self::home_content_width(self.home_viewport(window).0),
            folders: items.folders.len(),
            docs: items.docs.len(),
            lead: items.lead,
            pinned: items.pinned,
            capped: items.capped,
            can_search_bodies: self.folder_root.is_some(),
        })
    }

    /// 内容区最多能往下滚多少
    pub(in crate::workspace) fn home_max_scroll(layout: &HomeLayout, view_h: f32) -> f32 {
        (layout.height() + CONTENT_PAD_TOP + CONTENT_PAD_BOTTOM - view_h).max(0.0)
    }

    /// 换成宫格或列表：文档从原来的位置变过去，屏幕上看着的那几篇不跑掉
    pub(in crate::workspace) fn set_home_grid(&mut self, grid: bool, window: &Window, cx: &mut Context<Self>) {
        let from_grid = self.prefs.home_grid;
        if from_grid == grid {
            return;
        }
        let (view_w, view_h) = self.home_viewport(window);
        let width = Self::home_content_width(view_w);
        let offset = self.home.scroll.offset();
        let scroll = -f32::from(offset.y);
        let items = self.home_items(window, cx);
        let to = self.home_layout(&items, grid, window);
        let resumed = self.home.view_morph.get().and_then(|m| m.resume(from_grid, scroll));
        let mut morph = resumed.unwrap_or_else(|| {
            let from = self.home_layout(&items, from_grid, window);
            let there = anchored_scroll(&from.slots(width), &to.slots(width), scroll);
            ViewMorph::new(from_grid, if grid { [scroll, there] } else { [there, scroll] })
        });
        let next = morph.go(grid, Self::home_max_scroll(&to, view_h), !cx.reduce_motion());
        self.home.view_morph.set(Some(morph));
        self.home.scroll.set_offset(point(offset.x, px(-next)));
        self.prefs.home_grid = grid;
        storage::save_prefs(&self.prefs);
        cx.notify();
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

    pub(in crate::workspace) fn toggle_home_pin(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.prefs.toggle_pinned(path);
        storage::save_prefs(&self.prefs);
        self.refresh_home_data(cx);
        cx.notify();
    }

    /// 文件库里要不要连子文件夹中的文档一起列出
    pub(in crate::workspace) fn set_home_subfolders(&mut self, on: bool, cx: &mut Context<Self>) {
        self.prefs.home_subfolders = on;
        storage::save_prefs(&self.prefs);
        self.refresh_home_data(cx);
        cx.notify();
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
        if !self.show_home || self.home.settings_open || m.control || m.platform || m.alt {
            return false;
        }
        // 右键菜单键；很多笔记本没有这个键，Windows 里 Shift+F10 和它一样
        if matches!((ev.keystroke.key.as_str(), m.shift), ("menu", false) | ("f10", true)) {
            return self.open_home_menu(window, cx);
        }
        if m.shift {
            return false;
        }
        let searching = gpui_kit::Focusable::focus_handle(self.home_search_input.read(cx), cx).is_focused(window);
        let editing_text = searching && !self.home_search_input.read(cx).value().is_empty();
        // 用 Tab 把焦点移到了排序、宫格这类按钮上
        let on_button = !searching && !self.focus_handle.is_focused(window) && self.focus_handle.contains_focused(window, cx);
        let step = match ev.keystroke.key.as_str() {
            "up" => HomeStep::Up,
            "down" => HomeStep::Down,
            "left" if !editing_text => HomeStep::Left,
            "right" if !editing_text => HomeStep::Right,
            "home" if !editing_text => HomeStep::First,
            "end" if !editing_text => HomeStep::Last,
            // 焦点在按钮上时，回车归按钮
            "enter" => return !on_button && self.open_home_selection(window, cx),
            // 按住退格删字时，删完了不接着往上级跳
            "backspace" if !editing_text => return !ev.is_held && self.home_go_up(window, cx),
            "escape" if self.home.selected.is_some() && !editing_text => {
                self.home.selected = None;
                cx.notify();
                return true;
            }
            _ => return false,
        };
        // 改为在列表里选了，接下来的回车要打开选中的
        if on_button {
            window.focus(&self.focus_handle, cx);
        }
        self.move_home_selection(step, window, cx);
        true
    }

    fn move_home_selection(&mut self, step: HomeStep, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.home_items(window, cx);
        let layout = self.home_layout(&items, self.prefs.home_grid, window);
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
        let items = self.home_items(window, cx);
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

    /// 键盘打开右键菜单：选中了就是那一项的；文件库里没有选中时是当前文件夹的，在根目录就是工作区的
    fn open_home_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let items = self.home_items(window, cx);
        let page = items.page;
        let selected = self.home.selected.as_deref().and_then(|p| items.index_of(p));
        if let Some(ix) = selected
            && let Some(path) = items.path(ix).map(Path::to_path_buf)
        {
            let layout = self.home_layout(&items, self.prefs.home_grid, window);
            let is_folder = ix < items.folders.len();
            let bounds = self.home.scroll.bounds();
            let view_w = f32::from(bounds.size.width);
            let Some((x, y)) = layout.menu_anchor(ix, Self::home_content_width(view_w)) else {
                return false;
            };
            // 选中以后可能又滚走了
            if let Some((top, bottom)) = layout.span_of(ix) {
                self.scroll_home_to(top, bottom, ix == 0, window);
            }
            let left = ((view_w - CONTENT_MAX_W) / 2.0).max(0.0) + CONTENT_PAD_X;
            let anchor = bounds.origin
                + point(px(left + x), px(CONTENT_PAD_TOP + y) + self.home.scroll.offset().y);
            let entries = if is_folder {
                self.tree_entry_menu(path, true, cx)
            } else {
                self.home_doc_menu(path, cx)
            };
            self.open_context_menu(menu_key("home-selected", 0), anchor, entries, cx);
            return true;
        }
        let Some(root) = self.folder_root.clone().filter(|_| page == HomePage::Library) else {
            return false;
        };
        let dir = self.home.shown_dir().filter(|d| sidebar::path_within(d, &root)).unwrap_or(&root).to_path_buf();
        let entries = if sidebar::same_path(&dir, &root) {
            // 移除时按登记的写法比对
            let listed = self.prefs.workspaces.iter().find(|w| sidebar::same_path(Path::new(w), &root));
            let key = listed.cloned().unwrap_or_else(|| root.to_string_lossy().into_owned());
            self.home_workspace_menu(root, key, cx)
        } else {
            self.tree_entry_menu(dir, true, cx)
        };
        self.toggle_trigger_menu(menu_key("home-dir", 0), Anchor::TopLeft, entries, cx);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_recent_or_pinned_document_is_listed_once() {
        let doc = |name: &str| HomeDocItem {
            path: PathBuf::from(format!("C:/n/{name}.md")),
            file_name: format!("{name}.md"),
            title: name.into(),
            preview_lines: Vec::new(),
            has_code: false,
            has_table: false,
            has_image: false,
            parent_label: "n".into(),
            modified_secs: 0,
            size_bytes: 0,
        };
        let recent = ["a", "b", "c", "d", "e"].map(doc);
        // b 在“继续写”里，D 只和 d 差大小写，z 很久没打开过
        let pinned = ["z", "b", "D"].map(doc);
        let (docs, lead, pins) = arrange_recent(&recent, &pinned, 3);
        let names: Vec<&str> = docs.iter().map(|d| d.title.as_str()).collect();
        assert_eq!((names, lead, pins), (vec!["a", "b", "c", "z", "D", "e"], 3, 2));

        let (docs, lead, pins) = arrange_recent(&[], &pinned, 0);
        assert_eq!((docs.len(), lead, pins), (3, 0, 3));
    }
}
