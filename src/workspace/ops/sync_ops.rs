//! 同步浮层的操作：找和处理冲突副本、Git 同步、对象存储与 WebDAV 同步。
//! 真正的工作在 [`crate::sync`] 里，这里负责放到后台跑、核对编辑器的状态、把结果告诉用户。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::{ClipboardItem, Context, ScrollStrategy, Window};

use crate::links::media::{self, Gather, Gathered, Strays};
use crate::links;
use crate::markdown::richtext::is_image_extension;
use crate::media::picgo;
use crate::platform;
use crate::platform::credentials;
use crate::search;
use crate::storage::{self, fileio, history, sidebar};
use crate::sync::config::{ConfigError, RemoteConfig, RemoteKind};
use crate::sync::conflicts::ConflictCopy;
use crate::sync::engine::{Engine, Failure, LocalActions, Report, SyncError};
use crate::sync::git::{self, Change, ChangeKind, Git, GitError, Repo};
use crate::sync::http::EndpointError;
use crate::sync::merge::{Choice, Chunk, TextMerge};
use crate::sync::placeholder::{self, CloudDrive};
use crate::sync::remote::{self, Remote, RemoteError};
use crate::sync::{self, baseline, scan};
use crate::ui::i18n::Locale;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::history_ops::diff_rows;
use crate::workspace::substates::{CommitLog, Compare, DiffRow, HistoryDiff, Job, JobKind, SyncTab, TextCompare, compare_rows};
use crate::workspace::types::{action_button, lucide_icon};

struct ConflictCopyNotice;

/// 差异视图里显示的文件最多多大
const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;

/// 冲突副本文件名里的时间，Windows 文件名不能有冒号
fn copy_stamp() -> String {
    platform::now_string().replace(':', "")
}

pub(in crate::workspace) fn file_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(in crate::workspace) fn git_error_text(locale: Locale, err: &GitError) -> String {
    match err {
        GitError::NotInstalled => locale.text("sync_git_missing").into(),
        GitError::TooOld(version) => locale.format("sync_git_too_old", "version", version),
        GitError::NotARepository => locale.text("sync_git_not_repository").into(),
        GitError::UntrustedOwner => locale.text("sync_git_untrusted").into(),
        GitError::OperationInProgress => locale.text("sync_git_in_progress").into(),
        GitError::DetachedHead => locale.text("sync_git_detached").into(),
        GitError::NoRemote => locale.text("sync_git_no_remote").into(),
        GitError::UnresolvedCopies(n) => locale.format("sync_unresolved_copies", "count", n),
        GitError::FileTooLarge(path) => locale.format("sync_git_file_too_large", "name", path),
        GitError::Unrelated => locale.text("sync_git_unrelated").into(),
        GitError::LoginFailed => locale.text("sync_login_failed").into(),
        GitError::Network => locale.text("sync_network_failed").into(),
        GitError::Rejected => locale.text("sync_git_rejected").into(),
        GitError::Cancelled => locale.text("sync_cancelled").into(),
        GitError::TimedOut => locale.text("sync_timed_out").into(),
        GitError::Other(said) => locale.format("error_notice", "error", said),
    }
}

fn config_error_text(locale: Locale, err: ConfigError) -> &'static str {
    match err {
        ConfigError::Endpoint(EndpointError::Invalid) => locale.text("sync_bad_endpoint"),
        ConfigError::Endpoint(EndpointError::Insecure) => locale.text("sync_insecure_endpoint"),
        ConfigError::MissingBucket => locale.text("sync_bad_bucket"),
        ConfigError::MissingUser => locale.text("sync_missing_user"),
        ConfigError::BadPrefix => locale.text("sync_bad_prefix"),
    }
}

pub(in crate::workspace) fn remote_error_text(locale: Locale, err: &RemoteError) -> String {
    match err {
        RemoteError::Changed => locale.text("sync_changed_meanwhile").into(),
        RemoteError::NotFound => locale.text("sync_remote_not_found").into(),
        RemoteError::Denied => locale.text("sync_login_failed").into(),
        RemoteError::Network(detail) => format!("{} ({detail})", locale.text("sync_network_failed")),
        RemoteError::BadAnswer(detail) => locale.format("sync_bad_answer", "detail", detail),
        RemoteError::Full => locale.text("sync_remote_full").into(),
        RemoteError::Server { status, message } => locale.format("sync_server_error", "detail", &format!("{status} {message}").trim_end()),
        RemoteError::Cancelled => locale.text("sync_cancelled").into(),
    }
}

fn sync_error_text(locale: Locale, err: &SyncError) -> String {
    match err {
        SyncError::Local(detail) => locale.format("error_notice", "error", detail),
        SyncError::Remote(err) => remote_error_text(locale, err),
        SyncError::Busy => locale.text("sync_busy_elsewhere").into(),
        SyncError::OutOfDate => locale.text("sync_out_of_date").into(),
    }
}

pub(in crate::workspace) fn failure_text(locale: Locale, failure: &Failure) -> String {
    match failure {
        Failure::ChangedMeanwhile => locale.text("sync_changed_meanwhile").into(),
        Failure::Local(detail) => locale.format("error_notice", "error", detail),
        Failure::Remote(err) => remote_error_text(locale, err),
    }
}

