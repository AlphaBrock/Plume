//! 光标所在处露出的 Markdown 标记，以及正文里的着色范围。

use std::ops::Range;

use crate::markdown::richtext::RichDoc;
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::RichText;

/// 一个叶子里要上色的 (字节区间, 颜色) 列表
type ColorRanges = Vec<(Range<usize>, gpui_kit::Hsla)>;

impl RichDoc {
    pub fn clear_reveal(&mut self) {
        if let Some(old) = self.revealed.take()
            && let Some(rt) = self.leaf_rich_text_mut(old)
        {
            rt.set_reveal(None);
        }
    }

    /// 当前露出符号的叶子：(leaf_key, 符号的显示范围)
    pub fn revealed_markers(&self) -> Option<(u64, Vec<Range<usize>>)> {
        let leaf = self.revealed?;
        let ranges = self.leaf_rich_text(leaf)?.marker_ranges();
        (!ranges.is_empty()).then(|| (self.leaf_key_for(leaf), ranges)).and_then(|(k, r)| Some((k?, r)))
    }

    /// 收集当前帧待渲染块中所有行内前景色区间（`<font color="...">` / `<span style="color:...">` / 长 `<sub>` 说明）
    /// 并与当前活动叶子的露出语法符号灰显区间合并，供 `RenderContext::with_foreground_ranges` 一次性注入。
    pub fn visible_foreground_ranges(
        &self,
        render_flags: &[bool],
        marker_color: gpui_kit::Hsla,
        dimmed_color: gpui_kit::Hsla,
    ) -> Vec<(u64, ColorRanges)> {
        let mut by_key: std::collections::HashMap<u64, ColorRanges> =
            std::collections::HashMap::new();

        let mut push_rt = |key: u64, rt: &RichText| {
            let dimmed = rt.dimmed_ranges();
            let colors = rt.color_ranges();
            if dimmed.is_empty() && colors.is_empty() {
                return;
            }
            let entry = by_key.entry(key).or_default();
            for r in dimmed {
                entry.push((r, dimmed_color));
            }
            for (r, [red, green, blue, alpha]) in colors {
                if alpha == 0 {
                    continue;
                }
                let hex = ((red as u32) << 24)
                    | ((green as u32) << 16)
                    | ((blue as u32) << 8)
                    | (alpha as u32);
                entry.push((r, gpui_kit::rgba(hex).into()));
            }
        };

        for (idx, block) in self.blocks.iter().enumerate() {
            if !render_flags.get(idx).copied().unwrap_or(false) {
                continue;
            }
            match block {
                RichBlock::Table { headers, rows, .. } => {
                    for (col, rt) in headers.iter().enumerate() {
                        if let Some(key) = self.leaf_key_for(LeafAddr::TableCell {
                            block: idx,
                            row: None,
                            col,
                        }) {
                            push_rt(key, rt);
                        }
                    }
                    for (row_i, row) in rows.iter().enumerate() {
                        for (col, rt) in row.iter().enumerate() {
                            if let Some(key) = self.leaf_key_for(LeafAddr::TableCell {
                                block: idx,
                                row: Some(row_i),
                                col,
                            }) {
                                push_rt(key, rt);
                            }
                        }
                    }
                }
                _ => {
                    if let Some(rt) = block.rich_text()
                        && let Some(key) = self.leaf_key_for(LeafAddr::Block(idx))
                    {
                        push_rt(key, rt);
                    }
                }
            }
        }

        if let Some((key, ranges)) = self.revealed_markers() {
            let entry = by_key.entry(key).or_default();
            for r in ranges {
                entry.push((r, marker_color));
            }
        }

        by_key.into_iter().collect()
    }

    /// 光标或选区变了：锚点和光标从显示偏移换成源码偏移，按新光标决定露出哪些符号，再换回显示偏移。
    /// 只有折叠的光标露出符号；返回新的 (锚点, 光标) 显示偏移。
    pub fn sync_reveal(
        &mut self,
        head_leaf: Option<LeafAddr>,
        head: usize,
        anchor_leaf: Option<LeafAddr>,
        anchor: usize,
    ) -> (usize, usize) {
        let anchor_leaf = anchor_leaf.or(head_leaf);
        let to_src = |doc: &Self, leaf: Option<LeafAddr>, off: usize| {
            leaf.and_then(|l| doc.leaf_rich_text(l)).map(|rt| rt.to_src(off, false))
        };
        let head_src = to_src(self, head_leaf, head);
        let anchor_src = to_src(self, anchor_leaf, anchor);
        let collapsed = anchor_leaf == head_leaf && anchor == head;
        let target = head_leaf.filter(|_| head_src.is_some());
        if self.revealed != target
            && let Some(old) = self.revealed.take()
            && let Some(rt) = self.leaf_rich_text_mut(old)
        {
            rt.set_reveal(None);
        }
        if let (Some(leaf), Some(hs)) = (target, head_src) {
            if let Some(rt) = self.leaf_rich_text_mut(leaf) {
                let next_reveal = if collapsed {
                    Some(hs)
                } else if anchor_leaf == head_leaf
                    && let Some(asrc) = anchor_src
                    && let Some(prev_rev) = rt.reveal_offset()
                {
                    // 同一叶子内双击选词/拖选：只要选区仍落在当前已展开的行内语法元素（如 `<sub>`/`<sup>`/公式）内，
                    // 就保持展开态，避免双击选词瞬间塌回原子渲染视图。
                    let (lo, hi) = if asrc <= hs { (asrc, hs) } else { (hs, asrc) };
                    if rt.selection_inside_revealed_elem(prev_rev, lo, hi) {
                        Some(lo)
                    } else {
                        None
                    }
                } else {
                    None
                };
                rt.set_reveal(next_reveal);
            }
            self.revealed = Some(leaf);
        }
        let back = |doc: &Self, leaf: Option<LeafAddr>, s: Option<usize>, fallback: usize| match (leaf, s) {
            (Some(l), Some(s)) => doc.leaf_rich_text(l).map_or(fallback, |rt| rt.to_disp(s)),
            _ => fallback,
        };
        let new_head = back(self, head_leaf, head_src, head);
        let new_anchor = back(self, anchor_leaf, anchor_src, anchor);
        (new_anchor, new_head)
    }
}
