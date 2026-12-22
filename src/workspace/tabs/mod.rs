//! 多标签页：每个打开的文档一个标签。
//!
//! 当前标签的文档和光标、滚动位置等就是工作区上那些字段（编辑代码照旧读 `self.doc`）；
//! 切走时把它们收进 `tabs[active]`，切回来时再放回去。`tabs[active].doc` 平时只是个空占位。

use std::sync::atomic::{AtomicU64, Ordering};

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui_kit::{App, Context, ParentElement, Pixels, Point, Styled, Window, WindowBounds, point, px};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, WindowExt, h_flex};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::notification::Notification;

use crate::markdown::richtext::{LeafAddr, ReplacedContent, RichBlock, RichDoc};
use crate::media::{image_cache, mermaid_engine, video_player};
use crate::platform;
use crate::storage::fileio::{self, FileFormat};
use crate::storage::{self, RecoveryData, sidebar};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::workspace::{MarkdownWorkspace, content_hash, recovered_doc};
use crate::workspace::types::{
    EditorViewMode, MeasureCache, SettingsPage, SidebarTab, action_button,
};

/// 后台非活动且无未保存改动的已加载文件标签上限：超出时将最久未访问的干净标签退回延迟加载态，释放其 AST 与排版测量缓存。
const MAX_LOADED_BG_TABS: usize = 2;

fn next_tab_access_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

/// 磁盘文件快照 `(修改时间, 字节大小)`，用于识别外部编辑并跳过自身保存引起的重复重载。
pub(in crate::workspace) type DiskStamp = (std::time::SystemTime, u64);

pub(in crate::workspace) fn file_disk_stamp(path: &Path) -> Option<DiskStamp> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 一个标签。当前标签的 `doc` 等字段是空占位，真正的内容在工作区上。
pub(in crate::workspace) struct DocTab {
    pub id: u64,
    pub group_id: gpui_kit::SharedString,
    pub doc: RichDoc,
    /// 预览标签：在目录树里单击文件时打开，下次单击别的文件会替换它；编辑或双击后固定
    pub preview: bool,
    /// 文件在目录树里被删掉后，标签继续显示原来的文件名（划掉），不全变成“未命名”分不清
    pub deleted_name: Option<String>,
    /// 打开或上次保存时的磁盘快照 `(mtime, len)`
    pub disk_stamp: Option<DiskStamp>,
    /// 延迟加载标记：会话恢复的非活动标签仅记录路径，首次切过去时才读盘解析（显著降低百标签启动耗时与内存）
    pending_path: Option<PathBuf>,
    /// 未命名标签独立恢复槽位 ID（多篇未命名草稿各写各的恢复文件，互不覆盖）
    pub(in crate::workspace) untitled_recovery_id: Option<String>,
    /// 未命名文档首次保存时对话框默认打开的文件夹（从主页某个文件夹里新建时记下）
    pub(in crate::workspace) save_dir: Option<PathBuf>,
    cursor_leaf: Option<LeafAddr>,
    anchor_leaf: Option<LeafAddr>,
    cursor_anchor: usize,
    cursor_head: Caret,
    scroll: Point<Pixels>,
    collapsed_code_blocks: HashSet<u64>,
    measured: MeasureCache,
    pub(in crate::workspace) recovery_hash: Option<u64>,
    /// 恢复数据写到了文档的哪个版本，没变就不用再序列化一遍
    pub(in crate::workspace) recovery_rev: Option<u64>,
    /// 最近一次作为活动标签被收起/创建时的单调序号，供后台干净标签休眠按 LRU 淘汰。
    last_active_seq: u64,
}

impl DocTab {
    pub(in crate::workspace) fn new(id: u64, doc: RichDoc, preview: bool) -> Self {
        let disk_stamp = doc.file_path.as_deref().and_then(file_disk_stamp);
        Self {
            id,
            group_id: format!("doc-tab-{id}").into(),
            doc,
            preview,
            deleted_name: None,
            disk_stamp,
            pending_path: None,
            untitled_recovery_id: Some(untitled_slot_id(id)),
            save_dir: None,
            cursor_leaf: Some(LeafAddr::Block(0)),
            anchor_leaf: None,
            cursor_anchor: 0,
            cursor_head: Caret::new(0),
            scroll: Point::default(),
            collapsed_code_blocks: HashSet::new(),
            measured: MeasureCache::default(),
            recovery_hash: None,
            recovery_rev: None,
            last_active_seq: next_tab_access_seq(),
        }
    }

    /// 构造延迟加载标签（零磁盘内容读取与 AST 解析，仅占位路径与标题）
    pub(in crate::workspace) fn lazy(id: u64, path: PathBuf) -> Self {
        let mut doc = placeholder_doc();
        doc.file_path = Some(path.clone());
        Self {
            id,
            group_id: format!("doc-tab-{id}").into(),
            doc,
            preview: false,
            deleted_name: None,
            disk_stamp: None,
            pending_path: Some(path),
            untitled_recovery_id: Some(untitled_slot_id(id)),
            save_dir: None,
            cursor_leaf: Some(LeafAddr::Block(0)),
            anchor_leaf: None,
            cursor_anchor: 0,
            cursor_head: Caret::new(0),
            scroll: Point::default(),
            collapsed_code_blocks: HashSet::new(),
            measured: MeasureCache::default(),
            recovery_hash: None,
            recovery_rev: None,
            last_active_seq: 0,
        }
    }

    pub(in crate::workspace) fn is_lazy(&self) -> bool {
        self.pending_path.is_some()
    }

    /// 后台标签里有还没写进恢复数据的修改
    pub(in crate::workspace) fn needs_recovery_write(&self) -> bool {
        !self.is_lazy() && self.doc.dirty && self.recovery_rev != Some(self.doc.revision)
    }

    /// 恢复数据已删掉或没写成：下次有未保存的修改时重新写
    pub(in crate::workspace) fn forget_recovery(&mut self) {
        self.recovery_hash = None;
        self.recovery_rev = None;
    }

    /// 文档被整体换掉后（AI 修改了这个后台标签）挪回光标。`remap` 返回新位置和块是否原样保留：
    /// 光标所在块被改掉时字内偏移不再可信，回到块开头并清掉选区
    pub(in crate::workspace) fn remap_cursor(&mut self, remap: &dyn Fn(LeafAddr) -> (LeafAddr, bool)) {
        let Some(leaf) = self.cursor_leaf else {
            return;
        };
        let (new_leaf, exact) = remap(leaf);
        let anchor = self.anchor_leaf.map(remap);
        self.cursor_leaf = Some(new_leaf);
        if exact && anchor.is_none_or(|(_, e)| e) {
            self.anchor_leaf = anchor.map(|(l, _)| l);
        } else {
            self.anchor_leaf = None;
            self.cursor_anchor = 0;
            self.cursor_head = Caret::new(0);
        }
    }

    /// 延迟加载（未加载或已休眠）标签要从磁盘读的文件
    pub(in crate::workspace) fn lazy_path(&self) -> Option<&Path> {
        self.pending_path.as_deref()
    }
}

/// 等“是否保存”问完之后要关的东西
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum PendingClose {
    Window,
    Tab(u64),
}

/// 未命名标签的恢复槽位 ID（带进程号，和别的进程、上次运行留下的槽位都不重名）。
pub(in crate::workspace) fn untitled_slot_id(tab_id: u64) -> String {
    format!("untitled-{}-{tab_id}", std::process::id())
}

/// 从未命名槽位 ID（`untitled-<进程号>-<标签号>`）里取出写它的进程号。
fn untitled_slot_pid(slot: &str) -> Option<u32> {
    slot.strip_prefix("untitled-")?.split('-').next()?.parse().ok()
}

#[cfg(windows)]
fn slot_owner_is_running(pid: u32) -> bool {
    platform::other_plume_is_running(pid)
}

#[cfg(not(windows))]
fn slot_owner_is_running(_pid: u32) -> bool {
    false
}

/// 判断某份未命名恢复草稿是否正由另一个存活中的 Plume 进程持有（`--new-window` 场景绝不能跨窗抢占）。
pub(in crate::workspace) fn is_live_other_window_untitled(recovery: &RecoveryData) -> bool {
    recovery.file_path.is_none()
        && recovery
            .untitled_id
            .as_deref()
            .and_then(untitled_slot_pid)
            .is_some_and(slot_owner_is_running)
}

/// 将超出上限的最久未访问的干净磁盘文件后台标签休眠回延迟加载态：
/// 保留滚动位置、光标和折叠代码块状态，释放整个 `RichDoc`（块/原文表/撤销栈）与 `MeasureCache`。
fn hibernate_tabs(
    tabs: &mut [DocTab],
    active_tab: usize,
    max_loaded_bg: usize,
    file_exists: impl Fn(&Path) -> bool,
    pinned: impl Fn(u64) -> bool,
) -> usize {
    let mut candidates: Vec<(u64, usize)> = tabs
        .iter()
        .enumerate()
        .filter_map(|(ix, tab)| {
            if ix == active_tab
                || tab.is_lazy()
                || tab.doc.dirty
                || tab.deleted_name.is_some()
                || pinned(tab.id)
            {
                return None;
            }
            let path = tab.doc.file_path.as_deref()?;
            file_exists(path).then_some((tab.last_active_seq, ix))
        })
        .collect();
    if candidates.len() <= max_loaded_bg {
        return 0;
    }
    candidates.sort_by_key(|&(seq, ix)| (seq, ix));
    let evict_count = candidates.len() - max_loaded_bg;
    for &(_, ix) in &candidates[..evict_count] {
        let tab = &mut tabs[ix];
        let Some(path) = tab.doc.file_path.clone() else {
            continue;
        };
        let mut stub = placeholder_doc();
        stub.file_path = Some(path.clone());
        tab.doc = stub;
        tab.pending_path = Some(path);
        tab.measured = MeasureCache::default();
    }
    evict_count
}

