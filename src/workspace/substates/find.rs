//! 查找 / 替换面板的开合状态、匹配列表与当前匹配下标（文档级 `FindState` 与代码块级 `CodeFindState` 相互独立）。
//!
//! 查找框、替换框输入框是 GPUI 实体，留在工作区上；匹配规则在 [`crate::search::Matcher`]，这里只放纯数据。

use std::ops::Range;
use std::rc::Rc;

use crate::markdown::richtext::{LeafAddr, SearchHit};
use crate::search::SearchOptions;

pub(in crate::workspace) struct FindState {
    pub(in crate::workspace) open: bool,
    /// 查找浮层是否停留在「替换」标签页。
    pub(in crate::workspace) replace_tab: bool,
    /// 所见即所得模式的匹配
    pub(in crate::workspace) hits: Vec<SearchHit>,
    /// 源码模式的匹配：正文里的字节范围，和源码编辑器共用一份
    source_hits: Rc<Vec<Range<usize>>>,
    pub(in crate::workspace) current: usize,
    /// 区分大小写、全词、正则（关面板后保留，下次打开沿用）
    pub(in crate::workspace) opts: SearchOptions,
    /// 正则表达式写错了（或只写了一半）
    pub(in crate::workspace) regex_error: bool,
    /// 面板入场动画版本号（仅在从关到开时递增）
    pub(in crate::workspace) anim_epoch: u64,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            open: false,
            replace_tab: false,
            hits: Vec::new(),
            source_hits: Rc::default(),
            current: 0,
            opts: SearchOptions::default(),
            regex_error: false,
            anim_epoch: 1,
        }
    }
}

impl FindState {
    pub(in crate::workspace) fn clear_hits(&mut self) {
        self.set_hits(Vec::new());
    }

    /// 匹配数
    pub(in crate::workspace) fn count(&self) -> usize {
        self.hits.len().max(self.source_hits.len())
    }

    /// 关面板并清空匹配
    pub(in crate::workspace) fn close(&mut self) {
        self.open = false;
        self.clear_hits();
    }

    /// 打开面板到查找或替换页；从关到开时换动画版本号
    pub(in crate::workspace) fn open_tab(&mut self, replace: bool) {
        if !self.open {
            self.anim_epoch = self.anim_epoch.wrapping_add(1);
        }
        self.open = true;
        self.replace_tab = replace;
    }

    pub(in crate::workspace) fn current_hit(&self) -> Option<&SearchHit> {
        self.hits.get(self.current)
    }

    /// 换成新的匹配列表；原下标越界就回到第一个
    pub(in crate::workspace) fn set_hits(&mut self, hits: Vec<SearchHit>) {
        self.regex_error = false;
        self.source_hits = Rc::default();
        self.hits = hits;
        if self.current >= self.hits.len() {
            self.current = 0;
        }
    }

    /// 换成源码编辑器算好的匹配和当前下标
    pub(in crate::workspace) fn set_source_hits(&mut self, hits: Rc<Vec<Range<usize>>>, current: usize) {
        self.clear_hits();
        self.source_hits = hits;
        self.set_current_clamped(current);
    }

    /// 当前匹配换成文档里 `addr` 的 `offset` 之后（含）第一处，没有就回到第一处
    pub(in crate::workspace) fn select_at_or_after(&mut self, addr: LeafAddr, offset: usize) {
        let from = (addr.position(), offset);
        let at = self.hits.partition_point(|h| (h.addr.position(), h.byte_range.start) < from);
        self.current = if at < self.hits.len() { at } else { 0 };
    }

    pub(in crate::workspace) fn current_source_hit(&self) -> Option<Range<usize>> {
        self.source_hits.get(self.current).cloned()
    }

    /// 把外部（源码编辑器搜索会话）给的当前下标夹到匹配范围内
    pub(in crate::workspace) fn set_current_clamped(&mut self, index: usize) {
        self.current = index.min(self.count().saturating_sub(1));
    }

    /// 前后循环步进当前匹配；没有匹配时不动
    pub(in crate::workspace) fn step(&mut self, forward: bool) {
        let len = self.hits.len();
        if len == 0 {
            return;
        }
        self.current = if forward {
            (self.current + 1) % len
        } else if self.current == 0 {
            len - 1
        } else {
            self.current - 1
        };
    }
}

/// 单个代码块内的局部「查找 / 替换」状态（与文档级 `FindState` 和工作区 `GlobalSearchState` 完全隔离）。
pub(in crate::workspace) struct CodeFindState {
    /// 当前打开查找条的代码块 ID；`None` 表示关闭
    pub(in crate::workspace) block_id: Option<u64>,
    /// 是否展开「替换」输入行
    pub(in crate::workspace) replace_open: bool,
    /// 区分大小写、全词、正则（默认都关，关面板后保留选项）
    pub(in crate::workspace) opts: SearchOptions,
    /// 正则语法无效标记（用于轻提示，不报错弹窗）
    pub(in crate::workspace) regex_error: bool,
    /// 当前代码块内的有序匹配字节区间
    pub(in crate::workspace) hits: Vec<Range<usize>>,
    /// 当前激活匹配下标
    pub(in crate::workspace) current: usize,
    /// 打开或切换目标代码块时递增的入场动效版本号
    pub(in crate::workspace) anim_epoch: u64,
}

