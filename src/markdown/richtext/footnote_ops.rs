//! 脚注：查找定义和引用、改名、改内容、插入新脚注。

use std::collections::HashMap;

use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::RichDoc;

impl RichDoc {
    /// 清洗脚注标识符（去首尾空白、禁止方括号与换行）。
    pub fn sanitize_footnote_label(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.contains(['[', ']', '\n', '\r', '\t'])
            || trimmed.chars().any(char::is_whitespace)
        {
            return None;
        }
        Some(trimmed.to_string())
    }

    /// 按标签（大小写不敏感）查找脚注定义块：返回 `(block_idx, block_id, exact_label, content_src)`。
    pub fn find_footnote_def(&self, target_label: &str) -> Option<(usize, u64, String, String)> {
        if target_label.is_empty() {
            return None;
        }
        self.blocks.iter().enumerate().find_map(|(idx, b)| match b {
            RichBlock::FootnoteDef { id, label, content }
                if label.eq_ignore_ascii_case(target_label) =>
            {
                Some((idx, *id, label.clone(), content.src().to_string()))
            }
            _ => None,
        })
    }

    /// 按块 ID 查找脚注定义块：返回 `(block_idx, label, content_src)`。
    pub fn footnote_def_by_id(&self, def_block_id: u64) -> Option<(usize, String, String)> {
        self.blocks.iter().enumerate().find_map(|(idx, b)| match b {
            RichBlock::FootnoteDef { id, label, content } if *id == def_block_id => {
                Some((idx, label.clone(), content.src().to_string()))
            }
            _ => None,
        })
    }

    /// 查找文档中所有引用 `[^label]` 的叶子位置（逐标签全文扫描；界面走 [`Self::footnote_ref_index`]，
    /// 这里保留作测试对照）。
    #[cfg(test)]
    pub fn footnote_ref_locations(&self, target_label: &str) -> Vec<LeafAddr> {
        let mut out = Vec::new();
        if target_label.is_empty() {
            return out;
        }
        for (idx, b) in self.blocks.iter().enumerate() {
            match b {
                RichBlock::Table { headers, rows, .. } => {
                    for (col, cell) in headers.iter().enumerate() {
                        if cell.count_footnote_refs(target_label) > 0 {
                            out.push(LeafAddr::TableCell { block: idx, row: None, col });
                        }
                    }
                    for (r, row) in rows.iter().enumerate() {
                        for (col, cell) in row.iter().enumerate() {
                            if cell.count_footnote_refs(target_label) > 0 {
                                out.push(LeafAddr::TableCell { block: idx, row: Some(r), col });
                            }
                        }
                    }
                }
                RichBlock::FootnoteDef { .. } => {}
                other => {
                    if other
                        .rich_text()
                        .is_some_and(|rt| rt.count_footnote_refs(target_label) > 0)
                    {
                        out.push(LeafAddr::Block(idx));
                    }
                }
            }
        }
        out
    }

    /// 一次遍历建出全文脚注引用索引：ASCII 小写标签 → 引用它的叶子（文档顺序，每个叶子只记一次）。
    /// 与逐个标签全文扫描的结果一致，但只扫一遍全文。
    pub fn footnote_ref_index(&self) -> HashMap<String, Vec<LeafAddr>> {
        let mut out: HashMap<String, Vec<LeafAddr>> = HashMap::new();
        let mut add = |rt: &RichText, addr: LeafAddr| {
            let mut seen: Vec<String> = Vec::new();
            for label in rt.footnote_ref_labels() {
                let key = label.to_ascii_lowercase();
                if key.is_empty() || seen.contains(&key) {
                    continue;
                }
                seen.push(key.clone());
                out.entry(key).or_default().push(addr);
            }
        };
        for (idx, b) in self.blocks.iter().enumerate() {
            match b {
                RichBlock::Table { headers, rows, .. } => {
                    for (col, cell) in headers.iter().enumerate() {
                        add(cell, LeafAddr::TableCell { block: idx, row: None, col });
                    }
                    for (r, row) in rows.iter().enumerate() {
                        for (col, cell) in row.iter().enumerate() {
                            add(cell, LeafAddr::TableCell { block: idx, row: Some(r), col });
                        }
                    }
                }
                RichBlock::FootnoteDef { .. } => {}
                other => {
                    if let Some(rt) = other.rich_text() {
                        add(rt, LeafAddr::Block(idx));
                    }
                }
            }
        }
        out
    }

    /// 统计文档中引用 `[^label]` 的总次数（含正文段落、列表、引用、表格）。
    pub fn footnote_ref_count(&self, target_label: &str) -> usize {
        if target_label.is_empty() {
            return 0;
        }
        let mut total = 0usize;
        for b in &self.blocks {
            match b {
                RichBlock::Table { headers, rows, .. } => {
                    for c in headers.iter().chain(rows.iter().flatten()) {
                        total += c.count_footnote_refs(target_label);
                    }
                }
                RichBlock::FootnoteDef { .. } => {}
                other => {
                    if let Some(rt) = other.rich_text() {
                        total += rt.count_footnote_refs(target_label);
                    }
                }
            }
        }
        total
    }

