//! 手动同步：先算出计划给用户看（[`Engine::preview`]），确认后再执行（[`Engine::run`]）。
//!
//! 执行时每个文件都重新核对：本机的和预览时不同、云端已经被别人改了，都跳过这一个、下次再说。
//! 中途断网或取消，做完的部分已经记下来，下次接着做。

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use super::baseline::{self, BaseEntry, Baseline};
use super::conflicts;
use super::crypto::sha256_hex;
use super::plan::{self, Action, Item, Local, Sides};
use super::remote::{Expect, Remote, RemoteError, RemoteFile, RemoteVersion};
use super::scan::{self, SkipReason, Skipped, Stamp, key};
use crate::storage::fileio;

/// 同时传几个文件
const WORKERS: usize = 4;
/// 至少传完这么多个文件才存一次记录，程序被强制结束也不用从头再来。
/// 记录每次都整份重写，所以文件越多存得越疏（见 `SAVE_SHARE`），不然几万个文件时大半时间花在存记录上
const SAVE_EVERY: usize = if cfg!(test) { 3 } else { 50 };

/// 另外要传完已有记录的几分之一
const SAVE_SHARE: usize = 20;

/// 改动本机文件的两个动作，由调用方提供（写之前记版本历史，删除进回收站）
pub struct LocalActions<'a> {
    pub write: &'a (dyn Fn(&Path, &[u8]) -> io::Result<()> + Sync),
    pub trash: &'a (dyn Fn(&Path) -> io::Result<()> + Sync),
}

pub struct Engine<'a> {
    pub root: PathBuf,
    pub remote: &'a dyn Remote,
    /// 云端是哪一份数据，见 `RemoteConfig::identity`
    pub identity: String,
    /// 上次同步的记录存在哪
    pub state_file: PathBuf,
    /// 编辑器里有没保存的修改的文件，这次不碰
    pub unsaved: Vec<PathBuf>,
    pub cancel: &'a AtomicBool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncError {
    /// 读不了本机的文件夹
    Local(String),
    Remote(RemoteError),
    /// 别的窗口正在同步这个工作区
    Busy,
    /// 预览之后已经同步过了，要重新看一遍
    OutOfDate,
}

impl From<RemoteError> for SyncError {
    fn from(e: RemoteError) -> Self {
        Self::Remote(e)
    }
}

#[derive(Clone, Debug)]
pub struct Preview {
    pub items: Vec<Item>,
    pub skipped: Vec<Skipped>,
    /// 以前同步过的文件数；0 就是第一次同步
    pub known: usize,
    /// 上次同步的时间（Unix 秒），没有同步过是 0
    pub synced_at: u64,
    revision: u64,
}

impl Preview {
    pub fn needs_delete_confirmation(&self) -> bool {
        plan::deletes_too_many(&self.items, self.known)
    }

    /// 要列给用户看的
    pub fn visible(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| i.action.is_visible())
    }
}

/// 一个文件没同步成的原因
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// 预览之后本机或云端又变了，下次同步再处理
    ChangedMeanwhile,
    Local(String),
    Remote(RemoteError),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub uploaded: usize,
    pub downloaded: usize,
    pub deleted_local: usize,
    pub deleted_remote: usize,
    /// 写出了冲突副本的文件
    pub conflicts: Vec<PathBuf>,
    pub failed: Vec<(String, Failure)>,
    /// 中途停下的原因（断网、密码错、取消）
    pub stopped: Option<RemoteError>,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn local_error(e: io::Error) -> Failure {
    Failure::Local(e.to_string())
}

/// 一个文件做完之后：记录怎么改
enum Done {
    Keep(BaseEntry),
    Remove,
    /// 有冲突，留着等用户处理
    Conflict(BaseEntry),
}