impl Default for CodeFindState {
    fn default() -> Self {
        Self {
            block_id: None,
            replace_open: false,
            opts: SearchOptions::default(),
            regex_error: false,
            hits: Vec::new(),
            current: 0,
            anim_epoch: 1,
        }
    }
}

impl CodeFindState {
    pub(in crate::workspace) fn is_open(&self) -> bool {
        self.block_id.is_some()
    }

    pub(in crate::workspace) fn clear_hits(&mut self) {
        self.hits.clear();
        self.current = 0;
        self.regex_error = false;
    }

    pub(in crate::workspace) fn open(&mut self, block_id: u64, replace: bool) {
        if self.block_id != Some(block_id) {
            self.anim_epoch = self.anim_epoch.wrapping_add(1);
            self.hits.clear();
            self.current = 0;
            self.regex_error = false;
        }
        self.block_id = Some(block_id);
        if replace {
            self.replace_open = true;
        }
    }

    pub(in crate::workspace) fn close(&mut self) -> Option<u64> {
        let prev = self.block_id.take();
        self.clear_hits();
        prev
    }

    pub(in crate::workspace) fn current_hit(&self) -> Option<Range<usize>> {
        self.hits.get(self.current).cloned()
    }

    pub(in crate::workspace) fn set_hits(&mut self, hits: Vec<Range<usize>>) {
        self.regex_error = false;
        self.hits = hits;
        if self.current >= self.hits.len() {
            self.current = 0;
        }
    }

    pub(in crate::workspace) fn step(&mut self, forward: bool) {
        let len = self.hits.len();
        if len == 0 {
            return;
        }
        self.current = if forward {
            (self.current + 1) % len
        } else if self.current == 0 {
            len - 1
        } else {
            self.current - 1
        };
    }

    /// 替换单个匹配后，将当前匹配定位到 `after_byte` 之后的首个命中（若已到末尾则回绕到 0）。
    pub(in crate::workspace) fn select_at_or_after(&mut self, after_byte: usize) {
        if self.hits.is_empty() {
            self.current = 0;
            return;
        }
        self.current = self
            .hits
            .iter()
            .position(|r| r.start >= after_byte)
            .unwrap_or(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(n: usize) -> Vec<SearchHit> {
        (0..n)
            .map(|i| SearchHit {
                block_index: i,
                leaf_key: 0,
                addr: LeafAddr::Block(i),
                byte_range: 0..1,
            })
            .collect()
    }

    #[test]
    fn open_bumps_anim_epoch_only_when_closed() {
        let mut f = FindState::default();
        f.open_tab(false);
        assert!(f.open && !f.replace_tab);
        assert_eq!(f.anim_epoch, 2);
        f.open_tab(true);
        assert!(f.replace_tab);
        assert_eq!(f.anim_epoch, 2, "切到替换页不重播动画");
        f.set_hits(hits(3));
        f.close();
        assert!(!f.open && f.hits.is_empty() && f.current == 0);
    }

    #[test]
    fn step_wraps_both_ways() {
        let mut f = FindState::default();
        f.step(true);
        assert_eq!(f.current, 0, "没有匹配时不动");
        f.set_hits(hits(3));
        f.step(false);
        assert_eq!(f.current, 2);
        f.step(true);
        assert_eq!(f.current, 0);
        f.step(true);
        assert_eq!(f.current_hit().unwrap().block_index, 1);
    }

    #[test]
    fn set_hits_and_clamp_keep_index_in_range() {
        let mut f = FindState::default();
        f.set_hits(hits(5));
        f.current = 4;
        f.set_hits(hits(2));
        assert_eq!(f.current, 0, "越界回到第一个");
        f.current = 1;
        f.set_hits(hits(3));
        assert_eq!(f.current, 1, "没越界保持原位");
        f.set_current_clamped(9);
        assert_eq!(f.current, 2);
        f.clear_hits();
        f.set_current_clamped(9);
        assert_eq!(f.current, 0);
    }

    #[test]
    fn source_hits_replace_document_hits() {
        let mut f = FindState::default();
        f.set_hits(hits(5));
        f.set_source_hits(Rc::new(vec![0..1, 4..5]), 7);
        assert_eq!((f.count(), f.current), (2, 1));
        assert!(f.current_hit().is_none());
        assert_eq!(f.current_source_hit(), Some(4..5));
        // 正则写错时不留着上一次的匹配
        f.clear_hits();
        f.regex_error = true;
        assert_eq!((f.count(), f.current_source_hit()), (0, None));
        f.set_hits(hits(1));
        assert!(!f.regex_error);
    }

    #[test]
    fn code_find_tracks_block_and_position() {
        // 切换代码块递增动效号并定位下一处
        let mut st = CodeFindState::default();
        st.open(10, false);
        let ep1 = st.anim_epoch;
        st.open(10, true);
        assert_eq!(st.anim_epoch, ep1);
        assert!(st.replace_open);
        st.open(20, false);
        assert_eq!(st.anim_epoch, ep1 + 1);
        st.set_hits(vec![2..5, 10..13, 20..23]);
        st.select_at_or_after(11);
        assert_eq!(st.current, 2);
        st.select_at_or_after(25);
        assert_eq!(st.current, 0);
    }
}
