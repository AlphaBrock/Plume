//! 块级插入、类型转换、列表缩进/切换、块移动/复制/删除与多行 Markdown 粘贴。

use super::*;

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
        if let Some(RichBlock::Paragraph { id: old_id, content }) = self.blocks.get(index) {
            if content.is_empty() {
                let old_id = *old_id;
                let new_id = block.id();
                if let Some(path) = self.nest.remove(&old_id) {
                    self.nest.insert(new_id, path);
                }
                self.blocks[index] = block;
                return index;
            }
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

    /// 查找文档中所有引用 `[^label]` 的叶子位置（用于从脚注定义一键跳回正文引用处）。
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
            if let RichBlock::FootnoteDef { label, .. } = b {
                if let Ok(n) = label.parse::<usize>() {
                    max_n = max_n.max(n);
                }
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

    /// 回车拆块：
    /// - H1–H6 标题在最左侧（`left_rt` 为空）按回车时，原行变为不带标题样式的普通空段落，
    ///   标题样式与内容整体下移到新行，光标落在新行（标题行）开头。
    /// - 其余块按常规拆分：左侧留在当前块，右侧写入新块并继承容器嵌套。
    pub fn split_block_on_enter(
        &mut self,
        idx: usize,
        left_rt: RichText,
        right_rt: RichText,
    ) -> usize {
        self.push_undo();
        if let RichBlock::Heading { id, level, .. } = self.blocks[idx] {
            if left_rt.is_empty() {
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
        }
        // 单段引用回车：变成引用里的两段（原来这块改成引用里的段落，新段落继承同样的容器）
        if let RichBlock::Blockquote { id, .. } = self.blocks[idx] {
            self.blocks[idx] = RichBlock::Paragraph {
                id,
                content: RichText::default(),
            };
            self.nest.entry(id).or_default().push(Ctn::Quote);
        }
        if let Some(rt) = self.blocks[idx].rich_text_mut() {
            *rt = left_rt;
        }
        let next_id = self.alloc_id();
        let next_block = match &self.blocks[idx] {
            RichBlock::BulletListItem { indent, .. } => RichBlock::BulletListItem {
                id: next_id,
                indent: *indent,
                content: right_rt,
            },
            RichBlock::OrderedListItem { indent, number, .. } => RichBlock::OrderedListItem {
                id: next_id,
                indent: *indent,
                number: number + 1,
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
        let next_idx = idx + 1;
        self.blocks.insert(next_idx, next_block);
        self.inherit_nest(idx, next_idx);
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
        let escaped = html_attr_escape(src.trim());
        let html = format!("<video src=\"{escaped}\" controls></video>");
        self.insert_block_at_or_after(index, RichBlock::HtmlBlock { id, html })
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

    pub fn set_heading_level(&mut self, index: usize, level: u8) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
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

    pub fn toggle_blockquote(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.blocks[index] = match block {
            RichBlock::Blockquote { content, .. } | RichBlock::Alert { content, .. } => {
                RichBlock::Paragraph { id, content }
            }
            other => RichBlock::Blockquote {
                id,
                content: other.rich_text().cloned().unwrap_or_default(),
            },
        };
        self.dirty = true;
    }

    pub fn toggle_bullet_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.blocks[index] = match block {
            RichBlock::BulletListItem { content, .. } => RichBlock::Paragraph { id, content },
            other => RichBlock::BulletListItem {
                id,
                indent: 0,
                content: other.rich_text().cloned().unwrap_or_default(),
            },
        };
        self.dirty = true;
    }

    pub fn toggle_ordered_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let id = block.id();
        let next_num = if index > 0 {
            match self.blocks.get(index - 1) {
                Some(RichBlock::OrderedListItem { number, .. }) => number + 1,
                _ => 1,
            }
        } else {
            1
        };
        self.push_undo();
        self.blocks[index] = match block {
            RichBlock::OrderedListItem { content, .. } => RichBlock::Paragraph { id, content },
            other => RichBlock::OrderedListItem {
                id,
                indent: 0,
                number: next_num,
                content: other.rich_text().cloned().unwrap_or_default(),
            },
        };
        self.dirty = true;
    }

    pub fn toggle_task_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        self.blocks[index] = match block {
            RichBlock::TaskListItem { content, .. } => RichBlock::Paragraph { id, content },
            other => RichBlock::TaskListItem {
                id,
                indent: 0,
                checked: false,
                content: other.rich_text().cloned().unwrap_or_default(),
            },
        };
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
            let id = self.alloc_id();
            self.blocks[0] = RichBlock::Paragraph {
                id,
                content: RichText::default(),
            };
            self.dirty = true;
            self.refresh_defs();
            return 0;
        }
        self.blocks.remove(index);
        self.dirty = true;
        self.refresh_defs();
        index.min(self.blocks.len().saturating_sub(1))
    }

    /// 拖动块手柄时一起搬走的块：列表项带上紧跟其后属于它的内容（缩进更深的子项、
    /// 缩进在它下面的段落/代码块/图片等），其他块就是它自己
    pub fn drag_span(&self, index: usize) -> std::ops::Range<usize> {
        let Some(level) = self.blocks.get(index).map(RichBlock::list_indent) else {
            return index..index;
        };
        let mut end = index + 1;
        if let Some(level) = level {
            let belongs = |b: &RichBlock| match b.list_indent() {
                Some(l) => l > level,
                None => self
                    .nest
                    .get(&b.id())
                    .is_some_and(|n| n.iter().any(|c| matches!(c, Ctn::Item(l) if *l >= level))),
            };
            while self.blocks.get(end).is_some_and(belongs) {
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
        let mut starts = self.ordered_run_starts();
        let count = range.len();
        let start = super::table_and_query::move_span(&mut self.blocks, range, to);
        self.relevel_moved(start..start + count, &mut starts);
        self.restore_ordered_starts(&starts);
        self.dirty = true;
        self.refresh_defs();
        Some(start)
    }

    /// 第 `k` 块所在的列表层级：列表项是自己的缩进，列表项里的续行段落/代码块是所属那项的层级
    fn item_level(&self, k: usize) -> Option<u8> {
        let b = self.blocks.get(k)?;
        b.list_indent().or_else(|| {
            self.nest_of(k)
                .iter()
                .filter_map(|c| match c {
                    Ctn::Item(l) => Some(*l),
                    Ctn::Quote => None,
                })
                .max()
        })
    }

    /// 从第 `from` 块往上找同一串列表里第 `level` 层的列表项（碰到更浅的项或列表外的块就停）
    fn list_item_at_level_above(&self, from: usize, level: u8) -> Option<usize> {
        for k in (0..=from.min(self.blocks.len().checked_sub(1)?)).rev() {
            match self.blocks[k].list_indent() {
                Some(l) if l == level => return Some(k),
                Some(l) if l < level => return None,
                Some(_) => {}
                None => {
                    if self.item_level(k)? < level {
                        return None;
                    }
                }
            }
        }
        None
    }

    /// 列表项落在 `prev` 和 `next` 两块之间时该在第几层，以及该学哪一项的列表类型：
    /// 下面紧跟的是列表项就当它的同级（最多比上面深一层），否则当上面那项的同级；
    /// 上面不是列表就回到最外层
    fn drop_level(&self, prev: Option<usize>, next: Option<usize>) -> (u8, Option<usize>) {
        let pl = prev.and_then(|k| self.item_level(k));
        let next_item = next.filter(|&k| self.blocks.get(k).is_some_and(RichBlock::is_list_item));
        let nl = next_item.and_then(|k| self.blocks[k].list_indent());
        match (prev, pl, nl) {
            (Some(p), Some(pl), Some(nl)) => {
                let level = nl.min(pl + 1);
                let like = if level == nl { next_item } else { self.list_item_at_level_above(p, level) };
                (level, like)
            }
            (Some(p), Some(pl), None) => (pl, self.list_item_at_level_above(p, pl)),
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

    /// 把 `span` 这组块整体从第 `cur` 层挪到第 `next` 层：列表项改缩进，续行段落等改容器里的层级。
    /// 挪了的有序项不再算原来那段的：编号由它们落进的那段决定
    fn shift_span_levels(&mut self, span: std::ops::Range<usize>, cur: u8, next: u8, starts: &mut HashMap<u64, u32>) {
        let d = i16::from(next) - i16::from(cur);
        let shift = |l: u8| (i16::from(l) + d).clamp(0, 5) as u8;
        for k in span {
            let id = self.blocks[k].id();
            starts.remove(&id);
            if d == 0 {
                continue;
            }
            match &mut self.blocks[k] {
                RichBlock::BulletListItem { indent, .. }
                | RichBlock::OrderedListItem { indent, .. }
                | RichBlock::TaskListItem { indent, .. } => *indent = shift(*indent),
                _ => {
                    if let Some(nest) = self.nest.get_mut(&id) {
                        for c in nest.iter_mut() {
                            if let Ctn::Item(l) = c {
                                if *l >= cur {
                                    *l = shift(*l);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// 搬到新位置的一组块：领头的是列表项就按新邻居定层级和列表类型（子项跟着一起挪层），
    /// 编号交给落进的那段列表重新数
    fn relevel_moved(&mut self, span: std::ops::Range<usize>, starts: &mut HashMap<u64, u32>) {
        let Some(cur) = self.blocks.get(span.start).and_then(RichBlock::list_indent) else {
            for k in span {
                starts.remove(&self.blocks[k].id());
            }
            return;
        };
        let (level, like) = self.drop_level(span.start.checked_sub(1), Some(span.end));
        let first = span.start;
        self.shift_span_levels(span, cur, level, starts);
        if let Some(like) = like {
            self.adopt_list_kind(first, like, false);
        }
    }

    /// 拖动中预览用：一组块落在插入点 `to`（挪动前的下标）时，领头的列表项会挪几层
    pub fn drop_level_delta(&self, span: &std::ops::Range<usize>, to: usize) -> i16 {
        let Some(cur) = self.blocks.get(span.start).and_then(RichBlock::list_indent) else {
            return 0;
        };
        let (level, _) = self.drop_level(to.checked_sub(1), Some(to));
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
        let target = cur - 1;
        let like = index.checked_sub(1).and_then(|p| self.list_item_at_level_above(p, target));
        self.push_undo();
        let mut starts = self.ordered_run_starts();
        let span = self.drag_span(index);
        self.shift_span_levels(span, cur, target, &mut starts);
        if let Some(like) = like {
            self.adopt_list_kind(index, like, true);
        }
        self.restore_ordered_starts(&starts);
        self.dirty = true;
        true
    }

    /// 有序列表一段段地找出来：每段是同一缩进、中间只隔着更深内容的那些有序项（下标）
    fn ordered_runs(&self) -> Vec<Vec<usize>> {
        let mut done = Vec::new();
        let mut open: Vec<(u8, Vec<usize>)> = Vec::new();
        let mut close_deeper = |open: &mut Vec<(u8, Vec<usize>)>, keep: Option<u8>, inclusive: bool| {
            while let Some((l, _)) = open.last() {
                let close = match keep {
                    None => true,
                    Some(k) if inclusive => *l >= k,
                    Some(k) => *l > k,
                };
                if !close {
                    break;
                }
                done.push(open.pop().map(|(_, r)| r).unwrap_or_default());
            }
        };
        for (i, b) in self.blocks.iter().enumerate() {
            match b {
                RichBlock::OrderedListItem { indent, .. } => {
                    close_deeper(&mut open, Some(*indent), false);
                    match open.last_mut() {
                        Some((l, run)) if l == indent => run.push(i),
                        _ => open.push((*indent, vec![i])),
                    }
                }
                RichBlock::BulletListItem { indent, .. } | RichBlock::TaskListItem { indent, .. } => {
                    close_deeper(&mut open, Some(*indent), true);
                }
                _ => {
                    let level = self.nest.get(&b.id()).and_then(|n| {
                        n.iter()
                            .filter_map(|c| match c {
                                Ctn::Item(l) => Some(*l),
                                Ctn::Quote => None,
                            })
                            .max()
                    });
                    close_deeper(&mut open, level, false);
                }
            }
        }
        close_deeper(&mut open, None, false);
        done
    }

    /// 挪块前记下每个有序项所在那段列表的起始编号
    fn ordered_run_starts(&self) -> HashMap<u64, u32> {
        let mut starts = HashMap::new();
        for run in self.ordered_runs() {
            let first = run.first().and_then(|&i| match &self.blocks[i] {
                RichBlock::OrderedListItem { number, .. } => Some(*number),
                _ => None,
            });
            if let Some(first) = first {
                for i in run {
                    starts.insert(self.blocks[i].id(), first);
                }
            }
        }
        starts
    }

    /// 挪块后每段有序列表的第一项用挪动前的起始编号（显示时按第一项往下数），
    /// 把第 1 项挪走后不会变成从 2 开始
    fn restore_ordered_starts(&mut self, starts: &HashMap<u64, u32>) {
        for run in self.ordered_runs() {
            // 整段都是新冒出来的（缩进出一层新的子列表）：从 1 开始
            let start = run.iter().filter_map(|&i| starts.get(&self.blocks[i].id())).min().copied().unwrap_or(1);
            if let Some(&first) = run.first() {
                if let RichBlock::OrderedListItem { number, .. } = &mut self.blocks[first] {
                    *number = start;
                }
            }
        }
    }

    pub fn move_block_up(&mut self, index: usize) -> Option<usize> {
        if index == 0 || index >= self.blocks.len() {
            return None;
        }
        self.push_undo();
        let mut starts = self.ordered_run_starts();
        self.blocks.swap(index - 1, index);
        self.relevel_moved(index - 1..index, &mut starts);
        self.restore_ordered_starts(&starts);
        self.dirty = true;
        Some(index - 1)
    }

    pub fn move_block_down(&mut self, index: usize) -> Option<usize> {
        if index + 1 >= self.blocks.len() {
            return None;
        }
        self.push_undo();
        let mut starts = self.ordered_run_starts();
        self.blocks.swap(index, index + 1);
        self.relevel_moved(index + 1..index + 2, &mut starts);
        self.restore_ordered_starts(&starts);
        self.dirty = true;
        Some(index + 1)
    }

    pub fn indent_list_item(&mut self, index: usize, delta: i8) -> bool {
        self.indent_list_items(index, index, delta)
    }

    /// 第 `index` 块最多能缩进到第几层：上面紧挨着的是列表项（或列表项里的续行段落）时，
    /// 最多比那一项深一层；上面不是列表就不能缩进
    fn max_list_indent(&self, index: usize) -> Option<u8> {
        let prev = index.checked_sub(1)?;
        match self.blocks.get(prev)?.list_indent() {
            Some(l) => Some((l + 1).min(5)),
            None => {
                let level = self.nest_of(prev).iter().filter_map(|c| match c {
                    Ctn::Item(l) => Some(*l),
                    Ctn::Quote => None,
                });
                level.max().map(|l| (l + 1).min(5))
            }
        }
    }

    /// Tab / Shift+Tab：把 `first..=last` 里的列表项缩进或取消缩进一层（一次撤销）。
    /// 子项和续行段落跟着一起挪；缩进最多比上一项深一层；有序列表缩进后重新编号
    /// （新冒出来的子列表从 1 开始，原来那段接着往下数）。
    pub fn indent_list_items(&mut self, first: usize, last: usize, delta: i8) -> bool {
        let mut starts = self.ordered_run_starts();
        let mut changed = false;
        let mut i = first;
        while i <= last && i < self.blocks.len() {
            let Some(cur) = self.blocks[i].list_indent() else {
                i += 1;
                continue;
            };
            let span = self.drag_span(i);
            let next = if delta > 0 {
                self.max_list_indent(i).map_or(cur, |max| cur.saturating_add(delta as u8).min(max).max(cur))
            } else {
                cur.saturating_sub(delta.unsigned_abs())
            };
            if next != cur {
                if !changed {
                    self.push_undo();
                    changed = true;
                }
                self.shift_span_levels(span.clone(), cur, next, &mut starts);
            }
            i = span.end.max(i + 1);
        }
        if changed {
            self.restore_ordered_starts(&starts);
            self.dirty = true;
        }
        changed
    }

    /// 粘贴多行 Markdown：解析为结构化块并优雅拼接到当前光标所在位置，保留所有富文本样式。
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
        let Some(cur_rt) = self.blocks.get_mut(idx).and_then(RichBlock::rich_text_mut) else {
            let mut last = idx;
            for blk in parsed.blocks {
                last += 1;
                self.blocks.insert(last, blk);
            }
            self.dirty = true;
            let len = self.leaf_rendered_text(LeafAddr::Block(last)).len();
            return (LeafAddr::Block(last), len);
        };
        let split_at = cur_rt.delete_range(sel);
        let (left_rt, right_rt) = cur_rt.split_at(split_at);
        let left_empty = left_rt.is_empty();
        let right_empty = right_rt.is_empty();

        let mut incoming = parsed.blocks;
        let last_idx: usize;
        let final_caret: usize;

        if left_empty && right_empty {
            // 当前块为空：直接用粘贴块替换当前块
            let count = incoming.len();
            self.blocks.splice(idx..=idx, incoming);
            last_idx = idx + count - 1;
            final_caret = self.leaf_rendered_text(LeafAddr::Block(last_idx)).len();
        } else {
            if let Some(rt) = self.blocks[idx].rich_text_mut() {
                *rt = left_rt;
            }
            // 若首粘贴块是普通段落，合并到 left_rt 末尾，避免多出空行
            let mut insert_pos = idx + 1;
            if let Some(RichBlock::Paragraph { .. }) = incoming.first() {
                if let RichBlock::Paragraph { content, .. } = incoming.remove(0) {
                    if let Some(rt) = self.blocks[idx].rich_text_mut() {
                        rt.append(content);
                    }
                }
            }
            for blk in incoming {
                self.blocks.insert(insert_pos, blk);
                insert_pos += 1;
            }
            last_idx = insert_pos - 1;
            if !right_empty {
                if let Some(last_rt) = self.blocks[last_idx].rich_text_mut() {
                    final_caret = last_rt.rendered_len();
                    last_rt.append(right_rt);
                } else {
                    let tail_id = self.alloc_id();
                    self.blocks.insert(
                        last_idx + 1,
                        RichBlock::Paragraph {
                            id: tail_id,
                            content: right_rt,
                        },
                    );
                    self.dirty = true;
                    return (LeafAddr::Block(last_idx + 1), 0);
                }
            } else {
                final_caret = self.leaf_rendered_text(LeafAddr::Block(last_idx)).len();
            }
        }
        self.dirty = true;
        self.refresh_defs();
        (LeafAddr::Block(last_idx), final_caret)
    }

    pub fn set_task_checked(&mut self, index: usize, value: bool) {
        if let Some(RichBlock::TaskListItem { checked, .. }) = self.blocks.get(index) {
            if *checked != value {
                self.push_undo();
                if let Some(RichBlock::TaskListItem { checked, .. }) = self.blocks.get_mut(index) {
                    *checked = value;
                }
                self.dirty = true;
            }
        }
    }

}