impl Engine<'_> {
    fn check_cancel(&self) -> Result<(), SyncError> {
        if self.cancel.load(Ordering::Relaxed) { Err(RemoteError::Cancelled.into()) } else { Ok(()) }
    }

    /// 看一遍两边，算出要做什么。不改动任何文件
    pub fn preview(&self) -> Result<Preview, SyncError> {
        let base = Baseline::load(&self.state_file, &self.identity);
        let local_io = |e: io::Error| {
            if self.cancel.load(Ordering::Relaxed) { RemoteError::Cancelled.into() } else { SyncError::Local(e.to_string()) }
        };
        let scanned = scan::scan(&self.root, self.cancel).map_err(local_io)?;
        let mut skipped = scanned.skipped;
        let remote = self.usable_remote_files(self.remote.list()?, &base, &mut skipped);
        for path in &self.unsaved {
            if let Ok(rel) = path.strip_prefix(&self.root) {
                let parts: Vec<_> = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect();
                skipped.push(Skipped { path: parts.join("/"), reason: SkipReason::Unsaved });
            }
        }
        let skip: HashSet<String> = skipped.iter().map(|s| key(&s.path)).collect();

        let mut local = BTreeMap::new();
        let mut identical = HashSet::new();
        for (k, file) in scanned.files {
            self.check_cancel()?;
            if skip.contains(&k) {
                continue;
            }
            let known = base.files.get(&k);
            let on_remote = remote.get(&k);
            // 大小和时间都没变就不读内容；两边都有、大小也一样时要比内容
            let same_size = on_remote.is_some_and(|r| r.version.size == file.stamp.size);
            let mut hash = None;
            if known.map_or(same_size, |b| b.stamp() != file.stamp) {
                let bytes = std::fs::read(scan::local_path(&self.root, &file.path)).map_err(local_io)?;
                if known.is_none() && on_remote.is_some_and(|r| self.remote.same_content(&r.version, &bytes) == Some(true)) {
                    identical.insert(k.clone());
                }
                hash = Some(sha256_hex(&bytes));
            }
            local.insert(k, Local { file, hash });
        }
        let items = plan::plan(&Sides { local: &local, remote: &remote, base: &base.files, skip: &skip, identical: &identical });
        Ok(Preview { items, skipped, known: base.files.len(), synced_at: base.synced_at, revision: base.revision })
    }

    /// 去掉不同步的，和在本机存不了的
    fn usable_remote_files(&self, files: Vec<RemoteFile>, base: &Baseline, skipped: &mut Vec<Skipped>) -> BTreeMap<String, RemoteFile> {
        let mut out: BTreeMap<String, RemoteFile> = BTreeMap::new();
        for file in files {
            if scan::is_ignored_path(&file.path) {
                continue;
            }
            let skip = |path: String, reason| Skipped { path, reason };
            if !scan::is_safe_path(&file.path) {
                skipped.push(skip(file.path, SkipReason::BadName));
                continue;
            }
            if file.version.size > scan::MAX_FILE_BYTES {
                skipped.push(skip(file.path, SkipReason::TooLarge));
                continue;
            }
            let k = key(&file.path);
            // 云端分大小写，本机不分：留以前同步过的那个，另一个不碰。
            // 不能记进 `skipped`，它的键和留下的那个一样
            let known = base.files.get(&k).map(|b| b.path.as_str());
            match out.get(&k) {
                Some(kept) if known == Some(kept.path.as_str()) || (known != Some(file.path.as_str()) && kept.path <= file.path) => {}
                _ => {
                    out.insert(k, file);
                }
            }
        }
        out
    }

    /// 按预览执行。`stamp` 是冲突副本名字里的时间，`progress` 收到（做完几个，一共几个）
    pub fn run(
        &self,
        preview: Preview,
        stamp: &str,
        local: &LocalActions<'_>,
        progress: &(dyn Fn(usize, usize) + Sync),
    ) -> Result<Report, SyncError> {
        let io_error = |e: io::Error| SyncError::Local(e.to_string());
        let Some(_lock) = baseline::lock(&self.state_file).map_err(io_error)? else {
            return Err(SyncError::Busy);
        };
        let base = Baseline::load(&self.state_file, &self.identity);
        if base.revision != preview.revision {
            return Err(SyncError::OutOfDate);
        }
        if !self.root.is_dir() {
            return Err(SyncError::Local(format!("{} is missing", self.root.display())));
        }
        let total = preview.visible().count();
        let (base, report) = (Mutex::new(base), Mutex::new(Report::default()));
        let (finished, unsaved_changes) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let stop = AtomicBool::new(false);
        // 先传完内容再删：中途停下时宁可多出文件，不少
        let (deletes, transfers): (Vec<Item>, Vec<Item>) =
            preview.items.into_iter().partition(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote));
        for mut batch in [transfers, deletes] {
            // 原文件没同步成，就先不删处理过的冲突副本：下次还要靠它知道原文件处理过
            let failed: HashSet<String> = guard(&report).failed.iter().map(|(path, _)| key(path)).collect();
            batch.retain(|i| plan::original_key(&i.key).is_none_or(|original| !failed.contains(&original)));
            let queue = Mutex::new(batch.into_iter());
            let work = || {
                while !stop.load(Ordering::Relaxed) {
                    let Some(item) = guard(&queue).next() else { break };
                    let result = if self.cancel.load(Ordering::Relaxed) {
                        Err(Failure::Remote(RemoteError::Cancelled))
                    } else {
                        self.perform(&item, stamp, local)
                    };
                    let succeeded = result.is_ok();
                    match result {
                        Ok(done) => self.record(&item, done, &mut guard(&base), &mut guard(&report)),
                        Err(Failure::Remote(e)) if e.is_fatal() => {
                            stop.store(true, Ordering::Relaxed);
                            guard(&report).stopped.get_or_insert(e);
                            break;
                        }
                        Err(failure) => guard(&report).failed.push((item.path.clone(), failure)),
                    }
                    if item.action.is_visible() {
                        progress(finished.fetch_add(1, Ordering::Relaxed) + 1, total);
                    }
                    if succeeded {
                        let mut base = guard(&base);
                        let waiting = unsaved_changes.fetch_add(1, Ordering::Relaxed) + 1;
                        if waiting >= SAVE_EVERY.max(base.files.len() / SAVE_SHARE) {
                            unsaved_changes.store(0, Ordering::Relaxed);
                            let _ = base.save(&self.state_file);
                        }
                    }
                }
            };
            std::thread::scope(|scope| {
                for _ in 1..WORKERS {
                    scope.spawn(work);
                }
                work();
            });
        }
        let mut base = base.into_inner().unwrap_or_else(PoisonError::into_inner);
        let mut report = report.into_inner().unwrap_or_else(PoisonError::into_inner);
        if report.stopped.is_none() {
            base.synced_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        }
        base.save(&self.state_file).map_err(io_error)?;
        report.failed.sort_by(|a, b| a.0.cmp(&b.0));
        report.conflicts.sort();
        Ok(report)
    }

    fn record(&self, item: &Item, done: Done, base: &mut Baseline, report: &mut Report) {
        match item.action {
            Action::Upload => report.uploaded += 1,
            Action::Download => report.downloaded += 1,
            Action::DeleteLocal => report.deleted_local += 1,
            Action::DeleteRemote => report.deleted_remote += 1,
            Action::Conflict | Action::Record | Action::Forget => {}
        }
        match done {
            Done::Keep(entry) => {
                base.files.insert(item.key.clone(), entry);
            }
            Done::Conflict(entry) => {
                base.files.insert(item.key.clone(), entry);
                report.conflicts.push(scan::local_path(&self.root, &item.path));
            }
            Done::Remove => {
                base.files.remove(&item.key);
            }
        }
    }

    /// 读本机的文件，并确认它还是预览时的样子
    fn read_local(&self, item: &Item) -> Result<Vec<u8>, Failure> {
        let path = scan::local_path(&self.root, &item.path);
        let bytes = std::fs::read(&path).map_err(|e| if e.kind() == io::ErrorKind::NotFound { Failure::ChangedMeanwhile } else { local_error(e) })?;
        // 读完再看时间：读到一半被改也能发现
        if item.local.is_none() || Stamp::read(&path) != item.local || bytes.len() as u64 != item.local.unwrap_or_default().size {
            return Err(Failure::ChangedMeanwhile);
        }
        Ok(bytes)
    }

    fn perform(&self, item: &Item, stamp: &str, local: &LocalActions<'_>) -> Result<Done, Failure> {
        let path = scan::local_path(&self.root, &item.path);
        let entry = |hash: String, at: Stamp, remote: RemoteVersion| BaseEntry {
            path: item.remote_path.clone(),
            hash,
            size: at.size,
            modified: at.modified,
            remote,
        };
        let remote_error = |e: RemoteError| if e == RemoteError::Changed { Failure::ChangedMeanwhile } else { Failure::Remote(e) };
        // 取下来的内容长度要和列出来的一致，不一致说明云端刚变过
        let download = || match self.remote.read(&item.remote_path) {
            Ok(bytes) if item.remote.as_ref().is_some_and(|v| v.size != bytes.len() as u64) => Err(Failure::ChangedMeanwhile),
            Ok(bytes) => Ok(bytes),
            Err(RemoteError::NotFound) => Err(Failure::ChangedMeanwhile),
            Err(e) => Err(remote_error(e)),
        };
        let version = || item.remote.clone().ok_or(Failure::ChangedMeanwhile);
        match item.action {
            Action::Upload => {
                let bytes = self.read_local(item)?;
                let expect = item.remote.as_ref().map_or(Expect::Absent, Expect::Version);
                let written = self.remote.write(&item.remote_path, &bytes, expect).map_err(remote_error)?;
                Ok(Done::Keep(entry(sha256_hex(&bytes), item.local.unwrap_or_default(), written)))
            }
            Action::Download => {
                let bytes = download()?;
                // 下载要一会儿，写之前再看一眼本机的有没有变
                if Stamp::read(&path) != item.local || (item.local.is_none() && path.exists()) {
                    return Err(Failure::ChangedMeanwhile);
                }
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(local_error)?;
                }
                (local.write)(&path, &bytes).map_err(local_error)?;
                let at = Stamp::read(&path).unwrap_or_default();
                Ok(Done::Keep(entry(sha256_hex(&bytes), at, version()?)))
            }
            Action::DeleteLocal => {
                if Stamp::read(&path) != item.local {
                    return Err(Failure::ChangedMeanwhile);
                }
                (local.trash)(&path).map_err(local_error)?;
                self.remove_empty_parents(&path);
                Ok(Done::Remove)
            }
            Action::DeleteRemote => {
                // 预览之后又建回来了
                if path.exists() {
                    return Err(Failure::ChangedMeanwhile);
                }
                self.remote.delete(&item.remote_path, &version()?).map_err(remote_error)?;
                Ok(Done::Remove)
            }
            Action::Conflict => {
                let theirs = download()?;
                let ours = self.read_local(item)?;
                let hash = sha256_hex(&theirs);
                if ours == theirs {
                    return Ok(Done::Keep(entry(hash, item.local.unwrap_or_default(), version()?)));
                }
                let copy = conflicts::copy_path(&path, stamp, &|p| p.exists());
                fileio::write_atomic(&copy, &theirs).map_err(local_error)?;
                // 记成“和云端一样、本机后来又改过”：处理完冲突再同步时就会传上去
                let at = Stamp { size: theirs.len() as u64, modified: 0 };
                Ok(Done::Conflict(entry(hash, at, version()?)))
            }
            Action::Record => {
                let hash = item.hash.clone().ok_or(Failure::ChangedMeanwhile)?;
                Ok(Done::Keep(entry(hash, item.local.unwrap_or_default(), version()?)))
            }
            Action::Forget => Ok(Done::Remove),
        }
    }

    /// 文件删掉后空了的文件夹也去掉。`remove_dir` 只删得掉空的
    fn remove_empty_parents(&self, path: &Path) {
        for dir in path.ancestors().skip(1).take_while(|d| *d != self.root && d.starts_with(&self.root)) {
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod chaos;
#[cfg(test)]
mod tests;
