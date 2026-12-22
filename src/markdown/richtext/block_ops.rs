//! 块级插入、类型转换、列表缩进/切换、块移动/复制/删除与多行 Markdown 粘贴。

use std::collections::HashMap;
use std::ops::Range;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::RichDoc;
use crate::markdown::richtext::text_util::video_html;
use crate::markdown::style::AlertKind;
use crate::markdown::TableAlign;

/// 白板图床上传完成后的收尾结果（见 [`RichDoc::finish_whiteboard_upload`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteboardUploadFinish {
    /// 内联白板块已整块替换为图片段落
    Replaced,
    /// 原图片所在段落保留，仅更新了其 URL，并移除了内联白板块
    ImageUpdated,
    /// 内联块已不存在或内容已变，未做任何修改
    Superseded,
}

/// 记录某段有序列表在结构变更前的起始编号与书写风格（供变更后自动重编号）
#[derive(Clone, Copy, Debug)]
pub(super) struct OrderedRunInfo {
    pub(super) start: u32,
    /// 原列表是否为全写 `1.` 风格（如 `1. 一\n1. 二\n1. 三`），若是则保持每项为 `1.`
    pub(super) all_ones: bool,
}

impl RichDoc {
    /// 点文档底部空白时在最后追加一个顶层空段落给光标落脚（引用、列表后面也在容器外）。
    /// 文末空段落不写进文件，所以不算改动。
    pub fn append_trailing_paragraph(&mut self) -> usize {
        self.push_undo();
        let p = self.new_empty_paragraph();
        self.blocks.push(p);
        self.blocks.len() - 1
    }

    pub fn insert_block_after(&mut self, index: usize, block: RichBlock) -> usize {
        self.push_undo();
        let insert_at = (index + 1).min(self.blocks.len());
        self.blocks.insert(insert_at, block);
        self.inherit_nest(index, insert_at);
        self.dirty = true;
        insert_at
    }

    pub fn insert_block_before(&mut self, index: usize, block: RichBlock) -> usize {
        self.push_undo();
        let insert_at = index.min(self.blocks.len());
        self.blocks.insert(insert_at, block);
        if insert_at + 1 < self.blocks.len() {
            self.inherit_nest(insert_at + 1, insert_at);
        }
        self.dirty = true;
        insert_at
    }

    fn place_block_at_or_after(&mut self, index: usize, block: RichBlock) -> usize {
        if let Some(RichBlock::Paragraph { id: old_id, content }) = self.blocks.get(index)
            && content.is_empty()
        {
            let old_id = *old_id;
            let new_id = block.id();
            if let Some(path) = self.nest.remove(&old_id) {
                self.nest.insert(new_id, path);
            }
            self.blocks[index] = block;
            return index;
        }
        let insert_at = (index + 1).min(self.blocks.len());
        self.blocks.insert(insert_at, block);
        self.inherit_nest(index, insert_at);
        insert_at
    }

    /// 当前块为空段落时原地替换为 `block`（避免 `/` 菜单或空行插入留下多余空行，并保留原有容器嵌套层级）；
    /// 否则插在 `index` 之后。
    pub fn insert_block_at_or_after(&mut self, index: usize, block: RichBlock) -> usize {
        self.push_undo();
        let idx = self.place_block_at_or_after(index, block);
        self.dirty = true;
        idx
    }

