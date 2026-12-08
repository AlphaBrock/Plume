//! 脚注胶囊悬停 / 固定批注浮层状态与延迟关闭的版本号。

use std::ops::Range;

use crate::markdown::richtext::LeafAddr;
use crate::workspace::types::FootnotePopoverState;

#[derive(Default)]
pub(in crate::workspace) struct FootnoteHoverState {
    /// 脚注批注带箭头浮层（鼠标悬停或单击脚注胶囊固定）
    pub(in crate::workspace) popover: Option<FootnotePopoverState>,
    /// 鼠标是否停在浮层卡片上
    pub(in crate::workspace) popover_hovered: bool,
    /// 延迟关闭定时器版本号：每次取消或重排关闭都递增，旧定时器到点时发现对不上就作废
    pub(in crate::workspace) close_seq: u64,
    /// 浮层入场动画版本号（换目标时递增）
    pub(in crate::workspace) epoch: u64,
    /// 鼠标当前是否正悬停在折叠态脚注胶囊上（决定显示手型指针；移至脚注右侧立即恢复输入光标）
    pub(in crate::workspace) pill_hovered: bool,
}

impl FootnoteHoverState {
    /// 有浮层或正悬停在胶囊上
    pub(in crate::workspace) fn is_active(&self) -> bool {
        self.popover.is_some() || self.pill_hovered
    }

    /// 立即收起浮层、清掉悬停态，并使挂起的关闭定时器失效
    pub(in crate::workspace) fn dismiss(&mut self) {
        self.popover = None;
        self.popover_hovered = false;
        self.pill_hovered = false;
        self.close_seq = self.close_seq.wrapping_add(1);
    }

    /// 让挂起的关闭定时器失效，返回新的版本号（排新定时器时用它）
    pub(in crate::workspace) fn bump_close_seq(&mut self) -> u64 {
        self.close_seq = self.close_seq.wrapping_add(1);
        self.close_seq
    }

    /// 浮层是悬停弹出（未固定）且鼠标不在浮层卡片上：离开胶囊时该排宽限关闭
    pub(in crate::workspace) fn unpinned_and_unhovered(&self) -> bool {
        self.popover.as_ref().is_some_and(|p| !p.pinned) && !self.popover_hovered
    }

    /// 鼠标移到脚注胶囊上：记为悬停、取消挂起的关闭，换了目标就弹出新的悬停浮层。返回是否有变化
    pub(in crate::workspace) fn hover_pill(
        &mut self,
        leaf_key: u64,
        addr: LeafAddr,
        range: Range<usize>,
        label: String,
    ) -> bool {
        let mut changed = false;
        if !self.pill_hovered {
            self.pill_hovered = true;
            changed = true;
        }
        self.bump_close_seq();
        let same_target = self.popover.as_ref().is_some_and(|p| {
            p.leaf_key == leaf_key && p.range == range && p.label == label
        });
        if !same_target {
            self.epoch = self.epoch.wrapping_add(1);
            self.popover = Some(FootnotePopoverState {
                leaf_key,
                addr,
                range,
                label,
                pinned: false,
            });
            changed = true;
        }
        changed
    }

    /// 单击脚注胶囊：同一胶囊已固定就收起，否则固定显示它的浮层（换目标才重播动画）
    pub(in crate::workspace) fn click_pill(
        &mut self,
        leaf_key: u64,
        addr: LeafAddr,
        range: Range<usize>,
        label: String,
    ) {
        let already_pinned = self
            .popover
            .as_ref()
            .is_some_and(|p| p.pinned && p.leaf_key == leaf_key && p.range == range);
        if already_pinned {
            self.dismiss();
            return;
        }
        let is_same = self
            .popover
            .as_ref()
            .is_some_and(|p| p.leaf_key == leaf_key && p.range == range);
        self.bump_close_seq();
        if !is_same {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.popover = Some(FootnotePopoverState {
            leaf_key,
            addr,
            range,
            label,
            pinned: true,
        });
    }

    /// 延迟关闭到点：仍是最新一轮、胶囊和卡片都没被悬停、浮层未固定才收起。返回是否收起了
    pub(in crate::workspace) fn close_timer_fired(&mut self, seq: u64) -> bool {
        if self.close_seq != seq || self.pill_hovered || self.popover_hovered {
            return false;
        }
        if self.popover.as_ref().is_some_and(|p| !p.pinned) {
            self.popover = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hover(s: &mut FootnoteHoverState, key: u64, label: &str) -> bool {
        s.hover_pill(key, LeafAddr::Block(0), 0..3, label.to_string())
    }

    #[test]
    fn hover_same_target_keeps_epoch() {
        let mut s = FootnoteHoverState::default();
        assert!(hover(&mut s, 1, "a"));
        assert_eq!(s.epoch, 1);
        assert!(s.is_active() && s.unpinned_and_unhovered());
        let seq = s.close_seq;
        assert!(!hover(&mut s, 1, "a"), "同一目标、已悬停：无变化");
        assert_eq!(s.epoch, 1);
        assert_eq!(s.close_seq, seq + 1, "仍取消挂起的关闭");
        assert!(hover(&mut s, 2, "b"));
        assert_eq!(s.epoch, 2);
    }

    #[test]
    fn click_pins_then_toggles_off() {
        let mut s = FootnoteHoverState::default();
        hover(&mut s, 1, "a");
        s.click_pill(1, LeafAddr::Block(0), 0..3, "a".into());
        assert_eq!(s.epoch, 1, "点的是正在悬停的同一个，不重播动画");
        assert!(s.popover.as_ref().unwrap().pinned);
        assert!(!s.unpinned_and_unhovered());
        s.click_pill(1, LeafAddr::Block(0), 0..3, "a".into());
        assert!(s.popover.is_none() && !s.pill_hovered, "再点一次收起");
    }

    #[test]
    fn close_timer_respects_seq_hover_and_pin() {
        let mut s = FootnoteHoverState::default();
        hover(&mut s, 1, "a");
        s.pill_hovered = false;
        let stale = s.bump_close_seq();
        let seq = s.bump_close_seq();
        assert!(!s.close_timer_fired(stale));
        s.popover_hovered = true;
        assert!(!s.close_timer_fired(seq));
        s.popover_hovered = false;
        assert!(s.close_timer_fired(seq));
        assert!(s.popover.is_none());

        s.click_pill(2, LeafAddr::Block(0), 0..3, "b".into());
        let seq = s.bump_close_seq();
        assert!(!s.close_timer_fired(seq), "固定的浮层不自动关");
        s.dismiss();
        assert!(!s.is_active());
    }
}
