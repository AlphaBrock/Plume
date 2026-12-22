//! 异步文件/目录读写、拖拽与粘贴媒体缓存、行内视频覆盖层与文档查找替换。

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AsyncWindowContext, Context, IntoElement, ParentElement, PathPromptOptions, PromptButton, PromptLevel,
    Styled, Window, div, px,
};
use gpui_kit::component::{ActiveTheme, WindowExt};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::prelude::*;

use crate::export::html as export;
use crate::export::scope::ExportScope;
use crate::markdown::richtext::RichDoc;
use crate::{Shell, platform};
use crate::storage::{self, fileio};
use crate::storage::sidebar::{self, FileEntry, TreeNode, scan_tree_nodes, tree_nodes_to_items};
use crate::ui::motion;
use crate::workspace::{MarkdownWorkspace, PendingDocOpen, content_hash, recovered_doc};
use crate::workspace::tabs::{self, PendingClose};
use crate::workspace::types::{
    HomeTab, SidebarTab, action_button, ensure_extension, lucide_icon,
    with_export_extension,
};

/// 不小于这个字节数的文档按顺序逐篇解析（见 [`LARGE_PARSE_GATE`]）
pub(in crate::workspace) const LARGE_PARSE_BYTES: usize = 256 * 1024;
/// 大文档解析闸门：同一时刻只有一篇大文档在后台解析，小文档不受限
static LARGE_PARSE_GATE: futures::lock::Mutex<()> = futures::lock::Mutex::new(());

struct PdfExportProgressNotice;
struct DocxExportProgressNotice;

/// 系统的保存对话框只问过用户输入的那个名字；补上扩展名后指到别的已有文件时，覆盖前再问一次。
async fn may_write_to(path: &Path, asked: &Path, cx: &mut AsyncWindowContext) -> bool {
    if path == asked || !path.exists() {
        return true;
    }
    let Ok(locale) = cx.update(|_, cx| MarkdownWorkspace::locale(cx)) else {
        return false;
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let answer = cx.prompt(
        PromptLevel::Warning,
        &locale.format("overwrite_title", "name", &name),
        None,
        // 第一个是默认按钮：误按回车不该覆盖
        &[PromptButton::cancel(locale.text("cancel")), PromptButton::new(locale.text("overwrite_ok"))],
    );
    answer.await == Ok(1)
}

/// 有图片没放进导出文件时说一声，不让用户发出去才发现缺图
fn notify_skipped_images(count: usize, window: &mut Window, cx: &mut App) {
    if count > 0 {
        let msg = MarkdownWorkspace::locale(cx).format("export_images_skipped", "count", &count);
        window.push_notification(Notification::warning(msg).autohide(false), cx);
    }
}

/// 导出 HTML / PDF 成功后弹出可点击的 `gpui-kit` 原生 `Notification`：
/// 点击操作按钮或提示卡片均可在资源管理器中定位导出的文件并自动关闭提示。
fn push_exported_notification(path: PathBuf, window: &mut Window, cx: &mut App) {
    let locale = MarkdownWorkspace::locale(cx);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let title = locale.format("exported_notice", "name", &file_name);
    let hint = locale.text("exported_reveal_hint");
    let action_label = locale.text("exported_reveal_action");
    let btn_id: gpui_kit::SharedString = format!("export-reveal-{}", path.display()).into();
    let btn_path = path.clone();
    let card_path = path;

    window.push_notification(
        Notification::new()
            .with_type(NotificationType::Success)
            .items_center()
            .title(title)
            .content(move |_, _, cx| {
                div()
                    .mt(px(2.))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint)
                    .into_any_element()
            })
            .cursor_pointer()
            .action(move |_, _, cx| {
                let p = btn_path.clone();
                action_button(btn_id.clone())
                    .outline()
                    .icon(lucide_icon("icons/folder-open.svg"))
                    .label(action_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        platform::reveal_in_explorer(&p);
                        this.dismiss(window, cx);
                    }))
            })
            .on_click(move |_, _, _| {
                platform::reveal_in_explorer(&card_path);
            }),
        cx,
    );
}

