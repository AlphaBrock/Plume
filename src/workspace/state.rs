//! 工作区状态协调、瞬态浮层关闭、剪贴板轻提示与文档派生缓存。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{App, ClipboardItem, Context, Window, WindowAppearance};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{RichBlock, RichDoc};
use crate::markdown::style as plugins_md;
use crate::{Shell, platform};
use crate::storage::{self, home};
use crate::storage::sidebar::{self, scan_tree_nodes, tree_nodes_to_items};
use crate::ui::i18n::Locale;
use crate::ui::{motion, theme};
use crate::workspace::{FootnoteRefIndex, MarkdownWorkspace, editor_view, tabs};
use crate::workspace::substates::memo;
use crate::workspace::types::{DocBlockIndex, SettingsPage, SidebarTab};

/// 源码模式在默认行高下的行高（字号的倍数）
pub(in crate::workspace) const SOURCE_LINE_HEIGHT: f32 = 1.65;

impl MarkdownWorkspace {
    /// 系统切换深浅色时：跟随系统外观更新深浅主题，并推迟重设 MicaAlt 的 DWM 深浅框架。
    pub(super) fn on_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx.global::<Shell>().follow_system {
            let dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            cx.global_mut::<Shell>().dark = dark;
            theme::apply(cx);
        }
        let dark = theme::is_dark(cx);
        cx.spawn_in(window, async move |_, cx| {
            let _ = cx.update(|window, _| platform::set_dark_frame(window, dark));
        })
        .detach();
        window.refresh();
    }

    pub(super) fn locale(cx: &App) -> Locale {
        cx.global::<Shell>().locale
    }

    /// 输入框建好后占位文字不会自己变，切换语言时重设一遍
    pub(super) fn sync_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        if locale == self.placeholder_locale {
            return;
        }
        self.placeholder_locale = locale;
        for (input, key) in [
            (&self.code_lang_input, "code_lang_placeholder"),
            (&self.home_search_input, "home_search_placeholder"),
            (&self.image_alt_input, "image_alt_placeholder"),
            (&self.find_input, "find_placeholder"),
            (&self.replace_input, "replace_placeholder"),
            (&self.code_find_input, "find_placeholder"),
            (&self.code_replace_input, "replace_placeholder"),
            (&self.global_search_input, "global_search_placeholder"),
            (&self.outline_filter_input, "outline_filter_placeholder"),
            (&self.global_replace_input, "replace_placeholder"),
            (&self.emoji_search_input, "emoji_search_placeholder"),
            (&self.shortcuts_filter_input, "shortcuts_search_placeholder"),
            (&self.meeting_search_input, "meeting_search_placeholder"),
            (&self.picgo_path_input, "settings_picgo_path_placeholder"),
        ] {
            let text = locale.text(key).to_string();
            input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        }
    }

    pub(super) fn base_font_size(&self) -> f32 {
        self.prefs.font_size.clamp(11.0, 28.0)
    }

    pub(super) fn font_size(&self) -> f32 {
        self.base_font_size() * self.zoom.factor()
    }

    /// 正文行高（字号的倍数）
    pub(super) fn body_line_height(&self) -> f32 {
        plugins_md::clamp_body_line_height(self.prefs.line_height)
    }

    pub(super) fn set_body_line_height(&mut self, ratio: f32, cx: &mut Context<Self>) {
        // 经十进制取整再存，设置文件里是 1.7 而不是 1.7000000476837158
        let snapped = plugins_md::clamp_body_line_height(f64::from(ratio));
        self.prefs.line_height = (f64::from(snapped) * 10.0).round() / 10.0;
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    /// 正文字重（300–700）
    pub(super) fn body_font_weight(&self) -> u16 {
        plugins_md::clamp_body_font_weight(self.prefs.font_weight)
    }

    pub(super) fn set_body_font_weight(&mut self, weight: u16, cx: &mut Context<Self>) {
        self.prefs.font_weight = plugins_md::clamp_body_font_weight(weight);
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    /// 画文档正文用的字重。放映页有自己的排版，不跟设置走
    pub(super) fn doc_font_weight(&self) -> plugins_md::BodyWeight {
        if self.presenting() { Default::default() } else { plugins_md::BodyWeight::new(self.prefs.font_weight) }
    }

    /// 默认行高下是字号 `ratio` 倍的一段高度，按现在的行高设置折算（px）。
    /// 用来估算行、段增删时挪动的距离
    pub(super) fn line_px(&self, ratio: f32) -> f32 {
        self.font_size() * ratio * (self.body_line_height() / plugins_md::BODY_LINE_HEIGHT)
    }

    /// 源码模式的行高（字号的倍数）：等宽字默认 1.65，跟着正文行高同比例变
    pub(super) fn source_line_height(&self) -> f32 {
        SOURCE_LINE_HEIGHT * (self.body_line_height() / plugins_md::BODY_LINE_HEIGHT)
    }

    pub(super) fn asset_base_dir(&self) -> Option<PathBuf> {
        self.doc
            .file_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| self.folder_root.clone())
    }

    /// 收起所有锚定在文档块或光标位置的瞬态浮层，返回是否有浮层被关闭。
    pub(super) fn close_anchored_overlays(&mut self) -> bool {
        let had_menus = self.overlay.close_menus();
        let had = had_menus
            || self.app_menu.is_some()
            || self.table_resize_block_id.is_some()
            || self.table_resize_hover.is_some()
            || self.editing_code_lang_id.is_some()
            || self.footnote.is_active();
        if let Some(m) = self.app_menu.take() {
            self.exiting_app_menu = Some(m);
            self.menu_geometry.borrow_mut().sub_panel = None;
        }
        self.table_resize_block_id = None;
        self.table_resize_hover = None;
        self.editing_code_lang_id = None;
        self.footnote.dismiss();
        had
    }

    /// 居中的搜索类浮层（命令面板、全局搜索）是否开着。再加同类浮层时只改这里和
    /// `dismiss_centered_overlays`，各处的拦截、让位、收起都跟着生效
    pub(super) fn centered_overlay_open(&self) -> bool {
        self.overlay.command_palette.is_some() || self.global_search.open || self.history.open || self.sync.open
    }

    /// 编辑区是否被整屏或居中的浮层盖住：滚轮缩放、文档内查找等不该落到底下文档上的操作统一看它。
    /// 主页和对话框由调用方另外判断
    pub(super) fn document_covered(&self) -> bool {
        self.presenting()
            || self.pending_doc_open.is_some()
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
            || self.whiteboard_loading.as_ref().is_some_and(|l| l.is_active())
            || self.centered_overlay_open()
    }

    /// 收起命令面板和全局搜索（不动焦点），返回是否有浮层被关闭
    pub(super) fn dismiss_centered_overlays(&mut self) -> bool {
        let had_cmd = if let Some(cmd) = self.overlay.command_palette.take() {
            self.overlay.exiting_command_palette = Some(cmd);
            true
        } else {
            false
        };
        let had_history = self.history.close();
        let had_sync = self.sync.close();
        self.global_search.close() || had_history || had_sync || had_cmd
    }

    /// 收起全部瞬态浮层（含命令面板和全局搜索），返回是否有浮层被关闭。
    pub(super) fn close_transient_overlays(&mut self) -> bool {
        let had_centered = self.dismiss_centered_overlays();
        self.close_anchored_overlays() || had_centered
    }

    /// 持有焦点的元素已经不在界面上（浮层关掉、切到主页、按钮消失）时按键没有去处，
    /// 所有快捷键都会失灵：把焦点交给当前该接键盘的地方
    pub(super) fn recover_lost_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 对话框、白板、看图查看器自己管焦点
        if window.has_active_dialog(cx) || self.whiteboard_editor.is_some() || self.image_viewer.is_some() {
            return;
        }
        if self.history.open {
            window.focus(&self.history_focus, cx);
        } else if self.sync.open {
            window.focus(&self.sync_focus, cx);
        } else if self.global_search.open {
            self.global_search_input.update(cx, |s, cx| s.focus(window, cx));
        } else if self.overlay.command_palette.is_some() {
            self.command_state.update(cx, |s, cx| s.focus(window, cx));
        } else if self.show_home || self.document_covered() {
            window.focus(&self.focus_handle, cx);
        } else {
            self.focus_active_editor(window, cx);
        }
        // 这里在绘制途中被调用，改焦点不会自动重画：补一帧让光标显示出来
        cx.defer_in(window, |_, window, _| window.refresh());
    }

    /// 从主页回到编辑区。凡是把 `show_home` 改回 `false`、接着显示或操作当前文档的地方都走这里，
    /// 免得漏掉重新载入源码编辑器（换文档的路径由 `after_doc_swapped` 同步）
    pub(super) fn show_editor_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_home {
            self.show_home = false;
            self.memory.note_left_home();
            cx.notify();
        }
        self.ensure_source_loaded(window, cx);
    }

    /// 写入剪贴板并弹出统一的「已复制」轻提示。
    pub(super) fn copy_with_notice(text: impl Into<String>, window: &mut Window, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
        window.push_notification(
            Notification::success(Self::locale(cx).text("copied_notice")),
            cx,
        );
    }

    pub(super) fn sync_workspace_watcher(&mut self) {
        let target = self
            .folder_root
            .as_deref()
            .or(self.home.browse_dir.as_deref())
            .or_else(|| self.doc.file_path.as_deref().and_then(Path::parent));
        self.fs_watcher.sync_root(target);
    }

    pub(super) fn refresh_home_data(&mut self, cx: &mut Context<Self>) {
        if self.home.browse_dir.as_ref().is_some_and(|d| !d.is_dir()) {
            self.home.browse_dir = self.folder_root.clone();
        }
        self.home.ensure_browse_dir(self.folder_root.as_ref());
        let dir = self
            .home
            .browse_dir
            .clone()
            .or_else(|| self.folder_root.clone());
        let root_dir = self.folder_root.clone();
        let (recent, pinned) = (self.prefs.recent_files.clone(), self.prefs.pinned_files.clone());
        let subfolders = self.prefs.home_subfolders;
        let scan_gen = self.home.begin_scan();
        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_spawn(async move {
                    home::scan_home_with_root(dir.as_deref(), root_dir.as_deref(), subfolders, &recent, &pinned)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.home.accept_scan(scan_gen, snapshot) {
                    // 文件变了，正在显示的搜索结果也跟着更新
                    this.run_home_search(std::time::Duration::ZERO, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 在主页对某工作区或子目录执行新建操作后，将主页视图与当前工作区对齐到目标目录，
    /// 确保左侧栏和右侧列表框立即展示刚创建的文件夹/文件。
    pub(in crate::workspace) fn align_home_to_dir(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let target_root = sidebar::owning_workspace_for_dir(
            dir,
            self.folder_root.as_deref(),
            &self.prefs.workspaces,
        );
        let root_changed = !self
            .folder_root
            .as_deref()
            .is_some_and(|cur| sidebar::same_path(cur, &target_root));
        if root_changed && target_root.is_dir() {
            self.folder_root = Some(target_root.clone());
            self.prefs.last_folder = Some(target_root.to_string_lossy().into_owned());
            self.file_entries.clear();
            self.file_tree_state
                .update(cx, |state, cx| state.set_items(Vec::new(), cx));
            self.sync_workspace_watcher();
            storage::save_prefs(&self.prefs);
        }
        self.home.focus_dir(dir.to_path_buf());
    }

    /// 处于主页时立即刷新主页快照；处于编辑模式时只标记脏，等切回主页再扫描（避免每次保存/Alt-Tab 扫 200+ 文件）。
    pub(super) fn mark_home_dirty_or_refresh(&mut self, cx: &mut Context<Self>) {
        // 工作区里的文件变过了：大纲页显示着的话，下一帧重新查反向链接
        self.links.backlinks.stale = true;
        if self.show_home {
            self.refresh_home_data(cx);
        } else {
            self.home.snapshot_dirty = true;
        }
    }

    /// 切换侧栏标签（大纲 / 文件），往右边的标签切时内容向左滑。已经是这个标签时返回 `false`。
    pub(super) fn switch_sidebar_tab(&mut self, tab: SidebarTab) -> bool {
        if self.sidebar_tab == tab {
            return false;
        }
        self.sidebar_tab_anim_dir = if tab.index() > self.sidebar_tab.index() {
            motion::ViewDirection::Left
        } else {
            motion::ViewDirection::Right
        };
        self.sidebar_tab = tab;
        self.sidebar_tab_anim_epoch = self.sidebar_tab_anim_epoch.wrapping_add(1);
        true
    }

    pub(super) fn set_sidebar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.prefs.sidebar_open == open {
            return;
        }
        self.prefs.sidebar_open = open;
        self.sidebar_tween.animate_to(self.sidebar_outer_target());
        // 窗口窄、两边放不下时左侧栏优先，收起右侧 AI 面板
        if open && self.agent_panel_open() && !self.editor_has_room_for_both() {
            self.prefs.agent_panel_open = false;
            self.agent_panel_tween.animate_to(0.0);
        }
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    pub(super) fn set_format_bar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.prefs.format_bar_open == open {
            return;
        }
        self.prefs.format_bar_open = open;
        self.format_bar_tween.animate_to(self.format_bar_target());
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    pub(super) fn switch_workspace(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if !folder.is_dir() {
            return;
        }
        // 开着的搜索结果是旧工作区的
        self.dismiss_centered_overlays();
        self.home.tree_collapsed = false;
        self.home.go_to_dir(folder.clone(), true);
        self.prefs.add_workspace(&folder.to_string_lossy());
        self.prefs.last_folder = Some(folder.to_string_lossy().into_owned());
        self.folder_root = Some(folder.clone());
        self.sync_workspace_watcher();
        if !self.show_home {
            self.set_sidebar_open(true, cx);
            self.switch_sidebar_tab(SidebarTab::Files);
        }
        storage::save_prefs(&self.prefs);
        self.refresh_home_data(cx);

        self.tree_scan_gen = self.tree_scan_gen.wrapping_add(1);
        let scan_gen = self.tree_scan_gen;
        let scan_dir = folder.clone();
        cx.spawn(async move |this, cx| {
            let (entries, nodes) = cx
                .background_spawn(async move {
                    let nodes = scan_tree_nodes(&scan_dir);
                    let entries = sidebar::tree_nodes_to_file_entries(&nodes);
                    (entries, nodes)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.tree_scan_gen == scan_gen && this.folder_root.as_ref() == Some(&folder) {
                    this.file_entries = entries;
                    let items = tree_nodes_to_items(&nodes);
                    this.file_tree_state
                        .update(cx, |state, cx| state.set_items(items, cx));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn remove_workspace(&mut self, path_str: &str, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let removed_name = Path::new(path_str)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path_str)
            .to_string();
        self.prefs.remove_workspace(path_str);

        let was_active = self
            .folder_root
            .as_ref()
            .is_some_and(|r| r.to_string_lossy().eq_ignore_ascii_case(path_str));
        if was_active {
            if let Some(next_ws) = self
                .prefs
                .workspaces
                .first()
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
            {
                self.switch_workspace(next_ws, cx);
            } else {
                self.folder_root = None;
                self.home.browse_dir = None;
                self.sync_workspace_watcher();
                self.prefs.last_folder = None;
                self.file_entries.clear();
                self.file_tree_state
                    .update(cx, |state, cx| state.set_items(Vec::new(), cx));
                self.refresh_home_data(cx);
            }
        }
        storage::save_prefs(&self.prefs);
        window.push_notification(
            Notification::info(locale.format("workspace_removed_notice", "name", &removed_name)),
            cx,
        );
        cx.notify();
    }

    pub(super) fn toggle_home_page(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open {
            self.close_whiteboard_editor_if_open(window, cx);
            self.cancel_pending_doc_open();
            self.code_find.close();
        }
        self.close_transient_overlays();
        self.cancel_smooth_scroll();
        if open {
            self.close_inline_video_runtime();
            self.zoom.hide_hud();
        }
        if self.show_home != open {
            self.view_anim_epoch = self.view_anim_epoch.wrapping_add(1);
            self.view_anim_dir = if open {
                motion::ViewDirection::Down
            } else {
                motion::ViewDirection::Up
            };
        }
        self.show_home = open;
        if !open {
            self.home.leave_home();
            self.whiteboard_return = None;
        }
        if open {
            self.memory.note_entered_home();
            self.home.ensure_browse_dir(self.folder_root.as_ref());
            self.refresh_home_data(cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::HomeIdle, window, cx);
        } else {
            self.memory.note_left_home();
            self.ensure_source_loaded(window, cx);
            self.focus_active_editor(window, cx);
        }
        cx.notify();
    }

    pub(super) fn open_settings_page(
        &mut self,
        page: Option<SettingsPage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_whiteboard_editor_if_open(window, cx);
        // 从白板过来的路径在这之后重新记下；别的入口打开设置不显示「返回白板」
        self.whiteboard_return = None;
        self.cancel_pending_doc_open();
        self.code_find.close();
        self.close_transient_overlays();
        self.cancel_smooth_scroll();
        if !self.show_home {
            self.close_inline_video_runtime();
            self.show_home = true;
            self.view_anim_epoch = self.view_anim_epoch.wrapping_add(1);
            self.view_anim_dir = motion::ViewDirection::Down;
            self.home.ensure_browse_dir(self.folder_root.as_ref());
            self.memory.note_entered_home();
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::HomeIdle, window, cx);
        }
        if let Some(target) = page {
            self.home.switch_settings_page(target);
        }
        self.home.ensure_settings_open();
        cx.notify();
    }

    pub(super) fn close_settings_page(&mut self, cx: &mut Context<Self>) {
        self.whiteboard_return = None;
        if self.home.close_settings() {
            self.home.ensure_browse_dir(self.folder_root.as_ref());
            self.refresh_home_data(cx);
            cx.notify();
        }
    }

    pub(super) fn open_welcome_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let mut doc = RichDoc::from_markdown(locale.text("home_sample_md"), None);
        doc.dirty = false;
        self.open_doc_in_tab(doc, false, window, cx);
    }

    pub(super) fn current_markdown(&self, cx: &App) -> String {
        if self.source_editor_live() {
            self.source_editor.read(cx).text().to_string()
        } else {
            self.doc.to_markdown()
        }
    }

    pub(super) fn document_title(&self, locale: Locale) -> String {
        if self.active_tab < self.tabs.len() {
            self.tab_title(self.active_tab, locale)
        } else {
            tabs::doc_title(&self.doc, locale)
        }
    }
    /// 文档派生缓存的键：`(标签页, 文档版本 ⊕ 文档身份)`。
    /// 新解析的文档版本号都从 0 开始，同一标签页换进另一篇文档时单靠版本号可能撞上旧缓存
    /// （缓存里的块下标会越界），所以再混入块数与首尾块 ID（块 ID 全局唯一）。
    pub(super) fn doc_cache_key(&self) -> (u64, u64) {
        let tab_id = self.tabs.get(self.active_tab).map_or(0, |t| t.id);
        let blocks = &self.doc.blocks;
        let mut identity = 0x9e37_79b9_7f4a_7c15u64;
        for v in [
            blocks.len() as u64,
            blocks.first().map_or(0, RichBlock::id),
            blocks.last().map_or(0, RichBlock::id),
        ] {
            identity = (identity ^ v).wrapping_mul(0xbf58_476d_1ce4_e5b9).rotate_left(31);
        }
        (tab_id, self.doc.revision ^ identity)
    }

    pub(super) fn doc_stats(&self) -> crate::markdown::DocStats {
        memo(&self.view_cache.stats, self.doc_cache_key(), || {
            self.doc.stats_with(&mut self.view_cache.stats_cache.borrow_mut())
        })
    }

    pub(super) fn doc_outline(&self) -> Arc<Vec<crate::markdown::OutlineItem>> {
        memo(&self.view_cache.outline, self.doc_cache_key(), || {
            Arc::new(self.doc.outline())
        })
    }

    /// 标题块下标与跨块 `<details>` 分组，按 `(标签页, 文档版本)` 缓存。
    pub(super) fn doc_block_index(&self) -> Rc<DocBlockIndex> {
        memo(&self.view_cache.block_index, self.doc_cache_key(), || {
            Rc::new(DocBlockIndex {
                headings: self
                    .doc
                    .blocks
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, b)| matches!(b, RichBlock::Heading { .. }).then_some(idx))
                    .collect(),
                details_spans: editor_view::multiblock_details_spans(&self.doc),
            })
        })
    }

    /// 全文脚注引用位置索引（小写标签 → 引用所在叶子，按文档顺序），按 `(标签页, 文档版本)` 缓存。
    pub(super) fn doc_footnote_refs(&self) -> FootnoteRefIndex {
        memo(&self.view_cache.footnote_refs, self.doc_cache_key(), || {
            Arc::new(self.doc.footnote_ref_index())
        })
    }

    pub(super) fn doc_display_numbers(&self) -> Arc<HashMap<usize, u32>> {
        memo(&self.view_cache.display_numbers, self.doc_cache_key(), || {
            Arc::new(self.doc.display_numbers())
        })
    }
}
