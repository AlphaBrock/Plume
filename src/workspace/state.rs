//! 工作区状态协调、恢复持久化、瞬态浮层关闭、剪贴板轻提示与文档派生缓存。

use super::*;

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
            (&self.emoji_search_input, "emoji_search_placeholder"),
            (&self.shortcuts_filter_input, "shortcuts_search_placeholder"),
            (&self.picgo_path_input, "settings_picgo_path_placeholder"),
        ] {
            let text = locale.text(key).to_string();
            input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        }
    }

    /// 当前文档的路径（恢复数据按它区分），未命名为 `None`。
    pub(super) fn doc_path_key(&self) -> Option<String> {
        self.doc
            .file_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
    }

    /// 当前文档的恢复存储键：已保存文档用文件路径，未命名文档用当前标签独立槽位 ID。
    pub(super) fn doc_recovery_key(&self) -> Option<String> {
        self.doc_path_key().or_else(|| {
            self.tabs
                .get(self.active_tab)
                .and_then(|t| t.untitled_recovery_id.clone())
        })
    }

    pub(super) fn recovery_data(&self, cx: &App) -> RecoveryData {
        let file_path = self.doc_path_key();
        let untitled_id = if file_path.is_none() {
            self.tabs
                .get(self.active_tab)
                .and_then(|t| t.untitled_recovery_id.clone())
        } else {
            None
        };
        RecoveryData {
            file_path,
            untitled_id,
            content: self.current_markdown(cx),
            saved_at: platform::now_string(),
            bom: self.doc.file_format.bom,
            crlf: self.doc.file_format.crlf,
        }
    }

    pub(super) fn autosave_recovery(&mut self, cx: &mut Context<Self>) {
        if !self.doc.dirty {
            return;
        }
        // WYSIWYG 模式下内容未变化直接 O(1) 跳过，避免每 2 秒全量序列化文档
        if self.mode == EditorViewMode::Wysiwyg && self.last_recovery_rev == Some(self.doc.revision) {
            return;
        }
        let rev = (self.mode == EditorViewMode::Wysiwyg).then_some(self.doc.revision);
        let data = self.recovery_data(cx);
        let hash = content_hash(&data.content);
        if self.last_recovery_hash == Some(hash) {
            self.last_recovery_rev = rev;
            return;
        }
        self.last_recovery_hash = Some(hash);
        self.last_recovery_rev = rev;
        // 写盘放到后台线程，避免大文档 JSON 序列化与原子替换阻塞 UI 线程。
        // 先领取代数：写盘前这份恢复数据若已被保存/放弃删掉，或有更新的写入，这次就不落盘
        let epoch = storage::reserve_recovery_write(data.storage_key());
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move { storage::save_recovery_reserved(&data, epoch) })
                .await;
            if saved.is_err() {
                // 写盘失败：清掉记下的哈希，下个周期即使内容没变也会重试
                let _ = this.update(cx, |this, _| {
                    if this.last_recovery_hash == Some(hash) {
                        this.last_recovery_hash = None;
                        this.last_recovery_rev = None;
                    }
                });
            }
        })
        .detach();
    }

    /// 丢弃当前文档的恢复数据（保存成功、选择不保存、换文档时）。
    pub(super) fn discard_recovery(&mut self) {
        storage::clear_recovery_for(self.doc_recovery_key().as_deref());
        self.last_recovery_hash = None;
        self.last_recovery_rev = None;
    }

    pub(super) fn base_font_size(&self) -> f32 {
        self.prefs.font_size.clamp(11.0, 28.0)
    }

    pub(super) fn editor_zoom(&self) -> f32 {
        self.editor_zoom
            .clamp(ops::scroll::EDITOR_ZOOM_MIN, ops::scroll::EDITOR_ZOOM_MAX)
    }

    pub(super) fn font_size(&self) -> f32 {
        self.base_font_size() * self.editor_zoom()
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
        let had = self.slash_menu.is_some()
            || self.fence_menu.is_some()
            || self.block_menu.is_some()
            || self.emoji_picker.is_some()
            || self.emoji_autocomplete.is_some()
            || self.app_menu.is_some()
            || self.table_resize_block_id.is_some()
            || self.table_resize_hover.is_some()
            || self.editing_code_lang_id.is_some()
            || self.footnote_popover.is_some()
            || self.hovered_footnote_pill;
        self.slash_menu = None;
        self.fence_menu = None;
        self.block_menu = None;
        self.emoji_picker = None;
        self.emoji_autocomplete = None;
        self.app_menu = None;
        self.table_resize_block_id = None;
        self.table_resize_hover = None;
        self.editing_code_lang_id = None;
        self.footnote_popover = None;
        self.footnote_popover_hovered = false;
        self.footnote_popover_close_seq = self.footnote_popover_close_seq.wrapping_add(1);
        self.hovered_footnote_pill = false;
        had
    }

    /// 收起全部瞬态浮层（含居中命令面板），返回是否有浮层被关闭。
    pub(super) fn close_transient_overlays(&mut self) -> bool {
        let had_cmd = self.command_palette.take().is_some();
        self.close_anchored_overlays() || had_cmd
    }

    /// 编程式更新输入框值时临时屏蔽 `InputEvent::Change` 反向写回（支持嵌套调用，杜绝早退漏复位）。
    pub(super) fn with_sync_suppressed<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.suppress_sync;
        self.suppress_sync = true;
        let out = f(self);
        self.suppress_sync = prev;
        out
    }

    /// 将指定 Markdown 文本同步到源码编辑器：若 `(tab_id, doc.revision)` 已同步且未经编辑，
    /// 直接跳过 `set_value`（避免重建 Rope、重置高亮器与软换行排版），实现毫秒级切换。
    pub(super) fn sync_source_editor_with_markdown(
        &mut self,
        md: String,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = self.doc_cache_key();
        if self.source_synced_key == Some(key) && !self.source_edited_since_sync {
            if focus {
                self.source_editor.update(cx, |s, cx| s.focus(window, cx));
            }
            return;
        }
        self.source_prev_len.set(md.len());
        self.with_sync_suppressed(|this| {
            this.source_editor.update(cx, |s, cx| {
                s.set_value(md, window, cx);
                if focus {
                    s.focus(window, cx);
                }
            });
        });
        self.source_synced_key = Some(key);
        self.source_edited_since_sync = false;
    }

    /// 将当前文档内容同步到源码编辑器（不触发反向脏标记）。
    pub(super) fn sync_source_editor_from_doc(
        &mut self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = self.doc_cache_key();
        if self.source_synced_key == Some(key) && !self.source_edited_since_sync {
            if focus {
                self.source_editor.update(cx, |s, cx| s.focus(window, cx));
            }
            return;
        }
        let md = self.doc.to_markdown();
        self.sync_source_editor_with_markdown(md, focus, window, cx);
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
            .or(self.home_browse_dir.as_deref())
            .or_else(|| self.doc.file_path.as_deref().and_then(Path::parent));
        self.fs_watcher.sync_root(target);
    }

    pub(super) fn refresh_home_data(&mut self, cx: &mut Context<Self>) {
        self.home_snapshot_dirty = false;
        if self.home_browse_dir.as_ref().is_some_and(|d| !d.is_dir()) {
            self.home_browse_dir = self.folder_root.clone();
        }
        let dir = self
            .home_browse_dir
            .clone()
            .or_else(|| self.folder_root.clone());
        let recent = self.prefs.recent_files.clone();
        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_spawn(async move { home::scan_home(dir.as_deref(), &recent) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.home_snapshot = snapshot;
                cx.notify();
            });
        })
        .detach();
    }

    /// 处于主页时立即刷新主页快照；处于编辑模式时只标记脏，等切回主页再扫描（避免每次保存/Alt-Tab 扫 200+ 文件）。
    pub(super) fn mark_home_dirty_or_refresh(&mut self, cx: &mut Context<Self>) {
        if self.show_home {
            self.refresh_home_data(cx);
        } else {
            self.home_snapshot_dirty = true;
        }
    }

    pub(super) fn set_sidebar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.prefs.sidebar_open == open {
            return;
        }
        self.prefs.sidebar_open = open;
        let target = if open {
            self.prefs.sidebar_width.clamp(210.0, 420.0) + theme::GAP
        } else {
            0.0
        };
        self.sidebar_tween.animate_to(target);
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    pub(super) fn set_format_bar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.prefs.format_bar_open == open {
            return;
        }
        self.prefs.format_bar_open = open;
        self.format_bar_tween
            .animate_to(if open { FORMAT_BAR_HEIGHT } else { 0.0 });
        storage::save_prefs(&self.prefs);
        cx.notify();
    }

    pub(super) fn switch_workspace(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if !folder.is_dir() {
            return;
        }
        self.home_tab = HomeTab::AllDocs;
        self.home_browse_dir = Some(folder.clone());
        self.prefs.add_workspace(&folder.to_string_lossy());
        self.prefs.last_folder = Some(folder.to_string_lossy().into_owned());
        self.folder_root = Some(folder.clone());
        self.sync_workspace_watcher();
        if !self.show_home {
            self.set_sidebar_open(true, cx);
            if self.sidebar_tab != SidebarTab::Files {
                self.sidebar_tab = SidebarTab::Files;
                self.sidebar_tab_anim_epoch = self.sidebar_tab_anim_epoch.wrapping_add(1);
            }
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
                self.home_browse_dir = None;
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
        self.close_transient_overlays();
        self.cancel_smooth_scroll();
        if open {
            self.stop_inline_video();
            self.zoom_hud_visible = false;
            self.zoom_hud_hovered = false;
        }
        if self.show_home != open {
            self.view_anim_epoch = self.view_anim_epoch.wrapping_add(1);
        }
        self.show_home = open;
        if !open {
            self.home_settings_open = false;
            self.about_release_notes_open = false;
            self.clear_picgo_verify_result();
        }
        if open {
            if self.home_browse_dir.is_none() {
                self.home_browse_dir = self.folder_root.clone();
            }
            self.refresh_home_data(cx);
        } else {
            if self.mode == EditorViewMode::Wysiwyg {
                window.focus(&self.focus_handle, cx);
            } else {
                self.source_editor.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        cx.notify();
    }

    pub(super) fn open_settings_page(
        &mut self,
        page: Option<SettingsPage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_transient_overlays();
        self.cancel_smooth_scroll();
        self.home_search_open = false;
        if !self.show_home {
            self.stop_inline_video();
            self.show_home = true;
            self.view_anim_epoch = self.view_anim_epoch.wrapping_add(1);
            if self.home_browse_dir.is_none() {
                self.home_browse_dir = self.folder_root.clone();
            }
        }
        if let Some(target) = page {
            if self.settings_page != target || self.about_release_notes_open {
                if self.settings_page == SettingsPage::Image && target != SettingsPage::Image {
                    self.clear_picgo_verify_result();
                }
                self.settings_page = target;
                self.about_release_notes_open = false;
                self.settings_anim_epoch = self.settings_anim_epoch.wrapping_add(1);
            }
        }
        if !self.home_settings_open {
            self.home_settings_open = true;
            self.about_release_notes_open = false;
            self.settings_anim_epoch = self.settings_anim_epoch.wrapping_add(1);
        }
        let _ = window;
        cx.notify();
    }

    pub(super) fn close_settings_page(&mut self, cx: &mut Context<Self>) {
        if self.home_settings_open {
            self.home_settings_open = false;
            self.about_release_notes_open = false;
            self.clear_picgo_verify_result();
            self.home_tab_anim_epoch = self.home_tab_anim_epoch.wrapping_add(1);
            self.refresh_home_data(cx);
            cx.notify();
        }
    }

    /// 清除设置中心「图像 -> PicGo 验证」已结束的结果条（验证进行中时不打断）。
    pub(super) fn clear_picgo_verify_result(&mut self) {
        if !matches!(self.picgo_verify_state, PicGoVerifyState::Testing) {
            self.picgo_verify_state = PicGoVerifyState::Idle;
            self.picgo_verify_epoch = self.picgo_verify_epoch.wrapping_add(1);
        }
    }

    pub(super) fn open_welcome_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let mut doc = RichDoc::from_markdown(locale.text("home_sample_md"), None);
        doc.dirty = false;
        self.open_doc_in_tab(doc, false, window, cx);
    }

    pub(super) fn current_markdown(&self, cx: &App) -> String {
        if self.mode != EditorViewMode::Wysiwyg {
            self.source_editor.read(cx).value().to_string()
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
        let key = self.doc_cache_key();
        if let Some((k, stats)) = *self.cached_stats.borrow() {
            if k == key {
                return stats;
            }
        }
        let stats = self.doc.stats_with(&mut self.stats_cache.borrow_mut());
        *self.cached_stats.borrow_mut() = Some((key, stats));
        stats
    }

    pub(super) fn doc_outline(&self) -> Arc<Vec<crate::markdown::OutlineItem>> {
        let key = self.doc_cache_key();
        if let Some((k, ref items)) = *self.cached_outline.borrow() {
            if k == key {
                return items.clone();
            }
        }
        let items = Arc::new(self.doc.outline());
        *self.cached_outline.borrow_mut() = Some((key, items.clone()));
        items
    }

    /// 标题块下标与跨块 `<details>` 分组，按 `(标签页, 文档版本)` 缓存。
    pub(super) fn doc_block_index(&self) -> Rc<DocBlockIndex> {
        let key = self.doc_cache_key();
        if let Some((k, ref index)) = *self.cached_block_index.borrow()
            && k == key
        {
            return index.clone();
        }
        let index = Rc::new(DocBlockIndex {
            headings: self
                .doc
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(idx, b)| matches!(b, RichBlock::Heading { .. }).then_some(idx))
                .collect(),
            details_spans: editor_view::multiblock_details_spans(&self.doc),
        });
        *self.cached_block_index.borrow_mut() = Some((key, index.clone()));
        index
    }

    /// 全文脚注引用位置索引（小写标签 → 引用所在叶子，按文档顺序），按 `(标签页, 文档版本)` 缓存。
    pub(super) fn doc_footnote_refs(&self) -> FootnoteRefIndex {
        let key = self.doc_cache_key();
        if let Some((k, ref refs)) = *self.cached_footnote_refs.borrow()
            && k == key
        {
            return refs.clone();
        }
        let refs = Arc::new(self.doc.footnote_ref_index());
        *self.cached_footnote_refs.borrow_mut() = Some((key, refs.clone()));
        refs
    }

    pub(super) fn doc_display_numbers(&self) -> Arc<HashMap<usize, u32>> {
        let key = self.doc_cache_key();
        if let Some((k, ref nums)) = *self.cached_display_numbers.borrow() {
            if k == key {
                return nums.clone();
            }
        }
        let nums = Arc::new(self.doc.display_numbers());
        *self.cached_display_numbers.borrow_mut() = Some((key, nums.clone()));
        nums
    }
}