/// 处理一份冲突副本：核对两个文件还是对比时的样子，把副本的内容记进版本历史，写好原文件，再把副本移进回收站
fn resolve_copy(copy: &ConflictCopy, seen: (u128, u128), choose: impl FnOnce(&[u8], Vec<u8>) -> Vec<u8>) -> io::Result<bool> {
    let (ours, theirs) = (fs::read(&copy.original)?, fs::read(&copy.copy)?);
    if (history::content_hash(&ours), history::content_hash(&theirs)) != seen {
        return Ok(false);
    }
    history::keep_other(&copy.original, &theirs);
    let result = choose(&ours, theirs);
    if result != ours {
        history::write(&copy.original, &result)?;
    }
    platform::move_to_recycle_bin(&copy.copy)?;
    Ok(true)
}

/// 差异视图里的一侧；没有这个文件时为空，不是文本的返回 `None`
pub(in crate::workspace) fn diff_side(bytes: Option<Vec<u8>>) -> Option<String> {
    let bytes = bytes.unwrap_or_default();
    if bytes.len() > MAX_DIFF_BYTES || bytes.contains(&0) {
        return None;
    }
    fileio::decode(bytes).ok().map(|(text, _)| text)
}

/// 新增或删掉的文件有一边是空的，不为它画一条空行
pub(in crate::workspace) fn without_blank_sides(rows: Vec<DiffRow>) -> Vec<DiffRow> {
    let tidy = |row: &DiffRow| match row {
        DiffRow::Removed(text) | DiffRow::Added(text) if text.trim().is_empty() => None,
        DiffRow::Changed { old, new, .. } if old.trim().is_empty() => Some(DiffRow::Added(new.clone())),
        DiffRow::Changed { old, new, .. } if new.trim().is_empty() => Some(DiffRow::Removed(old.clone())),
        other => Some(other.clone()),
    };
    let tidied: Vec<DiffRow> = rows.iter().filter_map(tidy).collect();
    // 只差空行时照原样显示，不然会被说成“内容相同”
    if tidied.is_empty() { rows } else { tidied }
}

/// 笔记旁边放图片的文件夹：按“图像”设置里选的来，选的位置同步不到时用 `assets`
fn media_dir_for(action: storage::ImageInsertAction, custom: &str, root: &Path, doc: &Path) -> PathBuf {
    let synced = |dir: &PathBuf| {
        let inside = sidebar::path_within(dir, root).then(|| links::relative_path(root, dir)).flatten();
        inside.is_some_and(|path| !scan::is_ignored_path(&format!("{path}/a.png")))
    };
    picgo::resolve_copy_target_dir(action, custom, Some(doc))
        .map(|dir| links::normalize(&dir))
        .filter(synced)
        .unwrap_or_else(|| doc.parent().unwrap_or(root).join("assets"))
}

fn copy_media(locale: Locale, file: &Path, dir: &Path) -> Result<PathBuf, String> {
    if file.metadata().is_ok_and(|m| m.len() > scan::MAX_FILE_BYTES) {
        return Err(locale.text("sync_skip_too_large").into());
    }
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let kind = if is_image_extension(ext) { storage::MediaKind::Image } else { storage::MediaKind::Video };
    storage::copy_media_file_to(dir, kind, file).map_err(|e| e.to_string())
}

fn gathered_note(locale: Locale, result: &Gathered, waiting: usize) -> Notification {
    let mut lines = vec![
        locale.text("sync_gathered").replace("{files}", &result.files.to_string()).replace("{notes}", &result.documents.to_string()),
    ];
    if waiting > 0 {
        lines.push(locale.format("sync_gather_unsaved", "count", &waiting));
    }
    lines.extend(result.failed.iter().take(5).map(|(path, why)| format!("{}: {why}", file_label(path))));
    if result.failed.len() > 5 {
        lines.push(format!("… {}", result.failed.len()));
    }
    let text = lines.join("\n");
    if waiting == 0 && result.failed.is_empty() { Notification::success(text) } else { Notification::warning(text) }
}

impl MarkdownWorkspace {
    // ---- 浮层 ----

