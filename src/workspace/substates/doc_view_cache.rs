//! 当前文档的视图缓存：上一帧的叶子排版几何、虚拟化块高与块顶位置，以及按
//! `(标签页, 文档版本)` 缓存的统计、大纲、编号、脚注引用与块索引。
//!
//! 全部字段都是内部可变的（渲染路径只拿 `&self`，还要克隆进闭包），类型与原先在工作区上时一致。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::markdown::{DocStats, OutlineItem};
use crate::ui::wysiwyg::LeafGeometries;
use crate::workspace::FootnoteRefIndex;
use crate::workspace::types::{DocBlockIndex, MeasureCache};

/// 按 `(标签页, 文档版本)` 缓存的文档派生数据
pub(in crate::workspace) type DocCache<T> = RefCell<Option<((u64, u64), T)>>;

/// 每块的 `(词数, 字符数)`，键是不含块 ID 的内容指纹，内容变了自然对不上，不会过期
pub(in crate::workspace) type BlockCounts = HashMap<u128, (usize, usize)>;

#[derive(Default)]
pub(in crate::workspace) struct DocViewCache {
    /// 上一帧各叶子的排版几何（命中测试、光标定位、浮层锚点用）
    pub(in crate::workspace) geometries: LeafGeometries,
    /// 虚拟化：各块量到的外高（含上下外边距）和量的时候的状态
    pub(in crate::workspace) measured: Rc<RefCell<MeasureCache>>,
    /// 上一帧各块顶部在滚动内容里的位置（最后一项是文档末尾），给跳转和大纲跟随用
    pub(in crate::workspace) block_tops: RefCell<Vec<f32>>,
    /// 字数统计按块缓存；切标签时随标签另存，切回来不用把整篇重新数一遍
    pub(in crate::workspace) stats_cache: RefCell<BlockCounts>,
    pub(in crate::workspace) stats: DocCache<DocStats>,
    pub(in crate::workspace) outline: DocCache<Arc<Vec<OutlineItem>>>,
    pub(in crate::workspace) display_numbers: DocCache<Arc<HashMap<usize, u32>>>,
    pub(in crate::workspace) footnote_refs: DocCache<FootnoteRefIndex>,
    pub(in crate::workspace) block_index: DocCache<Rc<DocBlockIndex>>,
}

/// 缓存键对得上就直接返回缓存值，否则现算一次并记下
pub(in crate::workspace) fn memo<T: Clone>(
    slot: &DocCache<T>,
    key: (u64, u64),
    compute: impl FnOnce() -> T,
) -> T {
    if let Some((k, ref value)) = *slot.borrow()
        && k == key
    {
        return value.clone();
    }
    let value = compute();
    *slot.borrow_mut() = Some((key, value.clone()));
    value
}

impl DocViewCache {
    /// 第 `idx` 块上一帧的顶部位置；没量过记 0
    pub(in crate::workspace) fn block_top(&self, idx: usize) -> f32 {
        self.block_tops.borrow().get(idx).copied().unwrap_or(0.0)
    }

    /// 换文档时清掉只属于上一个文档的几何、块顶与派生数据缓存（块高缓存随标签另存，不在这里清）
    pub(in crate::workspace) fn clear_doc(&self) {
        self.geometries.borrow_mut().clear();
        self.block_tops.borrow_mut().clear();
        {
            let mut stats = self.stats_cache.borrow_mut();
            stats.clear();
            stats.shrink_to_fit();
        }
        self.outline.borrow_mut().take();
        self.stats.borrow_mut().take();
        self.display_numbers.borrow_mut().take();
        self.footnote_refs.borrow_mut().take();
        self.block_index.borrow_mut().take();
    }

    /// 编辑器缩放倍率变了：全部块高和块顶按同一比例缩放，离屏块与可视块比例一致
    pub(in crate::workspace) fn scale_heights(&self, ratio: f32) {
        {
            let mut cache = self.measured.borrow_mut();
            for m in cache.blocks.values_mut() {
                m.height *= ratio;
            }
        }
        let mut tops = self.block_tops.borrow_mut();
        for t in tops.iter_mut() {
            *t *= ratio;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::types::{MeasureKey, Measured};

    fn measured(height: f32) -> Measured {
        Measured {
            key: MeasureKey {
                block_fp: 0,
                nest: Vec::new(),
                edges: (false, false),
                state: [false; 10],
                is_collapsible_raw: false,
                epoch: 0,
                defs_rev: 0,
            },
            env_gen: 0,
            height,
        }
    }

    #[test]
    fn memo_hits_on_same_key_only() {
        let slot: DocCache<u32> = RefCell::default();
        let mut calls = 0;
        assert_eq!(memo(&slot, (1, 1), || { calls += 1; 7 }), 7);
        assert_eq!(memo(&slot, (1, 1), || { calls += 1; 8 }), 7);
        assert_eq!(calls, 1);
        assert_eq!(memo(&slot, (1, 2), || { calls += 1; 9 }), 9);
        assert_eq!(calls, 2);
    }

    #[test]
    fn block_top_and_scale_heights() {
        let cache = DocViewCache::default();
        assert_eq!(cache.block_top(0), 0.0);
        *cache.block_tops.borrow_mut() = vec![0.0, 100.0, 250.0];
        cache.measured.borrow_mut().blocks.insert(5, measured(100.0));
        cache.scale_heights(1.5);
        assert_eq!(cache.block_top(1), 150.0);
        assert_eq!(cache.block_top(2), 375.0);
        assert_eq!(cache.block_top(9), 0.0);
        assert_eq!(cache.measured.borrow().blocks.get(&5).unwrap().height, 150.0);
    }

    #[test]
    fn clear_doc_keeps_measured_heights() {
        let cache = DocViewCache::default();
        *cache.block_tops.borrow_mut() = vec![1.0];
        cache.stats_cache.borrow_mut().insert(1, (2, 3));
        memo(&cache.display_numbers, (1, 1), || Arc::new(HashMap::from([(0, 1)])));
        cache.measured.borrow_mut().blocks.insert(5, measured(10.0));
        cache.clear_doc();
        assert!(cache.block_tops.borrow().is_empty());
        assert!(cache.stats_cache.borrow().is_empty());
        assert!(cache.display_numbers.borrow().is_none());
        assert_eq!(cache.measured.borrow().blocks.len(), 1);
    }
}
