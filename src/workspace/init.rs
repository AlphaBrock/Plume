//! 工作区初始化：构建输入框与订阅、恢复上次会话与崩溃恢复数据、启动后台刷新与温和光标闪烁。

use super::*;

impl MarkdownWorkspace {
    pub(super) fn new(
        initial_file: Option<PathBuf>,
        initial_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let locale = cx.global::<Shell>().locale;
        let mut prefs = storage::load_prefs();
        let mut status_notice = None;
        let mut opened_directly = initial_file.is_some();

        let mut recovered_untitled_id: Option<String> = None;
        let mut doc = if let Some(path) = initial_file {
            match fileio::read(&path) {
                Ok((text, format)) => {
                    prefs.record_recent(&path.to_string_lossy());
                    // 这个文件上次没保存就异常退出了：打开未保存的内容
                    match storage::load_recovery_for(Some(&path.to_string_lossy())) {
                        Some(recovery) => {
                            status_notice =
                                Some(locale.format("recovered_notice", "time", &recovery.saved_at));
                            recovered_doc(recovery)
                        }
                        None => {
                            let mut doc = RichDoc::from_markdown(&text, Some(path));
                            doc.file_format = format;
                            doc
                        }
                    }
                }
                Err(error) => {
                    // 读不了（比如不是 UTF-8）就明说，不能当成空文档打开后覆盖原文件
                    status_notice = Some(locale.format("error_notice", "error", &error));
                    RichDoc::from_markdown("", None)
                }
            }
        } else if let Some(mut recovery) =
            storage::latest_recovery_matching(|r| !tabs::is_live_other_window_untitled(r))
        {
            opened_directly = true;
            if recovery.file_path.is_none() {
                if recovery.untitled_id.is_none() {
                    // 旧版本的未命名恢复文件没有槽位 ID：挪到第一个标签（id 1）的槽位下，
                    // 免得之后恢复其余草稿时把它当成另一篇再开一个标签
                    recovery.untitled_id = Some(tabs::untitled_slot_id(1));
                    let _ = storage::move_recovery(None, &recovery);
                }
                recovered_untitled_id = recovery.untitled_id.clone();
            }
            status_notice = Some(locale.format("recovered_notice", "time", &recovery.saved_at));
            recovered_doc(recovery)
        } else {
            RichDoc::from_markdown("", None)
        };
        if doc.file_path.is_none() && !doc.dirty {
            doc.file_format.crlf = prefs.default_line_ending == storage::DefaultLineEnding::Crlf;
        }
        doc.set_indent_prefs(prefs.default_indent, prefs.align_indent);

        let show_home = !opened_directly;

        prefs.workspaces.retain(|p| Path::new(p).is_dir());
        if let Some(dir) = initial_dir.as_ref().filter(|d| d.is_dir()) {
            let dir_str = dir.to_string_lossy().into_owned();
            prefs.add_workspace(&dir_str);
            prefs.last_folder = Some(dir_str);
        }
        // 直接打开的文档在上次的工作区（或别的已登记工作区）里就沿用那个工作区，不把它所在的子文件夹当根目录
        let last_root = initial_dir
            .filter(|p| p.is_dir())
            .or_else(|| prefs.last_folder.as_ref().map(PathBuf::from))
            .or_else(|| prefs.workspaces.first().map(PathBuf::from))
            .filter(|p| p.is_dir())
            .map(|p| sidebar::outermost_workspace(&p, &prefs.workspaces));
        let folder_root = match &doc.file_path {
            Some(path) => {
                sidebar::root_for_opened_file(path, last_root.as_deref(), &prefs.workspaces).or(last_root)
            }
            None => last_root,
        }
        .filter(|p| p.is_dir());
        if let Some(root) = &folder_root {
            if prefs.workspaces.is_empty() {
                prefs.add_workspace(&root.to_string_lossy());
            }
        }
        let home_browse_dir = folder_root.clone();
        let home_tab = if folder_root.is_some() {
            HomeTab::AllDocs
        } else if !prefs.recent_files.is_empty() {
            HomeTab::Recent
        } else {
            HomeTab::AllDocs
        };

        // 启动阶段不阻塞主线程全盘扫描目录树，放到异步任务加载（见 new() 尾部）
        let file_entries: Vec<FileEntry> = Vec::new();
        let file_tree_state = cx.new(|cx| TreeState::new(cx));

        // 延迟填充源码编辑器（启动在 WYSIWYG / 主页时无需预序列化完整文档，切到源码模式时由 set_mode 填充）
        // 绑定 Plume 专属 Markdown 源码高亮与整行章节色带装饰器；关闭内置查找条以复用统一浮动查找替换面板
        let source_line_kinds = crate::markdown::highlight::SourceLineKinds::new();
        let source_editor = cx.new(|cx| {
            let mut ed = EditorState::new(window, cx)
                .language("markdown")
                .line_number(true)
                .soft_wrap(true)
                .searchable(false);
            ed.set_highlighter_factory(
                crate::markdown::highlight::markdown_editor_highlighter_factory(
                    source_line_kinds.clone(),
                ),
                cx,
            );
            let _ = ed.create_line_decorations_collection(
                crate::markdown::highlight::markdown_line_decoration_provider(source_line_kinds),
                cx,
            );
            ed
        });

        let mermaid_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 22)
                .soft_wrap(false)
                .placeholder("flowchart LR\n  A --> B")
        });
        let video_source_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .soft_wrap(true)
                .placeholder("<video src=\"...\" controls></video>")
        });
        let code_lang_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("code_lang_placeholder"))
        });
        let home_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("home_search_placeholder"))
        });
        let table_cols_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("3")
                .validate(|text, _| text.chars().all(|c| c.is_ascii_digit()))
        });
        let table_rows_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("4")
                .validate(|text, _| text.chars().all(|c| c.is_ascii_digit()))
        });
        let image_url_input = cx.new(|cx| InputState::new(window, cx).placeholder("https://..."));
        let image_alt_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("image_alt_placeholder"))
        });
        let initial_picgo_path = if prefs.picgo_path.trim().is_empty() {
            crate::media::picgo::detect_default_picgo_path().unwrap_or_default()
        } else {
            prefs.picgo_path.clone()
        };
        let picgo_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(locale.text("settings_picgo_path_placeholder"))
                .default_value(initial_picgo_path)
        });
        let image_custom_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("./assets/${filename}")
                .default_value(prefs.image_custom_path.clone())
        });
        // 侧栏筛选框只留搜索图标，不放占位文字
        let outline_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
        });
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(locale.text("find_placeholder")));
        let replace_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(locale.text("replace_placeholder")));
        let emoji_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("emoji_search_placeholder"))
        });
        let shortcuts_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("shortcuts_search_placeholder"))
        });
        let command_state = cx.new(|cx| CommandState::new(window, cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_window_appearance(window, Self::on_appearance));
        // 切回窗口时：若 OS 文件监听未挂载（如网络盘/受限目录），按 3 秒防抖兜底重扫工作区；
        // 主页停留在「最近」标签时也刷新跨工作区最近文件；其余情况由 OS 文件监听实时驱动，避免 Alt-Tab 无谓扫盘。
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                // 切回窗口时立即后台核对所有已打开标签的 `(mtime, len)`（零 UI 阻塞，无 3 秒漏检），
                // 支持外部编辑器/终端修改文件后即时自动重载（干净标签）或弹出可点击重载提示（未保存冲突）。
                this.sync_open_tabs_from_disk(window, cx);
                let now = Instant::now();
                let should_scan = this
                    .last_activation_rescan
                    .get()
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(3));
                if should_scan {
                    this.last_activation_rescan.set(Some(now));
                    if !this.fs_watcher.is_watching() {
                        this.refresh_workspace_tree(None, cx);
                    } else if this.show_home && this.home_tab == HomeTab::Recent {
                        this.refresh_home_data(cx);
                    }
                }
            } else {
                // 切走窗口时关掉菜单，回来时位置可能已经不对
                this.close_app_menu(cx);
            }
        }));
        subscriptions.push(cx.subscribe_in(
            &emoji_search_input,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let q = this.emoji_search_input.read(cx).value().trim().to_string();
                    if let Some(first) = emoji::search(&q).first() {
                        this.apply_picked_emoji(first.as_str(), true, window, cx);
                    }
                }
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &outline_filter_input,
            window,
            |_this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &shortcuts_filter_input,
            window,
            |_this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &home_search_input,
            window,
            |_this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        for tbl_in in [&table_cols_input, &table_rows_input] {
            subscriptions.push(cx.subscribe_in(
                tbl_in,
                window,
                |this, _state, event: &InputEvent, window, cx| {
                    if this.suppress_sync {
                        return;
                    }
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_table_resize_from_inputs(window, cx);
                    }
                },
            ));
        }

        subscriptions.push(cx.subscribe_in(
            &picgo_path_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let val = state.read(cx).value().trim().to_string();
                    if this.prefs.picgo_path != val {
                        this.prefs.picgo_path = val;
                        this.clear_picgo_verify_result();
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &image_custom_path_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let val = state.read(cx).value().trim().to_string();
                    if this.prefs.image_custom_path != val {
                        this.prefs.image_custom_path = val;
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &mermaid_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    if let Some(target_id) = this.editing_mermaid_id {
                        let new_code = state.read(cx).value().to_string();
                        let changed = this.doc.blocks.iter().any(|b| {
                            matches!(b, RichBlock::CodeBlock { id, code, .. } if *id == target_id && *code != new_code)
                        });
                        if changed {
                            this.record_input_undo(target_id);
                        }
                        if let Some(RichBlock::CodeBlock { code, .. }) =
                            this.doc.blocks.iter_mut().find(|b| b.id() == target_id)
                        {
                            if *code != new_code {
                                *code = new_code;
                                this.doc.dirty = true;
                                this.doc.bump_revision();
                                cx.notify();
                            }
                        }
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &video_source_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    if let Some(target_id) = this.editing_video_id {
                        let new_html = state.read(cx).value().to_string();
                        let changed = this.doc.blocks.iter().any(|b| match b {
                            RichBlock::HtmlBlock { id, html } if *id == target_id => {
                                *html != new_html
                            }
                            RichBlock::Paragraph { id, content } if *id == target_id => {
                                content.src() != new_html
                            }
                            _ => false,
                        });
                        if changed {
                            this.record_input_undo(target_id ^ 0x5649_4445);
                        }
                        if let Some(block) =
                            this.doc.blocks.iter_mut().find(|b| b.id() == target_id)
                        {
                            match block {
                                RichBlock::HtmlBlock { html, .. } if *html != new_html => {
                                    *html = new_html;
                                    this.doc.dirty = true;
                                    this.doc.bump_revision();
                                    cx.notify();
                                }
                                RichBlock::Paragraph { content, .. }
                                    if content.src() != new_html =>
                                {
                                    *content = RichText::from_markdown(&new_html);
                                    this.doc.dirty = true;
                                    this.doc.bump_revision();
                                    cx.notify();
                                }
                                _ => {}
                            }
                        }
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &image_url_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    if let Some((addr, piece_idx)) = this.selected_image {
                        let url = state.read(cx).value().to_string();
                        let alt = this.image_alt_input.read(cx).value().to_string();
                        let target = this.doc.leaf_key_for(addr).unwrap_or(0) ^ ((piece_idx as u64) << 48) ^ 1;
                        this.record_input_undo(target);
                        if let Some(rt) = this.doc.leaf_rich_text_mut(addr) {
                            rt.update_image(piece_idx, alt, url);
                            this.doc.dirty = true;
                            this.doc.bump_revision();
                            cx.notify();
                        }
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &image_alt_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    if let Some((addr, piece_idx)) = this.selected_image {
                        let alt = state.read(cx).value().to_string();
                        let url = this.image_url_input.read(cx).value().to_string();
                        let target = this.doc.leaf_key_for(addr).unwrap_or(0) ^ ((piece_idx as u64) << 48) ^ 2;
                        this.record_input_undo(target);
                        if let Some(rt) = this.doc.leaf_rich_text_mut(addr) {
                            rt.update_image(piece_idx, alt, url);
                            this.doc.dirty = true;
                            this.doc.bump_revision();
                            cx.notify();
                        }
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &source_editor,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if this.suppress_sync || this.mode == EditorViewMode::Wysiwyg {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let prev_len = this.source_prev_len.get();
                    let (cur_val, cur_pos) = {
                        let ed = this.source_editor.read(cx);
                        (ed.value().to_string(), ed.cursor())
                    };
                    let cur_len = cur_val.len();
                    this.source_prev_len.set(cur_len);

                    // 源码模式下单键输入 `/` 构成 `</` 时自动补全栈顶未闭合 HTML 标签（如 `font>`）
                    if cur_len == prev_len.saturating_add(1)
                        && cur_pos <= cur_val.len()
                        && cur_val.is_char_boundary(cur_pos)
                    {
                        if let Some(prefix) = cur_val[..cur_pos].strip_suffix("</") {
                            if let Some(tag) =
                                crate::markdown::html_ast::unclosed_html_tag_for_closing_slash(
                                    prefix,
                                )
                            {
                                let expected = format!("{tag}>");
                                let after = &cur_val[cur_pos..];
                                let already_present = after
                                    .as_bytes()
                                    .get(..expected.len())
                                    .is_some_and(|s| s.eq_ignore_ascii_case(expected.as_bytes()));
                                if !already_present {
                                    this.suppress_sync = true;
                                    this.source_editor.update(cx, |ed, cx| {
                                        ed.insert(expected.clone(), window, cx);
                                    });
                                    this.suppress_sync = false;
                                    this.source_prev_len.set(cur_len + expected.len());
                                }
                            }
                        }
                    }

                    this.doc.dirty = true;
                    this.doc.bump_revision();
                    this.source_edited_since_sync = true;
                    this.source_synced_key = None;
                    this.source_sync_seq = this.source_sync_seq.wrapping_add(1);
                    let seq = this.source_sync_seq;
                    // 350ms 防抖同步到大纲/统计，不再逐键深拷贝整文档撤销快照。
                    // 整篇重新解析放到后台线程（1MB 约 0.3s，以前在 UI 线程上每次停顿都卡这么久），
                    // 解析完回到 UI 线程时若期间又有输入（序号变了）、已切回所见即所得，
                    // 或文档本身换了/改了（切标签、磁盘重载等，看文档缓存键），就丢弃这次结果。
                    cx.spawn(async move |weak, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(350))
                            .await;
                        let Ok(Some((raw, path, doc_key))) = weak.update(cx, |this, cx| {
                            (this.source_sync_seq == seq && this.mode != EditorViewMode::Wysiwyg).then(|| {
                                (
                                    this.source_editor.read(cx).value().to_string(),
                                    this.doc.file_path.clone(),
                                    this.doc_cache_key(),
                                )
                            })
                        }) else {
                            return;
                        };
                        let rebuilt = cx
                            .background_executor()
                            .spawn(async move { RichDoc::from_markdown(&raw, path) })
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            if this.source_sync_seq != seq
                                || this.mode == EditorViewMode::Wysiwyg
                                || this.doc_cache_key() != doc_key
                            {
                                return;
                            }
                            this.doc.adopt_content(rebuilt);
                            this.refresh_search(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &code_lang_input,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if this.suppress_sync {
                    return;
                }
                match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.commit_code_lang_edit(window, cx),
                    _ => {}
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &find_input,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.refresh_search(cx);
                    this.jump_to_current_hit(window, cx);
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => {
                    this.step_search(!*shift, window, cx);
                }
                _ => {}
            },
        ));

        let focus_handle = cx.focus_handle();

        // 注册操作系统级工作区文件系统监听（零轮询，250ms 合并防抖，实时刷新主页、侧栏与已打开标签）
        let (mut fs_watcher, mut fs_rx) = WorkspaceWatcher::new();
        fs_watcher.sync_root(folder_root.as_deref());
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while fs_rx.next().await.is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                while fs_rx.try_recv().is_ok() {}
                let keep = this
                    .update_in(cx, |ws, window, cx| {
                        ws.refresh_workspace_tree(None, cx);
                        ws.sync_open_tabs_from_disk(window, cx);
                    })
                    .is_ok();
                if !keep {
                    break;
                }
            }
        })
        .detach();

        // 注册后台图片、Mermaid 与公式渲染完成刷新通道（零轮询 + 12ms 帧合并防抖，避免并发解码风暴反复全量重绘）
        let (refresh_tx, mut refresh_rx) = futures::channel::mpsc::unbounded::<()>();
        image_cache::register_refresh_sender(refresh_tx);
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while refresh_rx.next().await.is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(12))
                    .await;
                while refresh_rx.try_recv().is_ok() {}
                let keep = this.update(cx, |_, cx| cx.notify()).is_ok();
                cx.update(|cx| cx.refresh_windows());
                if !keep {
                    break;
                }
            }
        })
        .detach();

        // 有未保存的修改时每 2 秒写一次恢复数据，崩溃或被强制结束最多丢 2 秒内的输入；
        // 同时检查语法高亮引擎是否空闲超时（6s），超时后整块释放 SyntaxSet（保留轻量结果缓存）并提示堆回收；
        // 若持续停留在源码模式超过 6 秒，自动延迟释放 WYSIWYG 图片的 GPU 纹理，兼顾短时秒切与低内存常驻。
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if crate::markdown::highlight::release_idle_engine() {
                    #[cfg(windows)]
                    platform::compact_process_heap();
                }
                if this
                    .update_in(cx, |ws, window, cx| {
                        if ws.mode != EditorViewMode::Wysiwyg
                            && ws
                                .source_mode_entered_at
                                .is_some_and(|t| t.elapsed() >= Duration::from_secs(6))
                        {
                            ws.source_mode_entered_at = None;
                            image_cache::release_all_gpu_textures();
                            image_cache::drain_dropped_images(window);
                            #[cfg(windows)]
                            platform::compact_process_heap();
                        }
                        ws.autosave_recovery(cx);
                        ws.release_offscreen_inline_views();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // 光标温和闪烁计时器（530ms）：仅在窗口激活、编辑器聚焦、非主页、WYSIWYG 且无选区时翻转，
        // 避免后台/失焦/选区状态下每 530ms 空转触发全量重绘；输入重置 epoch 后跳过本拍防早闪。
        cx.spawn_in(window, async move |this, cx| {
            let mut seen_epoch = 0u64;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(530))
                    .await;
                let keep = this
                    .update_in(cx, |ws, window, cx| {
                        let active_caret = !ws.show_home
                            && ws.mode == EditorViewMode::Wysiwyg
                            && ws.cursor_leaf.is_some()
                            && !ws.has_selection()
                            && window.is_window_active()
                            && ws.focus_handle.is_focused(window);
                        if !active_caret {
                            seen_epoch = ws.caret_blink_epoch;
                            if !ws.caret_blink_on {
                                ws.caret_blink_on = true;
                            }
                            return;
                        }
                        if ws.caret_blink_epoch != seen_epoch {
                            seen_epoch = ws.caret_blink_epoch;
                            return;
                        }
                        ws.caret_blink_on = !ws.caret_blink_on;
                        cx.notify();
                    })
                    .is_ok();
                if !keep {
                    break;
                }
            }
        })
        .detach();

        let sidebar_initial_w = if prefs.sidebar_open {
            prefs.sidebar_width.clamp(210.0, 420.0) + theme::GAP
        } else {
            0.0
        };
        let format_bar_initial_h = if prefs.format_bar_open {
            FORMAT_BAR_HEIGHT
        } else {
            0.0
        };

        let active_disk_stamp = doc.file_path.as_deref().and_then(tabs::file_disk_stamp);
        let mut ws = Self {
            doc,
            prefs,
            mode: EditorViewMode::Wysiwyg,
            show_home,
            home_tab,
            home_settings_open: false,
            settings_page: SettingsPage::General,
            about_release_notes_open: false,
            release_notes_selected: Some(0),
            settings_scroll: ScrollHandle::new(),
            settings_anim_epoch: 1,
            update_check: UpdateCheckState::Idle,
            picgo_path_input,
            image_custom_path_input,
            picgo_verify_state: PicGoVerifyState::Idle,
            picgo_verify_epoch: 0,
            home_browse_dir,
            home_snapshot: HomeSnapshot::default(),
            home_search_input,
            home_search_open: false,
            home_search_anim_epoch: 1,
            home_scroll: ScrollHandle::new(),
            sidebar_tab: SidebarTab::Outline,
            folder_root,
            fs_watcher,
            file_entries,
            file_tree_state,
            outline_filter_input,
            placeholder_locale: locale,
            cursor_leaf: Some(LeafAddr::Block(0)),
            anchor_leaf: None,
            cursor_anchor: 0,
            cursor_head: Caret::new(0),
            ime_marked_range: None,
            dragging: false,
            caret_blink_on: true,
            caret_blink_epoch: 0,
            geometries: Rc::new(RefCell::new(HashMap::new())),
            measured: Rc::default(),
            block_tops: RefCell::default(),
            content_left: Rc::new(Cell::new(0.)),
            content_right: Rc::new(Cell::new(0.)),
            reveal_after_render: Cell::new(false),
            stats_cache: RefCell::default(),
            cached_stats: RefCell::default(),
            cached_outline: RefCell::default(),
            cached_display_numbers: RefCell::default(),
            cached_footnote_refs: RefCell::default(),
            cached_block_index: RefCell::default(),
            pending_upload_cleanup: RefCell::default(),
            last_math_preview: RefCell::default(),
            last_mermaid_preview: RefCell::default(),
            last_recovery_rev: None,
            home_snapshot_dirty: false,
            last_activation_rescan: Cell::new(None),
            source_sync_seq: 0,
            source_prev_len: Cell::new(0),
            slash_menu: None,
            fence_menu: None,
            fence_scroll: ScrollHandle::new(),
            tree_scan_gen: 0,
            table_resize_block_id: None,
            table_resize_hover: None,
            table_cols_input,
            table_rows_input,
            table_ui: Default::default(),
            table_geom: Rc::default(),
            table_frames: Rc::default(),
            block_drag: None,
            block_motion: RefCell::new(Default::default()),
            pending_scroll_leaf: None,
            scroll_tween: motion::Tween::new(0.0, motion::SCROLL_DURATION),
            scroll_anim_target: None,
            last_anim_scroll_y: None,
            editing_mermaid_id: None,
            editing_html_id: None,
            collapsed_block_heights: Rc::new(RefCell::new(HashMap::new())),
            mermaid_input,
            editing_footnote_def: None,
            footnote_popover: None,
            footnote_popover_hovered: false,
            footnote_popover_close_seq: 0,
            footnote_popover_epoch: 0,
            hovered_footnote_pill: false,
            playing_video_id: None,
            last_out_dismiss: None,
            app_menu: None,
            app_menu_epoch: 0,
            menu_geometry: Rc::new(RefCell::new(menu::MenuGeometry::default())),
            playing_video_src: None,
            editing_video_id: None,
            video_source_input,
            video_viewport_bounds: Rc::new(RefCell::new(HashMap::new())),
            editor_scroll_bounds: Rc::new(RefCell::new(None)),
            editing_code_lang_id: None,
            code_lang_input,
            collapsed_code_blocks: HashSet::new(),
            html_details_open: HashMap::new(),
            selected_image: None,
            image_url_input,
            image_alt_input,
            source_editor,
            source_synced_key: None,
            source_edited_since_sync: false,
            source_mode_entered_at: None,
            command_state,
            command_palette: None,
            command_palette_epoch: 1,
            cmd_palette_focus: cx.focus_handle(),
            last_video_sync: Rc::new(Cell::new(None)),
            find_open: false,
            find_replace_tab: false,
            find_input,
            replace_input,
            search_hits: Vec::new(),
            current_hit: 0,
            block_menu: None,
            emoji_picker: None,
            emoji_search_input,
            emoji_seed: 1,
            emoji_autocomplete: None,
            emoji_ac_anim_epoch: 1,
            editor_zoom: 1.0,
            pinch_zoom_accum: 0.0,
            zoom_hud_visible: false,
            zoom_hud_hovered: false,
            zoom_hud_anim_epoch: 1,
            zoom_hud_timer_epoch: 0,
            sidebar_tween: motion::Tween::new(sidebar_initial_w, motion::SIDEBAR_DURATION),
            sidebar_resizing: false,
            shortcuts_open: false,
            shortcuts_tween: motion::Tween::new(0.0, motion::SIDEBAR_DURATION),
            shortcuts_filter_input,
            shortcuts_scroll: ScrollHandle::new(),
            format_bar_tween: motion::Tween::new(format_bar_initial_h, motion::VIEW_DURATION),
            view_anim_epoch: 1,
            sidebar_tab_anim_epoch: 1,
            home_tab_anim_epoch: 1,
            find_anim_epoch: 1,
            slash_anim_epoch: 1,
            block_menu_anim_epoch: 1,
            emoji_anim_epoch: 1,
            status_notice,
            last_recovery_hash: None,
            input_undo: None,
            suppress_sync: false,
            scroll_handle: ScrollHandle::new(),
            outline_scroll: UniformListScrollHandle::new(),
            outline_followed: Cell::new(None),
            outline_scroll_anim: Cell::new(None),
            outline_prefer_cursor: Cell::new(false),
            viewport_anchor: Rc::new(RefCell::new(None)),
            pending_resize_anchor: Rc::new(RefCell::new(None)),
            tabs: {
                let mut t = DocTab::new(1, RichDoc::from_markdown("", None), false);
                if recovered_untitled_id.is_some() {
                    t.untitled_recovery_id = recovered_untitled_id;
                }
                vec![t]
            },
            active_tab: 0,
            next_tab_id: 1,
            tab_scroll: ScrollHandle::new(),
            tab_scrolled_left: Cell::new(false),
            closed_tabs: Vec::new(),
            active_disk_stamp,
            pending_close: None,
            hot_handoff_exiting: false,
            focus_handle,
            _subscriptions: subscriptions,
        };
        ws.restore_session(opened_directly);
        ws.restore_untitled_drafts();
        // 若当前活动文档有路径，按活动文档对齐侧栏目录树；否则按已选工作区在后台异步扫描目录树
        if ws.doc.file_path.is_some() {
            ws.ensure_sidebar_tree_for_active_doc(cx);
        } else if ws.folder_root.is_some() {
            ws.refresh_workspace_tree(None, cx);
        }
        ws.refresh_home_data(cx);
        ws
    }

}