fn placeholder_doc() -> RichDoc {
    RichDoc::from_markdown("", None)
}

/// 两个路径是否指同一个文件（Windows 不区分大小写）
fn same_path(a: &Path, b: &Path) -> bool {
    sidebar::path_within(a, b) && sidebar::path_within(b, a)
}

/// 按路径读一个文件成文档（上次异常退出留下的未保存内容优先）
/// 同时返回读之前的磁盘快照：读和解析期间文件又被别人改了，之后的同步才看得出来
pub(in crate::workspace) fn read_doc(path: &Path) -> Option<(RichDoc, Option<DiskStamp>)> {
    let stamp = file_disk_stamp(path);
    if let Some(recovery) = storage::load_recovery_for(Some(&path.to_string_lossy())) {
        return Some((recovered_doc(recovery), stamp));
    }
    let (text, format) = fileio::read(path).ok()?;
    let mut doc = RichDoc::from_markdown(&text, Some(path.to_path_buf()));
    doc.file_format = format;
    Some((doc, stamp))
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn alloc_tab_id(&mut self) -> u64 {
        self.next_tab_id += 1;
        self.next_tab_id
    }

    /// 第 `ix` 个标签的文档（当前标签读工作区上的那份）
    pub(in crate::workspace) fn tab_doc(&self, ix: usize) -> &RichDoc {
        if ix == self.active_tab { &self.doc } else { &self.tabs[ix].doc }
    }

    pub(in crate::workspace) fn active_tab_id(&self) -> u64 {
        self.tabs.get(self.active_tab).map_or(0, |t| t.id)
    }

    /// 按稳定 `tab_id` 获取对应标签的可变文档引用（活动标签返回 `self.doc`，非活动且已加载标签返回 `tabs[ix].doc`）。
    pub(in crate::workspace) fn tab_doc_mut_by_id(&mut self, tab_id: u64) -> Option<(bool, &mut RichDoc)> {
        let ix = self.tabs.iter().position(|t| t.id == tab_id)?;
        if ix == self.active_tab {
            Some((true, &mut self.doc))
        } else if !self.tabs[ix].is_lazy() {
            Some((false, &mut self.tabs[ix].doc))
        } else {
            None
        }
    }

    pub(in crate::workspace) fn find_tab_by_path(&self, path: &Path) -> Option<usize> {
        (0..self.tabs.len()).find(|&ix| {
            self.tab_doc(ix)
                .file_path
                .as_deref()
                .is_some_and(|p| same_path(p, path))
        })
    }

    /// 源码模式下以源码为准：收起标签前先把源码同步回文档（未在源码区编辑过则直接 O(1) 跳过）
    pub(in crate::workspace) fn sync_source_into_doc(&mut self, cx: &App) {
        if !self.source_editor_live() || !self.source.edited_since_sync {
            return;
        }
        let raw = self.source_editor.read(cx).text().to_string();
        let was_dirty = self.doc.dirty;
        let rebuilt = RichDoc::from_markdown(&raw, self.doc.file_path.clone());
        self.adopt_source(rebuilt);
        self.doc.dirty = was_dirty;
        self.source.edited_since_sync = false;
    }

    /// 把源码解析出的内容采用进文档；这次源码编辑的第一次采用前先记一步撤销
    pub(in crate::workspace) fn adopt_source(&mut self, rebuilt: RichDoc) -> ReplacedContent {
        if self.source.needs_undo_mark() {
            self.doc.push_undo();
        }
        self.doc.adopt_content(rebuilt)
    }

    /// 源码模式在后台线程把源码重新解析成文档（大纲、统计、查找跟着更新）。
    ///
    /// 1MB 解析约 0.3s、5MB 要 1s 以上，以前放在 UI 线程上每次停顿都卡这么久。同一时间只跑一个解析：
    /// 停顿触发（`force == false`）赶上解析在跑时只记一笔，跑完若之后没再输入就立刻用最新源码补一次；
    /// 持续打字的定时强制触发（`force == true`）赶上解析在跑就直接放弃，不会接力把一个核跑满。
    ///
    /// 解析完回到 UI 线程：已切回所见即所得，或文档本身换了/改了（切标签、磁盘重载、替换全部等，
    /// 看文档缓存键；源码打字不改文档版本）就丢弃。期间又有输入（序号变了）的过期结果照样采用，
    /// 大纲和统计至少跟到解析开始时的源码，但仍记着源码有未同步的编辑；
    /// 没有新输入的结果采用后记为已同步，之后切回所见即所得或切标签都不用再同步解析。
    pub(in crate::workspace) fn start_source_parse(&mut self, force: bool, cx: &mut Context<Self>) {
        // 已切回所见即所得，编辑器在主页上清空了，或源码已全部同步进文档（补跑请求可能晚于一次已经最新的解析）
        let Some(seq) = self
            .source
            .begin_parse(force, !self.source_editor_live())
        else {
            return;
        };
        let raw = self.source_editor.read(cx).text().to_string();
        let path = self.doc.file_path.clone();
        let doc_key = self.doc_cache_key();
        let started = Instant::now();
        cx.spawn(async move |weak, cx| {
            let rebuilt = cx
                .background_executor()
                .spawn(async move { RichDoc::from_markdown(&raw, path) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.source.finish_parse(started.elapsed());
                if this.mode != EditorViewMode::Wysiwyg && this.doc_cache_key() == doc_key {
                    let old = this.adopt_source(rebuilt);
                    // 旧的整篇块树放到后台线程释放，5MB 文档逐块析构也要几十毫秒
                    cx.background_executor().spawn(async move { drop(old) }).detach();
                    let synced_key = this.doc_cache_key();
                    this.source.mark_adopted(seq, synced_key, Instant::now());
                    this.source.heading_lines = this.doc.heading_source_lines();
                    this.refresh_search(cx);
                    cx.notify();
                }
                // 停顿之后没再输入：用户多半停手了，立刻补最后一次同步；
                // 停顿之后又打了字：那次按键自己的停顿计时器会再来触发，不必在这里接力
                if this.source.take_rerun() {
                    this.start_source_parse(false, cx);
                }
            });
        })
        .detach();
    }

    /// 把当前标签的文档和视图状态收进 `tabs[active]`
    fn stash_active(&mut self, cx: &App) {
        self.sync_source_into_doc(cx);
        let ix = self.active_tab;
        let mut doc = std::mem::replace(&mut self.doc, placeholder_doc());
        // 切入后台的标签立即可释放行内解析树（切回时仅对可见块按需重建，约 20µs/段），显著压低后台常驻内存
        doc.release_inline_views(|_| false);
        let measured = std::mem::take(&mut *self.view_cache.measured.borrow_mut());
        let tab = &mut self.tabs[ix];
        tab.doc = doc;
        tab.cursor_leaf = self.cursor_leaf;
        tab.anchor_leaf = self.anchor_leaf;
        tab.cursor_anchor = self.cursor_anchor;
        tab.cursor_head = self.cursor_head;
        tab.scroll = self.scroll_handle.offset();
        tab.collapsed_code_blocks = std::mem::take(&mut self.collapsed_code_blocks);
        tab.measured = measured;
        tab.recovery_hash = self.last_recovery_hash;
        tab.recovery_rev = None;
        tab.disk_stamp = self.active_disk_stamp;
        tab.last_active_seq = next_tab_access_seq();
    }

    fn hibernate_idle_background_tabs(&mut self) -> usize {
        let uploads = &self.whiteboard_upload_tabs;
        hibernate_tabs(&mut self.tabs, self.active_tab, MAX_LOADED_BG_TABS, Path::is_file, |id| {
            uploads.contains_key(&id)
        })
    }

    /// 将所有干净的后台磁盘标签（不限数量）全部休眠回延迟加载态（用于主页久置、失焦与最小化深度回收）。
    pub(in crate::workspace) fn hibernate_all_clean_bg_tabs(&mut self) -> usize {
        let uploads = &self.whiteboard_upload_tabs;
        hibernate_tabs(&mut self.tabs, self.active_tab, 0, Path::is_file, |id| {
            uploads.contains_key(&id)
        })
    }

    /// 换文档时清掉只属于上一个文档的浮层、选中和缓存
    pub(in crate::workspace) fn reset_doc_view_state(&mut self) {
        self.ime_marked_range = None;
        self.dragging = false;
        self.close_anchored_overlays();
        self.view_cache.clear_doc();
        self.source.synced_key = None;
        self.source.edited_since_sync = false;
        self.source.start_undo_session();
        self.source.forget_parked_view();
        self.source.heading_lines.clear();
        self.source.beacon.borrow_mut().take();
        self.source.ruler_clear_at = None;
        self.wysiwyg_jump_beacon = None;
        self.last_math_preview.borrow_mut().clear();
        self.last_mermaid_preview.borrow_mut().clear();
        self.mermaid_avail_w.borrow_mut().clear();
        self.last_whiteboard_preview.borrow_mut().clear();
        self.whiteboard_avail_w.borrow_mut().clear();
        self.whiteboard_src_keys.borrow_mut().clear();
        self.wb_image_scenes.borrow_mut().clear();
        self.pending_scroll_leaf = None;
        self.cancel_smooth_scroll();
        self.close_inline_video_runtime();
        self.editing_video_id = None;
        self.editing_mermaid_id = None;
        self.editing_html_id = None;
        self.collapsed_block_heights.borrow_mut().clear();
        self.editing_footnote_def = None;
        self.selected_image = None;
        self.last_recovery_rev = None;
        self.input_undo = None;
        self.find.clear_hits();
        self.outline_followed.set(None);
        self.outline_scroll_anim.set(None);
        self.outline_prefer_cursor.set(false);
        self.viewport_anchor.borrow_mut().take();
        self.pending_resize_anchor.borrow_mut().take();
        self.reset_table_ui();
        self.block_drag = None;
        self.flow_shift_anim = None;
        self.page_width_anim = None;
        self.code_fold_anim = None;
        self.task_check_anim = None;
        self.caret_motion.borrow_mut().reset();
        self.focus_spot = None;
        self.last_focus_block_id = None;
        *self.block_motion.borrow_mut() = Default::default();
    }

    /// 将键盘焦点切回当前活动的编辑视图（所见即所得画布或源码编辑器）。
    pub(in crate::workspace) fn focus_active_editor(&self, window: &mut Window, cx: &mut App) {
        if self.mode != EditorViewMode::Wysiwyg {
            self.source_editor.update(cx, |s, cx| s.focus(window, cx));
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// 把 `tabs[ix]` 放到工作区上成为当前标签（若为延迟加载标签则首次按需读盘解析）
    fn load_tab(&mut self, ix: usize, focus_editor: bool, window: &mut Window, cx: &mut Context<Self>) {
        // 焦点要给编辑区，盖在上面的命令面板和全局搜索就不能留着
        if focus_editor {
            self.dismiss_centered_overlays();
        }
        self.active_tab = ix;
        let tab = &mut self.tabs[ix];
        let pending = tab.pending_path.take();
        let (doc, disk_stamp, load_err_name) = if let Some(path) = pending {
            match read_doc(&path) {
                Some((loaded, stamp)) => {
                    tab.doc = placeholder_doc();
                    tab.disk_stamp = stamp;
                    (loaded, stamp, None)
                }
                None => {
                    // 读取失败（文件已被删除、权限不足或非 UTF-8）时绝不把原路径绑到空文档，避免后续保存覆盖原文件
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    tab.doc = placeholder_doc();
                    tab.disk_stamp = None;
                    tab.deleted_name = Some(name.clone());
                    (placeholder_doc(), None, Some(name))
                }
            }
        } else {
            let doc = std::mem::replace(&mut tab.doc, placeholder_doc());
            (doc, tab.disk_stamp, None)
        };
        let measured = std::mem::take(&mut tab.measured);
        let collapsed = std::mem::take(&mut tab.collapsed_code_blocks);
        let (cursor_leaf, anchor_leaf, cursor_anchor, cursor_head, scroll, recovery_hash) = (
            tab.cursor_leaf,
            tab.anchor_leaf,
            tab.cursor_anchor,
            tab.cursor_head,
            tab.scroll,
            tab.recovery_hash,
        );
        self.doc = doc;
        self.doc
            .set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
        *self.view_cache.measured.borrow_mut() = measured;
        self.collapsed_code_blocks = collapsed;
        self.cursor_leaf = cursor_leaf;
        self.anchor_leaf = anchor_leaf;
        self.cursor_anchor = cursor_anchor;
        self.cursor_head = cursor_head;
        self.last_recovery_hash = recovery_hash;
        self.active_disk_stamp = disk_stamp;
        self.reset_doc_view_state();
        self.clamp_cursor_after_doc_change();
        self.scroll_handle.set_offset(scroll);
        if self.hibernate_idle_background_tabs() > 0 {
            self.reclaim_closed_doc_media(false, window);
        }
        self.after_doc_swapped(focus_editor, window, cx);
        if let Some(name) = load_err_name {
            let locale = Self::locale(cx);
            window.push_notification(
                Notification::error(locale.format("error_notice", "error", &name)),
                cx,
            );
        }
    }

    /// 文档换了之后：同步源码区、焦点（预览保留在侧栏文件树、正式打开切回编辑区）、目录树选中、标签栏滚动
    fn after_doc_swapped(&mut self, focus_editor: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_home = false;
        self.status_notice = None;
        self.source.overview_ruler.clear(cx);
        if self.mode != EditorViewMode::Wysiwyg {
            self.sync_source_editor_from_doc(focus_editor, window, cx);
        } else {
            self.clear_unused_source_editor(window, cx);
            if focus_editor {
                window.focus(&self.focus_handle, cx);
            }
        }
        if !focus_editor && !self.file_entries.is_empty() && !window.has_active_dialog(cx) {
            self.file_tree_state.update(cx, |s, cx| s.focus(window, cx));
        }
        if let Some(path) = self.doc.file_path.clone() {
            if self
                .folder_root
                .as_deref()
                .is_none_or(|r| !sidebar::path_within(&path, r))
            {
                self.ensure_sidebar_tree_for_active_doc(cx);
            } else {
                self.reveal_in_tree(&path, cx);
            }
        }
        self.tab_scroll.scroll_to_item(self.active_tab);
        self.save_session();
        cx.notify();
    }

    pub(in crate::workspace) fn switch_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        crate::platform::bench_log::input("tab");
        self.switch_tab_with_focus(ix, true, window, cx);
    }

    fn switch_tab_with_focus(&mut self, ix: usize, focus_editor: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab_inner(ix, focus_editor, true, window, cx);
    }

    fn switch_tab_inner(
        &mut self,
        ix: usize,
        focus_editor: bool,
        cancel_pending: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_whiteboard_editor_if_open(window, cx);
        self.whiteboard_return = None;
        if cancel_pending {
            self.cancel_pending_doc_open();
        }
        if ix >= self.tabs.len() {
            return;
        }
        if ix == self.active_tab {
            self.show_editor_area(window, cx);
            if focus_editor {
                self.dismiss_centered_overlays();
                self.focus_active_editor(window, cx);
            } else if !self.file_entries.is_empty() {
                self.file_tree_state.update(cx, |s, cx| s.focus(window, cx));
            }
            return;
        }
        self.memory.note_left_home();
        self.memory.cancel_scroll();
        self.editor_view_anim_epoch = self.editor_view_anim_epoch.wrapping_add(1);
        self.editor_view_anim_dir = if ix > self.active_tab {
            motion::ViewDirection::Left
        } else {
            motion::ViewDirection::Right
        };
        self.stash_active(cx);
        self.load_tab(ix, focus_editor, window, cx);
        self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabSwitch, window, cx);
    }

    /// 当前标签能不能直接被新打开的文档替换：没改过的预览标签，或者没改过的空白未命名文档
    fn active_is_replaceable(&self) -> bool {
        if self.doc.dirty {
            return false;
        }
        self.tabs[self.active_tab].preview
            || (self.doc.file_path.is_none() && self.doc.to_markdown().trim().is_empty())
    }

    /// 在标签里打开一个文档：能替换当前标签就替换，否则在当前标签右边开一个新的
    pub(in crate::workspace) fn open_doc_in_tab(
        &mut self,
        mut doc: RichDoc,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        doc.set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
        self.memory.note_left_home();
        self.memory.cancel_scroll();
        let focus_editor = !preview;
        if self.active_is_replaceable() {
            self.discard_recovery();
            let ix = self.active_tab;
            let id = self.alloc_tab_id();
            let old_tab = std::mem::replace(&mut self.tabs[ix], DocTab::new(id, placeholder_doc(), preview));
            let old_doc = std::mem::replace(&mut self.doc, doc);
            let old_measured = std::mem::take(&mut *self.view_cache.measured.borrow_mut());
            cx.background_executor()
                .spawn(async move { drop((old_tab, old_doc, old_measured)) })
                .detach();
            self.active_disk_stamp = self.doc.file_path.as_deref().and_then(file_disk_stamp);
            self.doc
                .set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
            self.collapsed_code_blocks.clear();
            self.last_recovery_hash = None;
            self.cursor_leaf = Some(LeafAddr::Block(0));
            self.anchor_leaf = None;
            self.cursor_anchor = 0;
            self.cursor_head = Caret::new(0);
            self.reset_doc_view_state();
            self.scroll_handle.set_offset(Point::default());
            self.reclaim_closed_doc_media(false, window);
            self.after_doc_swapped(focus_editor, window, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
            return;
        }
        self.stash_active(cx);
        let id = self.alloc_tab_id();
        let at = self.active_tab + 1;
        self.tabs.insert(at, DocTab::new(id, doc, preview));
        self.load_tab(at, focus_editor, window, cx);
        self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabSwitch, window, cx);
    }

    /// 打开文件：已经开着就切过去（单击预览打开的、这次正式打开就固定下来并把焦点切回编辑区）；
    /// 在批量打开流程内不取消同批次其余在途文件的异步加载，仅顶掉旧的单击预览请求。
    pub(in crate::workspace) fn focus_open_tab(&mut self, path: &Path, preview: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.find_tab_by_path(path) else {
            return false;
        };
        self.pending_preview_gen = self.pending_preview_gen.wrapping_add(1);
        if self.pending_doc_open.as_ref().is_some_and(|p| p.preview) {
            self.pending_doc_open = None;
        } else if let Some(p) = self.pending_doc_open.as_mut() {
            p.from_home = false;
        }
        if !preview {
            self.tabs[ix].preview = false;
        }
        let from_home = self.show_home;
        self.switch_tab_inner(ix, !preview, false, window, cx);
        if from_home {
            self.show_home = false;
            self.memory.note_left_home();
            self.home.leave_home();
            self.view_anim_epoch = self.view_anim_epoch.wrapping_add(1);
            self.view_anim_dir = motion::ViewDirection::Up;
        }
        cx.notify();
        true
    }

    pub(in crate::workspace) fn pin_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(ix)
            && tab.preview
        {
            tab.preview = false;
            cx.notify();
        }
    }

    /// 关闭标签：有未保存的修改先问
    pub(in crate::workspace) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix == self.active_tab {
            self.close_whiteboard_editor_if_open(window, cx);
        }
        if ix >= self.tabs.len() {
            return;
        }
        if self.tab_doc(ix).dirty {
            let id = self.tabs[ix].id;
            self.switch_tab(ix, window, cx);
            self.prompt_unsaved(PendingClose::Tab(id), window, cx);
            return;
        }
        self.remove_tab(ix, window, cx);
    }

    pub(in crate::workspace) fn close_tab_by_id(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
            if ix == self.active_tab {
                self.close_whiteboard_editor_if_open(window, cx);
            }
            self.remove_tab(ix, window, cx);
        }
    }

    /// 记下刚关闭的文件路径（供 `Ctrl+Shift+T` 恢复，去重并保留最近 20 条）
    fn record_closed_tab(&mut self, path: PathBuf) {
        self.closed_tabs.retain(|p| !same_path(p, &path));
        self.closed_tabs.push(path);
        if self.closed_tabs.len() > 20 {
            let overflow = self.closed_tabs.len() - 20;
            self.closed_tabs.drain(..overflow);
        }
    }

    /// 重新打开最近关闭的文件标签（`Ctrl+Shift+T`）
    pub(in crate::workspace) fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(path) = self.closed_tabs.pop() {
            if !path.is_file() {
                continue;
            }
            self.open_file_from_path(path, window, cx);
            return;
        }
    }

    pub(super) fn tab_disk_stamp(&self, ix: usize) -> Option<DiskStamp> {
        if ix == self.active_tab {
            self.active_disk_stamp
        } else {
            self.tabs[ix].disk_stamp
        }
    }

    pub(super) fn set_tab_disk_stamp(&mut self, id: u64, stamp: Option<DiskStamp>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
            if ix == self.active_tab {
                self.active_disk_stamp = stamp;
            } else {
                self.tabs[ix].disk_stamp = stamp;
            }
        }
    }

    /// 直接移除标签（不问是否保存）。最后一个标签关掉后留一个空白文档并回到主页
    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix == self.active_tab {
            self.close_whiteboard_editor_if_open(window, cx);
        }
        if let Some(path) = self.tab_doc(ix).file_path.clone() {
            self.record_closed_tab(path);
        }
        if self.tabs.len() == 1 {
            let id = self.alloc_tab_id();
            let old_tab = std::mem::replace(&mut self.tabs[0], DocTab::new(id, placeholder_doc(), false));
            let old_doc = std::mem::replace(&mut self.doc, placeholder_doc());
            let old_measured = std::mem::take(&mut *self.view_cache.measured.borrow_mut());
            // 将旧文档 AST 与测量缓存移至后台线程析构，避免大文档关闭阻塞 UI 帧
            cx.background_executor()
                .spawn(async move { drop((old_tab, old_doc, old_measured)) })
                .detach();
            self.active_disk_stamp = None;
            self.collapsed_code_blocks.clear();
            self.last_recovery_hash = None;
            self.cursor_leaf = Some(LeafAddr::Block(0));
            self.anchor_leaf = None;
            self.cursor_anchor = 0;
            self.cursor_head = Caret::new(0);
            self.reset_doc_view_state();
            self.scroll_handle.set_offset(Point::default());
            self.reclaim_closed_doc_media(true, window);
            self.flush_upload_cleanup(false, cx);
            self.after_doc_swapped(true, window, cx);
            self.show_home = true;
            self.clear_unused_source_editor(window, cx);
            self.memory.note_entered_home();
            self.home.ensure_browse_dir(self.folder_root.as_ref());
            self.refresh_home_data(cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::HomeIdle, window, cx);
            cx.notify();
            return;
        }
        if ix == self.active_tab {
            // 先释放被关文档的 AST、测量缓存与独享媒体，再载入下一个标签，彻底消除关标签瞬时内存反向飙升
            self.memory.cancel_scroll();
            let old_doc = std::mem::replace(&mut self.doc, placeholder_doc());
            let old_measured = std::mem::take(&mut *self.view_cache.measured.borrow_mut());
            let removed_tab = self.tabs.remove(ix);
            cx.background_executor()
                .spawn(async move { drop((old_doc, old_measured, removed_tab)) })
                .detach();
            let next = ix.min(self.tabs.len() - 1);
            self.reclaim_media_for_tab_index(next, window);
            self.load_tab(next, true, window, cx);
            self.flush_upload_cleanup(false, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
        } else {
            let removed_tab = self.tabs.remove(ix);
            cx.background_executor()
                .spawn(async move { drop(removed_tab) })
                .detach();
            if ix < self.active_tab {
                self.active_tab -= 1;
            }
            self.reclaim_closed_doc_media(false, window);
            self.flush_upload_cleanup(false, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
            self.save_session();
            cx.notify();
        }
    }

    /// 关标签加载下一标签前，按即将激活的 `tabs[next]` 预先裁剪媒体缓存（若目标为延迟加载态则立刻清零旧缓存）。
    fn reclaim_media_for_tab_index(&self, next_ix: usize, window: &mut Window) {
        let Some(tab) = self.tabs.get(next_ix) else {
            self.reclaim_closed_doc_media(true, window);
            return;
        };
        if tab.is_lazy() {
            self.reclaim_closed_doc_media(true, window);
            return;
        }
        self.prune_media_to_doc(&tab.doc, window);
    }

    /// 关闭或替换文档后即时回收不再被当前活动文档引用的图片、Mermaid/公式、白板、视频封面与 GPU 纹理。
    /// 堆压缩与 DXGI Trim 交由动画安全静默调度器延迟执行，不在关标签动画首帧阻塞 UI 线程。
    pub(in crate::workspace) fn reclaim_closed_doc_media(
        &self,
        clear_all: bool,
        window: &mut Window,
    ) {
        if clear_all {
            image_cache::clear_memory_cache();
            mermaid_engine::clear_memory_caches();
            crate::media::whiteboard_engine::clear_memory_caches();
            video_player::clear_memory_cache();
            crate::markdown::highlight::clear_cache();
            crate::markdown::highlight::release_engine();
            image_cache::drain_dropped_images(window);
            return;
        }
        self.prune_media_to_doc(&self.doc, window);
    }

    /// 仅保留单个文档（通常是当前活动标签）引用的媒体缓存，精准裁剪其余文档的图片/Mermaid/公式/白板/视频。
    fn prune_media_to_doc(&self, doc: &RichDoc, window: &mut Window) {
        let base_dir = doc
            .file_path
            .as_deref()
            .and_then(Path::parent)
            .or(self.folder_root.as_deref());
        let mut refs = DocMediaRefs {
            has_code_highlight: self.mode != EditorViewMode::Wysiwyg,
            ..Default::default()
        };
        collect_doc_media_refs(
            doc,
            base_dir,
            image_cache::is_dark_mode(),
            crate::whiteboard::platform::hand_font_epoch(),
            &mut refs,
        );
        image_cache::prune_memory_cache_keeping(&refs.images);
        mermaid_engine::prune_mermaid_keeping(&refs.mermaid_sources);
        mermaid_engine::prune_math_keeping(&refs.math_keys);
        crate::media::whiteboard_engine::prune_memory_caches_keeping(&refs.whiteboard_sources);
        video_player::prune_memory_cache_keeping(&refs.videos);
        if !refs.has_code_highlight {
            crate::markdown::highlight::clear_cache();
            crate::markdown::highlight::release_engine();
        }
        image_cache::drain_dropped_images(window);
    }

    pub(in crate::workspace) fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if n < 2 {
            return;
        }
        let next = if forward {
            (self.active_tab + 1) % n
        } else {
            (self.active_tab + n - 1) % n
        };
        self.switch_tab(next, window, cx);
    }

    /// 拖动标签换位置
    pub(in crate::workspace) fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let active_id = self.tabs[self.active_tab].id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active_tab = self.tabs.iter().position(|t| t.id == active_id).unwrap_or(0);
        self.save_session();
        cx.notify();
    }

    /// 记下打开着的标签（下次启动恢复）
    pub(in crate::workspace) fn save_session(&mut self) {
        let paths: Vec<String> = (0..self.tabs.len())
            .filter_map(|ix| self.tab_doc(ix).file_path.as_ref())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let active = self
            .doc
            .file_path
            .as_ref()
            .and_then(|p| paths.iter().position(|s| same_path(Path::new(s), p)))
            .unwrap_or(0);
        if self.prefs.open_tabs != paths || self.prefs.active_tab != active {
            self.prefs.open_tabs = paths;
            self.prefs.active_tab = active;
            storage::save_prefs(&self.prefs);
        }
    }

    /// 启动时恢复上次打开的标签。`opened` 是这次启动直接打开的文档（它排在恢复的标签后面并成为当前标签）
    pub(in crate::workspace) fn restore_session(&mut self, opened_directly: bool) {
        let saved = self.prefs.open_tabs.clone();
        let saved_active = self.prefs.active_tab;
        let current = self.doc.file_path.clone();
        let mut restored: Vec<DocTab> = Vec::new();
        let mut current_ix = None;
        // 有的文件已经不在了，上次的当前标签在恢复出来的列表里排第几要重新数
        let mut restored_active = 0;
        for (saved_ix, s) in saved.iter().enumerate() {
            if saved_ix == saved_active {
                restored_active = restored.len();
            }
            let path = PathBuf::from(s);
            if current.as_deref().is_some_and(|c| same_path(c, &path)) {
                current_ix = Some(restored.len());
                let id = self.alloc_tab_id();
                restored.push(DocTab::new(id, placeholder_doc(), false));
                continue;
            }
            if !path.is_file() {
                continue;
            }
            // 会话恢复阶段对非活动标签使用延迟加载，启动时仅解析当前可见标签，避免百标签阻塞启动与内存暴涨
            let id = self.alloc_tab_id();
            restored.push(DocTab::lazy(id, path));
        }
        if restored.is_empty() {
            return;
        }
        // 当前文档（直接打开的，或空白未命名）放进标签列表
        let keep_current = opened_directly || self.doc.dirty || current_ix.is_some();
        let existing_untitled_id = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.untitled_recovery_id.clone());
        let active = match current_ix {
            Some(ix) => ix,
            None if keep_current => {
                let id = self.alloc_tab_id();
                let mut tab = DocTab::new(id, placeholder_doc(), false);
                if existing_untitled_id.is_some() {
                    tab.untitled_recovery_id = existing_untitled_id;
                }
                restored.push(tab);
                restored.len() - 1
            }
            None => {
                // 没直接打开文档：只按需加载上次的活动标签，其余标签保持延迟状态
                let ix = restored_active.min(restored.len() - 1);
                if let Some(path) = restored[ix].pending_path.take() {
                    if let Some((doc, stamp)) = read_doc(&path) {
                        restored[ix].doc = placeholder_doc();
                        restored[ix].disk_stamp = stamp;
                        self.doc = doc;
        self.doc
            .set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
                        self.active_disk_stamp = stamp;
                    }
                } else {
                    let stamp = restored[ix].disk_stamp;
                    let doc = std::mem::replace(&mut restored[ix].doc, placeholder_doc());
                    self.doc = doc;
        self.doc
            .set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
                    self.active_disk_stamp = stamp;
                }
                ix
            }
        };
        self.tabs = restored;
        self.active_tab = active;
    }

    /// 关窗或关标签前问“是否保存”
    pub(in crate::workspace) fn prompt_unsaved(&mut self, pending: PendingClose, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.pending_close = Some(pending);
        self.dismiss_centered_overlays();
        // 问的是哪个标签：对话框开着时，资源管理器打开文件、大文档载入完成、AI 打开文档都会换掉当前标签
        let asked = self.tabs[self.active_tab].id;
        let locale = Self::locale(cx);
        let doc_title = self.document_title(locale);
        let save_weak = cx.entity().downgrade();
        let discard_weak = cx.entity().downgrade();
        let cancel_weak = cx.entity().downgrade();
        let save_label = locale.text("close_save");
        Self::open_confirm_alert_dialog(
            locale.format("unsaved_title", "name", &doc_title),
            locale.text("close_unsaved_desc"),
            move |footer, _, cx| {
                let danger_c = cx.theme().danger;
                let save_w = save_weak.clone();
                let discard_w = discard_weak.clone();
                let cancel_w = cancel_weak.clone();
                footer
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        action_button("close-discard")
                            .ghost()
                            .text_color(danger_c)
                            .label(locale.text("close_discard"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = discard_w.update(cx, |this, cx| {
                                    if !this.return_to_asked_tab(asked, window, cx) {
                                        return;
                                    }
                                    this.discard_recovery();
                                    this.doc.dirty = false;
                                    this.continue_pending_close(window, cx);
                                });
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                action_button("close-cancel")
                                    .outline()
                                    .label(locale.text("cancel"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = cancel_w.update(cx, |this, _| this.pending_close = None);
                                    }),
                            )
                            .child(
                                action_button("close-save")
                                    .primary()
                                    .label(save_label)
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = save_w.update(cx, |this, cx| {
                                            if this.return_to_asked_tab(asked, window, cx) {
                                                this.save_file(false, true, window, cx);
                                            }
                                        });
                                    }),
                            ),
                    )
            },
            window,
            cx,
        );
    }

    /// “是否保存”有了答复：保存和放弃都作用在当前标签上，所以先切回当时问的那个标签。
    /// 它已经不在了就不再关任何东西，返回 `false`
    fn return_to_asked_tab(&mut self, asked: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.tabs.iter().position(|t| t.id == asked) else {
            self.pending_close = None;
            return false;
        };
        if ix != self.active_tab {
            self.switch_tab(ix, window, cx);
        }
        true
    }

    /// 当前文档保存或放弃之后，接着关窗口 / 关标签
    pub(in crate::workspace) fn continue_pending_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pending_close.take() {
            Some(PendingClose::Tab(id)) => self.close_tab_by_id(id, window, cx),
            Some(PendingClose::Window) => {
                // 还有别的标签没保存：切过去接着问
                if let Some(ix) = (0..self.tabs.len()).find(|&ix| self.tab_doc(ix).dirty) {
                    self.switch_tab(ix, window, cx);
                    let weak = cx.entity().downgrade();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.prompt_unsaved(PendingClose::Window, window, cx));
                    });
                } else {
                    self.flush_upload_cleanup(true, cx);
                    self.save_session();
                    window.remove_window();
                }
            }
            None => {}
        }
    }

    /// 关窗：所有标签都保存了就直接关，否则从第一个没保存的开始挨个问
    pub(in crate::workspace) fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.hot_handoff_exiting {
            return true;
        }
        // 关窗前先将未关闭的白板会话写回文档，使后续未保存确认框能完整接住修改
        self.close_whiteboard_editor_if_open(window, cx);
        let Some(ix) = (0..self.tabs.len()).find(|&ix| self.tab_doc(ix).dirty) else {
            self.flush_upload_cleanup(true, cx);
            self.save_session();
            return true;
        };
        if window.has_active_dialog(cx) {
            return false;
        }
        self.switch_tab(ix, window, cx);
        self.prompt_unsaved(PendingClose::Window, window, cx);
        false
    }

    /// 改名或移动了文件/文件夹：所有打开的标签、磁盘快照与最近关闭栈路径同步更新
    pub(in crate::workspace) fn remap_tab_paths(&mut self, from: &Path, to: &Path, cx: &App) {
        for ix in 0..self.tabs.len() {
            let Some(old) = self.tab_doc(ix).file_path.clone() else {
                continue;
            };
            let Some(next) = sidebar::remap_moved_path(&old, from, to) else {
                continue;
            };
            let stamp = file_disk_stamp(&next);
            if ix == self.active_tab {
                self.doc.file_path = Some(next);
                self.active_disk_stamp = stamp;
            } else {
                let tab = &mut self.tabs[ix];
                tab.doc.file_path = Some(next.clone());
                tab.disk_stamp = stamp;
                if tab.pending_path.is_some() {
                    tab.pending_path = Some(next);
                }
            }
            // 恢复数据按路径存：跟着挪到新路径，不在旧路径留一份过期的
            self.rekey_tab_recovery(ix, &old.to_string_lossy(), cx);
        }
        for p in &mut self.closed_tabs {
            if let Some(next) = sidebar::remap_moved_path(p, from, to) {
                *p = next;
            }
        }
    }

    /// 将单个已被删除的标签剥离磁盘路径、标为未保存并保留原名划掉（供手动删除与外部删除复用）。
    pub(super) fn detach_tab_at(&mut self, ix: usize, cx: &App) {
        let is_active = ix == self.active_tab;
        let lazy = !is_active && self.tabs[ix].is_lazy();
        let old_key = self
            .tab_doc(ix)
            .file_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let name = self
            .tab_doc(ix)
            .file_path
            .as_ref()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        let tab = &mut self.tabs[ix];
        // 内容只剩内存里一份了，不能再被单击别的文件替换掉
        tab.preview = false;
        tab.deleted_name = name;
        tab.pending_path = None;
        if lazy {
            // 从没打开过的标签内存里没有正文：上次异常退出留下的未保存内容就接着用（标为未保存），
            // 否则只是个划掉原名的空标签，不算未保存，免得关闭时问要不要保存一篇空文档
            tab.doc = old_key
                .as_deref()
                .and_then(|key| storage::load_recovery_for(Some(key)))
                .map_or_else(placeholder_doc, |recovery| {
                    let mut doc = recovered_doc(recovery);
                    doc.file_path = None;
                    doc
                });
            tab.disk_stamp = None;
        } else {
            let doc = if is_active { &mut self.doc } else { &mut self.tabs[ix].doc };
            doc.file_path = None;
            doc.dirty = true;
            if is_active {
                self.active_disk_stamp = None;
            } else {
                self.tabs[ix].disk_stamp = None;
            }
        }
        // 恢复数据从文件路径换到这个标签的未命名槽位下
        if let Some(old_key) = old_key {
            self.rekey_tab_recovery(ix, &old_key, cx);
        }
    }

    /// 后台（非当前）且已加载的标签的恢复数据，用内存里的正文。
    pub(in crate::workspace) fn stashed_recovery_data(&self, ix: usize) -> RecoveryData {
        let tab = &self.tabs[ix];
        let file_path = tab
            .doc
            .file_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let untitled_id = if file_path.is_none() {
            tab.untitled_recovery_id.clone()
        } else {
            None
        };
        RecoveryData {
            file_path,
            untitled_id,
            content: tab.doc.to_markdown(),
            saved_at: platform::now_string(),
            bom: tab.doc.file_format.bom,
            crlf: tab.doc.file_format.crlf,
            encoding: tab.doc.file_format.encoding,
        }
    }

    /// 标签的恢复存储键从 `old_key` 换成现在的键之后（改名、移动，或文件被删变成未命名），让恢复数据跟过去、旧键那份删掉。
    /// 当前未保存标签与已加载的后台未保存标签都直接用内存最新正文原子写入新键并清理旧键（消除 2 秒自动保存窗口内崩溃丢稿风险）；
    /// 干净标签或延迟标签仅挪用已落盘的那份。
    fn rekey_tab_recovery(&mut self, ix: usize, old_key: &str, cx: &App) {
        let is_active = ix == self.active_tab;
        if is_active && self.doc.dirty {
            let data = self.recovery_data(cx);
            let hash = content_hash(&data.content);
            let rev = (self.mode == EditorViewMode::Wysiwyg).then_some(self.doc.revision);
            if storage::move_recovery(Some(old_key), &data).is_ok() {
                self.last_recovery_hash = Some(hash);
                self.last_recovery_rev = rev;
            } else {
                self.last_recovery_hash = None;
                self.last_recovery_rev = None;
            }
            return;
        }
        if !is_active && !self.tabs[ix].is_lazy() && self.tabs[ix].doc.dirty {
            let _ = storage::move_recovery(Some(old_key), &self.stashed_recovery_data(ix));
        } else {
            let file_path = self
                .tab_doc(ix)
                .file_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            let untitled_id = self.tabs[ix].untitled_recovery_id.clone();
            let _ = storage::relocate_recovery(old_key, file_path.as_deref(), untitled_id.as_deref());
        }
        if is_active {
            self.last_recovery_hash = None;
            self.last_recovery_rev = None;
        } else {
            self.tabs[ix].forget_recovery();
        }
    }

    /// 启动时把上次异常退出留下的未命名草稿都恢复成标签，排在已有标签后面（已作为当前文档打开的那份除外）。
    /// 以前只恢复最新的一份，其余的要等以后每次启动才冒出来一份，带文件启动时更是一直看不到。
    pub(in crate::workspace) fn restore_untitled_drafts(&mut self) {
        let current_slot = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.untitled_recovery_id.clone());
        for mut recovery in storage::untitled_recoveries() {
            if recovery.untitled_id.is_some() && recovery.untitled_id == current_slot {
                continue;
            }
            // 空草稿没什么可恢复的（旧版本删掉未打开的标签时会留下这种），顺手清掉
            if recovery.content.trim().is_empty() {
                storage::clear_recovery_for(recovery.storage_key());
                continue;
            }
            // 别的 Plume 窗口（`--new-window`）还开着这篇草稿：不抢过来，两边各写各删会互相弄丢
            if is_live_other_window_untitled(&recovery) {
                continue;
            }
            let id = self.alloc_tab_id();
            let mut tab = DocTab::new(id, recovered_doc(recovery.clone()), false);
            match recovery.untitled_id.clone() {
                Some(slot) => tab.untitled_recovery_id = Some(slot),
                None => {
                    // 旧版本的未命名恢复文件没有槽位 ID：挪到这个标签自己的槽位下
                    recovery.untitled_id = tab.untitled_recovery_id.clone();
                    let _ = storage::move_recovery(None, &recovery);
                }
            }
            self.tabs.push(tab);
        }
    }

    /// 删除了文件/文件夹：打开着的相关文档变成未命名、标为未保存，内容不丢
    pub(in crate::workspace) fn detach_deleted_tabs(&mut self, deleted: &Path, cx: &App) {
        for ix in 0..self.tabs.len() {
            if !self
                .tab_doc(ix)
                .file_path
                .as_deref()
                .is_some_and(|p| sidebar::path_within(p, deleted))
            {
                continue;
            }
            self.detach_tab_at(ix, cx);
        }
        self.closed_tabs.retain(|p| !sidebar::path_within(p, deleted));
    }

    /// 标签上显示的名字：有路径用文件名，文件被删了用原名，否则“未命名”
    pub(in crate::workspace) fn tab_title(&self, ix: usize, locale: Locale) -> String {
        let doc = self.tab_doc(ix);
        match (&doc.file_path, &self.tabs[ix].deleted_name) {
            (None, Some(name)) => name.clone(),
            _ => doc_title(doc, locale),
        }
    }

    /// 这个标签的文件是不是在目录树里被删了（还没另存）
    pub(super) fn tab_file_deleted(&self, ix: usize) -> bool {
        self.tab_doc(ix).file_path.is_none() && self.tabs[ix].deleted_name.is_some()
    }

    /// 退出时：所有没保存的标签都写一份恢复数据，干净标签同步清理残留恢复文件
    pub(in crate::workspace) fn save_all_recovery(&self, cx: &App) {
        for ix in 0..self.tabs.len() {
            if ix == self.active_tab {
                if self.doc.dirty {
                    let _ = storage::save_recovery(&self.recovery_data(cx));
                } else {
                    storage::clear_recovery_for(self.doc_recovery_key().as_deref());
                }
                continue;
            }
            let tab = &self.tabs[ix];
            if tab.is_lazy() {
                continue;
            }
            if tab.doc.dirty {
                let _ = storage::save_recovery(&self.stashed_recovery_data(ix));
            } else {
                let key = tab
                    .doc
                    .file_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .or_else(|| tab.untitled_recovery_id.clone());
                storage::clear_recovery_for(key.as_deref());
            }
        }
    }

    /// 方案 A 热更新前捕获完整工作区状态（包含所有标签页的未保存内存正文、光标、滚动、视图与窗口几何）。
    pub(in crate::workspace) fn capture_hot_handoff_snapshot(
        &self,
        to_version: String,
        window: &Window,
        cx: &App,
    ) -> crate::platform::updater::HotHandoffSnapshot {
        use crate::platform::updater::{
            HandoffTabSnapshot, HandoffWindowGeometry, HotHandoffSnapshot,
        };

        let mut tabs = Vec::with_capacity(self.tabs.len());
        for (ix, tab) in self.tabs.iter().enumerate() {
            if ix == self.active_tab {
                let content = self.current_markdown(cx);
                let cursor_block = self.current_block_index();
                let cursor_offset = self.cursor_head.index;
                tabs.push(HandoffTabSnapshot {
                    file_path: self
                        .doc
                        .file_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                    content,
                    dirty: self.doc.dirty,
                    bom: self.doc.file_format.bom,
                    crlf: self.doc.file_format.crlf,
                    encoding: self.doc.file_format.encoding,
                    cursor_block,
                    cursor_offset,
                    scroll_y: f32::from(self.scroll_handle.offset().y),
                    source_mode: self.mode != EditorViewMode::Wysiwyg,
                    untitled_id: tab.untitled_recovery_id.clone(),
                });
            } else if let Some(path) = &tab.pending_path {
                // 延迟加载的非活动标签直接记录路径即可，新进程按需恢复
                tabs.push(HandoffTabSnapshot {
                    file_path: Some(path.to_string_lossy().into_owned()),
                    content: String::new(),
                    dirty: false,
                    bom: false,
                    crlf: false,
                    encoding: Default::default(),
                    cursor_block: 0,
                    cursor_offset: 0,
                    scroll_y: 0.0,
                    source_mode: false,
                    untitled_id: None,
                });
            } else {
                tabs.push(HandoffTabSnapshot {
                    file_path: tab
                        .doc
                        .file_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                    content: tab.doc.to_markdown(),
                    dirty: tab.doc.dirty,
                    bom: tab.doc.file_format.bom,
                    crlf: tab.doc.file_format.crlf,
                    encoding: tab.doc.file_format.encoding,
                    cursor_block: tab.cursor_leaf.map_or(0, LeafAddr::block_index),
                    cursor_offset: tab.cursor_head.index,
                    scroll_y: f32::from(tab.scroll.y),
                    source_mode: false,
                    untitled_id: tab.untitled_recovery_id.clone(),
                });
            }
        }

        let wb = window.window_bounds();
        let (bounds, maximized) = match wb {
            WindowBounds::Maximized(b) => (b, true),
            WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => (b, false),
        };
        let window_geom = Some(HandoffWindowGeometry {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
            maximized,
        });

        let settings_page = match self.home.settings_page {
            SettingsPage::General => "general",
            SettingsPage::Editor => "editor",
            SettingsPage::Image => "image",
            SettingsPage::Agent => "agent",
            SettingsPage::Shortcuts => "shortcuts",
            SettingsPage::Storage => "storage",
            SettingsPage::About => "about",
        }
        .to_string();

        HotHandoffSnapshot {
            schema_version: HotHandoffSnapshot::CURRENT_SCHEMA,
            from_version: env!("CARGO_PKG_VERSION").to_string(),
            to_version,
            tabs,
            active_tab: self.active_tab,
            show_home: self.show_home,
            home_settings_open: self.home.settings_open,
            settings_page,
            sidebar_open: self.prefs.sidebar_open,
            sidebar_files_tab: self.sidebar_tab == SidebarTab::Files,
            folder_root: self
                .folder_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            window: window_geom,
        }
    }

    /// 新进程启动时还原热更新交接快照（含全部未保存标签、光标、滚动位置与当前页面）。
    pub(in crate::workspace) fn restore_hot_handoff(
        &mut self,
        snap: crate::platform::updater::HotHandoffSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut restored_tabs: Vec<DocTab> = Vec::new();
        let mut active_source_mode = false;
        let mut active_scroll_y = 0.0f32;
        let mut active_cursor = (0usize, 0usize);

        let target_active = if snap.tabs.is_empty() {
            0
        } else {
            snap.active_tab.min(snap.tabs.len() - 1)
        };

        // 旧版本发来的快照没有槽位 ID：按正文找回旧进程写下的未命名恢复文件，沿用它的槽位，
        // 否则那份恢复文件在新进程里没人认领，以后启动会被当成一篇“已恢复”的旧草稿冒出来
        let mut orphan_drafts = if snap
            .tabs
            .iter()
            .any(|t| t.file_path.is_none() && t.dirty && t.untitled_id.is_none())
        {
            storage::untitled_recoveries()
        } else {
            Vec::new()
        };
        for (ix, item) in snap.tabs.into_iter().enumerate() {
            let id = self.alloc_tab_id();
            let untitled = item.file_path.is_none();
            let path = item.file_path.map(PathBuf::from);
            // 仅对非活动、未修改且文件存在的标签继续走 lazy，其余（含所有未保存改动）直接完整恢复内存态
            if ix != target_active && !item.dirty && item.content.is_empty()
                && path.as_ref().is_some_and(|p| p.is_file())
            {
                restored_tabs.push(DocTab::lazy(id, path.unwrap()));
                continue;
            }
            let mut doc = RichDoc::from_markdown(&item.content, path);
            doc.file_format = FileFormat {
                bom: item.bom,
                crlf: item.crlf,
                encoding: item.encoding,
            };
            doc.dirty = item.dirty;
            let mut tab = DocTab::new(id, doc, false);
            let slot = item.untitled_id.clone().or_else(|| {
                if !untitled || !item.dirty {
                    return None;
                }
                let found = orphan_drafts
                    .iter()
                    .rposition(|r| r.untitled_id.is_some() && r.content == item.content)?;
                orphan_drafts.remove(found).untitled_id
            });
            if slot.is_some() {
                tab.untitled_recovery_id = slot;
            }
            let clamped_blk = item
                .cursor_block
                .min(tab.doc.blocks.len().saturating_sub(1));
            tab.cursor_leaf = Some(LeafAddr::Block(clamped_blk));
            tab.cursor_head = Caret::new(item.cursor_offset);
            tab.cursor_anchor = item.cursor_offset;
            tab.scroll = point(px(0.0), px(item.scroll_y));
            if ix == target_active {
                active_source_mode = item.source_mode;
                active_scroll_y = item.scroll_y;
                active_cursor = (clamped_blk, item.cursor_offset);
            }
            restored_tabs.push(tab);
        }

        if !restored_tabs.is_empty() {
            self.tabs = restored_tabs;
            self.active_tab = target_active;
            self.doc = std::mem::replace(&mut self.tabs[target_active].doc, placeholder_doc());
            self.active_disk_stamp = self.tabs[target_active].disk_stamp;
            self.reset_doc_view_state();
            let addr = LeafAddr::Block(active_cursor.0);
            self.place_caret(addr, Caret::new(active_cursor.1), false);
            self.scroll_handle.set_offset(point(px(0.0), px(active_scroll_y)));
            if active_source_mode {
                self.set_mode(EditorViewMode::SourceCode, window, cx);
            }
        }

        self.show_home = snap.show_home;
        self.home.settings_open = snap.home_settings_open;
        self.home.settings_page = match snap.settings_page.as_str() {
            "editor" => SettingsPage::Editor,
            "image" => SettingsPage::Image,
            "agent" => SettingsPage::Agent,
            "shortcuts" => SettingsPage::Shortcuts,
            "storage" => SettingsPage::Storage,
            "about" => SettingsPage::About,
            _ => SettingsPage::General,
        };
        self.prefs.sidebar_open = snap.sidebar_open;
        self.sidebar_tab = if snap.sidebar_files_tab {
            SidebarTab::Files
        } else {
            SidebarTab::Outline
        };
        if let Some(root) = snap.folder_root.map(PathBuf::from).filter(|p| p.is_dir()) {
            self.folder_root = Some(root.clone());
            self.home.ensure_browse_dir(self.folder_root.as_ref());
            self.fs_watcher.sync_root(Some(&root));
            self.refresh_workspace_tree(None, cx);
        } else if self.show_home {
            self.refresh_home_data(cx);
        }
        cx.notify();
    }
}

