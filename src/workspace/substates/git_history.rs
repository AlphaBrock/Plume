//! Git 历史的状态：版本历史里一篇文档的旧版本，和同步浮层里工作区的提交记录。

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{ListAlignment, ListState, UniformListScrollHandle, px};

use crate::sync::git::graph::{Lanes, Row};
use crate::sync::git::history::{Commit, FileVersion, Start};
use crate::sync::git::{Change, GitError};
use crate::workspace::substates::HistoryDiff;

/// 一项后台工作的取消开关；换一项或者关掉浮层时它被丢掉，正在跑的 Git 随之停下
#[derive(Default)]
pub(in crate::workspace) struct CancelOnDrop(Arc<AtomicBool>);

impl CancelOnDrop {
    pub(in crate::workspace) fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }

    /// 带着 `flag` 出去的那项工作还是不是现在这一项
    pub(in crate::workspace) fn is(&self, flag: &Arc<AtomicBool>) -> bool {
        Arc::ptr_eq(&self.0, flag)
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// 一篇文档在 Git 里的历史
#[derive(Default)]
pub(in crate::workspace) struct FileLog {
    /// 开启了 Git 同步的工作区；没开启时为空，也就不显示这一页
    pub(in crate::workspace) root: Option<PathBuf>,
    /// 从新到旧，边找边加
    pub(in crate::workspace) versions: Vec<FileVersion>,
    pub(in crate::workspace) search: Option<CancelOnDrop>,
    pub(in crate::workspace) done: bool,
    pub(in crate::workspace) shallow: bool,
    pub(in crate::workspace) error: Option<GitError>,
    pub(in crate::workspace) selected: usize,
    /// 用户还没自己选过：最新的和现在一样时往下选第一个不同的
    pub(in crate::workspace) auto: bool,
    pub(in crate::workspace) scroll: UniformListScrollHandle,
}

/// 同步浮层的 Git 页里看的是什么
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum GitSection {
    #[default]
    Changes,
    Log,
}

/// 第一批取多少个提交，之后每次翻倍
const FIRST_BATCH: usize = 200;
const MAX_BATCH: usize = 5_000;
/// 不能分批时最多取多少
const WHOLE_LOG: usize = 50_000;

pub(in crate::workspace) struct CommitLog {
    pub(in crate::workspace) start: Option<Arc<Start>>,
    pub(in crate::workspace) commits: Vec<Commit>,
    /// 和 `commits` 一一对应
    pub(in crate::workspace) graph: Vec<Row>,
    lanes: Lanes,
    /// 连线占几条车道
    pub(in crate::workspace) width: usize,
    pub(in crate::workspace) done: bool,
    pub(in crate::workspace) loading: Option<CancelOnDrop>,
    pub(in crate::workspace) error: Option<GitError>,

    pub(in crate::workspace) selected: usize,
    /// 所选的提交改了哪些文件；还在读时为空
    pub(in crate::workspace) files: Option<Result<Rc<Vec<Change>>, GitError>>,
    pub(in crate::workspace) file: usize,
    /// 上下键在文件列表里移动，而不是在提交之间
    pub(in crate::workspace) in_files: bool,
    pub(in crate::workspace) detail: CancelOnDrop,
    pub(in crate::workspace) diff: HistoryDiff,
    pub(in crate::workspace) rows: ListState,
    pub(in crate::workspace) scroll: UniformListScrollHandle,
    pub(in crate::workspace) files_scroll: UniformListScrollHandle,
}

impl Default for CommitLog {
    fn default() -> Self {
        Self {
            start: None,
            commits: Vec::new(),
            graph: Vec::new(),
            lanes: Lanes::default(),
            width: 1,
            done: false,
            loading: None,
            error: None,
            selected: 0,
            files: None,
            file: 0,
            in_files: false,
            detail: CancelOnDrop::default(),
            diff: HistoryDiff::Loading,
            rows: ListState::new(0, ListAlignment::Top, px(300.)),
            scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
        }
    }
}

impl CommitLog {
    /// 下一批取多少
    pub(in crate::workspace) fn batch(loaded: usize, in_batches: bool) -> usize {
        if in_batches { loaded.clamp(FIRST_BATCH, MAX_BATCH) } else { WHOLE_LOG }
    }

    /// 接上刚取到的一批
    pub(in crate::workspace) fn extend(&mut self, commits: Vec<Commit>, done: bool) {
        for commit in &commits {
            let row = self.lanes.next(&commit.id, &commit.parents);
            self.width = self.width.max(row.width());
            self.graph.push(row);
        }
        self.commits.extend(commits);
        self.done = done;
    }

    pub(in crate::workspace) fn commit(&self) -> Option<&Commit> {
        self.commits.get(self.selected)
    }

    pub(in crate::workspace) fn changes(&self) -> Option<&Rc<Vec<Change>>> {
        self.files.as_ref()?.as_ref().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_continue_the_same_graph() {
        let commit = |id: usize, parents: &[usize]| Commit {
            id: id.to_string(),
            parents: parents.iter().map(usize::to_string).collect(),
            author: String::new(),
            time_ms: 0,
            subject: String::new(),
        };
        let all = [commit(0, &[1, 2]), commit(2, &[3]), commit(1, &[3]), commit(3, &[])];
        let (mut whole, mut parts) = (CommitLog::default(), CommitLog::default());
        whole.extend(all.to_vec(), true);
        all.chunks(1).for_each(|c| parts.extend(c.to_vec(), false));
        assert_eq!((whole.graph.clone(), whole.width), (parts.graph, 2));
        assert_eq!([0, 200, 600, 90_000].map(|n| CommitLog::batch(n, true)), [200, 200, 600, 5_000]);
    }

    #[test]
    fn dropping_the_switch_stops_the_work() {
        let switch = CancelOnDrop::default();
        let flag = switch.flag();
        assert!(switch.is(&flag) && !flag.load(Ordering::Relaxed));
        drop(switch);
        assert!(flag.load(Ordering::Relaxed) && !CancelOnDrop::default().is(&flag));
    }
}