    /// 打开同步浮层；没指定哪一页时，有冲突先看冲突，否则看正在用的那种方式
    pub(in crate::workspace) fn open_sync(&mut self, tab: Option<SyncTab>, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_centered_overlays();
        self.close_anchored_overlays();
        let root = self.folder_root.clone();
        self.sync.switch_root(root.as_deref());
        self.sync.open = true;
        window.focus(&self.sync_focus, cx);
        let uses_git = root.as_deref().is_some_and(|r| self.prefs.uses_git_sync(r));
        let uses_cloud = root.as_deref().is_some_and(|r| self.prefs.sync_remote(r).is_some());
        let tab = tab.unwrap_or(match () {
            _ if !self.sync.copies.is_empty() => SyncTab::Conflicts,
            _ if uses_git => SyncTab::Git,
            _ if uses_cloud => SyncTab::Cloud,
            _ => self.sync.tab,
        });
        if let Some(root) = root {
            cx.spawn(async move |this, cx| {
                let drive = cx.background_spawn({ let root = root.clone(); async move { placeholder::cloud_drive_for(&root) } }).await;
                let _ = this.update(cx, |this, cx| {
                    if this.sync.root.as_deref() == Some(&root) {
                        this.sync.drive = drive;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.find_strays(cx);
        self.show_sync_tab(tab, window, cx);
    }

    pub(in crate::workspace) fn close_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sync.close() {
            if self.show_home {
                window.focus(&self.focus_handle, cx);
            } else {
                self.focus_active_editor(window, cx);
            }
            cx.notify();
        }
    }

    pub(in crate::workspace) fn show_sync_tab(&mut self, tab: SyncTab, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.tab = tab;
        self.sync.diff = HistoryDiff::Rows(Rc::default());
        cx.notify();
        let Some(root) = self.sync.root.clone() else { return };
        match tab {
            SyncTab::Conflicts => {
                self.scan_conflict_copies(cx);
                self.select_copy(self.sync.selected_copy_index().unwrap_or(0), cx);
            }
            SyncTab::Git => {
                self.sync.git.in_repository = git::inside_repository(&root);
                if self.prefs.uses_git_sync(&root) {
                    // 提交记录就在本机，不用等连上远端
                    self.refresh_git_log(cx);
                    self.refresh_git(window, cx);
                } else if self.sync.git.git.is_none() {
                    self.find_git(cx);
                }
            }
            SyncTab::Cloud => {
                if self.prefs.sync_remote(&root).is_none() {
                    self.edit_cloud(window, cx);
                } else if self.sync.cloud.preview.is_none() && !self.sync.cloud.editing && self.sync.cloud.report.is_none() {
                    self.preview_cloud(window, cx);
                }
            }
        }
    }

    pub(in crate::workspace) fn cancel_sync_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.sync.job {
            job.cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// 工作区里有没保存修改的文档
    fn unsaved_in(&self, root: &Path) -> Vec<PathBuf> {
        (0..self.tabs.len())
            .map(|ix| self.tab_doc(ix))
            .filter(|doc| doc.dirty)
            .filter_map(|doc| doc.file_path.clone())
            .filter(|path| sidebar::path_within(path, root))
            .collect()
    }

    /// 把一项操作放到后台跑，做完后回到界面线程处理结果。途中定时重画，进度才会动
    fn run_sync_job<T: Send + 'static>(
        &mut self,
        kind: JobKind,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Job) -> T + Send + 'static,
        finish: impl FnOnce(&mut Self, bool, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(job) = self.sync.root.clone().and_then(|root| self.sync.begin_job(kind, root)) else { return };
        cx.notify();
        let id = job.id;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.sync.job.as_ref().is_some_and(|j| j.id == id);
                    if running && this.sync.open {
                        cx.notify();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let (job, result) = cx
                .background_spawn(async move {
                    let result = work(&job);
                    (job, result)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let current = this.sync.finish_job(&job);
                finish(this, current, result, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 同步写过本机的文件之后：刷新目录树，重新载入打开着的文档
    fn after_sync_wrote_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_workspace_tree(None, cx);
        self.sync_open_tabs_from_disk(window, cx);
    }

    // ---- 工作区外的图片、视频和音频 ----

    /// 这个文件夹用 Git 或云端同步
    fn is_synced(&self, root: &Path) -> bool {
        self.prefs.uses_git_sync(root) || self.prefs.sync_remote(root).is_some()
    }

    /// 正在编辑的文档在开了同步的文件夹里时，新插入的图片和视频该放在哪里：放在外面就同步不到别的电脑
    pub(in crate::workspace) fn synced_media_dir(&self) -> Option<PathBuf> {
        let (root, doc) = (self.folder_root.as_deref()?, self.doc.file_path.as_deref()?);
        (sidebar::path_within(doc, root) && self.is_synced(root))
            .then(|| media_dir_for(self.prefs.image_insert_action, &self.prefs.image_custom_path, root, doc))
    }

    /// 后台看看有没有换台电脑就打不开的图片
    fn find_strays(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.sync.root.clone() else { return };
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let root = root.clone();
                    async move {
                        let documents = search::collect_markdown_files(&root, &|| false);
                        media::find(&documents, &root, &|doc| search::read_text(doc), &|| false)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sync.root.as_deref() == Some(&root) {
                    this.sync.strays = Some(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 浮层里要不要提醒有图片同步不过去
    pub(in crate::workspace) fn stray_warning(&self) -> Option<&Strays> {
        let used = self.sync.drive.is_some() || self.sync.root.as_deref().is_some_and(|r| self.is_synced(r));
        self.sync.strays.as_ref().filter(|s| used && !s.is_empty())
    }

    /// 把这些文件复制到笔记旁边，并改好笔记里的地址。有没保存修改的笔记先不动
    pub(in crate::workspace) fn gather_strays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(root), Some(strays)) = (self.sync.root.clone(), self.sync.strays.clone()) else { return };
        let (action, custom) = (self.prefs.image_insert_action, self.prefs.image_custom_path.clone());
        let unsaved = self.unsaved_in(&root);
        let (waiting, documents): (Vec<_>, Vec<_>) =
            strays.documents.into_iter().partition(|doc| unsaved.iter().any(|u| sidebar::same_path(u, doc)));
        let locale = Self::locale(cx);
        self.run_sync_job(
            JobKind::GatherMedia,
            window,
            cx,
            move |job| {
                let dir_for = |doc: &Path| media_dir_for(action, &custom, &job.root, doc);
                let copy = |file: &Path, dir: &Path| copy_media(locale, file, dir);
                let mut gather = Gather::new(&job.root, &dir_for, &copy);
                job.progress.1.store(documents.len(), Ordering::Relaxed);
                for (ix, doc) in documents.iter().enumerate() {
                    if job.cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    match search::edit_file(doc, |text| gather.rewrite(text, doc)) {
                        Ok(0) => {}
                        Ok(_) => gather.result.documents += 1,
                        Err(err) => gather.result.failed.push((doc.clone(), err.to_string())),
                    }
                    job.progress.0.store(ix + 1, Ordering::Relaxed);
                }
                gather.result
            },
            move |this, current, result: Gathered, window, cx| {
                this.after_sync_wrote_files(window, cx);
                window.push_notification(gathered_note(locale, &result, waiting.len()), cx);
                if current {
                    this.sync.strays = None;
                    this.find_strays(cx);
                    this.sync.cloud.report = None;
                    this.sync.cloud.preview = None;
                    this.show_sync_tab(this.sync.tab, window, cx);
                }
            },
        );
    }

    // ---- 冲突副本 ----

    /// 后台找一遍工作区里的冲突副本。文件有变动就会调用，同时只跑一个
    pub(in crate::workspace) fn scan_conflict_copies(&mut self, cx: &mut Context<Self>) {
        let root = self.folder_root.clone();
        self.sync.switch_root(root.as_deref());
        let Some(root) = root else { return };
        if self.sync.scanning {
            self.sync.scan_again = true;
            return;
        }
        self.sync.scanning = true;
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let root = root.clone();
                    async move { scan::find_conflict_copies(&root, &AtomicBool::new(false)) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sync.scanning = false;
                if std::mem::take(&mut this.sync.scan_again) {
                    this.scan_conflict_copies(cx);
                    return;
                }
                // 有的文件夹读不了：留着上次的结果
                if let (Ok(found), true) = (found, this.sync.root.as_deref() == Some(&root)) {
                    this.conflict_copies_found(found, cx);
                }
            });
        })
        .detach();
    }

    fn conflict_copies_found(&mut self, found: Vec<ConflictCopy>, cx: &mut Context<Self>) {
        if *self.sync.copies == found {
            return;
        }
        let gone = self.sync.selected_copy.as_ref().is_none_or(|s| found.iter().all(|c| c.copy != *s));
        self.sync.noticed.retain(|p| found.iter().any(|c| c.copy == *p));
        self.sync.copies = Rc::new(found);
        if self.sync.open && self.sync.tab == SyncTab::Conflicts && gone {
            self.select_copy(0, cx);
        }
        self.note_open_conflict_copy();
        cx.notify();
    }

    /// 正在编辑的文档有没提醒过的冲突副本时，下一帧弹出提醒
    pub(in crate::workspace) fn note_open_conflict_copy(&mut self) {
        if self.sync.open || self.show_home || self.sync.copies.is_empty() {
            return;
        }
        let Some(path) = self.doc.file_path.as_deref() else { return };
        let copy = self.sync.copies.iter().find(|c| sidebar::same_path(&c.original, path) && !self.sync.noticed.contains(&c.copy));
        if let Some(copy) = copy.map(|c| c.copy.clone()) {
            self.sync.noticed.insert(copy.clone());
            self.sync.notice = Some(copy);
        }
    }

    pub(in crate::workspace) fn push_conflict_copy_notice(&mut self, copy: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(found) = self.sync.copies.iter().find(|c| c.copy == copy).cloned() else { return };
        let locale = Self::locale(cx);
        let message = locale.format("sync_copy_notice", "name", &file_label(&found.original));
        let label = locale.text("sync_copy_review");
        let weak = cx.entity().downgrade();
        window.push_notification(
            Notification::warning(message).id::<ConflictCopyNotice>().items_center().action(move |_, _, cx| {
                let (weak, copy) = (weak.clone(), copy.clone());
                action_button("sync-copy-review").outline().icon(lucide_icon("icons/git-compare.svg")).label(label).on_click(
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let _ = weak.update(cx, |this, cx| {
                            this.sync.selected_copy = Some(copy.clone());
                            this.open_sync(Some(SyncTab::Conflicts), window, cx);
                        });
                        this.dismiss(window, cx);
                    }),
                )
            }),
            cx,
        );
    }

    pub(in crate::workspace) fn select_copy(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.sync.generation = self.sync.generation.wrapping_add(1);
        let generation = self.sync.generation;
        self.sync.compare = Compare::Loading;
        cx.notify();
        let Some(copy) = self.sync.copies.get(ix).cloned() else {
            self.sync.selected_copy = None;
            return;
        };
        self.sync.selected_copy = Some(copy.copy.clone());
        self.sync.list_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let (ours, theirs) = (fs::read(&copy.original)?, fs::read(&copy.copy)?);
                    let hashes = (history::content_hash(&ours), history::content_hash(&theirs));
                    Ok::<_, io::Error>((hashes, TextMerge::new(&ours, &theirs)))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sync.generation != generation {
                    return;
                }
                this.sync.compare = match result {
                    Ok(((ours, theirs), merge)) => {
                        let text = merge.map(|merge| {
                            let rows = compare_rows(&merge.chunks);
                            this.sync.rows.reset(rows.len());
                            let choices = merge.chunks.iter().filter(|c| matches!(c, Chunk::Differ { .. })).map(Chunk::default_choice);
                            TextCompare { choices: Rc::new(choices.collect()), rows: Rc::new(rows), merge: Arc::new(merge) }
                        });
                        Compare::Ready { ours, theirs, text }
                    }
                    Err(err) => Compare::Failed(err.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn choose_side(&mut self, index: usize, choice: Choice, cx: &mut Context<Self>) {
        if let Compare::Ready { text: Some(text), .. } = &mut self.sync.compare
            && let Some(slot) = Rc::make_mut(&mut text.choices).get_mut(index)
        {
            *slot = choice;
            // 选中的那边显示得更清楚，行高不变，只用重画
            cx.notify();
        }
    }

    /// 处理选中的冲突副本。`whole` 为空时按逐处的选择合并，否则整份留一边
    pub(in crate::workspace) fn resolve_selected_copy(&mut self, whole: Option<Choice>, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let Some(copy) = self.sync.selected_copy_index().and_then(|ix| self.sync.copies.get(ix)).cloned() else { return };
        let Compare::Ready { ours, theirs, text } = &self.sync.compare else { return };
        let seen = (*ours, *theirs);
        let merge = text.as_ref().map(|t| (t.merge.clone(), t.choices.to_vec()));
        // 编辑器里没保存的内容会和写进去的结果打架
        let unsaved = |path: &Path| {
            (0..self.tabs.len()).map(|ix| self.tab_doc(ix)).any(|d| d.dirty && d.file_path.as_deref().is_some_and(|p| sidebar::same_path(p, path)))
        };
        if unsaved(&copy.original) || unsaved(&copy.copy) {
            window.push_notification(Notification::warning(locale.format("sync_save_first", "name", &file_label(&copy.original))), cx);
            return;
        }
        // 先从列表里拿掉，免得处理途中再点一次
        self.sync.compare = Compare::Loading;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn({
                    let copy = copy.clone();
                    async move {
                        resolve_copy(&copy, seen, |ours, theirs| match (whole, merge) {
                            (Some(Choice::Theirs), _) => theirs,
                            (None, Some((merge, choices))) => merge.build(&choices),
                            _ => ours.to_vec(),
                        })
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                let note = match result {
                    Ok(true) => Notification::success(locale.format("sync_copy_resolved", "name", &file_label(&copy.original))),
                    Ok(false) => Notification::warning(locale.text("sync_changed_look_again")),
                    Err(err) => Notification::error(locale.format("error_notice", "error", &err)),
                };
                window.push_notification(note, cx);
                this.after_sync_wrote_files(window, cx);
                if let Some(ix) = this.sync.selected_copy_index().filter(|_| copy.copy.exists()) {
                    this.select_copy(ix, cx);
                }
            });
        })
        .detach();
    }

    // ---- Git ----

    fn find_git(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async { Git::find() }).await;
            let _ = this.update(cx, |this, cx| {
                this.sync.git.git = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// 装好 Git 之后再找一遍
    pub(in crate::workspace) fn retry_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.git.git = None;
        self.sync.git.error = None;
        cx.notify();
        if self.sync.root.as_deref().is_some_and(|r| self.prefs.uses_git_sync(r)) {
            self.refresh_git(window, cx);
        } else {
            self.find_git(cx);
        }
    }

    pub(in crate::workspace) fn enable_git(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.sync.root.clone() else { return };
        self.prefs.set_git_sync(&root, on);
        storage::save_prefs(&self.prefs);
        self.sync.git.status = None;
        self.sync.git.error = None;
        self.sync.git.selected = None;
        self.sync.git.log = CommitLog::default();
        cx.notify();
        if on {
            self.refresh_git(window, cx);
        }
    }

    /// 把工作区建成 Git 仓库并连到填好的远端地址
    pub(in crate::workspace) fn create_git_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.sync.inputs.git_url.read(cx).value().trim().to_string();
        if !git::is_remote_url(&url) {
            self.sync.git.error = Some(GitError::NoRemote);
            cx.notify();
            return;
        }
        let found = self.sync.git.git.clone();
        self.sync.git.error = None;
        self.run_sync_job(
            JobKind::GitCreate,
            window,
            cx,
            move |job| {
                let git = found.unwrap_or_else(Git::find)?;
                git::create_repository(&git, &job.root, &url, &job.cancel)?;
                Ok(job.root.clone())
            },
            |this, current, result: Result<PathBuf, GitError>, window, cx| {
                match result {
                    Ok(root) => {
                        this.prefs.set_git_sync(&root, true);
                        storage::save_prefs(&this.prefs);
                        if current {
                            this.sync.git.in_repository = true;
                            this.refresh_git(window, cx);
                        }
                    }
                    Err(err) if current => this.sync.git.error = Some(err),
                    Err(_) => {}
                }
            },
        );
    }

    /// 取回远端的提交，再看两边各有什么改动
    pub(in crate::workspace) fn refresh_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.sync.git.git.clone();
        self.run_sync_job(
            JobKind::GitRefresh,
            window,
            cx,
            move |job| {
                let git = found.unwrap_or_else(Git::find);
                let status = (|| {
                    let git = git.as_ref().map_err(Clone::clone)?;
                    let repo = Repo::open(git, &job.root, &job.cancel)?;
                    // 连不上时也要能看到本机的改动
                    let fetched = match repo.status()?.remote {
                        Some(_) => repo.fetch(),
                        None => Err(GitError::NoRemote),
                    };
                    Ok((repo.status()?, fetched.err()))
                })();
                (git, status)
            },
            |this, current, (git, status), window, cx| {
                this.sync.git.git = Some(git);
                if !current {
                    return;
                }
                let error = match status {
                    Ok((status, error)) => {
                        this.git_status_changed(status, window, cx);
                        error
                    }
                    Err(err) => {
                        this.sync.git.status = None;
                        Some(err)
                    }
                };
                this.sync.git.error = error.filter(|e| *e != GitError::Cancelled);
                this.refresh_git_log(cx);
            },
        );
    }

    fn git_status_changed(&mut self, status: git::Status, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let count = status.local.len();
        let hint = locale.format("sync_git_default_message", "count", &count);
        self.sync.inputs.git_message.update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        let all = || status.local.iter().map(|c| (c.clone(), false)).chain(status.incoming.iter().map(|c| (c.clone(), true)));
        let selected = self.sync.git.selected.clone().filter(|s| all().any(|c| c == *s)).or_else(|| all().next());
        self.sync.git.status = Some(Rc::new(status));
        self.sync.git.selected = None;
        match selected {
            Some((change, incoming)) => self.select_git_change(change, incoming, cx),
            None => self.sync.diff = HistoryDiff::Rows(Rc::default()),
        }
    }

    /// 选中一个改动，后台算它改了什么
    pub(in crate::workspace) fn select_git_change(&mut self, change: Change, incoming: bool, cx: &mut Context<Self>) {
        self.sync.generation = self.sync.generation.wrapping_add(1);
        let generation = self.sync.generation;
        self.sync.git.selected = Some((change.clone(), incoming));
        self.sync.diff = HistoryDiff::Loading;
        cx.notify();
        let (Some(root), Some(Ok(git))) = (self.sync.root.clone(), self.sync.git.git.clone()) else { return };
        let upstream = self.sync.git.status.as_ref().and_then(|s| s.upstream.clone());
        let locale = Self::locale(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let run = AtomicBool::new(false);
                    let repo = Repo::open(&git, &root, &run)?;
                    let on_disk = fs::read(repo.file(&change.path)).ok();
                    let (old, new) = if incoming {
                        (on_disk, repo.content(upstream.as_deref(), &change.path)?)
                    } else {
                        (repo.content(None, &change.path)?, on_disk.filter(|_| change.kind != ChangeKind::Deleted))
                    };
                    Ok::<_, GitError>(diff_side(old).zip(diff_side(new)).map(|(old, new)| without_blank_sides(diff_rows(&old, &new))))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sync.generation != generation {
                    return;
                }
                this.sync.diff = match result {
                    Ok(Some(rows)) => {
                        this.sync.rows.reset(rows.len());
                        HistoryDiff::Rows(Rc::new(rows))
                    }
                    Ok(None) => HistoryDiff::Failed(locale.text("sync_not_text").into()),
                    Err(err) => HistoryDiff::Failed(git_error_text(locale, &err)),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// 提交、取回、合并、推送
    pub(in crate::workspace) fn run_git_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let Some(root) = self.sync.root.clone() else { return };
        if let Some(path) = self.unsaved_in(&root).first() {
            window.push_notification(Notification::warning(locale.format("sync_save_first", "name", &file_label(path))), cx);
            return;
        }
        let count = self.sync.git.status.as_ref().map_or(0, |s| s.local.len());
        let typed = self.sync.inputs.git_message.read(cx).value().trim().to_string();
        let message = if typed.is_empty() { locale.format("sync_git_default_message", "count", &count) } else { typed };
        let found = self.sync.git.git.clone();
        self.sync.git.error = None;
        self.run_sync_job(
            JobKind::GitSync,
            window,
            cx,
            move |job| {
                let git = found.unwrap_or_else(Git::find)?;
                let repo = Repo::open(&git, &job.root, &job.cancel)?;
                // Git 自己写文件，写之前把现在的内容留进版本历史
                let keep = |path: &Path| {
                    if let Ok(bytes) = fs::read(path) {
                        history::keep_other(path, &bytes);
                    }
                };
                repo.sync(&message, &copy_stamp(), &keep, &|step| job.progress.0.store(step as usize, Ordering::Relaxed))
            },
            |this, current, result, window, cx| {
                this.after_sync_wrote_files(window, cx);
                let locale = Self::locale(cx);
                match result {
                    Ok(done) => {
                        this.sync.inputs.git_message.update(cx, |s, cx| s.set_value("", window, cx));
                        if done.conflicts.is_empty() {
                            let text = if done.committed + done.received == 0 && !done.pushed {
                                locale.text("sync_up_to_date").to_string()
                            } else {
                                locale
                                    .text("sync_git_done")
                                    .replace("{sent}", &done.committed.to_string())
                                    .replace("{received}", &done.received.to_string())
                            };
                            window.push_notification(Notification::success(text), cx);
                            if current {
                                this.refresh_git(window, cx);
                            }
                        } else {
                            this.report_new_conflicts(done.conflicts.len(), current, window, cx);
                        }
                    }
                    Err(err) => {
                        if !(current && this.sync.open) {
                            window.push_notification(Notification::error(git_error_text(locale, &err)), cx);
                        }
                        if current {
                            this.sync.git.error = Some(err);
                        }
                    }
                }
            },
        );
    }

    /// 同步完有冲突：切到冲突那一页
    fn report_new_conflicts(&mut self, count: usize, current: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = Self::locale(cx).format("sync_conflicts_found", "count", &count);
        window.push_notification(Notification::warning(text), cx);
        if current && self.sync.open {
            self.sync.tab = SyncTab::Conflicts;
            self.scan_conflict_copies(cx);
        }
    }

    // ---- 对象存储和 WebDAV ----

    /// 打开设置表单，填上现在的设置
    pub(in crate::workspace) fn edit_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.sync.root.as_deref().and_then(|r| self.prefs.sync_remote(r)).cloned().unwrap_or_default();
        self.sync.cloud.editing = true;
        self.sync.cloud.kind = config.kind;
        self.sync.cloud.error = None;
        let i = &self.sync.inputs;
        for (input, value) in [
            (&i.endpoint, config.endpoint),
            (&i.bucket, config.bucket),
            (&i.region, config.region),
            (&i.prefix, config.prefix),
            (&i.user, config.user),
            (&i.secret, String::new()),
        ] {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        cx.notify();
    }

    pub(in crate::workspace) fn set_cloud_kind(&mut self, kind: RemoteKind, cx: &mut Context<Self>) {
        self.sync.cloud.kind = kind;
        self.sync.cloud.error = None;
        cx.notify();
    }

    /// 用填好的设置连一次，能读能写才保存
    pub(in crate::workspace) fn test_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let Some(root) = self.sync.root.clone() else { return };
        let i = &self.sync.inputs;
        let read = |input: &gpui_kit::Entity<gpui_kit::component::input::InputState>| input.read(cx).value().trim().to_string();
        let config = RemoteConfig {
            folder: root.to_string_lossy().into_owned(),
            kind: self.sync.cloud.kind,
            endpoint: read(&i.endpoint),
            bucket: read(&i.bucket),
            region: read(&i.region),
            prefix: read(&i.prefix),
            user: read(&i.user),
            ..RemoteConfig::default()
        };
        let typed = i.secret.read(cx).value().to_string();
        // 没重新填密码：用存着的那份
        let secret = if typed.is_empty() { credentials::load(&config.credential_name()) } else { Some(typed) };
        let problem = match (config.check(), &secret) {
            (Err(err), _) => Some(config_error_text(locale, err)),
            (Ok(_), None) => Some(locale.text("sync_missing_secret")),
            _ => None,
        };
        self.sync.cloud.error = problem.map(str::to_string);
        // 局域网里的明文地址：第一次点只提醒，再点才连。已经在用的地址不再问
        if problem.is_none() && config.check().is_ok_and(|e| e.exposes_password()) {
            let known = self.prefs.sync_remote(&root).is_some_and(|old| old.endpoint == config.endpoint)
                || self.sync.cloud.plain_http.as_ref() == Some(&config.endpoint);
            if !known {
                self.sync.cloud.plain_http = Some(config.endpoint);
                cx.notify();
                return;
            }
        }
        cx.notify();
        let (None, Some(secret)) = (problem, secret) else { return };
        self.run_sync_job(
            JobKind::CloudTest,
            window,
            cx,
            move |job| {
                let transport = Arc::new(platform::SyncTransport::new(job.cancel.clone()));
                let remote = remote::open(&config, &secret, transport, job.cancel.clone()).map_err(|e| config_error_text(locale, e).to_string())?;
                let abilities = remote.probe().map_err(|e| remote_error_text(locale, &e))?;
                let config = RemoteConfig { abilities, ..config };
                credentials::save(&config.credential_name(), &config.user, &secret)
                    .map_err(|e| locale.format("sync_secret_not_saved", "error", &e.message()))?;
                Ok((job.root.clone(), config))
            },
            |this, current, result: Result<(PathBuf, RemoteConfig), String>, window, cx| {
                match result {
                    Ok((root, config)) => {
                        this.save_sync_remote(&root, Some(config));
                        this.sync.inputs.secret.update(cx, |s, cx| s.set_value("", window, cx));
                        if current {
                            this.sync.cloud = Default::default();
                            this.preview_cloud(window, cx);
                        }
                    }
                    Err(err) if current => this.sync.cloud.error = Some(err),
                    Err(_) => {}
                }
            },
        );
    }

    /// 复制一份只够同步用的权限策略，桶名和文件夹用填好的
    pub(in crate::workspace) fn copy_s3_policy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = |input: &gpui_kit::Entity<gpui_kit::component::input::InputState>| input.read(cx).value().to_string();
        let config = RemoteConfig { bucket: read(&self.sync.inputs.bucket), prefix: read(&self.sync.inputs.prefix), ..RemoteConfig::default() };
        cx.write_to_clipboard(ClipboardItem::new_string(config.least_privilege_policy()));
        window.push_notification(Notification::success(Self::locale(cx).text("sync_s3_policy_copied")), cx);
    }

    /// 换上新的设置，不再有人用的旧密码一起删掉
    fn save_sync_remote(&mut self, root: &Path, config: Option<RemoteConfig>) {
        let old = self.prefs.sync_remote(root).map(RemoteConfig::credential_name);
        self.prefs.set_sync_remote(root, config);
        // 别的工作区还在用同一个账号时，密码留着
        if let Some(name) = old.filter(|name| self.prefs.sync_remotes.iter().all(|r| r.credential_name() != *name)) {
            let _ = credentials::delete(&name);
        }
        storage::save_prefs(&self.prefs);
    }

    /// 断开：只去掉设置，本机和云端的文件都不动。同步记录也留着，再连回来能接着用
    pub(in crate::workspace) fn disconnect_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.sync.root.clone() else { return };
        self.save_sync_remote(&root, None);
        self.sync.cloud = Default::default();
        self.edit_cloud(window, cx);
    }

    /// 在后台连到云端，准备好引擎再交给 `work`
    fn run_cloud_job<T: Send + 'static>(
        &mut self,
        kind: JobKind,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Engine<'_>, &Job) -> Result<T, SyncError> + Send + 'static,
        finish: impl FnOnce(&mut Self, bool, Result<T, String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let locale = Self::locale(cx);
        let Some(root) = self.sync.root.clone() else { return };
        let Some(config) = self.prefs.sync_remote(&root).cloned() else { return };
        let unsaved = self.unsaved_in(&root);
        self.sync.cloud.error = None;
        self.run_sync_job(
            kind,
            window,
            cx,
            move |job| {
                let secret = credentials::load(&config.credential_name()).ok_or_else(|| locale.text("sync_missing_secret").to_string())?;
                let state = sync::state_dir().ok_or_else(|| locale.text("sync_no_state_dir").to_string())?;
                let transport = Arc::new(platform::SyncTransport::new(job.cancel.clone()));
                let remote: Box<dyn Remote> = remote::open(&config, &secret, transport, job.cancel.clone())
                    .map_err(|e| config_error_text(locale, e).to_string())?;
                let identity = config.identity();
                let engine = Engine {
                    root: job.root.clone(),
                    remote: &*remote,
                    state_file: baseline::file_for(&state, &job.root, &identity),
                    identity,
                    unsaved,
                    cancel: &job.cancel,
                };
                work(&engine, job).map_err(|e| sync_error_text(locale, &e))
            },
            finish,
        );
    }

    /// 看看两边有什么不同，列出来给用户看，不改动任何文件
    pub(in crate::workspace) fn preview_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.cloud.report = None;
        self.sync.cloud.confirm_deletes = false;
        self.run_cloud_job(JobKind::CloudPreview, window, cx, |engine, _| engine.preview(), |this, current, result, _, _| {
            if !current {
                return;
            }
            match result {
                Ok(preview) => this.sync.cloud.preview = Some(Rc::new(preview)),
                Err(err) => {
                    this.sync.cloud.preview = None;
                    this.sync.cloud.error = Some(err);
                }
            }
        });
    }

    pub(in crate::workspace) fn run_cloud_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.sync.cloud.preview.clone().filter(|_| self.sync.job.is_none()) else { return };
        if preview.needs_delete_confirmation() && !self.sync.cloud.confirm_deletes {
            self.sync.cloud.confirm_deletes = true;
            cx.notify();
            return;
        }
        self.sync.cloud.confirm_deletes = false;
        let preview = (*preview).clone();
        self.run_cloud_job(
            JobKind::CloudSync,
            window,
            cx,
            move |engine, job| {
                let actions = LocalActions { write: &|path, bytes| history::write(path, bytes), trash: &|path| platform::move_to_recycle_bin(path) };
                engine.run(preview, &copy_stamp(), &actions, &|done, total| {
                    job.progress.0.store(done, Ordering::Relaxed);
                    job.progress.1.store(total, Ordering::Relaxed);
                })
            },
            |this, current, result: Result<Report, String>, window, cx| {
                this.after_sync_wrote_files(window, cx);
                let locale = Self::locale(cx);
                if current {
                    this.sync.cloud.preview = None;
                }
                let report = match result {
                    Ok(report) => report,
                    Err(err) => {
                        if current && this.sync.open {
                            this.sync.cloud.error = Some(err);
                        } else {
                            window.push_notification(Notification::error(err), cx);
                        }
                        return;
                    }
                };
                let conflicts = report.conflicts.len();
                let clean = report.stopped.is_none() && report.failed.is_empty();
                if !(current && this.sync.open) {
                    let note = match &report.stopped {
                        Some(err) => Notification::error(remote_error_text(locale, err)),
                        None if clean => Notification::success(locale.text("sync_cloud_done")),
                        None => Notification::warning(locale.format("sync_some_failed", "count", &report.failed.len())),
                    };
                    window.push_notification(note, cx);
                }
                if current {
                    this.sync.cloud.report = Some(Rc::new(report));
                }
                if conflicts > 0 {
                    this.report_new_conflicts(conflicts, current, window, cx);
                }
            },
        );
    }

    /// 浮层里要不要提醒“这个文件夹已经有同步盘在管”
    pub(in crate::workspace) fn drive_warning(&self) -> Option<CloudDrive> {
        self.sync.drive.filter(|_| self.sync.tab != SyncTab::Conflicts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::conflicts;
    use crate::sync::merge::Choice;

    #[test]
    fn stamps_make_valid_copy_names() {
        let copy = conflicts::copy_path(Path::new("C:/n/a.md"), &copy_stamp(), &|_| false);
        let name = copy.file_name().unwrap().to_str().unwrap();
        assert!(conflicts::parse_copy_name(name).is_some(), "{name}");
        assert!(scan::is_safe_path(name), "{name}");
    }

    #[test]
    fn a_new_or_deleted_file_shows_only_its_own_side() {
        let added = without_blank_sides(diff_rows("", "# a\n\nb\n"));
        assert!(!added.is_empty() && added.iter().all(|r| matches!(r, DiffRow::Added(_))), "{added:?}");
        let removed = without_blank_sides(diff_rows("# a\n\nb\n", ""));
        assert!(!removed.is_empty() && removed.iter().all(|r| matches!(r, DiffRow::Removed(_))), "{removed:?}");
    }

    #[test]
    fn resolving_writes_the_choice_and_removes_the_copy() {
        let dir = std::env::temp_dir().join(format!("plume-resolve-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let original = dir.join("a.md");
        let copy = ConflictCopy { copy: dir.join("a (conflict copy 2026-01-01 093012).md"), original, source: conflicts::CopySource::Plume };
        let (ours, theirs) = (b"one\ntwo\n".as_slice(), b"one\nTWO\nthree\n".as_slice());
        fs::write(&copy.original, ours).unwrap();
        fs::write(&copy.copy, theirs).unwrap();
        let seen = (history::content_hash(ours), history::content_hash(theirs));
        // 对比之后文件又变了：什么都不做
        assert!(!resolve_copy(&copy, (0, seen.1), |_, theirs| theirs).unwrap());
        assert!(copy.copy.exists() && fs::read(&copy.original).unwrap() == ours);
        let merge = TextMerge::new(ours, theirs).unwrap();
        assert!(resolve_copy(&copy, seen, |_, _| merge.build(&[Choice::Both])).unwrap());
        assert!(!copy.copy.exists());
        let text = fs::read_to_string(&copy.original).unwrap();
        assert!(text.contains("two") && text.contains("TWO") && text.contains("three"), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }
}
