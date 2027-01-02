//! 同步浮层的状态：冲突副本、Git、云端三页，以及正在后台跑的那一项操作。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{App, Entity, ListAlignment, ListState, UniformListScrollHandle, Window, px};

use crate::links::media::Strays;
use crate::storage::sidebar::same_path;
use crate::sync::config::RemoteKind;
use crate::sync::conflicts::ConflictCopy;
use crate::sync::engine::{Preview, Report};
use crate::sync::git::{Change, Git, GitError, Status};
use crate::sync::merge::{Choice, Chunk, TextMerge};
use crate::sync::placeholder::CloudDrive;
use crate::workspace::substates::{CommitLog, GitSection, HistoryDiff};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum SyncTab {
    Conflicts,
    Git,
    Cloud,
}

impl SyncTab {
    pub(in crate::workspace) const ALL: [Self; 3] = [Self::Conflicts, Self::Git, Self::Cloud];
}

/// 冲突副本对比里的一行
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum CompareRow {
    Same(String),
    /// 折起来的没有不同的行数
    Skipped(usize),
    /// 第几处不同
    Differ { index: usize, ours: String, theirs: String },
}

/// 每处不同的上下各显示几行
const CONTEXT_LINES: usize = 2;

/// 把比较结果排成要显示的行，离不同处远的折起来
pub(in crate::workspace) fn compare_rows(chunks: &[Chunk]) -> Vec<CompareRow> {
    let shown = |text: &str| text.trim_end_matches(['\r', '\n']).to_string();
    let mut rows = Vec::new();
    let mut index = 0;
    for (ix, chunk) in chunks.iter().enumerate() {
        match chunk {
            Chunk::Differ { ours, theirs } => {
                rows.push(CompareRow::Differ { index, ours: shown(ours), theirs: shown(theirs) });
                index += 1;
            }
            Chunk::Same(text) => {
                let lines: Vec<&str> = text.lines().collect();
                let head = if ix == 0 { 0 } else { CONTEXT_LINES };
                let tail = if ix + 1 == chunks.len() { 0 } else { CONTEXT_LINES };
                if lines.len() <= head + tail + 1 {
                    rows.push(CompareRow::Same(lines.join("\n")));
                    continue;
                }
                let (top, bottom) = (&lines[..head], &lines[lines.len() - tail..]);
                rows.extend((!top.is_empty()).then(|| CompareRow::Same(top.join("\n"))));
                rows.push(CompareRow::Skipped(lines.len() - head - tail));
                rows.extend((!bottom.is_empty()).then(|| CompareRow::Same(bottom.join("\n"))));
            }
        }
    }
    rows
}

/// 所选的冲突副本和原文件的对比
pub(in crate::workspace) enum Compare {
    Loading,
    Failed(String),
    /// 读到的两份内容的哈希；处理之前再核对一遍，免得按旧内容覆盖
    Ready { ours: u128, theirs: u128, text: Option<TextCompare> },
}

/// 能逐处选择的文本；图片等没有，只能整份选一边
pub(in crate::workspace) struct TextCompare {
    pub(in crate::workspace) merge: Arc<TextMerge>,
    pub(in crate::workspace) rows: Rc<Vec<CompareRow>>,
    pub(in crate::workspace) choices: Rc<Vec<Choice>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum JobKind {
    GitRefresh,
    GitSync,
    GitCreate,
    CloudTest,
    CloudPreview,
    CloudSync,
    GatherMedia,
}

/// 正在后台跑的操作；同一时间只有一个
#[derive(Clone)]
pub(in crate::workspace) struct Job {
    pub(in crate::workspace) id: u64,
    pub(in crate::workspace) kind: JobKind,
    pub(in crate::workspace) root: PathBuf,
    pub(in crate::workspace) cancel: Arc<AtomicBool>,
    /// 传文件时是（做完几个，一共几个）；Git 同步时前一个是第几步
    pub(in crate::workspace) progress: Arc<(AtomicUsize, AtomicUsize)>,
}

/// 设置表单和提交说明用的输入框
pub(in crate::workspace) struct SyncInputs {
    pub(in crate::workspace) git_url: Entity<InputState>,
    pub(in crate::workspace) git_message: Entity<InputState>,
    pub(in crate::workspace) endpoint: Entity<InputState>,
    pub(in crate::workspace) bucket: Entity<InputState>,
    pub(in crate::workspace) region: Entity<InputState>,
    pub(in crate::workspace) prefix: Entity<InputState>,
    pub(in crate::workspace) user: Entity<InputState>,
    pub(in crate::workspace) secret: Entity<InputState>,
}

impl SyncInputs {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        let mut input = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        Self {
            git_url: input("https://github.com/…/notes.git"),
            git_message: input(""),
            endpoint: input("https://…"),
            bucket: input("my-notes"),
            region: input("us-east-1"),
            prefix: input("notes"),
            user: input(""),
            secret: cx.new(|cx| InputState::new(window, cx).masked(true)),
        }
    }
}

#[derive(Default)]
pub(in crate::workspace) struct GitPanel {
    /// 找 Git 的结果；还没找过时为 `None`
    pub(in crate::workspace) git: Option<Result<Git, GitError>>,
    /// 工作区在不在 Git 仓库里
    pub(in crate::workspace) in_repository: bool,
    pub(in crate::workspace) status: Option<Rc<Status>>,
    pub(in crate::workspace) error: Option<GitError>,
    /// 正在看差异的文件；`true` 是远端带来的改动
    pub(in crate::workspace) selected: Option<(Change, bool)>,
    pub(in crate::workspace) section: GitSection,
    pub(in crate::workspace) log: CommitLog,
}