impl MarkdownWorkspace {
    /// 取消所有在途的异步文档打开请求并清除加载过渡骨架。
    pub(in crate::workspace) fn cancel_pending_doc_open(&mut self) {
        let had = self.pending_doc_open.take().is_some();
        if had {
            self.pending_doc_cancel_gen = self.pending_doc_cancel_gen.wrapping_add(1);
            self.pending_preview_gen = self.pending_preview_gen.wrapping_add(1);
            self.global_search.pending_jump = None;
        }
    }

    /// 新建空白文档（开一个新标签）
    pub(in crate::workspace) fn new_file_immediate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_doc_open();
        let locale = Self::locale(cx);
        let save_dir = self.home_new_doc_dir();
        let mut doc = RichDoc::from_markdown("", None);
        doc.file_format.crlf = self.prefs.default_line_ending == storage::DefaultLineEnding::Crlf;
        doc.set_indent_prefs(self.prefs.default_indent, self.prefs.align_indent);
        self.open_doc_in_tab(doc, false, window, cx);
        self.tabs[self.active_tab].save_dir = save_dir;
        window.push_notification(Notification::info(locale.text("new_doc_notice")), cx);
    }

    /// 在主页的某个文件夹里新建文档时，首次保存默认存到这个文件夹；其余情况沿用工作区根目录
    fn home_new_doc_dir(&self) -> Option<PathBuf> {
        (self.show_home && !self.home.settings_open && self.home.nav_tab() == HomeTab::AllDocs)
            .then(|| self.home.browse_dir.clone())
            .flatten()
    }

    pub(in crate::workspace) fn sync_folder_views(
        &mut self,
        root: PathBuf,
        entries: Vec<FileEntry>,
        mut tree_nodes: Vec<TreeNode>,
        register_workspace: bool,
        cx: &mut Context<Self>,
    ) {
        // 同一个工作区重新扫描（保存、新建、改名后）：沿用用户原来展开/折叠的文件夹
        let same_root = self
            .folder_root
            .as_deref()
            .is_some_and(|old| sidebar::same_path(old, &root));
        if same_root && !self.file_entries.is_empty() {
            let expanded = self.tree_expansion(cx);
            sidebar::apply_tree_expansion(&mut tree_nodes, &expanded);
        }
        if register_workspace {
            let root_str = root.to_string_lossy().into_owned();
            self.prefs.add_workspace(&root_str);
            self.prefs.last_folder = Some(root_str);
        }
        if !same_root
            && self
                .home
                .browse_dir
                .as_deref()
                .is_none_or(|b| !sidebar::path_within(b, &root))
        {
            self.home.browse_dir = Some(root.clone());
        }
        self.folder_root = Some(root);
        self.sync_workspace_watcher();
        self.file_entries = entries;
        let tree_items = tree_nodes_to_items(&tree_nodes);
        self.file_tree_state
            .update(cx, |state, cx| state.set_items(tree_items, cx));
    }

    /// 确保侧边栏文件树与当前活动文档所在目录（或所属工作区）保持一致，并展开高亮当前文件。
    pub(in crate::workspace) fn ensure_sidebar_tree_for_active_doc(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.doc.file_path.clone() else {
            return;
        };
        let desired = sidebar::root_for_opened_file(
            &path,
            self.folder_root.as_deref(),
            &self.prefs.workspaces,
        );
        let needs_scan =
            desired.is_some() || (self.folder_root.is_some() && self.file_entries.is_empty());
        let Some(root) = desired.or_else(|| needs_scan.then(|| self.folder_root.clone()).flatten())
        else {
            self.reveal_in_tree(&path, cx);
            return;
        };
        if !root.is_dir() {
            return;
        }
        self.tree_scan_gen = self.tree_scan_gen.wrapping_add(1);
        let scan_gen = self.tree_scan_gen;
        let reveal_path = path;
        cx.spawn(async move |this, cx| {
            let (entries, nodes) = cx
                .background_spawn({
                    let root = root.clone();
                    async move {
                        let nodes = scan_tree_nodes(&root);
                        let entries = sidebar::tree_nodes_to_file_entries(&nodes);
                        (entries, nodes)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.tree_scan_gen != scan_gen {
                    return;
                }
                this.sync_folder_views(root, entries, nodes, false, cx);
                this.reveal_in_tree(&reveal_path, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 目录树里当前展开的文件夹 id
    pub(in crate::workspace) fn tree_expansion(&self, cx: &App) -> HashSet<String> {
        let state = self.file_tree_state.read(cx);
        let roots: Vec<_> = (0..)
            .map_while(|ix| state.entry(ix))
            .filter(|entry| entry.depth() == 0)
            .map(|entry| entry.item().clone())
            .collect();
        let mut out = HashSet::new();
        sidebar::collect_tree_expansion(&roots, &mut out);
        out
    }

    /// 在目录树里展开到这个文件并滚过去（打开文档、新建文件后）
    pub(in crate::workspace) fn reveal_in_tree(&mut self, path: &Path, cx: &mut Context<Self>) {
        let kind = if path.is_dir() { "dir" } else { "file" };
        let id: gpui_kit::SharedString = format!("{kind}:{}", path.to_string_lossy()).into();
        self.file_tree_state.update(cx, |state, cx| {
            state.reveal_item(&id, gpui_kit::ScrollStrategy::Nearest, cx);
            let ix = state.index_of(&id);
            state.set_selected_index(ix, cx);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace) fn apply_opened_document(
        &mut self,
        path: PathBuf,
        doc: RichDoc,
        disk_stamp: Option<tabs::DiskStamp>,
        recovered_at: Option<String>,
        folder_scan: Option<(PathBuf, Vec<FileEntry>, Vec<TreeNode>)>,
        preview: bool,
        from_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        // 读文件期间别处已经打开了它（不取消同批次仍在读盘的其它文件）
        if self.focus_open_tab(&path, preview, window, cx) {
            if !from_tree {
                self.ensure_sidebar_tree_for_active_doc(cx);
            }
            self.consume_pending_search_jump(window, cx);
            return;
        }
        self.prefs.record_recent(&path.to_string_lossy());
        if let Some((parent, entries, nodes)) = folder_scan {
            self.tree_scan_gen = self.tree_scan_gen.wrapping_add(1);
            self.sync_folder_views(parent, entries, nodes, false, cx);
        }
        self.open_doc_in_tab(doc, preview, window, cx);
        // 用读文件之前的快照：解析期间文件又被别的程序改了，下次同步要能发现
        self.active_disk_stamp = disk_stamp;
        if crate::platform::bench_log::enabled() {
            let name = path.to_string_lossy().into_owned();
            window.on_next_frame(move |_, _| crate::platform::bench_log::mark("doc_ready", &name));
        }
        self.status_notice =
            recovered_at.map(|time| locale.format("recovered_notice", "time", &time));
        storage::save_prefs(&self.prefs);
        self.mark_home_dirty_or_refresh(cx);
        // 从侧栏「搜索」结果打开的：跳到命中处
        self.consume_pending_search_jump(window, cx);
        cx.notify();
    }

    /// 打开文件（正式标签，来源为首页卡片 / 最近打开 / 打开文件对话框 / 外部双击）
    pub(in crate::workspace) fn open_file_from_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file_with(path, false, false, window, cx);
    }

    /// 从侧边栏文件树内打开文件（单击预览、双击/回车固定；保持当前文件树根目录不动）
    pub(in crate::workspace) fn open_file_from_tree(
        &mut self,
        path: PathBuf,
        pin: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_with(path, !pin, true, window, cx);
    }

    fn open_file_with(
        &mut self,
        path: PathBuf,
        preview: bool,
        from_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_whiteboard_editor_if_open(window, cx);
        if self.focus_open_tab(&path, preview, window, cx) {
            if !from_tree {
                self.ensure_sidebar_tree_for_active_doc(cx);
            }
            return;
        }
        // 立即进入平滑过渡态：从主页打开时第一时间滑入编辑页，超过 65ms 柔和淡入骨架屏，
        // 避免大文档冷启动在主页停顿后再硬切。
        // 非预览打开（拖入多个文件、命令行/资源管理器批量打开）不递增 `pending_doc_cancel_gen`，
        // 确保批量打开中的每一篇都会正常落入标签页；连续单击预览则递增 `pending_preview_gen` 只保留最后一次。
        self.pending_doc_open_seq = self.pending_doc_open_seq.wrapping_add(1);
        let load_seq = self.pending_doc_open_seq;
        let cancel_gen = self.pending_doc_cancel_gen;
        // 任意新的打开动作都顶掉尚未落盘的旧预览请求（不影响同批次正式打开的多个文件）
        self.pending_preview_gen = self.pending_preview_gen.wrapping_add(1);
        let preview_gen = self.pending_preview_gen;
        let was_home = self.show_home;
        let prev_from_home = self.pending_doc_open.as_ref().is_some_and(|p| p.from_home);
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        self.pending_doc_open = Some(PendingDocOpen {
            seq: load_seq,
            title,
            started: Instant::now(),
            from_home: was_home || prev_from_home,
            preview,
        });
        if was_home {
            // 马上要换成新文档，不必先把当前文档重新载入源码编辑器；没打开成会退回主页，
            // 其余没换成的情况由渲染时的兜底检查补上
            self.show_home = false;
            self.home.leave_home();
            self.view_anim_epoch = self.view_anim_epoch.wrapping_add(1);
            self.view_anim_dir = motion::ViewDirection::Up;
        }
        cx.notify();
        // 小文件在 65ms 内即可读完，不闪骨架；大文件超过 65ms 时触发一次刷新淡入加载骨架
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(65))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pending_doc_open.as_ref().is_some_and(|p| p.seq == load_seq) {
                    cx.notify();
                }
            });
        })
        .detach();

        let current_root = self.folder_root.clone();
        let workspaces = self.prefs.workspaces.clone();
        let need_initial_scan = current_root.is_some() && self.file_entries.is_empty();
        let opening = path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let read_res = cx
                .background_spawn(async move {
                    let stamp = tabs::file_disk_stamp(&path);
                    let (content, format) = fileio::read(&path)?;
                    let recovery = storage::load_recovery_for(Some(&path.to_string_lossy()));
                    let recovered_at = recovery.as_ref().map(|r| r.saved_at.clone());
                    // 在后台线程完成 Markdown AST 解析，避免大文档打开瞬间阻塞 UI 线程；
                    // 大文档一次只解析一篇：每 MB 解析时临时要多占约 70 MB，一次拖入多篇时并行解析会叠出很高的峰值
                    let gate = if content.len() >= LARGE_PARSE_BYTES {
                        Some(LARGE_PARSE_GATE.lock().await)
                    } else {
                        None
                    };
                    let doc = match recovery {
                        Some(recovery) => recovered_doc(recovery),
                        None => {
                            let mut doc = RichDoc::from_markdown(&content, Some(path.clone()));
                            doc.file_format = format;
                            doc
                        }
                    };
                    drop(gate);
                    let new_root = sidebar::root_for_opened_file_opts(
                        &path,
                        current_root.as_deref(),
                        &workspaces,
                        from_tree,
                    )
                    .or_else(|| need_initial_scan.then_some(current_root).flatten());
                    let scanned = new_root.map(|root| {
                        let nodes = scan_tree_nodes(&root);
                        let entries = sidebar::tree_nodes_to_file_entries(&nodes);
                        (root, entries, nodes)
                    });
                    Ok::<_, std::io::Error>((path, doc, stamp, recovered_at, scanned))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.pending_doc_cancel_gen != cancel_gen
                    || (preview && this.pending_preview_gen != preview_gen)
                {
                    return;
                }
                let mut loaded_from_home = false;
                if this.pending_doc_open.as_ref().is_some_and(|p| p.seq == load_seq) {
                    loaded_from_home = this.pending_doc_open.take().is_some_and(|p| p.from_home);
                } else if read_res.is_ok()
                    && let Some(p) = this.pending_doc_open.as_mut()
                {
                    // 批量打开中前一篇已成功落位，后续其它文件若读盘失败不应再退回主页
                    p.from_home = false;
                }
                match read_res {
                    Ok((path, doc, stamp, recovered_at, scanned)) => {
                        this.editor_view_anim_epoch = this.editor_view_anim_epoch.wrapping_add(1);
                        this.editor_view_anim_dir = if loaded_from_home {
                            motion::ViewDirection::Up
                        } else {
                            motion::ViewDirection::Left
                        };
                        this.apply_opened_document(
                            path,
                            doc,
                            stamp,
                            recovered_at,
                            scanned,
                            preview,
                            from_tree,
                            window,
                            cx,
                        );
                    }
                    Err(error) => {
                        // 没打开就不跳了，免得以后再打开同一个文件时突然跳走
                        if this.global_search.pending_jump.as_ref().is_some_and(|j| j.path == opening) {
                            this.global_search.pending_jump = None;
                        }
                        if loaded_from_home {
                            this.toggle_home_page(true, window, cx);
                        } else if this.focus_handle.is_focused(window) && !this.show_home && !this.document_covered() {
                            // 载入期间焦点暂放在窗口上，没打开成就还给编辑区（源码模式下是源码编辑器）
                            this.focus_active_editor(window, cx);
                        }
                        let msg = Self::locale(cx).format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn open_file_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Self::locale(cx).text("btn_open");
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.open_file_from_path(path.clone(), window, cx);
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn open_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Self::locale(cx).text("open_folder");
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let (entries, nodes) = cx
                .background_spawn({
                    let folder = folder.clone();
                    async move {
                        let nodes = scan_tree_nodes(&folder);
                        let entries = sidebar::tree_nodes_to_file_entries(&nodes);
                        (entries, nodes)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.home.tree_collapsed = false;
                this.home.go_to_dir(folder.clone(), true);
                this.tree_scan_gen = this.tree_scan_gen.wrapping_add(1);
                this.sync_folder_views(folder, entries, nodes, true, cx);
                if !this.show_home {
                    this.set_sidebar_open(true, cx);
                    this.sidebar_tab = SidebarTab::Files;
                }
                storage::save_prefs(&this.prefs);
                this.refresh_home_data(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 保存。`close_after` 为真时保存成功后关闭窗口（关窗时选了“保存”）。
    pub(in crate::workspace) fn save_file(
        &mut self,
        save_as: bool,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !close_after {
            self.pending_close = None;
        }
        let tab_id = self.tabs[self.active_tab].id;
        let content = self.current_markdown(cx);
        let saved_hash = content_hash(&content);
        let format = self.doc.file_format;
        let existing = if save_as {
            None
        } else {
            self.doc.file_path.clone()
        };
        let suggested = self.document_title(Self::locale(cx));
        let start_dir = self.tabs[self.active_tab]
            .save_dir
            .clone()
            .filter(|p| self.doc.file_path.is_none() && p.is_dir())
            .or_else(|| self.asset_base_dir().filter(|p| p.is_dir()))
            .unwrap_or_default();
        let current_root = self.folder_root.clone();
        let first_save = self.doc.file_path.is_none();

        if let Some(path) = existing {
            cx.spawn_in(window, async move |this, cx| {
                let (write_res, disk_stamp) = cx
                    .background_spawn({
                        let path = path.clone();
                        async move {
                            let res = fileio::write(&path, &content, format);
                            let stamp = res.is_ok().then(|| tabs::file_disk_stamp(&path)).flatten();
                            (res, stamp)
                        }
                    })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.finish_save(tab_id, path, write_res, disk_stamp, None, saved_hash, close_after, window, cx);
                });
            })
            .detach();
            return;
        }

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                // 用户取消另存为时清理待关闭状态，防止后续任意保存意外触发关窗/关标签
                let _ = this.update(cx, |this, _| {
                    if close_after {
                        this.pending_close = None;
                    }
                });
                return;
            };
            let path = ensure_extension(raw_path.clone(), "md");
            if !may_write_to(&path, &raw_path, cx).await {
                let _ = this.update(cx, |this, _| {
                    if close_after {
                        this.pending_close = None;
                    }
                });
                return;
            }
            let write_res = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let relocated = match path.parent() {
                            Some(_) if first_save => storage::relocate_cached_media(&content)?,
                            _ => None,
                        };
                        let content = relocated.clone().unwrap_or(content);
                        fileio::write(&path, &content, format)?;
                        let stamp = tabs::file_disk_stamp(&path);
                        let root = current_root.or_else(|| path.parent().map(Path::to_path_buf));
                        let scanned = root.map(|r| {
                            let nodes = scan_tree_nodes(&r);
                            let entries = sidebar::tree_nodes_to_file_entries(&nodes);
                            (r, entries, nodes)
                        });
                        Ok::<_, std::io::Error>((scanned, relocated, stamp))
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match write_res {
                Ok((scanned, relocated, stamp)) => {
                    let saved_hash = match relocated {
                        Some(md) => {
                            // 仅当保存期间用户未继续修改正文时才用搬迁后的 Markdown 同步回文档，避免覆盖并发输入
                            if this.tabs[this.active_tab].id == tab_id {
                                if content_hash(&this.current_markdown(cx)) == saved_hash {
                                    this.adopt_saved_markdown(&md, window, cx);
                                }
                            } else if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id)
                                && content_hash(&tab.doc.to_markdown()) == saved_hash
                            {
                                tab.doc.replace_from_markdown(&md);
                            }
                            content_hash(&md)
                        }
                        None => saved_hash,
                    };
                    this.finish_save(tab_id, path, Ok(()), stamp, scanned, saved_hash, close_after, window, cx)
                }
                Err(err) => {
                    this.finish_save(tab_id, path, Err(err), None, None, saved_hash, close_after, window, cx)
                }
            });
        })
        .detach();
    }

    /// 保存时改写了内容（媒体路径换成 assets/ 相对路径），让编辑区和源码区跟写进文件的一致。
    fn adopt_saved_markdown(&mut self, md: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.doc.replace_from_markdown(md);
        self.clamp_cursor_after_doc_change();
        // 主页上源码编辑器已清空时只改文档，回到编辑区再载入
        if self.source_editor_live() {
            let value = md.to_string();
            self.with_sync_suppressed(|this| {
                this.source_editor
                    .update(cx, |s, cx| s.set_value(value, window, cx));
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace) fn finish_save(
        &mut self,
        tab_id: u64,
        path: PathBuf,
        result: std::io::Result<()>,
        disk_stamp: Option<tabs::DiskStamp>,
        scanned: Option<(PathBuf, Vec<FileEntry>, Vec<TreeNode>)>,
        saved_hash: u64,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        // 保存期间切到了别的标签：结果记到原来那个标签上（含错误提示、旧恢复清理与关闭收尾）
        if self.tabs[self.active_tab].id != tab_id {
            match result {
                Ok(()) => {
                    let mut still_dirty = false;
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let old_key = tab
                            .doc
                            .file_path
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .or_else(|| tab.untitled_recovery_id.clone());
                        storage::clear_recovery_for(old_key.as_deref());
                        storage::clear_recovery_for(Some(&path.to_string_lossy()));
                        tab.forget_recovery();
                        tab.doc.file_path = Some(path.clone());
                        // 保存期间已经休眠的标签里没有正文，它休眠时就是没有修改的
                        still_dirty = !tab.is_lazy() && content_hash(&tab.doc.to_markdown()) != saved_hash;
                        tab.doc.dirty = still_dirty;
                        tab.deleted_name = None;
                        tab.disk_stamp = disk_stamp;
                    }
                    self.prefs.record_recent(&path.to_string_lossy());
                    if let Some((root, entries, nodes)) = scanned {
                        self.tree_scan_gen = self.tree_scan_gen.wrapping_add(1);
                        self.sync_folder_views(root, entries, nodes, false, cx);
                    }
                    storage::save_prefs(&self.prefs);
                    self.mark_home_dirty_or_refresh(cx);
                    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    window.push_notification(
                        Notification::success(locale.format("saved_notice", "name", &file_name)),
                        cx,
                    );
                    self.save_session();
                    if close_after && !still_dirty {
                        if self.pending_close == Some(PendingClose::Tab(tab_id)) {
                            self.pending_close = None;
                            self.close_tab_by_id(tab_id, window, cx);
                        } else {
                            self.continue_pending_close(window, cx);
                        }
                    }
                }
                Err(error) => {
                    if close_after {
                        self.pending_close = None;
                    }
                    let msg = locale.format("error_notice", "error", &error);
                    window.push_notification(Notification::error(msg), cx);
                }
            }
            cx.notify();
            return;
        }
        match result {
            Ok(()) => {
                // 旧路径（另存为、未命名）和新路径的恢复数据都不再需要
                self.discard_recovery();
                self.doc.file_path = Some(path.clone());
                self.tabs[self.active_tab].deleted_name = None;
                self.active_disk_stamp = disk_stamp;
                self.discard_recovery();
                // 保存期间又输入了内容，仍然算未保存
                self.doc.dirty = content_hash(&self.current_markdown(cx)) != saved_hash;
                self.status_notice = None;
                self.prefs.record_recent(&path.to_string_lossy());
                if let Some((root, entries, nodes)) = scanned {
                    self.tree_scan_gen = self.tree_scan_gen.wrapping_add(1);
                    self.sync_folder_views(root, entries, nodes, false, cx);
                }
                storage::save_prefs(&self.prefs);
                self.mark_home_dirty_or_refresh(cx);
                let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                window.push_notification(
                    Notification::success(locale.format("saved_notice", "name", &file_name)),
                    cx,
                );
                self.save_session();
                if close_after && !self.doc.dirty {
                    self.continue_pending_close(window, cx);
                }
            }
            Err(error) => {
                if close_after {
                    self.pending_close = None;
                }
                let msg = locale.format("error_notice", "error", &error);
                window.push_notification(Notification::error(msg), cx);
            }
        }
        cx.notify();
    }

    /// 除了文档目录，导出时还能从哪里取图：打开的工作区、设置里自定义的图片目录
    fn export_image_dirs(&self) -> Vec<PathBuf> {
        let custom = crate::media::picgo::resolve_copy_target_dir(
            storage::ImageInsertAction::CopyToCustomPath,
            &self.prefs.image_custom_path,
            self.doc.file_path.as_deref(),
        );
        self.folder_root.iter().cloned().chain(custom).collect()
    }

    pub(in crate::workspace) fn export_html(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let title = self.document_title(locale);
        let default_name = format!(
            "{}.html",
            title.trim_end_matches(".md").trim_end_matches(".markdown")
        );
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let start_dir = base_dir.clone().unwrap_or_default();
        let image_dirs = self.export_image_dirs();
        let md = self.current_markdown(cx);
        let dark = cx.global::<Shell>().dark;

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = with_export_extension(raw_path.clone(), "html");
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            let write_res = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let skipped = RefCell::<BTreeSet<PathBuf>>::default();
                        let scope = ExportScope {
                            base_dir: base_dir.as_deref(),
                            extra_roots: &image_dirs,
                            locale,
                            skipped: Some(&skipped),
                        };
                        let html = export::render_standalone_html(&title, &md, dark, &scope);
                        fileio::write_atomic(&path, html.as_bytes()).map(|()| skipped.into_inner().len())
                    }
                })
                .await;
            let _ = this.update_in(cx, |_this, window, cx| {
                let locale = Self::locale(cx);
                match write_res {
                    Ok(skipped) => {
                        push_exported_notification(path, window, cx);
                        notify_skipped_images(skipped, window, cx);
                    }
                    Err(error) => {
                        let msg = locale.format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 导出 PDF：始终以浅色纸面生成同源独立 HTML，交由离屏 WebView2 按 A4 版式静默打印为 PDF。
    pub(in crate::workspace) fn export_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let title = self.document_title(locale);
        let default_name = format!(
            "{}.pdf",
            title.trim_end_matches(".md").trim_end_matches(".markdown")
        );
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let start_dir = base_dir.clone().unwrap_or_default();
        let image_dirs = self.export_image_dirs();
        let md = self.current_markdown(cx);

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = with_export_extension(raw_path.clone(), "pdf");
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            let _ = this.update_in(cx, |_this, window, cx| {
                window.push_notification(
                    Notification::info(Self::locale(cx).text("exporting_pdf_notice"))
                        .id::<PdfExportProgressNotice>()
                        .autohide(false),
                    cx,
                );
            });
            let ((html, headings), skipped) = cx
                .background_spawn(async move {
                    let skipped = RefCell::<BTreeSet<PathBuf>>::default();
                    let scope = ExportScope {
                        base_dir: base_dir.as_deref(),
                        extra_roots: &image_dirs,
                        locale,
                        skipped: Some(&skipped),
                    };
                    let rendered = export::render_pdf_html(&title, &md, &scope);
                    (rendered, skipped.into_inner().len())
                })
                .await;
            let pdf_res =
                crate::export::printing::export_pdf(html, headings, path.clone(), cx).await;
            let _ = this.update_in(cx, |_this, window, cx| {
                window.remove_notification::<PdfExportProgressNotice>(cx);
                let locale = Self::locale(cx);
                match pdf_res {
                    Ok(()) => {
                        push_exported_notification(path, window, cx);
                        notify_skipped_images(skipped, window, cx);
                    }
                    Err(crate::export::printing::PdfError::MissingRuntime) => {
                        window.push_notification(
                            Notification::error(locale.text("pdf_webview2_missing")),
                            cx,
                        );
                    }
                    Err(crate::export::printing::PdfError::Timeout) => {
                        window.push_notification(
                            Notification::error(locale.text("pdf_timeout")),
                            cx,
                        );
                    }
                    Err(crate::export::printing::PdfError::Failed(error)) => {
                        let msg = locale.format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 导出 Word (.docx)：
    /// 在后台线程用纯 Rust 引擎（mathra 公式、mermaid-svg 图表）编译为原生 ECMA-376 OOXML `.docx`（含原生可编辑 OMML 公式、双轨矢量图、高亮代码块与提示块）。
    pub(in crate::workspace) fn export_docx(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let title = self.document_title(locale);
        let stem = title
            .trim_end_matches(".md")
            .trim_end_matches(".markdown")
            .trim_end_matches(".txt");
        let default_name = format!("{stem}.docx");
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let start_dir = base_dir.clone().unwrap_or_default();
        let image_dirs = self.export_image_dirs();
        let md = self.current_markdown(cx);

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = with_export_extension(raw_path.clone(), "docx");
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            let _ = this.update_in(cx, |_this, window, cx| {
                window.push_notification(
                    Notification::info(Self::locale(cx).text("exporting_docx_notice"))
                        .id::<DocxExportProgressNotice>()
                        .autohide(false),
                    cx,
                );
            });
            let write_res = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let skipped = RefCell::<BTreeSet<PathBuf>>::default();
                        let scope = ExportScope {
                            base_dir: base_dir.as_deref(),
                            extra_roots: &image_dirs,
                            locale,
                            skipped: Some(&skipped),
                        };
                        let bytes = crate::export::docx::render_docx(&title, &md, &scope)?;
                        fileio::write_atomic(&path, &bytes).map_err(|e| e.to_string())?;
                        Ok::<_, String>(skipped.into_inner().len())
                    }
                })
                .await;
            let _ = this.update_in(cx, |_this, window, cx| {
                window.remove_notification::<DocxExportProgressNotice>(cx);
                let locale = Self::locale(cx);
                match write_res {
                    Ok(skipped) => {
                        push_exported_notification(path, window, cx);
                        notify_skipped_images(skipped, window, cx);
                    }
                    Err(error) => {
                        let msg = locale.format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- 查找替换与撤销重做 ----

}
