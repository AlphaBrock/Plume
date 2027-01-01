//! 标签的保存和恢复：下次启动恢复打开的标签、异常退出留下的草稿、热更新交接快照。

use std::path::{Path, PathBuf};

use gpui_kit::{App, Context, Window, WindowBounds, point, px};
use gpui_kit::base::text::editor_host::Caret;

use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::platform;
use crate::storage::fileio::FileFormat;
use crate::storage::{self, RecoveryData};
use crate::workspace::{MarkdownWorkspace, content_hash, recovered_doc};
use crate::workspace::types::{EditorViewMode, SettingsPage, SidebarTab};

use super::{DocTab, is_live_other_window_untitled, placeholder_doc, read_doc, same_path};

impl MarkdownWorkspace {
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
    pub(super) fn rekey_tab_recovery(&mut self, ix: usize, old_key: &str, cx: &App) {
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
                let content = self.current_markdown_for_save(cx);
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
            SettingsPage::Voice => "voice",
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
            "voice" => SettingsPage::Voice,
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
