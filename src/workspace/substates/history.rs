//! 版本历史浮层的状态。

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::{ListAlignment, ListState, UniformListScrollHandle, px};

use crate::storage::history::Version;
use crate::workspace::substates::FileLog;

/// 差异视图里的一行：一块，或者一段折起来的没变的块
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum DiffRow {
    /// 改动旁边没变的一块
    Same(String),
    /// 折起来的没变的块数
    Skipped(usize),
    /// 只有所选版本里有
    Removed(String),
    /// 只有现在的文档里有
    Added(String),
    /// 两边都有但文字不同
    Changed { old: String, deleted: Vec<Range<usize>>, new: String, inserted: Vec<Range<usize>> },
}

pub(in crate::workspace) enum HistoryDiff {
    Loading,
    Failed(String),
    /// 和现在的内容相同时为空
    Rows(Rc<Vec<DiffRow>>),
}

/// 看哪里的旧版本
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum HistoryTab {
    /// 每次保存记在本机的
    #[default]
    Local,
    /// 提交到 Git 里的
    Git,
}

pub(in crate::workspace) struct HistoryState {
    pub(in crate::workspace) open: bool,
    pub(in crate::workspace) path: PathBuf,
    /// 从新到旧；还在读时为 `None`
    pub(in crate::workspace) versions: Option<Rc<Vec<Version>>>,
    pub(in crate::workspace) selected: usize,
    pub(in crate::workspace) tab: HistoryTab,
    pub(in crate::workspace) git: FileLog,
    pub(in crate::workspace) diff: HistoryDiff,
    /// 换了版本或关掉浮层时递增，旧的一轮结果作废
    pub(in crate::workspace) generation: u64,
    pub(in crate::workspace) versions_scroll: UniformListScrollHandle,
    pub(in crate::workspace) rows: ListState,
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            open: false,
            path: PathBuf::new(),
            versions: None,
            selected: 0,
            tab: HistoryTab::Local,
            git: FileLog::default(),
            diff: HistoryDiff::Loading,
            generation: 0,
            versions_scroll: UniformListScrollHandle::new(),
            rows: ListState::new(0, ListAlignment::Top, px(300.)),
        }
    }
}

impl HistoryState {
    pub(in crate::workspace) fn close(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        // 正在翻历史的 Git 马上停下
        self.git.search = None;
        std::mem::take(&mut self.open)
    }

    /// 退场动画播完后放掉内容
    pub(in crate::workspace) fn release(&mut self) {
        if !self.path.as_os_str().is_empty() {
            *self = Self { generation: self.generation, ..Self::default() };
        }
    }

    /// 现在这一页有几个版本，选中的是第几个
    pub(in crate::workspace) fn position(&self) -> (usize, usize) {
        match self.tab {
            HistoryTab::Local => (self.versions.as_ref().map_or(0, |v| v.len()), self.selected),
            HistoryTab::Git => (self.git.versions.len(), self.git.selected),
        }
    }
}