#[derive(Default)]
pub(in crate::workspace) struct CloudPanel {
    pub(in crate::workspace) editing: bool,
    pub(in crate::workspace) kind: RemoteKind,
    pub(in crate::workspace) preview: Option<Rc<Preview>>,
    pub(in crate::workspace) report: Option<Rc<Report>>,
    pub(in crate::workspace) error: Option<String>,
    /// 要删的文件很多，等用户再点一次
    pub(in crate::workspace) confirm_deletes: bool,
    /// 提醒过“密码会明文经过局域网”的地址，再点一次才连
    pub(in crate::workspace) plain_http: Option<String>,
}

pub(in crate::workspace) struct SyncState {
    pub(in crate::workspace) open: bool,
    pub(in crate::workspace) tab: SyncTab,
    /// 下面这些说的是哪个工作区；换了工作区就清空
    pub(in crate::workspace) root: Option<PathBuf>,
    /// 放在哪个同步盘里
    pub(in crate::workspace) drive: Option<CloudDrive>,
    /// 换台电脑就打不开的图片、视频和音频
    pub(in crate::workspace) strays: Option<Strays>,

    pub(in crate::workspace) copies: Rc<Vec<ConflictCopy>>,
    pub(in crate::workspace) scanning: bool,
    /// 扫描途中又有改动，扫完再来一遍
    pub(in crate::workspace) scan_again: bool,
    /// 提醒过的冲突副本，每份只提醒一次
    pub(in crate::workspace) noticed: HashSet<PathBuf>,
    /// 下一次绘制时弹出提醒：正在编辑的文档有这份冲突副本
    pub(in crate::workspace) notice: Option<PathBuf>,
    pub(in crate::workspace) selected_copy: Option<PathBuf>,
    pub(in crate::workspace) compare: Compare,

    pub(in crate::workspace) git: GitPanel,
    pub(in crate::workspace) cloud: CloudPanel,
    pub(in crate::workspace) job: Option<Job>,
    next_job: u64,

    pub(in crate::workspace) diff: HistoryDiff,
    /// 换了选中的文件时递增，旧的一轮结果作废
    pub(in crate::workspace) generation: u64,
    pub(in crate::workspace) list_scroll: UniformListScrollHandle,
    pub(in crate::workspace) rows: ListState,
    pub(in crate::workspace) inputs: SyncInputs,
}

impl SyncState {
    pub(in crate::workspace) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            open: false,
            tab: SyncTab::Conflicts,
            root: None,
            drive: None,
            strays: None,
            copies: Rc::default(),
            scanning: false,
            scan_again: false,
            noticed: HashSet::new(),
            notice: None,
            selected_copy: None,
            compare: Compare::Loading,
            git: GitPanel::default(),
            cloud: CloudPanel::default(),
            job: None,
            next_job: 0,
            diff: HistoryDiff::Loading,
            generation: 0,
            list_scroll: UniformListScrollHandle::new(),
            rows: ListState::new(0, ListAlignment::Top, px(300.)),
            inputs: SyncInputs::new(window, cx),
        }
    }

    pub(in crate::workspace) fn close(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        std::mem::take(&mut self.open)
    }

    /// 换工作区：放掉上一个工作区的内容。正在跑的操作让它跑完，结果只发通知
    pub(in crate::workspace) fn switch_root(&mut self, root: Option<&Path>) {
        let same = match (self.root.as_deref(), root) {
            (Some(a), Some(b)) => same_path(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.root = root.map(Path::to_path_buf);
        self.drive = None;
        self.strays = None;
        self.copies = Rc::default();
        self.selected_copy = None;
        self.git = GitPanel { git: self.git.git.take(), ..GitPanel::default() };
        self.cloud = CloudPanel::default();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(in crate::workspace) fn begin_job(&mut self, kind: JobKind, root: PathBuf) -> Option<Job> {
        if self.job.is_some() {
            return None;
        }
        self.next_job += 1;
        let job = Job { id: self.next_job, kind, root, cancel: Arc::default(), progress: Arc::default() };
        self.job = Some(job.clone());
        Some(job)
    }

    /// 操作做完了。返回浮层里显示的还是不是它那个工作区
    pub(in crate::workspace) fn finish_job(&mut self, job: &Job) -> bool {
        if self.job.as_ref().is_some_and(|j| j.id == job.id) {
            self.job = None;
        }
        self.root.as_deref().is_some_and(|r| same_path(r, &job.root))
    }

    pub(in crate::workspace) fn selected_copy_index(&self) -> Option<usize> {
        let selected = self.selected_copy.as_deref()?;
        self.copies.iter().position(|c| c.copy == selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::merge::compare;

    #[test]
    fn far_lines_are_folded_and_differences_are_numbered() {
        let ours = "1\n2\n3\n4\n5\n6\nx\n8\n9\n10\n11\n12\n13\n14\ny\n";
        let theirs = "1\n2\n3\n4\n5\n6\nX\n8\n9\n10\n11\n12\n13\n14\nY\n";
        let rows = compare_rows(&compare(ours, theirs));
        let differ = |index, ours: &str, theirs: &str| CompareRow::Differ { index, ours: ours.into(), theirs: theirs.into() };
        assert_eq!(
            rows,
            [
                CompareRow::Skipped(4),
                CompareRow::Same("5\n6".into()),
                differ(0, "x", "X"),
                CompareRow::Same("8\n9".into()),
                CompareRow::Skipped(3),
                CompareRow::Same("13\n14".into()),
                differ(1, "y", "Y"),
            ]
        );
        // 只差一行就能全显示的，不折
        assert_eq!(compare_rows(&compare("a\nb\nc\nx\n", "a\nb\nc\ny\n"))[0], CompareRow::Same("a\nb\nc".into()));
        assert!(compare_rows(&[]).is_empty());
    }
}