#[derive(Default)]
struct DocMediaRefs {
    images: HashSet<String>,
    mermaid_sources: HashSet<u64>,
    math_keys: HashSet<u64>,
    whiteboard_sources: HashSet<u64>,
    videos: HashSet<String>,
    has_code_highlight: bool,
}

/// 扫描行内 Markdown 文本中真实配对的 `$...$` / `$$...$$` 数学公式并收集其缓存键，
/// 避免把普通货币金额（如 `$100`）或环境变量（如 `$PATH`）误判为公式而锁死公式缓存。
fn collect_inline_math_keys(src: &str, math_keys: &mut HashSet<u64>) {
    if !src.contains('$') {
        return;
    }
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_code_ticks = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'\\' && in_code_ticks == 0 {
            i += 2;
            continue;
        }
        if b == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            if in_code_ticks == 0 {
                in_code_ticks = count;
            } else if in_code_ticks == count {
                in_code_ticks = 0;
            }
            continue;
        }
        if in_code_ticks == 0 && b == b'$' {
            let is_display = i + 1 < len && bytes[i + 1] == b'$';
            let delim = if is_display { 2 } else { 1 };
            let content_start = i + delim;
            if content_start >= len {
                break;
            }
            // 单 `$` 行内公式起始紧跟空白时不成立（如 "$ 100 and $ 200"）
            if !is_display && bytes[content_start].is_ascii_whitespace() {
                i += 1;
                continue;
            }
            let mut j = content_start;
            let mut found_end = None;
            while j < len {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if is_display {
                    if j + 1 < len && bytes[j] == b'$' && bytes[j + 1] == b'$' {
                        found_end = Some(j);
                        break;
                    }
                } else if bytes[j] == b'`' || bytes[j] == b'\n' {
                    break;
                } else if bytes[j] == b'$' {
                    if j > content_start
                        && !bytes[j - 1].is_ascii_whitespace()
                        && bytes.get(j + 1).is_none_or(|c| !c.is_ascii_digit())
                    {
                        found_end = Some(j);
                    }
                    break;
                }
                j += 1;
            }
            if let Some(end) = found_end {
                let inner = src[content_start..end].trim();
                if !inner.is_empty() {
                    math_keys.insert(mermaid_engine::math_cache_key(inner, is_display));
                }
                i = end + delim;
                continue;
            }
            i += delim;
            continue;
        }
        i += 1;
    }
}

