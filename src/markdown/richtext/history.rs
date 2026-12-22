//! 撤销重做栈：结构共享的快照、记录和恢复。

use std::collections::HashMap;
use std::sync::Arc;

use crate::markdown::richtext::{CursorSnapshot, MAX_UNDO_STEPS, RichDoc, UndoSnapshot};
use crate::markdown::richtext::block::{LeafAddr, RichBlock};

/// 撤销快照里的块副本：不带行内解析缓存，免得快照一直攥着整篇文档的解析结果（撤销恢复后用到时再建）
fn snapshot_block(block: &RichBlock) -> Arc<RichBlock> {
    let mut copy = block.clone();
    copy.release_inline_views();
    Arc::new(copy)
}

impl RichDoc {
    pub fn set_cursor_snapshot(&mut self, leaf: Option<LeafAddr>, anchor: usize, head: usize) {
        self.cursor_snapshot = CursorSnapshot { leaf, anchor, head };
    }

    /// 构造带结构共享的撤销快照：优先按同下标、其次按块 ID 复用参考快照中未改动的 `Arc<RichBlock>` 与 `Arc<nest>`。
    fn build_snapshot(&self, reference: Option<&UndoSnapshot>) -> UndoSnapshot {
        let mut by_id: Option<HashMap<u64, &Arc<RichBlock>>> = None;
        let blocks = match reference {
            Some(prev) => self
                .blocks
                .iter()
                .enumerate()
                .map(|(idx, cur)| {
                    if let Some(prev_arc) = prev.blocks.get(idx)
                        && **prev_arc == *cur
                    {
                        return Arc::clone(prev_arc);
                    }
                    let index = by_id.get_or_insert_with(|| {
                        prev.blocks
                            .iter()
                            .map(|arc| (arc.id(), arc))
                            .collect()
                    });
                    if let Some(prev_arc) = index.get(&cur.id())
                        && ***prev_arc == *cur
                    {
                        return Arc::clone(prev_arc);
                    }
                    snapshot_block(cur)
                })
                .collect(),
            None => self.blocks.iter().map(snapshot_block).collect(),
        };
        let nest = match reference {
            Some(prev) if *prev.nest == self.nest => Arc::clone(&prev.nest),
            _ => Arc::new(self.nest.clone()),
        };
        UndoSnapshot {
            blocks,
            nest,
            source: Arc::clone(&self.source),
            cursor: self.cursor_snapshot.clone(),
        }
    }

    pub fn push_undo(&mut self) {
        self.typing = None;
        self.bump_revision();
        if self.undo_stack.last().is_some_and(|top| {
            top.blocks.len() == self.blocks.len()
                && top.blocks.iter().zip(&self.blocks).all(|(a, b)| **a == *b)
                && *top.nest == self.nest
                && Arc::ptr_eq(&top.source, &self.source)
        }) {
            return;
        }
        let snap = self.build_snapshot(self.undo_stack.last());
        self.undo_stack.push(snap);
        self.undo_pushes += 1;
        if self.undo_stack.len() > MAX_UNDO_STEPS {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    #[cfg(test)]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// 撤销栈的深度：外部用它判断自上次记录之后有没有别的修改。
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    /// 把撤销栈到了 `depth` 层之后的几步并成一步（一个菜单动作里先后改了几次文档时用）。
    pub fn merge_undo_since(&mut self, depth: usize) {
        self.undo_stack.truncate(depth + 1);
    }

    /// 测试用：返回最后两个撤销快照共享同一 `Arc<RichBlock>` 指针的块数。
    #[cfg(test)]
    pub(crate) fn undo_shared_block_count(&self) -> usize {
        if self.undo_stack.len() < 2 {
            return 0;
        }
        let a = &self.undo_stack[self.undo_stack.len() - 2];
        let b = &self.undo_stack[self.undo_stack.len() - 1];
        a.blocks
            .iter()
            .zip(&b.blocks)
            .filter(|(x, y)| Arc::ptr_eq(x, y))
            .count()
    }

    fn restore_history_step(&mut self, is_undo: bool) -> Option<CursorSnapshot> {
        self.typing = None;
        let snap = if is_undo {
            self.undo_stack.pop()?
        } else {
            self.redo_stack.pop()?
        };
        let current = self.build_snapshot(Some(&snap));
        self.blocks = snap.blocks.iter().map(|b| (**b).clone()).collect();
        self.nest = (*snap.nest).clone();
        self.source = snap.source;
        self.cursor_snapshot = snap.cursor.clone();
        if is_undo {
            self.redo_stack.push(current);
        } else {
            self.undo_stack.push(current);
        }
        self.dirty = true;
        self.refresh_defs();
        self.bump_revision();
        Some(snap.cursor)
    }

    pub fn undo(&mut self) -> Option<CursorSnapshot> {
        self.restore_history_step(true)
    }

    pub fn redo(&mut self) -> Option<CursorSnapshot> {
        self.restore_history_step(false)
    }
}
