//! 工作区初始化：构建输入框与订阅、恢复上次会话与崩溃恢复数据、启动后台刷新与温和光标闪烁。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::command::CommandState;
use gpui_kit::component::input::{EditorState, InputEvent, InputState, TextareaState};
use gpui_kit::component::tree::TreeState;
use gpui_kit::{Context, ScrollHandle, UniformListScrollHandle, Window, WindowVisibility};
use gpui_kit::prelude::*;

use crate::markdown::emoji;
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, RichText};
use crate::media::image_cache;
use crate::Shell;
#[cfg(windows)]
use crate::platform;
use crate::storage::fs_watch::WorkspaceWatcher;
use crate::storage::{self, fileio};
use crate::storage::sidebar::{self, FileEntry};
use crate::ui::{motion, theme};
use crate::workspace::chrome::menu;
use crate::workspace::{MarkdownWorkspace, recovered_doc};
use crate::workspace::substates::{
    AsrUiState, CodeFindState, DocViewCache, FindState, FootnoteHoverState, GlobalSearchState, HistoryState, HomeSettingsState,
    LinksState, MemoryLifecycleState,
    OverlayState, ReclaimTier, SourceModeState, ZoomState,
    source_beacon_line_decoration_provider,
};
use crate::workspace::tabs::{self, DocTab};
use crate::workspace::types::{EditorViewMode, FORMAT_BAR_HEIGHT, HomeTab, SidebarTab};

impl MarkdownWorkspace {
    pub(super) fn new(
        initial_file: Option<PathBuf>,
        initial_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(windows)]
        let _ = platform::detect_window_uma_gpu(window);
        let locale = cx.global::<Shell>().locale;
        let mut prefs = storage::load_prefs();
        let mut status_notice = None;
        let mut opened_directly = initial_file.is_some();