/// 收集单个已加载文档引用的全部图片、Mermaid、公式、白板、视频缓存键及代码高亮需求，
/// 供关闭或切换标签后按精确引用集合裁剪内存缓存。
fn collect_doc_media_refs(
    doc: &RichDoc,
    base_dir: Option<&Path>,
    dark: bool,
    whiteboard_font_epoch: u64,
    refs: &mut DocMediaRefs,
) {
    let mut record_url = |url: &str| {
        if !url.is_empty() {
            refs.images.insert(image_cache::cache_key_for_uri(url, base_dir));
        }
    };
    for block in &doc.blocks {
        if let Some(vsrc) = block.video_src()
            && !vsrc.is_empty()
        {
            refs.videos
                .insert(video_player::cache_key_for_uri(&vsrc, base_dir));
        }
        match block {
            RichBlock::CodeBlock { lang, code, .. } if lang.trim().eq_ignore_ascii_case("mermaid") => {
                refs.mermaid_sources
                    .insert(mermaid_engine::mermaid_source_key(code, dark));
            }
            RichBlock::CodeBlock { code, .. } if block.is_whiteboard() => {
                refs.whiteboard_sources.insert(
                    crate::media::whiteboard_engine::compute_source_key(
                        code,
                        dark,
                        whiteboard_font_epoch,
                    ),
                );
            }
            RichBlock::CodeBlock { .. }
            | RichBlock::Frontmatter { .. }
            | RichBlock::Definition { .. } => {
                refs.has_code_highlight = true;
            }
            RichBlock::MathBlock { tex, .. } => {
                refs.math_keys
                    .insert(mermaid_engine::math_cache_key(tex.trim(), true));
                refs.has_code_highlight = true;
            }
            RichBlock::HtmlBlock { html, .. } => {
                refs.has_code_highlight = true;
                let parsed = crate::markdown::html_ast::parse_html_block(html);
                collect_html_block_img_urls(&parsed, &mut record_url);
            }
            RichBlock::Table { headers, rows, .. } => {
                for cell in headers.iter().chain(rows.iter().flatten()) {
                    collect_inline_math_keys(cell.src(), &mut refs.math_keys);
                    if !cell.facts().has_async {
                        continue;
                    }
                    for url in cell.image_urls() {
                        record_url(&url);
                    }
                }
            }
            other => {
                if let Some(rt) = other.rich_text() {
                    collect_inline_math_keys(rt.src(), &mut refs.math_keys);
                    // 源码里根本没有图片写法（`![` / `<img`）的段落不做行内解析：
                    // image_urls 会为每段建出并常驻完整的行内视图，5 MB 文档在 UI 线程上要花近 1 秒
                    if !rt.facts().has_async {
                        continue;
                    }
                    for url in rt.image_urls() {
                        record_url(&url);
                    }
                }
            }
        }
    }
}

