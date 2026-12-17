//! 查找 / 替换面板的开合状态、匹配列表与当前匹配下标。
//!
//! 查找框、替换框两个输入框是 GPUI 实体，留在工作区上；这里只放纯数据，不依赖 GPUI 就能测。

use crate::markdown::richtext::SearchHit;

pub(in crate::workspace) struct FindState {
    pub(in crate::workspace) open: bool,
    /// 查找浮层是否停留在「替换」标签页。
    pub(in crate::workspace) replace_tab: bool,
    pub(in crate::workspace) hits: Vec<SearchHit>,
    pub(in crate::workspace) current: usize,
    /// 只匹配整个单词（关面板后保留，下次打开沿用）
    pub(in crate::workspace) whole_word: bool,
    /// 面板入场动画版本号（仅在从关到开时递增）
    pub(in crate::workspace) anim_epoch: u64,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            open: false,
            replace_tab: false,
            hits: Vec::new(),
            current: 0,
            whole_word: false,
            anim_epoch: 1,
        }
    }
}

impl FindState {
    pub(in crate::workspace) fn clear_hits(&mut self) {
        self.hits.clear();
        self.current = 0;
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
        self.hits = hits;
        if self.current >= self.hits.len() {
            self.current = 0;
        }
    }

    /// 把外部（源码编辑器搜索会话）给的当前下标夹到匹配范围内
    pub(in crate::workspace) fn set_current_clamped(&mut self, index: usize) {
        self.current = index.min(self.hits.len().saturating_sub(1));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::richtext::LeafAddr;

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
}
