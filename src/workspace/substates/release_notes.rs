//! 版本说明页的状态：哪些版本展开着、哪些长说明展开了全文、键盘选中的是哪一行。

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// 版本说明页里能用方向键选中的一行
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::workspace) enum NotesRow {
    /// 第几个版本的标题行
    Release(usize),
    /// 第几个版本的第几条说明（跨分类连续编号）
    Item(usize, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum NotesStep {
    Up,
    Down,
    First,
    Last,
}

#[derive(Default)]
pub(in crate::workspace) struct ReleaseNotesState {
    expanded: BTreeSet<usize>,
    full_items: BTreeSet<(usize, usize)>,
    selected: Option<NotesRow>,
    /// 最后一次操作来自键盘：这时才画选中框
    from_keyboard: bool,
    /// 下一次绘制时把选中的行滚进视口，画到那一行时清掉
    pub(in crate::workspace) reveal: Rc<Cell<bool>>,
}

impl ReleaseNotesState {
    /// 刚打开页面：只展开最新的版本
    pub(in crate::workspace) fn reset(&mut self) {
        *self = Self::default();
        self.expanded.insert(0);
    }

    pub(in crate::workspace) fn is_expanded(&self, release: usize) -> bool {
        self.expanded.contains(&release)
    }

    pub(in crate::workspace) fn is_full(&self, release: usize, item: usize) -> bool {
        self.full_items.contains(&(release, item))
    }

    /// 这一行要不要画键盘选中框
    pub(in crate::workspace) fn shows_focus(&self, row: NotesRow) -> bool {
        self.from_keyboard && self.selected == Some(row)
    }

    /// 鼠标点了一行：展开或收起，之后方向键从这一行接着走
    pub(in crate::workspace) fn click(&mut self, row: NotesRow) {
        self.selected = Some(row);
        self.from_keyboard = false;
        self.toggle(row);
    }

    fn toggle(&mut self, row: NotesRow) {
        match row {
            NotesRow::Release(r) => {
                if !self.expanded.remove(&r) {
                    self.expanded.insert(r);
                }
            }
            NotesRow::Item(r, i) => {
                if !self.full_items.remove(&(r, i)) {
                    self.full_items.insert((r, i));
                }
            }
        }
    }

    /// 从上到下能选中的行；`item_counts` 是每个版本的条目数
    fn rows(&self, item_counts: &[usize]) -> Vec<NotesRow> {
        let mut rows = Vec::new();
        for (r, &count) in item_counts.iter().enumerate() {
            rows.push(NotesRow::Release(r));
            if self.is_expanded(r) {
                rows.extend((0..count).map(|i| NotesRow::Item(r, i)));
            }
        }
        rows
    }

    fn select(&mut self, row: NotesRow) {
        self.selected = Some(row);
        self.from_keyboard = true;
        self.reveal.set(true);
    }

    pub(in crate::workspace) fn step(&mut self, step: NotesStep, item_counts: &[usize]) {
        let rows = self.rows(item_counts);
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let from = self.selected.and_then(|s| rows.iter().position(|&row| row == s));
        let to = match (step, from) {
            (NotesStep::First, _) | (NotesStep::Up | NotesStep::Down, None) => 0,
            (NotesStep::Last, _) => last,
            (NotesStep::Up, Some(ix)) => ix.saturating_sub(1),
            (NotesStep::Down, Some(ix)) => (ix + 1).min(last),
        };
        self.select(rows[to]);
    }

    /// 回车或空格：展开、收起选中的行。没有选中时返回 `false`
    pub(in crate::workspace) fn activate(&mut self) -> bool {
        let Some(row) = self.selected else {
            return false;
        };
        self.toggle(row);
        self.select(row);
        true
    }

    /// 右方向键：展开；版本已经展开时走到它的第一条
    pub(in crate::workspace) fn open_selected(&mut self, item_counts: &[usize]) -> bool {
        let Some(row) = self.selected else {
            return false;
        };
        match row {
            NotesRow::Release(r) if !self.expanded.insert(r) => {
                if item_counts.get(r).is_some_and(|&count| count > 0) {
                    self.select(NotesRow::Item(r, 0));
                }
                return true;
            }
            NotesRow::Release(_) => {}
            NotesRow::Item(r, i) => {
                self.full_items.insert((r, i));
            }
        }
        self.select(row);
        true
    }

    /// 左方向键：先收起全文，再回到所属版本，最后收起版本
    pub(in crate::workspace) fn close_selected(&mut self) -> bool {
        let Some(row) = self.selected else {
            return false;
        };
        let next = match row {
            NotesRow::Release(r) => {
                self.expanded.remove(&r);
                row
            }
            NotesRow::Item(r, i) if self.full_items.remove(&(r, i)) => row,
            NotesRow::Item(r, _) => NotesRow::Release(r),
        };
        self.select(next);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COUNTS: &[usize] = &[2, 3, 1];

    fn opened() -> ReleaseNotesState {
        let mut s = ReleaseNotesState::default();
        s.reset();
        s
    }

    #[test]
    fn opening_the_page_expands_only_the_latest_release() {
        let mut s = opened();
        s.click(NotesRow::Release(2));
        s.click(NotesRow::Item(0, 1));
        assert!(s.is_expanded(0) && s.is_expanded(2), "可以同时展开多个版本");
        assert!(s.is_full(0, 1));
        s.reset();
        assert!(s.is_expanded(0) && !s.is_expanded(1) && !s.is_expanded(2));
        assert!(!s.is_full(0, 1));
    }

    #[test]
    fn arrows_walk_through_visible_rows_only() {
        let mut s = opened();
        let mut seen = Vec::new();
        for _ in 0..6 {
            s.step(NotesStep::Down, COUNTS);
            seen.push(s.selected.unwrap());
        }
        use NotesRow::{Item, Release};
        assert_eq!(
            seen,
            [Release(0), Item(0, 0), Item(0, 1), Release(1), Release(2), Release(2)],
            "收起的版本跳过条目，到底就停住"
        );
        s.step(NotesStep::Up, COUNTS);
        assert_eq!(s.selected, Some(Release(1)));
        s.step(NotesStep::First, COUNTS);
        assert_eq!(s.selected, Some(Release(0)));
        s.step(NotesStep::Last, COUNTS);
        assert_eq!(s.selected, Some(Release(2)));
        s.step(NotesStep::Down, &[]);
        assert_eq!(s.selected, Some(Release(2)), "没有版本时不动");
    }

    #[test]
    fn enter_and_side_arrows_open_and_close() {
        let mut s = opened();
        assert!(!s.activate() && !s.open_selected(COUNTS) && !s.close_selected(), "没有选中时不处理");
        s.step(NotesStep::Down, COUNTS);
        assert!(s.activate());
        assert!(!s.is_expanded(0));
        s.open_selected(COUNTS);
        assert!(s.is_expanded(0));
        assert_eq!(s.selected, Some(NotesRow::Release(0)));
        s.open_selected(COUNTS);
        assert_eq!(s.selected, Some(NotesRow::Item(0, 0)));
        s.open_selected(COUNTS);
        assert!(s.is_full(0, 0));
        s.close_selected();
        assert!(!s.is_full(0, 0));
        assert_eq!(s.selected, Some(NotesRow::Item(0, 0)));
        s.close_selected();
        assert_eq!(s.selected, Some(NotesRow::Release(0)));
        s.close_selected();
        assert!(!s.is_expanded(0));
    }

    #[test]
    fn focus_ring_and_scrolling_follow_the_keyboard_only() {
        let mut s = opened();
        s.click(NotesRow::Release(1));
        assert!(!s.shows_focus(NotesRow::Release(1)));
        assert!(!s.reveal.get());
        s.step(NotesStep::Up, COUNTS);
        assert!(s.shows_focus(NotesRow::Item(0, 1)), "从刚点过的那一行接着走");
        assert!(s.reveal.get());
    }
}