fn collect_html_inline_img_urls(
    inlines: &[crate::markdown::html_ast::HtmlInline],
    record: &mut impl FnMut(&str),
) {
    for item in inlines {
        if let crate::markdown::html_ast::HtmlInline::Image { img, .. } = item {
            record(&img.src);
            if let Some(d) = img.dark_src.as_deref() {
                record(d);
            }
            if let Some(l) = img.light_src.as_deref() {
                record(l);
            }
        }
    }
}

fn collect_html_block_img_urls(
    blocks: &[crate::markdown::html_ast::HtmlBlock],
    record: &mut impl FnMut(&str),
) {
    use crate::markdown::html_ast::HtmlBlock;
    for b in blocks {
        match b {
            HtmlBlock::Heading { inlines, .. } | HtmlBlock::Paragraph { inlines, .. } => {
                collect_html_inline_img_urls(inlines, record);
            }
            HtmlBlock::Container { children, .. } | HtmlBlock::Blockquote { children } => {
                collect_html_block_img_urls(children, record);
            }
            HtmlBlock::Details { summary, children, .. } => {
                collect_html_inline_img_urls(summary, record);
                collect_html_block_img_urls(children, record);
            }
            HtmlBlock::List { items, .. } => {
                for item in items {
                    collect_html_block_img_urls(item, record);
                }
            }
            HtmlBlock::DefinitionList { items } => {
                for (dt, dd) in items {
                    collect_html_inline_img_urls(dt, record);
                    collect_html_block_img_urls(dd, record);
                }
            }
            HtmlBlock::Table { caption, rows } => {
                if let Some(cap) = caption {
                    collect_html_inline_img_urls(cap, record);
                }
                for row in rows {
                    for cell in row {
                        collect_html_inline_img_urls(&cell.inlines, record);
                    }
                }
            }
            HtmlBlock::Pre { .. }
            | HtmlBlock::Progress { .. }
            | HtmlBlock::MediaLink { .. }
            | HtmlBlock::HorizontalRule => {}
        }
    }
}