        let mut recovered_untitled_id: Option<String> = None;
        // 大文档不在这里同步解析：首帧前在 UI 线程解析 5 MB 要 1 秒多。先用空白文档出窗口，
        // 创建完由 `workspace::open` 交给后台解析后替换这个空白标签。有未保存的恢复内容、
        // 或它本来就在上次会话的标签里（要占回原来的位置）时仍按原样同步打开
        let pending_initial_open = initial_file
            .as_ref()
            .filter(|path| {
                std::fs::metadata(path).is_ok_and(|m| {
                    m.len() >= crate::workspace::ops::file_ops::LARGE_PARSE_BYTES as u64
                }) && storage::load_recovery_for(Some(&path.to_string_lossy())).is_none()
                    && !prefs
                        .open_tabs
                        .iter()
                        .any(|s| sidebar::same_path(Path::new(s), path))
            })
            .cloned();
        let mut doc = if pending_initial_open.is_some() {
            RichDoc::from_markdown("", None)
        } else if let Some(path) = initial_file {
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
        let initial_dir_given = initial_dir.as_ref().is_some_and(|d| d.is_dir());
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
        if let Some(root) = &folder_root
            && prefs.workspaces.is_empty()
        {
            prefs.add_workspace(&root.to_string_lossy());
        }
        let home_browse_dir = folder_root.clone();
        // 指明打开某个文件夹时显示它的内容；平时从最近打开的文档接着写
        let home_tab = if initial_dir_given || prefs.recent_files.is_empty() {
            HomeTab::AllDocs
        } else {
            HomeTab::Recent
        };

        // 启动阶段不阻塞主线程全盘扫描目录树，放到异步任务加载（见 new() 尾部）
        let file_entries: Vec<FileEntry> = Vec::new();
        let file_tree_state = cx.new(|cx| TreeState::new(cx));

        // 延迟填充源码编辑器（启动在 WYSIWYG / 主页时无需预序列化完整文档，切到源码模式时由 set_mode 填充）
        // 绑定 Plume 专属 Markdown 源码高亮、整行章节色带与跳转定位信标装饰器；关闭内置查找条以复用统一浮动查找替换面板
        let source_line_kinds = crate::markdown::highlight::SourceLineKinds::new();
        let source_state_init = SourceModeState::default();
        let source_beacon_slot = source_state_init.beacon.clone();
        let mut source_overview_ruler = None;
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
            let _ = ed.create_line_decorations_collection(
                source_beacon_line_decoration_provider(source_beacon_slot),
                cx,
            );
            source_overview_ruler = Some(ed.create_overview_ruler_decorations_collection(Vec::new(), cx));
            ed
        });
        let mut source_state = source_state_init;
        if let Some(ruler) = source_overview_ruler {
            source_state.overview_ruler = ruler;
        }

        // Mermaid 源码用轻量代码编辑器（无行号 / 折叠 / 缩进参考线 / 内置查找），套用与代码块同源的 Mermaid 高亮；
        // 高度由卡片按行数给出，和代码块一样随内容自适应
        let mermaid_input = cx.new(|cx| {
            let mut ed = EditorState::new(window, cx)
                .language("mermaid")
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(false)
                .searchable(false)
                .placeholder("flowchart LR\n  A --> B");
            ed.set_highlighter_factory(crate::markdown::highlight::input_highlighter_factory(), cx);
            ed
        });
        let video_source_input = cx.new(|cx| {
            let mut ed = EditorState::new(window, cx)
                .language("html")
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(true)
                .scroll_beyond_last_line(Some(0))
                .searchable(false)
                .placeholder("<video src=\"...\" controls></video>");
            ed.set_highlighter_factory(crate::markdown::highlight::input_highlighter_factory(), cx);
            ed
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
        // 大纲筛选框：漏斗图标 + 「筛选标题」占位，和「搜索」页的全文搜索框区分开
        let outline_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("outline_filter_placeholder"))
        });
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(locale.text("find_placeholder")));
        let replace_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(locale.text("replace_placeholder")));
        let code_find_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(locale.text("find_placeholder")));
        let code_replace_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(locale.text("replace_placeholder")));
        let global_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("global_search_placeholder"))
        });
        let global_replace_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("replace_placeholder"))
        });
        let emoji_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("emoji_search_placeholder"))
        });
        let shortcuts_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("shortcuts_search_placeholder"))
        });
        let meeting_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(locale.text("meeting_search_placeholder"))
        });
        let meeting_edit_input = cx.new(|cx| InputState::new(window, cx));
        let chat_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(locale.text("chat_placeholder"))
        });
        let meeting_rename_input = cx.new(|cx| InputState::new(window, cx));
        let command_state = cx.new(|cx| CommandState::new(window, cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_window_appearance(window, Self::on_appearance));
        subscriptions.push(cx.on_focus_lost(window, Self::recover_lost_focus));
        // 切回窗口时：若 OS 文件监听未挂载（如网络盘/受限目录），按 3 秒防抖兜底重扫工作区；
        // 主页停留在「最近」标签时也刷新跨工作区最近文件；其余情况由 OS 文件监听实时驱动，避免 Alt-Tab 无谓扫盘。
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.memory.note_window_active(active);
            if active {
                this.agent.last_active_ms = crate::agent::activity::now_ms();
                // Windows 上改了系统的“动画效果”开关没有人通知，切回窗口时重新读一次；
                // 设置里选了减少或开启时不受影响
                gpui_kit::base::apply_system_reduce_motion(cx);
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
                    } else if this.show_home && this.home.tab == HomeTab::Recent {
                        this.refresh_home_data(cx);
                    }
                }
                if this.show_home && !this.memory.home_idle_trimmed {
                    this.schedule_memory_reclaim(ReclaimTier::HomeIdle, window, cx);
                }
            } else {
                // 切走窗口时关掉菜单，回来时位置可能已经不对；若失焦超过 12s 则进入静默低内存态
                this.close_app_menu(cx);
                if this.memory.window_visible {
                    this.schedule_memory_reclaim(ReclaimTier::WindowBlur, window, cx);
                }
            }
        }));
        // 监听窗口最小化/隐藏与恢复可见：最小化 500ms 后自动挂起 1×1 交换链与媒体缓存，恢复时立即唤醒重绘
        let vis_weak = cx.entity().downgrade();
        subscriptions.push(window.observe_window_visibility(move |visibility, window, cx| {
            let visible = visibility == WindowVisibility::Visible;
            let _ = vis_weak.update(cx, |this, cx| {
                this.memory.note_window_visible(visible);
                if visible {
                    cx.notify();
                    if this.show_home {
                        this.schedule_memory_reclaim(ReclaimTier::HomeIdle, window, cx);
                    }
                } else {
                    this.schedule_memory_reclaim(ReclaimTier::WindowMinimize, window, cx);
                }
            });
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
            &global_search_input,
            window,
            // 回车由浮层自己处理（打开命中），这里不再重搜
            |this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule_global_search(cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &global_replace_input,
            window,
            |this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) && this.global_search.confirm_replace {
                    this.global_search.confirm_replace = false;
                    cx.notify();
                }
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
            &chat_input,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                // 发送按钮跟着有没有内容变
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { shift: false, .. } => this.chat_send(window, cx),
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &meeting_search_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change)
                    && let Some(m) = &mut this.meeting
                {
                    m.search_query = state.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &meeting_edit_input,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.meeting_commit_edit_entry(window, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &meeting_rename_input,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.meeting_commit_rename_speaker(true, window, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &home_search_input,
            window,
            |this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.home_query_changed(cx);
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
                        this.home.clear_picgo_verify_result();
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
                if matches!(event, InputEvent::Change)
                    && let Some(target_id) = this.editing_mermaid_id
                {
                    let new_code = state.read(cx).value().to_string();
                    let changed = this.doc.blocks.iter().any(|b| {
                        matches!(b, RichBlock::CodeBlock { id, code, .. } if *id == target_id && *code != new_code)
                    });
                    if changed {
                        this.record_input_undo(target_id);
                    }
                    if let Some(RichBlock::CodeBlock { code, .. }) =
                        this.doc.blocks.iter_mut().find(|b| b.id() == target_id)
                        && *code != new_code
                    {
                        *code = new_code;
                        this.doc.dirty = true;
                        this.doc.bump_revision();
                        cx.notify();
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
                if matches!(event, InputEvent::Change)
                    && let Some(target_id) = this.editing_video_id
                {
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
                    let mut updated_src: Option<Option<String>> = None;
                    if let Some(block) =
                        this.doc.blocks.iter_mut().find(|b| b.id() == target_id)
                    {
                        match block {
                            RichBlock::HtmlBlock { html, .. } if *html != new_html => {
                                *html = new_html;
                                updated_src = Some(block.video_src());
                                this.doc.dirty = true;
                                this.doc.bump_revision();
                                cx.notify();
                            }
                            RichBlock::Paragraph { content, .. }
                                if content.src() != new_html =>
                            {
                                *content = RichText::from_markdown(&new_html);
                                updated_src = Some(block.video_src());
                                this.doc.dirty = true;
                                this.doc.bump_revision();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }
                    if let Some(next_src) = updated_src
                        && this.playing_video_id == Some(target_id)
                    {
                        match next_src {
                            Some(src) if this.playing_video_src.as_deref() != Some(src.as_str()) => {
                                this.playing_video_src = Some(src);
                                this.last_video_sync.set(None);
                            }
                            None => this.stop_inline_video(),
                            _ => {}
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
                if matches!(event, InputEvent::Change)
                    && let Some((addr, piece_idx)) = this.selected_image
                {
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
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &image_alt_input,
            window,
            |this, state, event: &InputEvent, _window, cx| {
                if this.suppress_sync {
                    return;
                }
                if matches!(event, InputEvent::Change)
                    && let Some((addr, piece_idx)) = this.selected_image
                {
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
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &source_editor,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                // 主页上清空过的编辑器里的文本不是正文，不能解析进文档
                if this.suppress_sync || !this.source_editor_live() {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let prev_len = this.source.prev_len.get();
                    // 只读 Rope 的长度和光标前两个字节：大文档逐键复制全文要好几毫秒，
                    // 只有单键输入恰好构成 `</` 时才复制光标前的文本去找未闭合标签
                    let (cur_len, close_tag) = {
                        let ed = this.source_editor.read(cx);
                        let text = ed.text();
                        let pos = ed.cursor();
                        let len = text.len();
                        let mut close_tag = None;
                        // 源码模式下单键输入 `/` 构成 `</` 时自动补全栈顶未闭合 HTML 标签（如 `font>`）
                        if len == prev_len.saturating_add(1)
                            && (2..=len).contains(&pos)
                            && text.byte(pos - 2) == b'<'
                            && text.byte(pos - 1) == b'/'
                        {
                            let prefix = text.slice(..pos - 2).to_string();
                            if let Some(tag) =
                                crate::markdown::html_ast::unclosed_html_tag_for_closing_slash(
                                    &prefix,
                                )
                            {
                                let expected = format!("{tag}>");
                                let already_present = pos + expected.len() <= len
                                    && expected
                                        .bytes()
                                        .enumerate()
                                        .all(|(k, b)| text.byte(pos + k).eq_ignore_ascii_case(&b));
                                if !already_present {
                                    close_tag = Some(expected);
                                }
                            }
                        }
                        (len, close_tag)
                    };
                    this.source.prev_len.set(cur_len);
                    if let Some(expected) = close_tag {
                        this.suppress_sync = true;
                        this.source_editor.update(cx, |ed, cx| {
                            ed.insert(expected.clone(), window, cx);
                        });
                        this.suppress_sync = false;
                        this.source.prev_len.set(cur_len + expected.len());
                    }

                    // 文档本身要等后台解析采用后才变，这里不递增文档版本：
                    // 否则统计、大纲、块索引等按版本缓存的派生数据会逐键对着旧文档白算一遍
                    this.source.clear_beacon(cx);
                    this.doc.dirty = true;
                    let seq = this.source.note_edit(Instant::now());
                    // 停顿 350ms 同步到大纲/统计；一直在打字时按 `SourceModeState::parse_due` 定时强制解析一次，
                    // 整篇重新解析在后台线程做，见 `start_source_parse`。
                    cx.spawn(async move |weak, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(350))
                            .await;
                        let _ = weak.update(cx, |this, cx| {
                            if this.source.sync_seq == seq {
                                this.start_source_parse(false, cx);
                            } else if this.source.parse_due(Instant::now()) {
                                this.start_source_parse(true, cx);
                            }
                        });
                    })
                    .detach();
                }
            },
        ));

        // 源码模式大纲实时 Scroll-Spy：仅当滚动或移动光标实际跨越章节标题时才通知工作区刷新，
        // 同章节内连续滚动/打字零多余重绘，保 120fps+ 帧率。
        subscriptions.push(cx.observe(&source_editor, |this, ed, cx| {
            this.source_touched = true;
            if this.suppress_sync || this.show_home || this.mode != EditorViewMode::SourceCode {
                return;
            }
            let (cur_scroll_y, cur_line) = {
                let state = ed.read(cx);
                (state.scroll_y_f64(), state.cursor_position().line as usize)
            };
            let prev_scroll = this.source.last_observed_scroll_y.replace(cur_scroll_y);
            let prev_line = this.source.last_observed_cursor_line.replace(cur_line);
            let scrolled = (cur_scroll_y - prev_scroll).abs() > 1.0;
            let cursor_moved = cur_line != prev_line;
            if scrolled && !cursor_moved {
                this.outline_prefer_cursor.set(false);
            } else if cursor_moved && !scrolled {
                this.outline_prefer_cursor.set(true);
            }
            if (scrolled || cursor_moved)
                && this.outline_followed.get() != this.active_outline_block(cx)
            {
                cx.notify();
            }
        }));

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

        subscriptions.push(cx.subscribe_in(
            &replace_input,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.replace_current(window, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &code_find_input,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if this.suppress_sync {
                    return;
                }
                match event {
                    InputEvent::Change => {
                        this.refresh_code_find(cx);
                        this.scroll_to_code_find_hit(window, cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        this.step_code_find(!*shift, window, cx);
                    }
                    _ => {}
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &code_replace_input,
            window,
            |this, _state, event: &InputEvent, window, cx| {
                if this.suppress_sync {
                    return;
                }
                if let InputEvent::PressEnter { .. } = event {
                    this.replace_current_in_code_block(window, cx);
                }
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
                let released_syntax = crate::markdown::highlight::release_idle_engine();
                if this
                    .update_in(cx, |ws, window, cx| {
                        let animating = ws.has_active_animations();
                        #[cfg(windows)]
                        if released_syntax && !animating {
                            platform::collect_allocator_light();
                        }
                        if !animating
                            && ws.mode != EditorViewMode::Wysiwyg
                            && ws
                                .source.mode_entered_at
                                .is_some_and(|t| t.elapsed() >= Duration::from_secs(6))
                        {
                            ws.source.mode_entered_at = None;
                            image_cache::release_all_gpu_textures();
                            image_cache::drain_dropped_images(window);
                            #[cfg(windows)]
                            {
                                platform::trim_window_gpu_memory(window, None, false, false);
                                platform::compact_process_heap();
                            }
                        }
                        ws.autosave_recovery(cx);
                        if !animating {
                            ws.release_offscreen_inline_views();
                        }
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

        let agent_panel_initial_w = if prefs.agent_enabled && prefs.agent_panel_open {
            crate::workspace::chrome::agent_panel::AGENT_PANEL_W + theme::GAP
        } else {
            0.0
        };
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
        let focus_dim_initial = if prefs.focus_mode { 0.30 } else { 1.0 };

        let active_disk_stamp = doc.file_path.as_deref().and_then(tabs::file_disk_stamp);
        let mut ws = Self {
            doc,
            prefs,
            mode: EditorViewMode::Wysiwyg,
            show_home,
            home: HomeSettingsState::new(home_tab, home_browse_dir),
            picgo_path_input,
            image_custom_path_input,
            home_search_input,
            sidebar_tab: SidebarTab::Outline,
            links: LinksState::default(),
            backlinks_scroll: UniformListScrollHandle::new(),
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
            caret_motion: Rc::default(),
            view_cache: DocViewCache::default(),
            content_left: Rc::new(Cell::new(0.)),
            content_right: Rc::new(Cell::new(0.)),
            reveal_after_render: Cell::new(false),
            image_uploads: Default::default(),
            html_image_clicked: None,
            pending_upload_cleanup: RefCell::default(),
            last_math_preview: RefCell::default(),
            last_mermaid_preview: RefCell::default(),
            mermaid_avail_w: Rc::default(),
            carousels: RefCell::default(),
            last_whiteboard_preview: RefCell::default(),
            whiteboard_avail_w: Rc::default(),
            whiteboard_src_keys: RefCell::default(),
            wb_image_scenes: RefCell::default(),
            image_viewer: None,
            whiteboard_editor: None,
            whiteboard_leaving: None,
            whiteboard_return: None,
            whiteboard_last_write: None,
            whiteboard_loading: None,
            whiteboard_loading_gen: 0,
            whiteboard_upload_tabs: HashMap::new(),
            image_viewer_flush_frames: 0,
            immersive: None,
            presentation: None,
            more_menu_open: false,
            more_menu_epoch: 1,
            stray_breaks: 0,
            workspace_root_bounds: Rc::default(),
            editor_panel_bounds: Rc::default(),
            editor_area_bounds: Rc::default(),
            body_area_bounds: Rc::default(),
            last_recovery_rev: None,
            source_touched: true,
            source_autosaving: false,
            last_activation_rescan: Cell::new(None),
            source: source_state,
            overlay: OverlayState::default(),
            tree_scan_gen: 0,
            table_resize_block_id: None,
            table_resize_hover: None,
            table_cols_input,
            table_rows_input,
            table_ui: Default::default(),
            table_geom: Rc::default(),
            table_frames: Rc::default(),
            table_motion: RefCell::default(),
            block_drag: None,
            block_motion: RefCell::new(Default::default()),
            edge_scroll_at: Cell::new(None),
            pending_scroll_leaf: None,
            scroll_tween: motion::Spring::new(0.0, motion::SPRING_SCROLL).with_rest(motion::PIXEL_REST),
            scroll_anim_target: None,
            last_anim_scroll_y: None,
            focus_dim_spring: motion::Spring::new(
                focus_dim_initial,
                motion::SPRING_FOCUS_DIM,
            ),
            last_focus_block_id: None,
            focus_spot: None,
            focus_block_anim_epoch: 0,
            focus_block_changed_at: Instant::now() - Duration::from_secs(1),
            last_reduce_motion: false,
            editing_mermaid_id: None,
            editing_html_id: None,
            collapsed_block_heights: Rc::new(RefCell::new(HashMap::new())),
            mermaid_input,
            editing_footnote_def: None,
            footnote: FootnoteHoverState::default(),
            playing_video_id: None,
            last_out_dismiss: None,
            app_menu: None,
            exiting_app_menu: None,
            app_menu_epoch: 0,
            menu_geometry: Rc::new(RefCell::new(menu::MenuGeometry::default())),
            playing_video_src: None,
            playing_video_started: None,
            editing_video_id: None,
            video_source_input,
            video_viewport_bounds: Rc::new(RefCell::new(HashMap::new())),
            editor_scroll_bounds: Rc::new(RefCell::new(None)),
            editing_code_lang_id: None,
            code_lang_input,
            collapsed_code_blocks: HashSet::new(),
            code_fold_anim: None,
            task_check_anim: None,
            html_details_open: HashMap::new(),
            selected_image: None,
            image_url_input,
            image_alt_input,
            source_editor,
            command_state,
            cmd_palette_focus: cx.focus_handle(),
            global_search_focus: cx.focus_handle(),
            history_focus: cx.focus_handle(),
            history: HistoryState::default(),
            spell: Default::default(),
            last_video_sync: Rc::new(Cell::new(None)),
            find: FindState::default(),
            find_input,
            replace_input,
            code_find: CodeFindState::default(),
            code_find_input,
            code_replace_input,
            global_search: GlobalSearchState::default(),
            global_search_input,
            global_replace_input,
            global_search_scroll: UniformListScrollHandle::new(),
            emoji_search_input,
            zoom: ZoomState::default(),
            sidebar_tween: motion::Spring::new(sidebar_initial_w, motion::SPRING_PANEL).with_rest(motion::PIXEL_REST),
            sidebar_resizing: false,
            shortcuts_open: false,
            more_submenu: None,
            last_more_submenu: None,
            shortcuts_tween: motion::Spring::new(0.0, motion::SPRING_PANEL).with_rest(motion::PIXEL_REST),
            agent_panel_tween: motion::Spring::new(agent_panel_initial_w, motion::SPRING_PANEL).with_rest(motion::PIXEL_REST),
            shortcuts_filter_input,
            shortcuts_scroll: ScrollHandle::new(),
            shortcuts_group: None,
            shortcuts_page: Default::default(),
            format_bar_tween: motion::Spring::new(format_bar_initial_h, motion::SPRING_PANEL).with_rest(motion::PIXEL_REST),
            flow_shift_anim: None,
            page_width_anim: None,
            wysiwyg_jump_beacon: None,
            agent: Default::default(),
            chat: Default::default(),
            chat_input,
            asr: AsrUiState::default(),
            asr_service: crate::asr::service::DictationService::new(),
            meeting: None,
            meeting_tails: Vec::new(),
            meeting_service: crate::asr::meeting_service::MeetingService::new(),
            #[cfg(windows)]
            meeting_audio_player: None,
            meeting_search_input,
            meeting_edit_input,
            meeting_rename_input,
            pending_doc_open: None,
            pending_doc_open_seq: 0,
            pending_doc_cancel_gen: 0,
            pending_preview_gen: 0,
            view_anim_epoch: 1,
            view_anim_dir: motion::ViewDirection::Up,
            editor_view_anim_epoch: 0,
            editor_view_anim_dir: motion::ViewDirection::Left,
            sidebar_tab_anim_epoch: 1,
            sidebar_tab_anim_dir: motion::ViewDirection::Left,
            status_notice,
            pending_initial_open,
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
            tab_lens_metrics: Rc::new(RefCell::new(tabs::bar_view::TabLensMetrics::default())),
            closed_tabs: Vec::new(),
            active_disk_stamp,
            pending_close: None,
            memory: MemoryLifecycleState::new((1, 0, 1, 1, 1)),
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
        if ws.show_home {
            ws.schedule_memory_reclaim(ReclaimTier::HomeIdle, window, cx);
        }
        ws
    }

}