    /// 仅更新目标脚注定义块的标签（用于用户在正文行内直接修改 `[^old]` → `[^new]` 时实时同步目标区）。
    pub fn rename_footnote_label_only(&mut self, def_block_id: u64, new_label: &str) -> bool {
        let Some(clean) = Self::sanitize_footnote_label(new_label) else {
            return false;
        };
        let Some(idx) = self.blocks.iter().position(|b| b.id() == def_block_id) else {
            return false;
        };
        if let RichBlock::FootnoteDef { label, .. } = &mut self.blocks[idx] {
            if *label == clean {
                return false;
            }
            *label = clean;
            self.dirty = true;
            self.refresh_defs();
            self.bump_revision();
            return true;
        }
        false
    }

    /// 原子更新脚注定义的标签与内容，并将全篇所有 `[^old_label]` 引用同步重命名为 `[^new_label]`。
    pub fn update_footnote_by_id(
        &mut self,
        def_block_id: u64,
        new_label: &str,
        new_content: Option<&str>,
    ) -> bool {
        let Some(clean_label) = Self::sanitize_footnote_label(new_label) else {
            return false;
        };
        let Some(idx) = self.blocks.iter().position(|b| b.id() == def_block_id) else {
            return false;
        };
        let (old_label, old_content) = match &self.blocks[idx] {
            RichBlock::FootnoteDef { label, content, .. } => {
                (label.clone(), content.src().to_string())
            }
            _ => return false,
        };
        let label_changed = old_label != clean_label;
        let content_changed = new_content.is_some_and(|c| c != old_content);
        if !label_changed && !content_changed {
            return false;
        }
        // 避免与另一条已有脚注定义冲突
        if label_changed
            && self.blocks.iter().any(|b| match b {
                RichBlock::FootnoteDef { id, label, .. } => {
                    *id != def_block_id && label.eq_ignore_ascii_case(&clean_label)
                }
                _ => false,
            })
        {
            return false;
        }
        self.push_undo();
        if let RichBlock::FootnoteDef { label, content, .. } = &mut self.blocks[idx] {
            if label_changed {
                *label = clean_label.clone();
            }
            if let Some(next_content) = new_content {
                *content = RichText::from_markdown(next_content);
            }
        }
        if label_changed {
            for b in &mut self.blocks {
                match b {
                    RichBlock::Table { headers, rows, .. } => {
                        for cell in headers.iter_mut().chain(rows.iter_mut().flatten()) {
                            cell.rename_footnote_refs(&old_label, &clean_label);
                        }
                    }
                    RichBlock::FootnoteDef { .. } => {}
                    other => {
                        if let Some(rt) = other.rich_text_mut() {
                            rt.rename_footnote_refs(&old_label, &clean_label);
                        }
                    }
                }
            }
        }
        self.dirty = true;
        self.refresh_defs();
        self.bump_revision();
        true
    }

    /// 确保存在指定标签的脚注定义；若不存在则追加到文档末尾（已有脚注定义组之后）并立即刷新 `defs`。
    pub fn ensure_footnote_def(&mut self, label: &str, sample: &str) -> Option<usize> {
        let clean = Self::sanitize_footnote_label(label)?;
        if let Some((idx, ..)) = self.find_footnote_def(&clean) {
            return Some(idx);
        }
        self.push_undo();
        let id = self.alloc_id();
        let insert_at = self.blocks.len();
        self.blocks.push(RichBlock::FootnoteDef {
            id,
            label: clean,
            content: RichText::from_markdown(sample),
        });
        self.dirty = true;
        self.refresh_defs();
        self.bump_revision();
        Some(insert_at)
    }

    /// 计算下一个可用的数字脚注编号（1, 2, 3...），兼顾已有定义与正文引用。
    pub fn next_footnote_number(&self) -> usize {
        let mut max_n = 0usize;
        for b in &self.blocks {
            if let RichBlock::FootnoteDef { label, .. } = b
                && let Ok(n) = label.parse::<usize>()
            {
                max_n = max_n.max(n);
            }
        }
        max_n + 1
    }

    pub fn insert_footnote_block(&mut self, index: usize, sample: &str) -> usize {
        let next_num = self.next_footnote_number();
        let id = self.alloc_id();
        let idx = self.insert_block_at_or_after(
            index,
            RichBlock::FootnoteDef {
                id,
                label: next_num.to_string(),
                content: RichText::from_markdown(sample),
            },
        );
        self.refresh_defs();
        idx
    }
}