pub(in crate::workspace) fn doc_title(doc: &RichDoc, locale: Locale) -> String {
    doc.file_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| locale.text("untitled").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_refs_skip_inline_parse_for_text_without_images() {
        let mut doc = RichDoc::from_markdown(
            "Plain paragraph with **bold** text.

See ![logo](img/logo.png) here.
",
            Some(PathBuf::from("C:/sample/doc.md")),
        );
        let mut refs = DocMediaRefs::default();
        collect_doc_media_refs(&doc, Some(Path::new("C:/sample")), false, 0, &mut refs);
        assert_eq!(refs.images.len(), 1, "the image paragraph is still collected");
        let mut views: Vec<bool> = doc
            .blocks
            .iter_mut()
            .filter_map(|b| b.rich_text_mut().map(crate::markdown::richtext::RichText::release_view))
            .collect();
        views.sort();
        // 只有含图片的那段建了行内视图，纯文本段没有被解析
        assert_eq!(views, vec![false, true]);
    }

    #[test]
    fn inline_math_collector_ignores_currency_and_code_but_captures_formulas() {
        let mut keys = HashSet::new();
        collect_inline_math_keys(
            "Total cost is $100 and $200 or $50-$99, `$x+y$` in code, $PATH too.",
            &mut keys,
        );
        assert!(keys.is_empty(), "currency, env vars and inline code must not trigger math retention");

        collect_inline_math_keys("Energy $E=mc^2$ and display $$a^2 + b^2 = c^2$$.", &mut keys);
        assert!(keys.contains(&mermaid_engine::math_cache_key("E=mc^2", false)));
        assert!(keys.contains(&mermaid_engine::math_cache_key("a^2 + b^2 = c^2", true)));
    }

    #[test]
    fn hibernate_tabs_skips_tabs_with_pending_whiteboard_upload() {
        let make = |id: u64, seq: u64| {
            let path = PathBuf::from(format!("C:/sample/up-{id}.md"));
            let mut tab = DocTab::new(id, RichDoc::from_markdown("Body
", Some(path)), false);
            tab.last_active_seq = seq;
            tab
        };
        let mut tabs = vec![make(1, 10), make(2, 20), make(3, 30)];
        // 最旧的标签 1 有进行中的白板上传：改为淘汰次旧的标签 2
        let evicted = hibernate_tabs(&mut tabs, 2, 0, |_| true, |id| id == 1);
        assert_eq!(evicted, 1);
        assert!(!tabs[0].is_lazy(), "tab with pending upload must stay loaded");
        assert!(tabs[1].is_lazy());
    }

    #[test]
    fn dirty_background_tab_asks_for_a_recovery_write_once_per_change() {
        let mut tab = DocTab::new(1, RichDoc::from_markdown("a\n", None), false);
        assert!(!tab.needs_recovery_write());
        // 全局替换改了后台标签
        tab.doc.replace_from_markdown("b\n");
        tab.doc.dirty = true;
        assert!(tab.needs_recovery_write());
        tab.recovery_rev = Some(tab.doc.revision);
        assert!(!tab.needs_recovery_write());
        tab.doc.replace_from_markdown("c\n");
        tab.doc.dirty = true;
        assert!(tab.needs_recovery_write());
        assert!(!DocTab::lazy(2, "x.md".into()).needs_recovery_write());
    }

    #[test]
    fn hibernate_tabs_demotes_oldest_clean_file_tabs_and_preserves_state() {
        let make_file_tab = |id: u64, seq: u64, dirty: bool| {
            let path = PathBuf::from(format!("C:/sample/doc-{id}.md"));
            let mut doc = RichDoc::from_markdown("# Title\n\nBody paragraph.\n", Some(path));
            doc.dirty = dirty;
            let mut tab = DocTab::new(id, doc, false);
            tab.last_active_seq = seq;
            tab.scroll = Point::new(px(0.), px(-240.0));
            tab.cursor_leaf = Some(LeafAddr::Block(1));
            tab
        };

        let mut tabs = vec![
            make_file_tab(1, 10, false), // 最旧干净标签 -> 应休眠
            make_file_tab(2, 20, true),  // 有未保存改动 -> 绝不休眠
            make_file_tab(3, 30, false), // 次旧干净标签 -> 应休眠
            make_file_tab(4, 40, false), // 较新干净标签 -> 保留
            make_file_tab(5, 50, false), // 当前活动标签 -> 绝不休眠
            DocTab::new(6, RichDoc::from_markdown("Untitled draft", None), false), // 无文件路径 -> 绝不休眠
        ];

        // 限制最多保留 1 个干净后台文件标签（共 3 个干净后台文件标签：1、3、4 -> 淘汰 1 与 3）
        let evicted = hibernate_tabs(&mut tabs, 4, 1, |_| true, |_| false);
        assert_eq!(evicted, 2);

        assert!(tabs[0].is_lazy(), "oldest clean file tab must hibernate");
        assert_eq!(
            tabs[0].doc.file_path.as_deref(),
            Some(Path::new("C:/sample/doc-1.md")),
            "hibernated tab keeps file_path for tab title & lookup"
        );
        assert_eq!(tabs[0].scroll, Point::new(px(0.), px(-240.0)), "scroll preserved");
        assert_eq!(tabs[0].cursor_leaf, Some(LeafAddr::Block(1)), "cursor preserved");
        assert_eq!(tabs[0].doc.blocks.len(), 1, "full AST released to 1-block placeholder");

        assert!(!tabs[1].is_lazy(), "dirty tab must NEVER hibernate");
        assert!(tabs[2].is_lazy(), "second oldest clean file tab must hibernate");
        assert!(!tabs[3].is_lazy(), "newest clean background tab stays loaded within cap");
        assert!(!tabs[4].is_lazy(), "active tab must NEVER hibernate");
        assert!(!tabs[5].is_lazy(), "untitled tab must NEVER hibernate");
    }
}

pub(in crate::workspace) mod bar_view;
mod disk_sync;