    pub fn insert_code_block(&mut self, index: usize, lang: &str) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::CodeBlock {
                id,
                lang: lang.to_string(),
                code: String::new(),
            },
        )
    }

    /// 新块和参照块在同一个容器里（引用里回车，新段落还在引用里）
    pub fn inherit_nest(&mut self, from: usize, to: usize) {
        let (Some(a), Some(b)) = (self.blocks.get(from), self.blocks.get(to)) else {
            return;
        };
        let (from_id, to_id) = (a.id(), b.id());
        match self.nest.get(&from_id).cloned() {
            Some(path) => {
                self.nest.insert(to_id, path);
            }
            None => {
                self.nest.remove(&to_id);
            }
        }
    }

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

    /// 丢掉 `keep` 以外各块缓存的行内解析结果（不算修改，不动版本号），返回丢掉了几份
    pub fn release_inline_views(&mut self, keep: impl Fn(usize) -> bool) -> usize {
        self.blocks
            .iter_mut()
            .enumerate()
            .filter(|(idx, _)| !keep(*idx))
            .map(|(_, b)| b.release_inline_views())
            .sum()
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

    pub fn nest_of(&self, index: usize) -> &[Ctn] {
        self.blocks
            .get(index)
            .and_then(|b| self.nest.get(&b.id()))
            .map_or(&[], Vec::as_slice)
    }

    pub fn new_empty_paragraph(&mut self) -> RichBlock {
        RichBlock::Paragraph {
            id: self.alloc_id(),
            content: RichText::default(),
        }
    }

    #[cfg(test)]
    pub fn insert_default_table(&mut self, index: usize) -> usize {
        let id = self.alloc_id();
        self.insert_block_after(
            index,
            RichBlock::Table {
                id,
                alignments: vec![TableAlign::None, TableAlign::None, TableAlign::None],
                headers: vec![
                    RichText::plain("Column 1"),
                    RichText::plain("Column 2"),
                    RichText::plain("Column 3"),
                ],
                rows: vec![
                    vec![
                        RichText::plain("Cell 1"),
                        RichText::plain("Cell 2"),
                        RichText::plain("Cell 3"),
                    ],
                    vec![
                        RichText::plain("Cell 4"),
                        RichText::plain("Cell 5"),
                        RichText::plain("Cell 6"),
                    ],
                ],
            },
        )
    }

    /// 按指定列数和总行数（含表头，如 3×4 = 3 列、1 表头 + 3 数据行）插入新表格。
    pub fn insert_table_sized(&mut self, index: usize, cols: usize, total_rows: usize) -> usize {
        let cols = cols.clamp(1, 20);
        let body_rows = total_rows.clamp(2, 50) - 1;
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::Table {
                id,
                alignments: vec![TableAlign::None; cols],
                headers: vec![RichText::default(); cols],
                rows: vec![vec![RichText::default(); cols]; body_rows],
            },
        )
    }

    pub fn insert_math_block(&mut self, index: usize) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::MathBlock {
                id,
                tex: String::new(),
            },
        )
    }

    pub fn insert_alert_block(&mut self, index: usize, kind: AlertKind, sample: &str) -> usize {
        self.insert_alert_with_emoji(index, kind, None, sample)
    }

    pub fn insert_alert_with_emoji(
        &mut self,
        index: usize,
        kind: AlertKind,
        emoji: Option<String>,
        sample: &str,
    ) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::Alert {
                id,
                kind,
                emoji,
                content: RichText::from_markdown(sample),
            },
        )
    }

    pub fn set_alert_kind(&mut self, index: usize, new_kind: AlertKind) {
        if let Some(RichBlock::Alert { kind, .. }) = self.blocks.get(index) {
            if *kind == new_kind {
                return;
            }
            self.push_undo();
            if let Some(RichBlock::Alert { kind, .. }) = self.blocks.get_mut(index) {
                *kind = new_kind;
                self.dirty = true;
            }
        }
    }

    pub fn set_alert_emoji(&mut self, index: usize, new_emoji: Option<String>) {
        if let Some(RichBlock::Alert { emoji, .. }) = self.blocks.get(index) {
            if *emoji == new_emoji {
                return;
            }
            self.push_undo();
            if let Some(RichBlock::Alert { emoji, .. }) = self.blocks.get_mut(index) {
                *emoji = new_emoji;
                self.dirty = true;
            }
        }
    }

    pub fn convert_to_alert(&mut self, index: usize, kind: AlertKind, emoji: Option<String>) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.blocks[index] = match block {
            RichBlock::Alert { content, .. } => RichBlock::Paragraph { id, content },
            other => RichBlock::Alert {
                id,
                kind,
                emoji,
                content: other.rich_text().cloned().unwrap_or_default(),
            },
        };
        self.dirty = true;
    }

    pub fn convert_to_code_block(&mut self, index: usize, lang: &str) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let id = block.id();
        let code = match block {
            RichBlock::CodeBlock { .. } => return,
            other => other
                .rich_text()
                .map(|rt| rt.plain_text())
                .unwrap_or_default(),
        };
        self.push_undo();
        self.blocks[index] = RichBlock::CodeBlock {
            id,
            lang: lang.to_string(),
            code,
        };
        self.dirty = true;
    }

    pub fn insert_toc_block(&mut self, index: usize) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(index, RichBlock::Toc { id })
    }

    /// 将目录块转为可编辑的 `[TOC]` 段落（保留块 ID 与嵌套信息，支持撤销）。
    #[cfg(test)]
    pub fn edit_toc_as_paragraph(&mut self, index: usize) -> Option<(LeafAddr, usize)> {
        let block = self.blocks.get(index)?;
        if !matches!(block, RichBlock::Toc { .. }) {
            return None;
        }
        let id = block.id();
        self.push_undo();
        self.blocks[index] = RichBlock::Paragraph {
            id,
            content: RichText::plain("[TOC]"),
        };
        self.dirty = true;
        Some((LeafAddr::Block(index), "[TOC]".len()))
    }

    /// 段落文本恰好为 `[TOC]`（大小写不敏感）时按回车转换为目录块，并在下方补一个空段落。
    pub fn convert_toc_paragraph_on_enter(&mut self, index: usize) -> Option<LeafAddr> {
        let is_toc = match self.blocks.get(index) {
            Some(RichBlock::Paragraph { content, .. }) => {
                content.rendered_text().trim().eq_ignore_ascii_case("[toc]")
            }
            _ => false,
        };
        if !is_toc {
            return None;
        }
        self.push_undo();
        let id = self.blocks[index].id();
        self.blocks[index] = RichBlock::Toc { id };
        let p = self.new_empty_paragraph();
        let next = (index + 1).min(self.blocks.len());
        self.blocks.insert(next, p);
        self.inherit_nest(index, next);
        self.dirty = true;
        Some(LeafAddr::Block(next))
    }

    /// 段落或列表项里写了 ```` ```lang ```` 要插代码块时，把这一块原地换成空代码块（不记撤销，调用方负责）。
    ///
    /// 列表项里输入时，代码块挂到同一层的上一项下面（成为那一项的续行子块，保存为缩进的围栏代码），
    /// 而不是留下一个只装着代码的空项；前面没有可挂的同层项（列表第一项）时，换成列表外同一层容器里的代码块。
    /// 有序列表随后重排编号。不是段落/列表项时返回 false。
    pub fn fence_into_code_block(&mut self, index: usize, lang: String) -> bool {
        let Some(block) = self.blocks.get(index) else {
            return false;
        };
        let list_level = block.list_indent();
        if list_level.is_none() && !matches!(block, RichBlock::Paragraph { .. }) {
            return false;
        }
        let id = block.id();
        let meta = list_level.map(|_| self.ordered_run_meta());
        let scope = self.nest_of(index).to_vec();
        let attach = list_level.filter(|&level| self.has_list_item_above(index, &scope, level));
        self.blocks[index] = RichBlock::CodeBlock {
            id,
            lang,
            code: String::new(),
        };
        if let Some(level) = attach {
            let mut path = scope;
            path.push(Ctn::Item(level));
            self.nest.insert(id, path);
        }
        if let Some(meta) = meta {
            self.restore_ordered_runs(&meta);
        }
        self.dirty = true;
        true
    }

    /// `index` 上方是否有同一层（容器路径 `scope`、缩进 `level`）的列表项可以挂续行子块：
    /// 往上跳过更深的子项和已经挂在别的项下的内容，碰到同层项为是，碰到别的块为否。
    fn has_list_item_above(&self, index: usize, scope: &[Ctn], level: u8) -> bool {
        for k in (0..index).rev() {
            let path = self.nest_of(k);
            if path.len() > scope.len() && path.starts_with(scope) {
                // 某个项的续行内容：挂在同层项下就说明同层项就在上面
                if path[scope.len()] == Ctn::Item(level) {
                    return true;
                }
                continue;
            }
            if path != scope {
                return false;
            }
            match self.blocks[k].list_indent() {
                Some(l) if l == level => return true,
                Some(l) if l > level => continue,
                _ => return false,
            }
        }
        false
    }

    /// 回车拆块：
    /// - H1–H6 标题在最左侧（`left_rt` 为空）按回车时，原行变为不带标题样式的普通空段落，
    ///   标题样式与内容整体下移到新行，光标落在新行（标题行）开头。
    /// - 若非空列表项下方紧跟属于它的续行子块（如 `Paragraph[Ctn::Item(level)]`），在项内回车插入同层续行子段，
    ///   避免新建空列表项把原有子内容“抢走”（与 Typora `<li><p>...</p><p>...</p></li>` 行为一致）。
    /// - 其余块按常规拆分：左侧留在当前块，右侧写入新块并继承容器嵌套，有序列表自动重编号。
    pub fn split_block_on_enter(
        &mut self,
        idx: usize,
        left_rt: RichText,
        right_rt: RichText,
    ) -> usize {
        self.push_undo();
        let meta = self.ordered_run_meta();
        if let RichBlock::Heading { id, level, .. } = self.blocks[idx]
            && left_rt.is_empty()
        {
            let para_id = self.alloc_id();
            self.blocks[idx] = RichBlock::Paragraph {
                id: para_id,
                content: RichText::default(),
            };
            let next_idx = idx + 1;
            self.blocks.insert(
                next_idx,
                RichBlock::Heading {
                    id,
                    level,
                    content: right_rt,
                },
            );
            self.inherit_nest(next_idx, idx);
            self.dirty = true;
            return next_idx;
        }
        // 单段引用回车：变成引用里的两段（原来这块改成引用里的段落，新段落继承同样的容器）
        if let RichBlock::Blockquote { id, .. } = self.blocks[idx] {
            self.blocks[idx] = RichBlock::Paragraph {
                id,
                content: RichText::default(),
            };
            self.nest.entry(id).or_default().push(Ctn::Quote);
        }
        let cur_list_indent = self.blocks[idx].list_indent();
        let cur_scope = self.nest_of(idx).to_vec();
        // 列表项下方紧跟该项自己的续行子块（非子列表项）且左侧非空时，回车新增同层续行子段落
        let insert_as_continuation = if let Some(level) = cur_list_indent {
            !left_rt.is_empty()
                && self.blocks.get(idx + 1).is_some_and(|next| {
                    !next.is_list_item() && {
                        let np = self.nest_of(idx + 1);
                        np.starts_with(&cur_scope)
                            && np.get(cur_scope.len()) == Some(&Ctn::Item(level))
                    }
                })
        } else {
            false
        };
        let prev_display_num = self.display_numbers().get(&idx).copied();
        if let Some(rt) = self.blocks[idx].rich_text_mut() {
            *rt = left_rt;
        }
        let next_id = self.alloc_id();
        let next_idx = idx + 1;
        if insert_as_continuation {
            let level = cur_list_indent.unwrap_or(0);
            self.blocks.insert(
                next_idx,
                RichBlock::Paragraph {
                    id: next_id,
                    content: right_rt,
                },
            );
            let mut cont_path = cur_scope;
            cont_path.push(Ctn::Item(level));
            self.nest.insert(next_id, cont_path);
            self.dirty = true;
            return next_idx;
        }
        let next_block = match &self.blocks[idx] {
            RichBlock::BulletListItem { indent, .. } => RichBlock::BulletListItem {
                id: next_id,
                indent: *indent,
                content: right_rt,
            },
            RichBlock::OrderedListItem { indent, number, .. } => RichBlock::OrderedListItem {
                id: next_id,
                indent: *indent,
                number: prev_display_num.unwrap_or(*number).saturating_add(1),
                content: right_rt,
            },
            RichBlock::TaskListItem { indent, .. } => RichBlock::TaskListItem {
                id: next_id,
                indent: *indent,
                checked: false,
                content: right_rt,
            },
            _ => RichBlock::Paragraph {
                id: next_id,
                content: right_rt,
            },
        };
        self.blocks.insert(next_idx, next_block);
        self.inherit_nest(idx, next_idx);
        if cur_list_indent.is_some() {
            self.restore_ordered_runs(&meta);
        }
        self.dirty = true;
        next_idx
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

    pub fn insert_html_block(&mut self, index: usize) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::HtmlBlock {
                id,
                html: "<div>\n  \n</div>".to_string(),
            },
        )
    }

    pub fn insert_video_block(&mut self, index: usize, src: &str) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(index, RichBlock::HtmlBlock { id, html: video_html(src) })
    }

    /// 插入的视频在后台复制好了，把指向原文件的那些换成指向复制出来的。没有找到时返回 false。
    /// 只认 [`Self::insert_video_block`] 写的那种，用户自己写的标签不动。不进撤销：两个地址都能放。
    pub fn replace_video_src(&mut self, old: &str, new: &str) -> bool {
        let (old, new) = (video_html(old), video_html(new));
        let mut changed = false;
        for block in &mut self.blocks {
            if let RichBlock::HtmlBlock { html, .. } = block
                && *html == old
            {
                html.clone_from(&new);
                changed = true;
            }
        }
        if changed {
            self.dirty = true;
            self.bump_revision();
        }
        changed
    }

    pub fn insert_mermaid_block(&mut self, index: usize) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::CodeBlock {
                id,
                lang: "mermaid".into(),
                code: "flowchart LR\n    A[Start] --> B{Ready?}\n    B -->|Yes| C[Ship]\n    B -->|No| D[Polish]".into(),
            },
        )
    }

    pub fn insert_whiteboard_block(&mut self, index: usize, code: String) -> usize {
        let id = self.alloc_id();
        self.insert_block_at_or_after(
            index,
            RichBlock::CodeBlock {
                id,
                lang: "excalidraw".into(),
                code,
            },
        )
    }

    /// 在文档末尾追加一个白板代码块并记入单条撤销记录，返回其下标。
    pub fn append_whiteboard_block(&mut self, code: String) -> usize {
        self.push_undo();
        let id = self.alloc_id();
        self.blocks.push(RichBlock::CodeBlock {
            id,
            lang: "excalidraw".into(),
            code,
        });
        self.dirty = true;
        self.bump_revision();
        self.blocks.len() - 1
    }

    /// 按块 ID 在其后插入白板代码块；若 `after_block_id` 缺失或已不存在，追加到文末并返回 `(下标, 是否触发兜底)`。
    pub fn insert_whiteboard_block_after_id(
        &mut self,
        after_block_id: Option<u64>,
        code: String,
    ) -> (usize, bool) {
        if let Some(target_id) = after_block_id {
            if let Some(pos) = self.blocks.iter().position(|b| b.id() == target_id) {
                return (self.insert_whiteboard_block(pos, code), false);
            }
            return (self.append_whiteboard_block(code), true);
        }
        (self.append_whiteboard_block(code), false)
    }

    /// 确保第 `index` 块之后存在一个可编辑段落（用于插入不可文本编辑的白板卡片后安全落光标）。
    /// 不额外增加撤销栈条目，返回该后续段落下标。
    pub fn ensure_paragraph_after(&mut self, index: usize) -> usize {
        let next = index + 1;
        if let Some(block) = self.blocks.get(next)
            && !block.is_card_block()
            && block.rich_text().is_some()
        {
            return next;
        }
        let id = self.alloc_id();
        let insert_at = next.min(self.blocks.len());
        self.blocks.insert(
            insert_at,
            RichBlock::Paragraph {
                id,
                content: RichText::default(),
            },
        );
        self.bump_revision();
        insert_at
    }

    /// 按「块 ID + 原 URL」精确定位图片（不依赖易漂移的序号），返回 `(块下标, 图片序号, 原 alt)`。
    fn find_image_by_block_and_url(&self, block_id: u64, url: &str) -> Option<(usize, usize, String)> {
        let pos = self.blocks.iter().position(|b| b.id() == block_id)?;
        let rt = self.blocks[pos].rich_text()?;
        (0..).map_while(|ordinal| rt.image_by_piece(ordinal).map(|img| (ordinal, img))).find_map(
            |(ordinal, (alt, img_url))| (img_url == url).then(|| (pos, ordinal, alt.to_string())),
        )
    }

    /// 一次性更新指定代码块内容并记入单条撤销记录（用于白板会话完成写回）。
    pub fn update_code_block_by_id(&mut self, target_id: u64, new_code: String) -> bool {
        let Some(pos) = self
            .blocks
            .iter()
            .position(|b| matches!(b, RichBlock::CodeBlock { id, .. } if *id == target_id))
        else {
            return false;
        };
        if let RichBlock::CodeBlock { code, .. } = &self.blocks[pos]
            && *code == new_code
        {
            return true;
        }
        self.push_undo();
        if let RichBlock::CodeBlock { code, .. } = &mut self.blocks[pos] {
            *code = new_code;
        }
        self.dirty = true;
        self.bump_revision();
        true
    }

    /// 图床上传成功后，把先行写入的内联白板块换成图片链接（单条撤销记录）：
    /// - 内联块已被删除，或上传期间内容又被改过 → 保持原样，返回 `Superseded`；
    /// - 指定的原图片（块 ID + 原 URL）仍在（它所在段落还有其它内容）→ 就地更新其 URL 并移除内联块；
    /// - 否则 → 把内联块整块替换为图片段落。
    pub fn finish_whiteboard_upload(
        &mut self,
        pending_id: u64,
        expected_code: &str,
        original_image: Option<(u64, &str)>,
        alt: &str,
        url: &str,
    ) -> WhiteboardUploadFinish {
        let Some(pending_pos) = self.blocks.iter().position(|b| {
            matches!(b, RichBlock::CodeBlock { id, code, .. }
                if *id == pending_id && code.trim() == expected_code.trim())
        }) else {
            return WhiteboardUploadFinish::Superseded;
        };
        let original = original_image
            .and_then(|(block_id, old_url)| self.find_image_by_block_and_url(block_id, old_url));
        self.push_undo();
        let finish = if let Some((pos, ordinal, _)) = original {
            if let Some(rt) = self.blocks[pos].rich_text_mut() {
                rt.update_image(ordinal, alt.to_string(), url.to_string());
            }
            self.blocks.remove(pending_pos);
            WhiteboardUploadFinish::ImageUpdated
        } else {
            let new_id = self.alloc_id();
            self.blocks[pending_pos] = RichBlock::Paragraph {
                id: new_id,
                content: RichText::from_markdown(&format!("![{alt}]({url})")),
            };
            WhiteboardUploadFinish::Replaced
        };
        self.dirty = true;
        self.bump_revision();
        finish
    }

    /// 远程白板图片回落为内联块时调用：
    /// - 若目标块是普通段落且仅包含 `old_url` 这一张图片（两侧至多有空白），则整块替换为内联白板块（1 步撤销）；
    /// - 若段落里还有其他文字或图片，则把内联白板块插到它后面；
    /// - 若目标块已不存在，兜底追加到文末并返回 `fallback = true`。
    pub fn replace_standalone_image_with_whiteboard(
        &mut self,
        block_id: u64,
        old_url: &str,
        code: String,
    ) -> (usize, bool) {
        let Some(pos) = self.blocks.iter().position(|b| b.id() == block_id) else {
            return (self.append_whiteboard_block(code), true);
        };
        let standalone = match &self.blocks[pos] {
            RichBlock::Paragraph { content, .. } => content.is_standalone_image(old_url),
            _ => false,
        };
        if standalone {
            self.push_undo();
            let new_id = self.alloc_id();
            self.blocks[pos] = RichBlock::CodeBlock {
                id: new_id,
                lang: "excalidraw".into(),
                code,
            };
            self.dirty = true;
            self.bump_revision();
            (pos, false)
        } else {
            (self.insert_whiteboard_block(pos, code), false)
        }
    }

    pub fn set_heading_level(&mut self, index: usize, level: u8) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.detach_children_of_former_item(index);
        self.blocks[index] = if level == 0 {
            RichBlock::Paragraph { id, content }
        } else {
            RichBlock::Heading {
                id,
                level: level.clamp(1, 6),
                content,
            }
        };
        self.dirty = true;
    }

    /// 第 `index` 块若是列表项，马上要变成标题、段落或引用：它后面的子项脱离了列表，要重新排层级，
    /// 否则内存里还是深几层，保存后重新打开却浅了。
    fn detach_children_of_former_item(&mut self, index: usize) {
        if !self.blocks.get(index).is_some_and(RichBlock::is_list_item) {
            return;
        }
        let mut meta = self.ordered_run_meta();
        meta.remove(&self.blocks[index].id());
        let scope = self.nest_of(index).to_vec();
        self.restart_list_levels_from(index + 1, &scope, &mut meta);
        self.restore_ordered_runs(&meta);
    }

    /// 列表在第 `start` 块前面断开了：后面这串列表项上面没有父项了，从最外层重新排层级，
    /// 原来谁是谁的子项、谁和谁同级都不变；挂在已断开那几层下面的续行块改挂到还在的上级，没有就移出列表。
    fn restart_list_levels_from(
        &mut self,
        start: usize,
        scope: &[Ctn],
        meta: &mut HashMap<u64, OrderedRunInfo>,
    ) {
        // 当前位置上方各级列表项原来的层级，下标就是新的层级
        let mut levels: Vec<u8> = Vec::new();
        for k in start..self.blocks.len() {
            let id = self.blocks[k].id();
            let path = self.nest_of(k).to_vec();
            if path == scope {
                let Some(old) = self.blocks[k].list_indent().filter(|&l| l > 0) else {
                    return;
                };
                while levels.last().is_some_and(|&l| l >= old) {
                    levels.pop();
                }
                let new = levels.len() as u8;
                levels.push(old);
                if new != old {
                    meta.remove(&id);
                    if let RichBlock::BulletListItem { indent, .. }
                    | RichBlock::OrderedListItem { indent, .. }
                    | RichBlock::TaskListItem { indent, .. } = &mut self.blocks[k]
                    {
                        *indent = new;
                    }
                }
            } else {
                let Some(&Ctn::Item(old)) = path.get(scope.len()).filter(|_| path.starts_with(scope)) else {
                    return;
                };
                let mut path = path;
                match levels.iter().rposition(|&l| l <= old) {
                    Some(new) => path[scope.len()] = Ctn::Item(new as u8),
                    None => {
                        path.remove(scope.len());
                    }
                }
                if path.is_empty() {
                    self.nest.remove(&id);
                } else {
                    self.nest.insert(id, path);
                }
            }
        }
    }

    /// 转成引用块；提示块也转成普通引用（[`Self::toggle_blockquote`] 会把它变回正文）。
    pub fn convert_to_blockquote(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index) else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.detach_children_of_former_item(index);
        self.blocks[index] = RichBlock::Blockquote { id, content };
        self.dirty = true;
    }

    pub fn toggle_blockquote(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.detach_children_of_former_item(index);
        self.blocks[index] = match block {
            RichBlock::Blockquote { .. } | RichBlock::Alert { .. } => {
                RichBlock::Paragraph { id, content }
            }
            _ => RichBlock::Blockquote { id, content },
        };
        self.dirty = true;
    }

    pub fn toggle_bullet_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let scope = self.nest_of(index).to_vec();
        match block {
            RichBlock::BulletListItem { .. } => {
                self.blocks[index] = RichBlock::Paragraph { id, content };
                self.restart_list_levels_from(index + 1, &scope, &mut meta);
            }
            other => {
                let indent = if let Some(cur) = other.list_indent() {
                    cur
                } else if let Some(cont_level) = self.pop_trailing_item_nest(id) {
                    (cont_level + 1).min(5)
                } else {
                    0
                };
                meta.remove(&id);
                self.blocks[index] = RichBlock::BulletListItem { id, indent, content };
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
    }

    pub fn toggle_ordered_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let scope = self.nest_of(index).to_vec();
        match block {
            RichBlock::OrderedListItem { .. } => {
                meta.remove(&id);
                self.blocks[index] = RichBlock::Paragraph { id, content };
                self.restart_list_levels_from(index + 1, &scope, &mut meta);
            }
            other => {
                let indent = if let Some(cur) = other.list_indent() {
                    cur
                } else if let Some(cont_level) = self.pop_trailing_item_nest(id) {
                    (cont_level + 1).min(5)
                } else {
                    0
                };
                let new_scope = self.nest_of(index).to_vec();
                let next_num = index
                    .checked_sub(1)
                    .and_then(|p| self.list_item_at_level_above_in_scope(p, indent, &new_scope))
                    .and_then(|p| {
                        matches!(self.blocks[p], RichBlock::OrderedListItem { .. })
                            .then(|| self.display_numbers().get(&p).copied().unwrap_or(1) + 1)
                    })
                    .unwrap_or(1);
                meta.remove(&id);
                self.blocks[index] = RichBlock::OrderedListItem {
                    id,
                    indent,
                    number: next_num,
                    content,
                };
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
    }

    pub fn toggle_task_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let scope = self.nest_of(index).to_vec();
        match block {
            RichBlock::TaskListItem { .. } => {
                self.blocks[index] = RichBlock::Paragraph { id, content };
                self.restart_list_levels_from(index + 1, &scope, &mut meta);
            }
            other => {
                let indent = if let Some(cur) = other.list_indent() {
                    cur
                } else if let Some(cont_level) = self.pop_trailing_item_nest(id) {
                    (cont_level + 1).min(5)
                } else {
                    0
                };
                meta.remove(&id);
                self.blocks[index] = RichBlock::TaskListItem {
                    id,
                    indent,
                    checked: false,
                    content,
                };
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
    }

    pub fn insert_thematic_break(&mut self, index: usize) -> usize {
        self.push_undo();
        let hr_id = self.alloc_id();
        let p_id = self.alloc_id();
        let hr_idx = self.place_block_at_or_after(index, RichBlock::ThematicBreak { id: hr_id });
        let para_idx = hr_idx + 1;
        self.blocks.insert(
            para_idx,
            RichBlock::Paragraph {
                id: p_id,
                content: RichText::default(),
            },
        );
        self.inherit_nest(hr_idx, para_idx);
        self.dirty = true;
        para_idx
    }

    pub fn set_code_block_lang_by_id(&mut self, block_id: u64, new_lang: String) -> bool {
        let Some(index) = self.blocks.iter().position(|b| b.id() == block_id) else {
            return false;
        };
        let mut trimmed = new_lang.trim().to_string();
        if let Some(RichBlock::CodeBlock { lang, .. }) = self.blocks.get(index) {
            // 只换语言，信息串后面的部分（如 `title="x"`）保留
            let rest = lang.trim().split_once(char::is_whitespace).map(|(_, r)| r.trim()).unwrap_or("");
            if !rest.is_empty() && !trimmed.contains(char::is_whitespace) {
                trimmed = format!("{trimmed} {rest}");
            }
            if *lang == trimmed {
                return false;
            }
            self.push_undo();
            if let Some(RichBlock::CodeBlock { lang, .. }) = self.blocks.get_mut(index) {
                *lang = trimmed;
            }
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn duplicate_block(&mut self, index: usize) -> Option<usize> {
        let cloned = self.blocks.get(index)?.clone();
        let fresh_id = self.alloc_id();
        let dup = match cloned {
            RichBlock::Paragraph { content, .. } => RichBlock::Paragraph {
                id: fresh_id,
                content,
            },
            RichBlock::Heading { level, content, .. } => RichBlock::Heading {
                id: fresh_id,
                level,
                content,
            },
            RichBlock::Blockquote { content, .. } => RichBlock::Blockquote {
                id: fresh_id,
                content,
            },
            RichBlock::Alert {
                kind,
                emoji,
                content,
                ..
            } => RichBlock::Alert {
                id: fresh_id,
                kind,
                emoji,
                content,
            },
            RichBlock::BulletListItem {
                indent, content, ..
            } => RichBlock::BulletListItem {
                id: fresh_id,
                indent,
                content,
            },
            RichBlock::OrderedListItem {
                indent,
                number,
                content,
                ..
            } => RichBlock::OrderedListItem {
                id: fresh_id,
                indent,
                number: number + 1,
                content,
            },
            RichBlock::TaskListItem {
                indent,
                checked,
                content,
                ..
            } => RichBlock::TaskListItem {
                id: fresh_id,
                indent,
                checked,
                content,
            },
            RichBlock::CodeBlock { lang, code, .. } => RichBlock::CodeBlock {
                id: fresh_id,
                lang,
                code,
            },
            RichBlock::Table {
                alignments,
                headers,
                rows,
                ..
            } => RichBlock::Table {
                id: fresh_id,
                alignments,
                headers,
                rows,
            },
            RichBlock::ThematicBreak { .. } => RichBlock::ThematicBreak { id: fresh_id },
            RichBlock::Frontmatter { yaml, .. } => RichBlock::Frontmatter { id: fresh_id, yaml },
            RichBlock::MathBlock { tex, .. } => RichBlock::MathBlock { id: fresh_id, tex },
            RichBlock::HtmlBlock { html, .. } => RichBlock::HtmlBlock { id: fresh_id, html },
            RichBlock::Definition { text, .. } => RichBlock::Definition { id: fresh_id, text },
            RichBlock::FootnoteDef { label, content, .. } => RichBlock::FootnoteDef {
                id: fresh_id,
                label,
                content,
            },
            RichBlock::Toc { .. } => RichBlock::Toc { id: fresh_id },
        };
        let out = self.insert_block_after(index, dup);
        self.refresh_defs();
        Some(out)
    }

    pub fn delete_block(&mut self, index: usize) -> usize {
        if index >= self.blocks.len() {
            return self.blocks.len().saturating_sub(1);
        }
        self.push_undo();
        if self.blocks.len() == 1 {
            let old_id = self.blocks[0].id();
            self.nest.remove(&old_id);
            let id = self.alloc_id();
            self.blocks[0] = RichBlock::Paragraph {
                id,
                content: RichText::default(),
            };
            self.dirty = true;
            self.refresh_defs();
            return 0;
        }
        let mut meta = self.ordered_run_meta();
        let removed_level = self.blocks[index].list_indent();
        let removed_scope = self.nest_of(index).to_vec();
        let removed_id = self.blocks.remove(index).id();
        self.nest.remove(&removed_id);
        meta.remove(&removed_id);
        if let Some(level) = removed_level {
            let still_has_parent = index > 0
                && self
                    .item_level_in_scope(index - 1, &removed_scope)
                    .is_some_and(|pl| pl >= level);
            if !still_has_parent {
                self.detach_orphaned_list_children_from(index, level, &removed_scope, &mut meta);
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        self.refresh_defs();
        index.min(self.blocks.len().saturating_sub(1))
    }

    /// 将文档中所有图片地址精确等于 `old_url` 的图片替换为 `new_url`（用于图床上传完成后替换占位路径）。
    pub fn replace_image_url(&mut self, old_url: &str, new_url: &str) -> bool {
        let mut changed = false;
        for block in &mut self.blocks {
            match block {
                RichBlock::Paragraph { content, .. }
                | RichBlock::Heading { content, .. }
                | RichBlock::Blockquote { content, .. }
                | RichBlock::Alert { content, .. }
                | RichBlock::BulletListItem { content, .. }
                | RichBlock::OrderedListItem { content, .. }
                | RichBlock::TaskListItem { content, .. }
                | RichBlock::FootnoteDef { content, .. } => {
                    if content.replace_image_url(old_url, new_url) {
                        changed = true;
                    }
                }
                RichBlock::Table { headers, rows, .. } => {
                    for cell in headers.iter_mut() {
                        if cell.replace_image_url(old_url, new_url) {
                            changed = true;
                        }
                    }
                    for row in rows.iter_mut() {
                        for cell in row.iter_mut() {
                            if cell.replace_image_url(old_url, new_url) {
                                changed = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.dirty = true;
            self.bump_revision();
        }
        changed
    }

    /// 拖动块手柄时一起搬走的块：列表项带上紧跟其后属于它的内容（同引用作用域内缩进更深的子项、
    /// 缩进在它下面的段落/代码块/图片等），其他块就是它自己
    pub fn drag_span(&self, index: usize) -> std::ops::Range<usize> {
        let Some(level) = self.blocks.get(index).map(RichBlock::list_indent) else {
            return index..index;
        };
        let mut end = index + 1;
        if let Some(level) = level {
            let scope = self.nest_of(index);
            let belongs = |k: usize| {
                let b = &self.blocks[k];
                let p = self.nest_of(k);
                match b.list_indent() {
                    Some(l) if p == scope => l > level,
                    _ => {
                        p.starts_with(scope)
                            && matches!(p.get(scope.len()), Some(Ctn::Item(l)) if *l >= level)
                    }
                }
            };
            while end < self.blocks.len() && belongs(end) {
                end += 1;
            }
        }
        index..end
    }

    /// 把 `blocks[range]` 整段挪到插入点 `to`（按挪动前的下标，`0..=块数`），单步撤销；
    /// 落点在原区间两头之内算没挪。返回挪动后这段的新起点。
    pub fn move_blocks(&mut self, range: std::ops::Range<usize>, to: usize) -> Option<usize> {
        let len = self.blocks.len();
        if range.is_empty() || range.end > len || to > len || (range.start..=range.end).contains(&to) {
            return None;
        }
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let count = range.len();
        let start = super::table_and_query::move_span(&mut self.blocks, range, to);
        self.relevel_moved(start..start + count, &mut meta);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        self.refresh_defs();
        Some(start)
    }

    /// 如果 `id` 的容器路径末尾是 `Ctn::Item(level)`，弹出它并返回 `Some(level)`（空路径同步清理）
    pub(super) fn pop_trailing_item_nest(&mut self, id: u64) -> Option<u8> {
        let path = self.nest.get_mut(&id)?;
        let level = match path.last() {
            Some(&Ctn::Item(l)) => l,
            _ => return None,
        };
        path.pop();
        if path.is_empty() {
            self.nest.remove(&id);
        }
        Some(level)
    }

    /// 在指定外层作用域 `scope`（如顶层 `[]` 或引用内 `[Ctn::Quote]`）内，第 `k` 块所处的列表层级：
    /// 同作用域列表项返回自身缩进；同作用域列表项内容区内的续行块返回该作用域下一层的 `Ctn::Item(l)`。
    pub(super) fn item_level_in_scope(&self, k: usize, scope: &[Ctn]) -> Option<u8> {
        let b = self.blocks.get(k)?;
        let p = self.nest_of(k);
        if p == scope {
            return b.list_indent();
        }
        if p.starts_with(scope)
            && let Some(&Ctn::Item(l)) = p.get(scope.len())
        {
            return Some(l);
        }
        None
    }

    /// 从第 `from` 块往上找同一作用域 `scope`、同一串列表里第 `level` 层的列表项（碰到更浅的项或列表外/跨作用域块就停）
    fn list_item_at_level_above_in_scope(&self, from: usize, level: u8, scope: &[Ctn]) -> Option<usize> {
        for k in (0..=from.min(self.blocks.len().checked_sub(1)?)).rev() {
            let p = self.nest_of(k);
            if p == scope {
                match self.blocks[k].list_indent() {
                    Some(l) if l == level => return Some(k),
                    Some(l) if l < level => return None,
                    Some(_) => {}
                    None => return None,
                }
            } else if p.starts_with(scope) {
                match p.get(scope.len()) {
                    Some(&Ctn::Item(l)) if l >= level => {}
                    _ => return None,
                }
            } else {
                return None;
            }
        }
        None
    }

    /// 当位于 `scope`、层级 `parent_level` 的列表项被删除或降级为列表外段落时，
    /// 清理紧跟其后从属于它的子块，避免残留无父列表项的孤儿 `Ctn::Item` 或越级子项。
    pub(super) fn detach_orphaned_list_children_from(
        &mut self,
        start_idx: usize,
        parent_level: u8,
        scope: &[Ctn],
        meta: &mut HashMap<u64, OrderedRunInfo>,
    ) {
        let mut k = start_idx;
        while k < self.blocks.len() {
            let id = self.blocks[k].id();
            let p = self.nest_of(k).to_vec();
            if p == scope {
                match self.blocks[k].list_indent() {
                    Some(l) if l > parent_level => {
                        meta.remove(&id);
                        match &mut self.blocks[k] {
                            RichBlock::BulletListItem { indent, .. }
                            | RichBlock::OrderedListItem { indent, .. }
                            | RichBlock::TaskListItem { indent, .. } => {
                                *indent = l.saturating_sub(1);
                            }
                            _ => {}
                        }
                        k += 1;
                    }
                    _ => break,
                }
            } else if p.starts_with(scope) {
                match p.get(scope.len()) {
                    Some(&Ctn::Item(l)) if l >= parent_level => {
                        meta.remove(&id);
                        if let Some(nest) = self.nest.get_mut(&id) {
                            if l == parent_level {
                                if parent_level == 0 {
                                    nest.remove(scope.len());
                                } else {
                                    nest[scope.len()] = Ctn::Item(parent_level - 1);
                                }
                            } else {
                                nest[scope.len()] = Ctn::Item(l - 1);
                            }
                            if nest.is_empty() {
                                self.nest.remove(&id);
                            }
                        }
                        k += 1;
                    }
                    _ => break,
                }
            } else {
                break;
            }
        }
    }

    /// 列表项落在 `prev` 和 `next` 两块之间时该在第几层，以及该学哪一项的列表类型：
    /// 下面紧跟的是列表项就当它的同级（最多比上面深一层），否则当上面那项的同级；
    /// 上面不是列表就回到最外层
    fn drop_level(&self, prev: Option<usize>, next: Option<usize>, scope: &[Ctn]) -> (u8, Option<usize>) {
        let pl = prev.and_then(|k| self.item_level_in_scope(k, scope));
        let next_item = next.filter(|&k| {
            self.blocks.get(k).is_some_and(RichBlock::is_list_item) && self.nest_of(k) == scope
        });
        let nl = next_item.and_then(|k| self.blocks[k].list_indent());
        match (prev, pl, nl) {
            (Some(p), Some(pl), Some(nl)) => {
                let level = nl.min(pl + 1);
                let like = if level == nl {
                    next_item
                } else {
                    self.list_item_at_level_above_in_scope(p, level, scope)
                };
                (level, like)
            }
            (Some(p), Some(pl), None) => (pl, self.list_item_at_level_above_in_scope(p, pl, scope)),
            (_, _, Some(0)) => (0, next_item),
            _ => (0, None),
        }
    }

    /// 第 `k` 个列表项改成和第 `like` 项一样的列表类型（有序/无序互换；`with_task` 时也跟着变成或变回任务项，
    /// 任务项的勾选状态会丢，所以只在内容为空时用）
    fn adopt_list_kind(&mut self, k: usize, like: usize, with_task: bool) {
        #[derive(PartialEq)]
        enum Kind {
            Bullet,
            Ordered,
            Task,
        }
        let kind = |b: &RichBlock| match b {
            RichBlock::BulletListItem { .. } => Some(Kind::Bullet),
            RichBlock::OrderedListItem { .. } => Some(Kind::Ordered),
            RichBlock::TaskListItem { .. } => Some(Kind::Task),
            _ => None,
        };
        let (Some(want), Some(have)) = (kind(&self.blocks[like]), kind(&self.blocks[k])) else {
            return;
        };
        // 任务项和无序项在 GFM 里本来就是同一串列表，平常只在有序/无序之间换；
        // 有勾选状态的任务项不变成有序项
        let want = if with_task {
            want
        } else {
            match (want == Kind::Ordered, &have) {
                (true, Kind::Bullet) => Kind::Ordered,
                (false, Kind::Ordered) => Kind::Bullet,
                _ => return,
            }
        };
        if want == have {
            return;
        }
        let (id, indent, content) = match &mut self.blocks[k] {
            RichBlock::BulletListItem { id, indent, content }
            | RichBlock::OrderedListItem { id, indent, content, .. }
            | RichBlock::TaskListItem { id, indent, content, .. } => (*id, *indent, std::mem::take(content)),
            _ => return,
        };
        self.blocks[k] = match want {
            Kind::Bullet => RichBlock::BulletListItem { id, indent, content },
            Kind::Ordered => RichBlock::OrderedListItem { id, indent, number: 1, content },
            Kind::Task => RichBlock::TaskListItem { id, indent, checked: false, content },
        };
    }

    /// 把 `span` 这组块在 `scope` 作用域内整体从第 `cur` 层挪到第 `next` 层：列表项改缩进，续行段落等改容器里的层级。
    /// 挪了的有序项不再算原来那段的：编号由它们落进的那段决定
    fn shift_span_levels(
        &mut self,
        span: std::ops::Range<usize>,
        cur: u8,
        next: u8,
        scope: &[Ctn],
        meta: &mut HashMap<u64, OrderedRunInfo>,
    ) {
        let d = i16::from(next) - i16::from(cur);
        let shift = |l: u8| (i16::from(l) + d).clamp(0, 5) as u8;
        for k in span {
            let id = self.blocks[k].id();
            meta.remove(&id);
            if d == 0 {
                continue;
            }
            let same_scope = self.nest_of(k) == scope;
            if same_scope {
                match &mut self.blocks[k] {
                    RichBlock::BulletListItem { indent, .. }
                    | RichBlock::OrderedListItem { indent, .. }
                    | RichBlock::TaskListItem { indent, .. } => {
                        *indent = shift(*indent);
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(nest) = self.nest.get_mut(&id)
                && nest.starts_with(scope)
                && let Some(Ctn::Item(l)) = nest.get_mut(scope.len())
                && *l >= cur
            {
                *l = shift(*l);
            }
        }
    }

    /// 搬到新位置的一组块：领头的是列表项就按新邻居定层级和列表类型（子项跟着一起挪层），
    /// 编号交给落进的那段列表重新数
    fn relevel_moved(&mut self, span: std::ops::Range<usize>, meta: &mut HashMap<u64, OrderedRunInfo>) {
        let Some(cur) = self.blocks.get(span.start).and_then(RichBlock::list_indent) else {
            for k in span {
                meta.remove(&self.blocks[k].id());
            }
            return;
        };
        let scope = self.nest_of(span.start).to_vec();
        let (level, like) = self.drop_level(span.start.checked_sub(1), Some(span.end), &scope);
        let first = span.start;
        self.shift_span_levels(span, cur, level, &scope, meta);
        if let Some(like) = like {
            self.adopt_list_kind(first, like, false);
        }
    }

    /// 拖动中预览用：一组块落在插入点 `to`（挪动前的下标）时，领头的列表项会挪几层
    pub fn drop_level_delta(&self, span: &std::ops::Range<usize>, to: usize) -> i16 {
        let Some(cur) = self.blocks.get(span.start).and_then(RichBlock::list_indent) else {
            return 0;
        };
        let scope = self.nest_of(span.start);
        let (level, _) = self.drop_level(to.checked_sub(1), Some(to), scope);
        i16::from(level) - i16::from(cur)
    }

    /// 空列表项回车：深层的退回上一层，跟着上一层那串列表的类型往下编号；已在最外层返回 false
    pub fn outdent_empty_list_item(&mut self, index: usize) -> bool {
        let Some(cur) = self.blocks.get(index).and_then(RichBlock::list_indent) else {
            return false;
        };
        if cur == 0 {
            return false;
        }
        let scope = self.nest_of(index).to_vec();
        let target = cur - 1;
        let like = index
            .checked_sub(1)
            .and_then(|p| self.list_item_at_level_above_in_scope(p, target, &scope));
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let span = self.drag_span(index);
        self.shift_span_levels(span, cur, target, &scope, &mut meta);
        if let Some(like) = like {
            self.adopt_list_kind(index, like, true);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 空顶层列表项回车：退出列表变为同作用域普通段落，清理可能存在的孤儿续行子块，并重排后续有序列表编号。
    pub fn exit_empty_top_level_list_item(&mut self, index: usize) -> bool {
        let Some(cur) = self.blocks.get(index) else {
            return false;
        };
        if cur.list_indent() != Some(0) || !cur.rich_text().is_some_and(RichText::is_empty) {
            return false;
        }
        let id = cur.id();
        let scope = self.nest_of(index).to_vec();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        meta.remove(&id);
        self.blocks[index] = RichBlock::Paragraph {
            id,
            content: RichText::default(),
        };
        self.detach_orphaned_list_children_from(index + 1, 0, &scope, &mut meta);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 空列表子内容段落（`Paragraph[.., Ctn::Item(level)]`）按 Enter（Typora 双回车体验）：
    /// 升级为第 `level` 层的下一个同级列表项（自动匹配父列表的有序/无序/任务类型并连续编号）；
    /// 若找不到父列表项则兜底剥离 `Ctn::Item` 回到普通段落。
    pub fn enter_on_empty_list_continuation(&mut self, index: usize) -> bool {
        let Some(RichBlock::Paragraph { id, content }) = self.blocks.get(index) else {
            return false;
        };
        if !content.is_empty() {
            return false;
        }
        let id = *id;
        let path = self.nest_of(index);
        let Some(&Ctn::Item(level)) = path.last() else {
            return false;
        };
        let scope = path[..path.len() - 1].to_vec();
        let parent = index
            .checked_sub(1)
            .and_then(|p| self.list_item_at_level_above_in_scope(p, level, &scope));
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        if scope.is_empty() {
            self.nest.remove(&id);
        } else {
            self.nest.insert(id, scope);
        }
        if let Some(p_idx) = parent {
            match &self.blocks[p_idx] {
                RichBlock::OrderedListItem { .. } => {
                    let next_num = self.display_numbers().get(&p_idx).copied().unwrap_or(1).saturating_add(1);
                    self.blocks[index] = RichBlock::OrderedListItem {
                        id,
                        indent: level,
                        number: next_num,
                        content: RichText::default(),
                    };
                }
                RichBlock::BulletListItem { .. } => {
                    self.blocks[index] = RichBlock::BulletListItem {
                        id,
                        indent: level,
                        content: RichText::default(),
                    };
                }
                RichBlock::TaskListItem { .. } => {
                    self.blocks[index] = RichBlock::TaskListItem {
                        id,
                        indent: level,
                        checked: false,
                        content: RichText::default(),
                    };
                }
                _ => {}
            }
        }
        meta.remove(&id);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 列表项行首按 Backspace（Typora 列表子内容核心体验）：
    /// - 若上方（同引用作用域内）存在前驱列表项或列表续行块：移除当前列表序号/圆点/复选框，
    ///   将其转为所属前驱列表项的子内容段落（`Paragraph[.., Ctn::Item(target)]`），不打断列表且自动重排后续编号；
    /// - 若本身已是列表第一项：转为同作用域普通段落，清理可能残留的孤儿续行，并让剩余有序列表从原起始号重新编号。
    pub fn backspace_at_start_of_list_item(&mut self, index: usize) -> bool {
        let Some(cur_indent) = self.blocks.get(index).and_then(RichBlock::list_indent) else {
            return false;
        };
        let scope = self.nest_of(index).to_vec();
        let prev_level = index
            .checked_sub(1)
            .and_then(|p| self.item_level_in_scope(p, &scope));
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let span = self.drag_span(index);
        let (id, content) = match &mut self.blocks[index] {
            RichBlock::BulletListItem { id, content, .. }
            | RichBlock::OrderedListItem { id, content, .. }
            | RichBlock::TaskListItem { id, content, .. } => (*id, std::mem::take(content)),
            _ => return false,
        };
        meta.remove(&id);
        self.blocks[index] = RichBlock::Paragraph { id, content };
        if let Some(pl) = prev_level {
            let target = pl.min(cur_indent);
            if target < cur_indent && span.end > index + 1 {
                self.shift_span_levels(index + 1..span.end, cur_indent, target, &scope, &mut meta);
            }
            let mut cont_path = scope;
            cont_path.push(Ctn::Item(target));
            self.nest.insert(id, cont_path);
        } else if span.end > index + 1 {
            self.detach_orphaned_list_children_from(index + 1, cur_indent, &scope, &mut meta);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 段落行首按 Backspace 向上合并进前一个富文本块，清理被移除块的容器嵌套并自动重排有序列表编号。
    pub fn merge_paragraph_into_prev(&mut self, index: usize) -> Option<usize> {
        if index == 0 || index >= self.blocks.len() {
            return None;
        }
        if !matches!(self.blocks[index], RichBlock::Paragraph { .. })
            || self.blocks[index - 1].rich_text().is_none()
        {
            return None;
        }
        self.push_undo();
        let meta = self.ordered_run_meta();
        let join_offset = self.blocks[index - 1]
            .rich_text()
            .map_or(0, RichText::rendered_len);
        let removed = self.blocks.remove(index);
        let removed_id = removed.id();
        self.nest.remove(&removed_id);
        if let RichBlock::Paragraph { content, .. } = removed
            && let Some(prev_rt) = self.blocks[index - 1].rich_text_mut()
        {
            prev_rt.append(content);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        self.refresh_defs();
        Some(join_offset)
    }

    /// 块尾按 Delete 把紧邻的下一富文本块并入当前块，处理列表子块归属并自动重排有序列表编号。
    pub fn merge_next_into_block(&mut self, index: usize) -> bool {
        if index + 1 >= self.blocks.len()
            || self.blocks[index].rich_text().is_none()
            || self.blocks[index + 1].rich_text().is_none()
        {
            return false;
        }
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let next_level = self.blocks[index + 1].list_indent();
        let next_scope = self.nest_of(index + 1).to_vec();
        let next_rt = self.blocks[index + 1]
            .rich_text()
            .cloned()
            .unwrap_or_default();
        if let Some(cur_rt) = self.blocks[index].rich_text_mut() {
            cur_rt.append(next_rt);
        }
        let removed_id = self.blocks.remove(index + 1).id();
        self.nest.remove(&removed_id);
        meta.remove(&removed_id);
        if let Some(level) = next_level {
            let cur_covers = self
                .item_level_in_scope(index, &next_scope)
                .is_some_and(|cl| cl >= level);
            if !cur_covers {
                self.detach_orphaned_list_children_from(index + 1, level, &next_scope, &mut meta);
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        self.refresh_defs();
        true
    }

    /// 单个段落在列表上下文中执行 Tab / Shift+Tab（不压撤销，供单块和跨块批量共用）：
    /// - `delta > 0`（Tab）：若前一块（同作用域）处于列表项或续行内，按层逐步缩进为列表子内容 `Ctn::Item(level)`；
    /// - `delta < 0`（Shift+Tab）：从列表子内容逐层退回，直到回到同作用域普通段落。
    fn try_indent_paragraph_inner(&mut self, index: usize, delta: i8) -> Option<Vec<Ctn>> {
        if !matches!(self.blocks.get(index), Some(RichBlock::Paragraph { .. })) || delta == 0 {
            return None;
        }
        let path = self.nest_of(index);
        let (scope, cur_item) = match path.last() {
            Some(&Ctn::Item(l)) => (&path[..path.len() - 1], Some(l)),
            _ => (path, None),
        };
        let next_item = if delta > 0 {
            let prev_level = index
                .checked_sub(1)
                .and_then(|p| self.item_level_in_scope(p, scope))?;
            match cur_item {
                None => Some(0),
                Some(l) if l < prev_level => Some(l + 1),
                _ => return None,
            }
        } else {
            let l = cur_item?;
            if l > 0 { Some(l - 1) } else { None }
        };
        let mut new_path = scope.to_vec();
        if let Some(l) = next_item {
            new_path.push(Ctn::Item(l));
        }
        Some(new_path)
    }

    /// 单段落 Tab / Shift+Tab 进出列表子内容（单步撤销并自动重排有序列表）。
    pub fn indent_paragraph_in_list(&mut self, index: usize, delta: i8) -> bool {
        let Some(new_path) = self.try_indent_paragraph_inner(index, delta) else {
            return false;
        };
        self.push_undo();
        let meta = self.ordered_run_meta();
        let id = self.blocks[index].id();
        if new_path.is_empty() {
            self.nest.remove(&id);
        } else {
            self.nest.insert(id, new_path);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 有序列表一段段地找出来：每段是同一外层作用域、同一缩进、中间只隔着更深内容或续行块的那些有序项（下标）
    fn ordered_runs(&self) -> Vec<Vec<usize>> {
        let mut done = Vec::new();
        let mut open: Vec<(Vec<Ctn>, u8, Vec<usize>)> = Vec::new();
        for (i, b) in self.blocks.iter().enumerate() {
            let path = self.nest_of(i);
            let is_ordered = matches!(b, RichBlock::OrderedListItem { .. });
            let list_indent = b.list_indent();
            while let Some((scope, level, _)) = open.last() {
                let stays = if let Some(bl) = list_indent {
                    if path == scope.as_slice() {
                        bl > *level || (bl == *level && is_ordered)
                    } else {
                        path.starts_with(scope)
                            && matches!(path.get(scope.len()), Some(Ctn::Item(l)) if *l >= *level)
                    }
                } else {
                    path.starts_with(scope)
                        && matches!(path.get(scope.len()), Some(Ctn::Item(l)) if *l >= *level)
                };
                if stays {
                    break;
                }
                if let Some((_, _, run)) = open.pop() {
                    done.push(run);
                }
            }
            if let RichBlock::OrderedListItem { indent, .. } = b {
                match open.last_mut() {
                    Some((scope, level, run)) if scope.as_slice() == path && *level == *indent => {
                        run.push(i);
                    }
                    _ => open.push((path.to_vec(), *indent, vec![i])),
                }
            }
        }
        while let Some((_, _, run)) = open.pop() {
            done.push(run);
        }
        done
    }

    /// 结构变更前记下每个有序项所在那段列表的起始编号与是否全写 `1.` 风格
    pub(super) fn ordered_run_meta(&self) -> HashMap<u64, OrderedRunInfo> {
        let mut meta = HashMap::new();
        for run in self.ordered_runs() {
            let first = run.first().and_then(|&i| match &self.blocks[i] {
                RichBlock::OrderedListItem { number, .. } => Some(*number),
                _ => None,
            });
            if let Some(start) = first {
                let all_ones = run.len() >= 2
                    && run
                        .iter()
                        .all(|&i| matches!(self.blocks[i], RichBlock::OrderedListItem { number: 1, .. }));
                let info = OrderedRunInfo { start, all_ones };
                for i in run {
                    meta.insert(self.blocks[i].id(), info);
                }
            }
        }
        meta
    }

    /// 结构变更后重排每段有序列表的编号：
    /// - 保留每段原本的起始号（新冒出来的子列表默认从 1 开始）；
    /// - 若原段是“全写 `1.`”风格则维持全 `1.` 不破坏原文风格；
    /// - 其余常规递增列表按位置连续重排（仅改写编号实际发生变化的项，未触碰的列表保持原文无损）。
    pub(super) fn restore_ordered_runs(&mut self, meta: &HashMap<u64, OrderedRunInfo>) {
        for run in self.ordered_runs() {
            let start = run
                .iter()
                .filter_map(|&i| meta.get(&self.blocks[i].id()).map(|m| m.start))
                .min()
                .unwrap_or(1);
            let all_ones = start == 1
                && run
                    .iter()
                    .filter_map(|&i| meta.get(&self.blocks[i].id()))
                    .any(|m| m.all_ones);
            for (pos, &idx) in run.iter().enumerate() {
                let want = if all_ones {
                    1
                } else {
                    start.saturating_add(pos as u32)
                };
                if let RichBlock::OrderedListItem { number, .. } = &mut self.blocks[idx]
                    && *number != want
                {
                    *number = want;
                }
            }
        }
    }

    pub fn move_block_up(&mut self, index: usize) -> Option<usize> {
        if index == 0 || index >= self.blocks.len() {
            return None;
        }
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        self.blocks.swap(index - 1, index);
        self.relevel_moved(index - 1..index, &mut meta);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        Some(index - 1)
    }

    pub fn move_block_down(&mut self, index: usize) -> Option<usize> {
        if index + 1 >= self.blocks.len() {
            return None;
        }
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        self.blocks.swap(index, index + 1);
        self.relevel_moved(index + 1..index + 2, &mut meta);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        Some(index + 1)
    }

    pub fn indent_list_item(&mut self, index: usize, delta: i8) -> bool {
        self.indent_list_items(index, index, delta)
    }

    /// 第 `index` 块最多能缩进到第几层：上面紧挨着的是同作用域列表项（或列表项里的续行段落）时，
    /// 最多比那一项深一层；上面不是同作用域列表就不能缩进
    fn max_list_indent(&self, index: usize) -> Option<u8> {
        let prev = index.checked_sub(1)?;
        let scope = self.nest_of(index);
        self.item_level_in_scope(prev, scope).map(|l| (l + 1).min(5))
    }

    /// Tab / Shift+Tab：把 `first..=last` 里的列表项及列表子内容段落缩进或取消缩进一层（一次撤销）。
    /// 列表项的子项和续行段落跟着一起挪；缩进最多比上一项深一层；有序列表缩进后重新编号
    /// （新冒出来的子列表从 1 开始，原来那段接着往下数）。
    pub fn indent_list_items(&mut self, first: usize, last: usize, delta: i8) -> bool {
        let mut meta = self.ordered_run_meta();
        let mut changed = false;
        let mut i = first;
        while i <= last && i < self.blocks.len() {
            if let Some(cur) = self.blocks[i].list_indent() {
                let span = self.drag_span(i);
                let scope = self.nest_of(i).to_vec();
                let next = if delta > 0 {
                    self.max_list_indent(i)
                        .map_or(cur, |max| cur.saturating_add(delta as u8).min(max).max(cur))
                } else {
                    cur.saturating_sub(delta.unsigned_abs())
                };
                if next != cur {
                    if !changed {
                        self.push_undo();
                        changed = true;
                    }
                    self.shift_span_levels(span.clone(), cur, next, &scope, &mut meta);
                }
                i = span.end.max(i + 1);
            } else if let Some(new_path) = self.try_indent_paragraph_inner(i, delta) {
                if !changed {
                    self.push_undo();
                    changed = true;
                }
                let id = self.blocks[i].id();
                if new_path.is_empty() {
                    self.nest.remove(&id);
                } else {
                    self.nest.insert(id, new_path);
                }
                i += 1;
            } else {
                i += 1;
            }
        }
        if changed {
            self.restore_ordered_runs(&meta);
            self.dirty = true;
        }
        changed
    }

    /// 将粘贴落点块号映射为合法可编辑叶子（避免落到 Table/ThematicBreak/Toc/Mermaid 的无效 Block 地址）。
    fn valid_end_leaf_for_block(&self, block_idx: usize) -> (LeafAddr, usize) {
        let leaves = self.ordered_leaves();
        if let Some((_, addr)) = leaves.iter().rev().find(|(_, a)| a.block_index() == block_idx) {
            let len = self.leaf_rendered_text(*addr).len();
            return (*addr, len);
        }
        if let Some((_, addr)) = leaves
            .iter()
            .find(|(_, a)| a.block_index() > block_idx)
            .or_else(|| leaves.iter().rev().find(|(_, a)| a.block_index() < block_idx))
        {
            let len = self.leaf_rendered_text(*addr).len();
            return (*addr, len);
        }
        let addr = LeafAddr::Block(block_idx.min(self.blocks.len().saturating_sub(1)));
        let len = self.leaf_rendered_text(addr).len();
        (addr, len)
    }

    /// 粘贴多行 Markdown：解析为结构化块并优雅拼接到当前光标所在位置，保留所有富文本样式与容器嵌套。
    pub fn paste_markdown_blocks(
        &mut self,
        idx: usize,
        sel: Range<usize>,
        markdown: &str,
    ) -> (LeafAddr, usize) {
        let parsed = RichDoc::from_markdown(markdown, None);
        if parsed.blocks.is_empty() {
            return (LeafAddr::Block(idx), sel.start);
        }
        self.push_undo();
        let parsed_nest = parsed.nest;
        let Some(cur_rt) = self.blocks.get_mut(idx).and_then(RichBlock::rich_text_mut) else {
            let mut last = idx;
            for blk in parsed.blocks {
                let bid = blk.id();
                if let Some(path) = parsed_nest.get(&bid) {
                    self.nest.insert(bid, path.clone());
                }
                last += 1;
                self.blocks.insert(last, blk);
            }
            self.dirty = true;
            self.refresh_defs();
            return self.valid_end_leaf_for_block(last);
        };
        let split_at = cur_rt.delete_range(sel);
        let (left_rt, right_rt) = cur_rt.split_at(split_at);
        let left_empty = left_rt.is_empty();
        let right_empty = right_rt.is_empty();

        let mut incoming = parsed.blocks;
        let last_idx: usize;
        let mut explicit_result: Option<(LeafAddr, usize)> = None;

        if left_empty && right_empty {
            // 当前块为空：直接用粘贴块替换当前块，并继承嵌套容器信息
            let count = incoming.len();
            for blk in &incoming {
                if let Some(path) = parsed_nest.get(&blk.id()) {
                    self.nest.insert(blk.id(), path.clone());
                }
            }
            self.blocks.splice(idx..=idx, incoming);
            last_idx = idx + count - 1;
        } else {
            if let Some(rt) = self.blocks[idx].rich_text_mut() {
                *rt = left_rt;
            }
            // 若首粘贴块是顶层普通段落，合并到 left_rt 末尾，避免多出空行
            let mut insert_pos = idx + 1;
            let first_is_plain_para = incoming.first().is_some_and(|b| {
                matches!(b, RichBlock::Paragraph { .. }) && !parsed_nest.contains_key(&b.id())
            });
            if first_is_plain_para
                && let RichBlock::Paragraph { content, .. } = incoming.remove(0)
                && let Some(rt) = self.blocks[idx].rich_text_mut()
            {
                rt.append(content);
            }
            for blk in incoming {
                let bid = blk.id();
                if let Some(path) = parsed_nest.get(&bid) {
                    self.nest.insert(bid, path.clone());
                }
                self.blocks.insert(insert_pos, blk);
                insert_pos += 1;
            }
            last_idx = insert_pos - 1;
            if !right_empty {
                if let Some(last_rt) = self.blocks[last_idx].rich_text_mut() {
                    let caret = last_rt.rendered_len();
                    last_rt.append(right_rt);
                    explicit_result = Some((LeafAddr::Block(last_idx), caret));
                } else {
                    let tail_id = self.alloc_id();
                    self.blocks.insert(
                        last_idx + 1,
                        RichBlock::Paragraph {
                            id: tail_id,
                            content: right_rt,
                        },
                    );
                    explicit_result = Some((LeafAddr::Block(last_idx + 1), 0));
                }
            }
        }
        self.dirty = true;
        self.refresh_defs();
        explicit_result.unwrap_or_else(|| self.valid_end_leaf_for_block(last_idx))
    }

    pub fn set_task_checked(&mut self, index: usize, value: bool) {
        if let Some(RichBlock::TaskListItem { checked, .. }) = self.blocks.get(index)
            && *checked != value
        {
            self.push_undo();
            if let Some(RichBlock::TaskListItem { checked, .. }) = self.blocks.get_mut(index) {
                *checked = value;
            }
            self.dirty = true;
        }
    }

}
