//! 看 Git 历史的操作：一篇文档的旧版本（版本历史的 Git 页），和工作区的提交记录（同步浮层）。
//! 都是只读的，而且只在用户为这个工作区开启了 Git 同步之后才运行 Git。

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::{ClipboardItem, Context, ScrollStrategy, Window};

use crate::sync::git::history::{Commit, FileVersion, Start};
use crate::sync::git::{Git, GitError, Repo};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::history_ops::diff_rows;
use crate::workspace::ops::sync_ops::{diff_side, git_error_text, without_blank_sides};
use crate::workspace::substates::{CancelOnDrop, CommitLog, GitSection, HistoryDiff, HistoryTab, SyncTab};

type FoundGit = Option<Result<Git, GitError>>;

/// 打开仓库做一件只读的事。`found` 是之前找到的 Git，没有就现在找
pub(in crate::workspace) fn with_repo<T>(
    found: FoundGit,
    root: &Path,
    cancel: &AtomicBool,
    work: impl FnOnce(&Repo<'_>) -> Result<T, GitError>,
) -> Result<T, GitError> {
    let git = found.unwrap_or_else(Git::find)?;
    work(&Repo::open_read_only(&git, root, cancel)?)
}

enum Found {
    Versions(Vec<FileVersion>),
    Done(Result<bool, GitError>),
}

impl MarkdownWorkspace {
    // ---- 一篇文档的历史 ----

    /// 第一次看 Git 那一页时开始找，找到一些就显示一些
    pub(in crate::workspace) fn load_file_log(&mut self, cx: &mut Context<Self>) {
        let log = &mut self.history.git;
        let Some(root) = log.root.clone().filter(|_| log.search.is_none()) else { return };
        let switch = CancelOnDrop::default();
        let flag = switch.flag();
        log.search = Some(switch);
        log.auto = true;
        cx.notify();
        let (path, found) = (self.history.path.clone(), self.sync.git.git.clone());
        let (tx, mut rx) = mpsc::unbounded();
        let cancel = flag.clone();
        cx.background_spawn(async move {
            let result = with_repo(found, &root, &cancel, |repo| {
                let Some(path) = repo.path_of(&path) else { return Ok(false) };
                repo.file_log(&path, &mut |versions| {
                    let _ = tx.unbounded_send(Found::Versions(versions));
                })?;
                Ok(repo.history_start()?.shallow)
            });
            let _ = tx.unbounded_send(Found::Done(result));
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                // 一下子找到很多时攒在一起，只重画一次
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let current = this.update(cx, |this, cx| {
                    let log = &mut this.history.git;
                    if !log.search.as_ref().is_some_and(|s| s.is(&flag)) {
                        return false;
                    }
                    let was_empty = log.versions.is_empty();
                    for found in batch {
                        match found {
                            Found::Versions(versions) => log.versions.extend(versions),
                            Found::Done(result) => {
                                log.done = true;
                                match result {
                                    Ok(shallow) => log.shallow = shallow,
                                    Err(err) => log.error = Some(err),
                                }
                            }
                        }
                    }
                    if was_empty && !log.versions.is_empty() && this.history.tab == HistoryTab::Git {
                        this.show_history(0, cx);
                    }
                    cx.notify();
                    true
                });
                if !current.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    // ---- 工作区的提交记录 ----

    pub(in crate::workspace) fn show_git_section(&mut self, section: GitSection, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.sync_focus, cx);
        self.sync.git.section = section;
        cx.notify();
        match section {
            GitSection::Log => self.refresh_git_log(cx),
            GitSection::Changes => {
                if let Some((change, incoming)) = self.sync.git.selected.clone() {
                    self.select_git_change(change, incoming, cx);
                }
            }
        }
    }

    /// 正在看提交记录；没开启 Git 同步时看不到
    pub(in crate::workspace) fn showing_git_log(&self) -> bool {
        self.sync.git.section == GitSection::Log && self.sync.root.as_deref().is_some_and(|r| self.prefs.uses_git_sync(r))
    }

    /// 从头取提交记录。两边都没有新提交时保持原样，滚动位置和所选的都不变
    pub(in crate::workspace) fn refresh_git_log(&mut self, cx: &mut Context<Self>) {
        if self.showing_git_log() {
            self.load_git_log(true, cx);
        }
    }

    /// 快滚到底时接着取
    pub(in crate::workspace) fn load_more_git_log(&mut self, cx: &mut Context<Self>) {
        let log = &self.sync.git.log;
        if !log.done && log.loading.is_none() && log.error.is_none() && log.start.is_some() {
            self.load_git_log(false, cx);
        }
    }

    fn load_git_log(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let Some(root) = self.sync.root.clone() else { return };
        let found = self.sync.git.git.clone();
        let log = &mut self.sync.git.log;
        let switch = CancelOnDrop::default();
        let flag = switch.flag();
        log.loading = Some(switch);
        cx.notify();
        let (known, loaded) = (log.start.clone(), log.commits.len());
        let cancel = flag.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    with_repo(found, &root, &cancel, |repo| {
                        let start = match &known {
                            Some(start) if !fresh => start.clone(),
                            _ => Arc::new(repo.history_start()?),
                        };
                        if fresh && known.as_ref() == Some(&start) {
                            return Ok(None);
                        }
                        let skip = if fresh { 0 } else { loaded };
                        let count = CommitLog::batch(skip, repo.log_in_batches());
                        let commits = repo.log(&start, skip, count)?;
                        let done = commits.len() < count;
                        Ok(Some((start, commits, done)))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let log = &mut this.sync.git.log;
                if !log.loading.as_ref().is_some_and(|s| s.is(&flag)) {
                    return;
                }
                log.loading = None;
                log.error = None;
                cx.notify();
                match result {
                    Ok(None) => {}
                    Ok(Some((start, commits, done))) if fresh => this.replace_git_log(start, commits, done, cx),
                    Ok(Some((_, commits, done))) => log.extend(commits, done),
                    Err(err) => log.error = Some(err),
                }
            });
        })
        .detach();
    }

    fn replace_git_log(&mut self, start: Arc<Start>, commits: Vec<Commit>, done: bool, cx: &mut Context<Self>) {
        let selected = self.sync.git.log.commit().map(|c| c.id.clone());
        let mut log = CommitLog::default();
        log.start = Some(start);
        log.extend(commits, done);
        let ix = selected.and_then(|id| log.commits.iter().position(|c| c.id == id)).unwrap_or(0);
        self.sync.git.log = log;
        self.select_commit(ix, cx);
    }

    /// 选中一个提交，后台看它改了哪些文件
    pub(in crate::workspace) fn select_commit(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (root, found) = (self.sync.root.clone(), self.sync.git.git.clone());
        let log = &mut self.sync.git.log;
        log.selected = ix;
        log.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        log.detail = CancelOnDrop::default();
        log.files = None;
        log.file = 0;
        log.in_files = false;
        log.diff = HistoryDiff::Loading;
        cx.notify();
        let (Some(root), Some(id)) = (root, log.commit().map(|c| c.id.clone())) else { return };
        let flag = log.detail.flag();
        cx.spawn(async move |this, cx| {
            let cancel = flag.clone();
            let result = cx.background_spawn(async move { with_repo(found, &root, &cancel, |repo| repo.commit_files(&id)) }).await;
            let _ = this.update(cx, |this, cx| {
                let log = &mut this.sync.git.log;
                if log.detail.is(&flag) {
                    log.files = Some(result.map(Rc::new));
                    this.select_commit_file(0, cx);
                }
            });
        })
        .detach();
    }

    /// 选中提交里的一个文件，后台算这次改了什么
    pub(in crate::workspace) fn select_commit_file(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (root, found) = (self.sync.root.clone(), self.sync.git.git.clone());
        let locale = Self::locale(cx);
        let log = &mut self.sync.git.log;
        log.file = ix;
        log.files_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        log.detail = CancelOnDrop::default();
        log.diff = HistoryDiff::Loading;
        cx.notify();
        let (Some(root), Some(id)) = (root, log.commit().map(|c| c.id.clone())) else { return };
        let Some(path) = log.changes().and_then(|files| files.get(ix)).map(|c| c.path.clone()) else { return };
        let flag = log.detail.flag();
        cx.spawn(async move |this, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move {
                    let (old, new) = with_repo(found, &root, &cancel, |repo| repo.sides(&id, &path))?;
                    Ok::<_, GitError>(diff_side(old).zip(diff_side(new)).map(|(old, new)| without_blank_sides(diff_rows(&old, &new))))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let log = &mut this.sync.git.log;
                if !log.detail.is(&flag) {
                    return;
                }
                log.diff = match result {
                    Ok(Some(rows)) => {
                        log.rows.reset(rows.len());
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

    pub(in crate::workspace) fn copy_commit_id(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.sync.git.log.commit().map(|c| c.id.clone()) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(id));
        window.push_notification(Notification::success(Self::locale(cx).text("copied_notice")), cx);
    }

    /// 提交记录里的按键：上下换提交，回车或右键头进到文件里，`Esc` 或左键头退回来。返回有没有用掉
    pub(in crate::workspace) fn git_log_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.sync.tab != SyncTab::Git || !self.showing_git_log() {
            return false;
        }
        let log = &mut self.sync.git.log;
        let files = log.changes().map_or(0, |f| f.len());
        let (at, len) = if log.in_files { (log.file, files) } else { (log.selected, log.commits.len()) };
        let last = len.saturating_sub(1);
        let to = match key {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(last),
            "pageup" => at.saturating_sub(10),
            "pagedown" => (at + 10).min(last),
            "home" => 0,
            "end" => last,
            "enter" | "right" if !log.in_files && files > 0 => {
                log.in_files = true;
                cx.notify();
                return true;
            }
            "escape" | "left" if log.in_files => {
                log.in_files = false;
                cx.notify();
                return true;
            }
            _ => return false,
        };
        if to != at {
            if log.in_files { self.select_commit_file(to, cx) } else { self.select_commit(to, cx) }
        }
        true
    }
}
