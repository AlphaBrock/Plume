//! 叶子定位、单叶子替换与输入合并、跨块选区/删除/格式化与段落块级快捷触发。

use std::ops::Range;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{
    DocPos, HARD_BREAK, InlineFormat, RichDoc, TYPING_GROUP_PAUSE, TypingGroup,
};
use crate::markdown::richtext::block::{
    LeafAddr, RichBlock, encode_block_leaf_key, encode_table_cell_key,
};
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::text_util::{clamp_str_boundary, parallel_map};
use crate::markdown::style::AlertKind;

impl RichDoc {
    /// 列出所有可编辑叶子的 `(leaf_key, LeafAddr)`，按视觉阅读顺序排列。
    pub fn ordered_leaves(&self) -> Vec<(u64, LeafAddr)> {
        let mut out = Vec::new();
        for (idx, block) in self.blocks.iter().enumerate() {
            match block {
                RichBlock::ThematicBreak { .. } | RichBlock::Toc { .. } => {}
                RichBlock::CodeBlock { .. } if block.is_card_block() => {}
                RichBlock::Table {
                    id, headers, rows, ..
                } => {
                    for col in 0..headers.len() {
                        out.push((
                            encode_table_cell_key(*id, None, col),
                            LeafAddr::TableCell {
                                block: idx,
                                row: None,
                                col,
                            },
                        ));
                    }
                    for (r_idx, row) in rows.iter().enumerate() {
                        for col in 0..row.len() {
                            out.push((
                                encode_table_cell_key(*id, Some(r_idx), col),
                                LeafAddr::TableCell {
                                    block: idx,
                                    row: Some(r_idx),
                                    col,
                                },
                            ));
                        }
                    }
                }
                _ => {
                    out.push((encode_block_leaf_key(block.id()), LeafAddr::Block(idx)));
                }
            }
        }
        out
    }

    pub fn locate_leaf(&self, key: u64) -> Option<LeafAddr> {
        self.ordered_leaves()
            .into_iter()
            .find(|(k, _)| *k == key)
            .map(|(_, addr)| addr)
    }

    pub fn leaf_key_for(&self, addr: LeafAddr) -> Option<u64> {
        match addr {
            LeafAddr::Block(idx) => self.blocks.get(idx).map(|b| encode_block_leaf_key(b.id())),
            LeafAddr::TableCell { block, row, col } => self
                .blocks
                .get(block)
                .map(|b| encode_table_cell_key(b.id(), row, col)),
        }
    }

    /// 读取指定叶子的渲染态 UTF-8 文本（与 `LeafGeometry` 偏移严格一致）。
    fn leaf_rendered_len(&self, addr: LeafAddr) -> usize {
        let raw = match addr {
            LeafAddr::Block(idx) => self.blocks.get(idx).and_then(RichBlock::raw_text),
            LeafAddr::TableCell { .. } => None,
        };
        raw.map_or_else(|| self.leaf_rich_text(addr).map_or(0, RichText::rendered_len), |raw| raw.len())
    }

    pub fn leaf_rendered_text(&self, addr: LeafAddr) -> String {
        match addr {
            LeafAddr::Block(idx) => match self.blocks.get(idx) {
                Some(b) if b.raw_text().is_some() => b.raw_text().cloned().unwrap_or_default(),
                Some(b) => b.rich_text().map(RichText::rendered_text).unwrap_or_default(),
                None => String::new(),
            },
            LeafAddr::TableCell { block, row, col } => match self.blocks.get(block) {
                Some(RichBlock::Table { headers, rows, .. }) => match row {
                    None => headers.get(col).map(RichText::rendered_text).unwrap_or_default(),
                    Some(r) => rows
                        .get(r)
                        .and_then(|line| line.get(col))
                        .map(RichText::rendered_text)
                        .unwrap_or_default(),
                },
                _ => String::new(),
            },
        }
    }

    pub fn leaf_rich_text(&self, addr: LeafAddr) -> Option<&RichText> {
        match addr {
            LeafAddr::Block(idx) => self.blocks.get(idx)?.rich_text(),
            LeafAddr::TableCell { block, row, col } => match self.blocks.get(block)? {
                RichBlock::Table { headers, rows, .. } => match row {
                    None => headers.get(col),
                    Some(r) => rows.get(r)?.get(col),
                },
                _ => None,
            },
        }
    }

    pub fn leaf_rich_text_mut(&mut self, addr: LeafAddr) -> Option<&mut RichText> {
        match addr {
            LeafAddr::Block(idx) => self.blocks.get_mut(idx)?.rich_text_mut(),
            LeafAddr::TableCell { block, row, col } => match self.blocks.get_mut(block)? {
                RichBlock::Table { headers, rows, .. } => match row {
                    None => headers.get_mut(col),
                    Some(r) => rows.get_mut(r)?.get_mut(col),
                },
                _ => None,
            },
        }
    }

    /// 在指定叶子中替换字节区间并插入文本，自动触发块级/行内快捷语法。
    /// 返回 `(新偏移, 是否发生了块结构变更)`。
    pub fn replace_in_leaf(
        &mut self,
        addr: LeafAddr,
        range: Range<usize>,
        inserted: &str,
    ) -> (usize, bool) {
        self.push_undo();
        self.replace_in_leaf_inner(addr, range, inserted, true)
    }

    /// 键盘输入和删除：连续的输入合并成一步撤销。停顿超过 1.5 秒、换了位置或叶子、
    /// 输入和删除交替、或在字母数字后开始输入空白/标点时，另起一步（大致按词撤销）。
    /// `force_continue` 用于输入法上屏：组合开始时已经记过撤销，上屏不再另记。
    pub fn type_in_leaf(
        &mut self,
        addr: LeafAddr,
        range: Range<usize>,
        inserted: &str,
        shortcuts: bool,
        force_continue: bool,
    ) -> (usize, bool) {
        let now = std::time::Instant::now();
        let deleting = inserted.is_empty();
        let first = inserted.chars().next();
        let continues = force_continue
            || self.typing.is_some_and(|g| {
                let word_break = !deleting
                    && g.last_char.is_some_and(char::is_alphanumeric)
                    && first.is_some_and(|c| !c.is_alphanumeric());
                g.leaf == addr
                    && g.deleting == deleting
                    && (range.start == g.caret || range.end == g.caret)
                    && now.duration_since(g.at) < TYPING_GROUP_PAUSE
                    && !word_break
                    && !inserted.contains(['\n', HARD_BREAK])
            });
        let prev_last_char = self.typing.and_then(|g| g.last_char);
        if continues {
            self.redo_stack.clear();
        } else {
            self.push_undo();
        }
        let pushes = self.undo_pushes;
        let (caret, transformed) = self.replace_in_leaf_inner(addr, range, inserted, shortcuts);
        // 触发了快捷语法转换（转换前另记了一步）就结束分组，否则记下这次输入，下次接着合并
        let converted = transformed || self.undo_pushes != pushes;
        self.typing = (!converted).then(|| TypingGroup {
            leaf: addr,
            deleting,
            caret,
            last_char: inserted.chars().last().or(prev_last_char),
            at: now,
        });
        (caret, transformed)
    }

    /// 删掉末尾的空行，连同硬换行的反斜杠一起删，否则正文末尾会留下一个 `\`。
    pub fn remove_trailing_empty_line(&mut self, addr: LeafAddr) {
        if !self.leaf_rich_text(addr).is_some_and(|rt| rt.rendered_text().ends_with('\n')) {
            return;
        }
        self.push_undo();
        self.dirty = true;
        self.bump_revision();
        if let Some(rt) = self.leaf_rich_text_mut(addr) {
            rt.remove_trailing_break();
        }
    }

    /// 改文字但不记撤销、不做快捷语法转换（输入法组合过程中的拼音）。
    pub fn replace_in_leaf_silent(&mut self, addr: LeafAddr, range: Range<usize>, inserted: &str) -> usize {
        self.redo_stack.clear();
        let (caret, _) = self.replace_in_leaf_inner(addr, range, inserted, false);
        if let Some(g) = &mut self.typing {
            g.caret = caret;
            g.at = std::time::Instant::now();
        }
        caret
    }

    fn replace_in_leaf_inner(
        &mut self,
        addr: LeafAddr,
        range: Range<usize>,
        inserted: &str,
        shortcuts: bool,
    ) -> (usize, bool) {
        self.dirty = true;
        self.bump_revision();
        match addr {
            LeafAddr::Block(idx) => match self.blocks.get_mut(idx) {
                Some(RichBlock::CodeBlock { code, .. }) => {
                    let s = clamp_str_boundary(code, range.start.min(range.end));
                    let e = clamp_str_boundary(code, range.start.max(range.end));
                    code.replace_range(s..e, inserted);
                    return (s + inserted.len(), false);
                }
                Some(
                    RichBlock::Frontmatter { .. }
                    | RichBlock::MathBlock { .. }
                    | RichBlock::HtmlBlock { .. }
                    | RichBlock::Definition { .. },
                ) => {
                    let is_def = matches!(self.blocks[idx], RichBlock::Definition { .. });
                    let Some(raw_mut) = self.blocks[idx].raw_text_mut() else {
                        return (0, false);
                    };
                    let s = clamp_str_boundary(raw_mut, range.start.min(range.end));
                    let e = clamp_str_boundary(raw_mut, range.start.max(range.end));
                    raw_mut.replace_range(s..e, inserted);
                    if is_def {
                        self.refresh_defs();
                    }
                    return (s + inserted.len(), false);
                }
                _ => {}
            },
            LeafAddr::TableCell { .. } => {}
        }

        // 硬换行在表格单元格和标题里写 `<br>`，其余写反斜杠换行
        let single_line = matches!(addr, LeafAddr::TableCell { .. })
            || matches!(addr, LeafAddr::Block(i) if matches!(self.blocks.get(i), Some(RichBlock::Heading { .. })));
        let is_footnote_def = matches!(addr, LeafAddr::Block(i) if matches!(self.blocks.get(i), Some(RichBlock::FootnoteDef { .. })));
        let Some(rt) = self.leaf_rich_text_mut(addr) else {
            return (0, false);
        };
        let had_def_marker = is_footnote_def || rt.src().contains("]:");
        // 行内语法不用转换：源码就是 Markdown，敲完 `**粗**` 解析出来就是粗体
        let pos = rt.delete_range(range);
        let caret = rt.insert_with_breaks(pos, inserted, single_line);
        let has_def_marker = had_def_marker || rt.src().contains("]:");
        if has_def_marker {
            self.refresh_defs();
        }
        if !shortcuts {
            return (caret, false);
        }

        // 块级快捷触发（支持普通段落、列表续行子段落与无序列表内输入 `# ` / `- ` / `1. ` / `[]` / `[ ] ` / `- [ ] ` / `> `，
        // 以及引用里输入 `[!TIP] `）
        if let LeafAddr::Block(idx) = addr
            && matches!(
            self.blocks.get(idx),
            Some(RichBlock::Paragraph { .. } | RichBlock::BulletListItem { .. } | RichBlock::Blockquote { .. })
            )
        {
            let block_id = self.blocks[idx].id();
            let literal = self.blocks[idx].clone();
            let literal_nest = self.nest.get(&block_id).cloned();
            let mut meta = self.ordered_run_meta();
            if let Some(new_caret) = self.try_paragraph_block_shortcut(idx, caret, inserted) {
                let converted = std::mem::replace(&mut self.blocks[idx], literal);
                let converted_nest = match literal_nest {
                    Some(old) => self.nest.insert(block_id, old),
                    None => self.nest.remove(&block_id),
                };
                self.push_undo();
                self.blocks[idx] = converted;
                match converted_nest {
                    Some(new_path) => {
                        self.nest.insert(block_id, new_path);
                    }
                    None => {
                        self.nest.remove(&block_id);
                    }
                }
                if let RichBlock::OrderedListItem { number, .. } = &self.blocks[idx] {
                    // 保留用户显式输入的起始号（如 `5. `），若紧接在已有有序列表下方则并入重排
                    meta.insert(
                        block_id,
                        super::list_ops::OrderedRunInfo {
                            start: *number,
                            all_ones: false,
                        },
                    );
                    self.restore_ordered_runs(&meta);
                } else if self.blocks[idx].is_list_item() {
                    self.restore_ordered_runs(&meta);
                }
                return (new_caret, true);
            }
        }
        (caret, false)
    }

    // ---------- 跨块选区 ----------

    /// O(1) 计算叶子在文档中的阅读序键 `(block_idx, row_rank, col)`，同时校验叶子是否有效可编辑。
    fn leaf_order_key(&self, addr: LeafAddr) -> Option<(usize, usize, usize)> {
        let idx = addr.block_index();
        let block = self.blocks.get(idx)?;
        match addr {
            LeafAddr::Block(i) => match block {
                RichBlock::ThematicBreak { .. }
                | RichBlock::Toc { .. }
                | RichBlock::Table { .. } => None,
                RichBlock::CodeBlock { .. } if block.is_card_block() => None,
                _ => Some((i, 0, 0)),
            },
            LeafAddr::TableCell { block: i, row, col } => match block {
                RichBlock::Table { headers, rows, .. } => match row {
                    None if col < headers.len() => Some((i, 0, col)),
                    Some(r) if rows.get(r).is_some_and(|cells| col < cells.len()) => {
                        Some((i, r + 1, col))
                    }
                    _ => None,
                },
                _ => None,
            },
        }
    }

    /// 两个位置按文档顺序排好，返回 `(前, 后)`；位置失效时返回 `None`（O(1) 零分配）。
    pub fn order_positions(&self, a: DocPos, b: DocPos) -> Option<(DocPos, DocPos)> {
        let ka = self.leaf_order_key(a.leaf)?;
        let kb = self.leaf_order_key(b.leaf)?;
        Some(if (ka, a.offset) <= (kb, b.offset) { (a, b) } else { (b, a) })
    }

    /// 选区经过的每个叶子和其中选中的字节范围，按文档顺序。`start` 要在 `end` 之前。
    /// 只遍历 `[start.block, end.block]` 区间，避免在大文档中构造全量 `ordered_leaves()`。
    pub fn selection_spans(&self, start: DocPos, end: DocPos) -> Vec<(u64, LeafAddr, Range<usize>)> {
        let (Some(sk), Some(ek)) = (
            self.leaf_order_key(start.leaf),
            self.leaf_order_key(end.leaf),
        ) else {
            return Vec::new();
        };
        if sk > ek {
            return Vec::new();
        }
        let mut range_leaves = Vec::new();
        for idx in sk.0..=ek.0 {
            let Some(block) = self.blocks.get(idx) else {
                continue;
            };
            match block {
                RichBlock::ThematicBreak { .. } | RichBlock::Toc { .. } => {}
                RichBlock::CodeBlock { .. } if block.is_card_block() => {}
                RichBlock::Table {
                    id, headers, rows, ..
                } => {
                    for col in 0..headers.len() {
                        let k = (idx, 0, col);
                        if k >= sk && k <= ek {
                            range_leaves.push((
                                encode_table_cell_key(*id, None, col),
                                LeafAddr::TableCell { block: idx, row: None, col },
                            ));
                        }
                    }
                    for (r, cells) in rows.iter().enumerate() {
                        for col in 0..cells.len() {
                            let k = (idx, r + 1, col);
                            if k >= sk && k <= ek {
                                range_leaves.push((
                                    encode_table_cell_key(*id, Some(r), col),
                                    LeafAddr::TableCell { block: idx, row: Some(r), col },
                                ));
                            }
                        }
                    }
                }
                _ => {
                    let k = (idx, 0, 0);
                    if k >= sk && k <= ek {
                        range_leaves.push((encode_block_leaf_key(block.id()), LeafAddr::Block(idx)));
                    }
                }
            }
        }
        let last_ix = range_leaves.len().saturating_sub(1);
        // 没解析过的段落要解析了才知道有多长，全选大文档时分给几个线程
        let lens = parallel_map(range_leaves.iter().map(|(_, addr)| *addr).collect(), |addr| self.leaf_rendered_len(addr));
        range_leaves
            .into_iter()
            .zip(lens)
            .enumerate()
            .map(|(k, ((key, addr), len))| {
                let s = if k == 0 { start.offset.min(len) } else { 0 };
                let e = if k == last_ix { end.offset.min(len) } else { len };
                (key, addr, s..e.max(s))
            })
            .collect()
    }

    fn block_of(addr: LeafAddr) -> usize {
        addr.block_index()
    }

    /// 选区的 Markdown：首尾两块只取选中部分，中间的块（含分割线、Mermaid）整块，表格整张。
    pub fn selection_markdown(&self, start: DocPos, end: DocPos) -> String {
        let spans = self.selection_spans(start, end);
        let (Some(first), Some(last)) = (spans.first(), spans.last()) else {
            return String::new();
        };
        let (sb, eb) = (Self::block_of(first.1), Self::block_of(last.1));
        let mut ranges: Vec<Option<Range<usize>>> = vec![None; eb + 1 - sb];
        for (_, addr, range) in &spans {
            if let LeafAddr::Block(idx) = addr {
                ranges[idx - sb] = Some(range.clone());
            }
        }
        let mut parts: Vec<(bool, String)> = Vec::new();
        for idx in sb..=eb {
            let Some(block) = self.blocks.get(idx) else {
                continue;
            };
            let range = ranges[idx - sb].take();
            let mut piece = block.clone();
            match (&mut piece, range) {
                (RichBlock::CodeBlock { code, .. } | RichBlock::Frontmatter { yaml: code, .. } | RichBlock::MathBlock { tex: code, .. } | RichBlock::HtmlBlock { html: code, .. } | RichBlock::Definition { text: code, .. }, Some(r)) => {
                    let s = clamp_str_boundary(code, r.start);
                    let e = clamp_str_boundary(code, r.end);
                    *code = code[s..e].to_string();
                }
                (b, Some(r)) => {
                    if let Some(rt) = b.rich_text_mut() {
                        *rt = rt.slice(r);
                    }
                }
                _ => {}
            }
            parts.push((block.is_list_item(), piece.to_markdown()));
        }
        let mut out = String::new();
        for (k, (is_item, md)) in parts.iter().enumerate() {
            if k > 0 {
                out.push_str(if *is_item && parts[k - 1].0 { "\n" } else { "\n\n" });
            }
            out.push_str(md);
        }
        out
    }

    /// 删除跨块选区：首块留选区前的部分、尾块留选区后的部分，能合并时合成一块（保留首块的类型），
    /// 中间的块整块删掉。代码块、表格不和别的块合并，只删掉其中选中的文字。返回删除后的光标位置。
    pub fn delete_across(&mut self, start: DocPos, end: DocPos) -> DocPos {
        let spans = self.selection_spans(start, end);
        if spans.is_empty() || start == end {
            return start;
        }
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        self.dirty = true;
        let (sb, eb) = (Self::block_of(start.leaf), Self::block_of(end.leaf));
        // 表格里的单元格只清掉选中的文字
        for (_, addr, range) in &spans {
            if matches!(addr, LeafAddr::TableCell { .. })
                && let Some(rt) = self.leaf_rich_text_mut(*addr)
            {
                rt.delete_range(range.clone());
            }
        }
        if sb == eb {
            if let LeafAddr::Block(_) = start.leaf {
                // 同一块里（不会走到这里，单叶子选区由调用方处理），保险起见按区间删
                if let Some(rt) = self.leaf_rich_text_mut(start.leaf) {
                    rt.delete_range(start.offset..end.offset);
                }
            }
            return start;
        }

        // 尾块：去掉选中的开头部分
        let mut tail: Option<RichText> = None;
        if let LeafAddr::Block(_) = end.leaf {
            match &mut self.blocks[eb] {
                RichBlock::CodeBlock { code, .. } | RichBlock::Frontmatter { yaml: code, .. } | RichBlock::MathBlock { tex: code, .. } | RichBlock::HtmlBlock { html: code, .. } | RichBlock::Definition { text: code, .. } => {
                    let e = clamp_str_boundary(code, end.offset);
                    code.replace_range(..e, "");
                }
                block => {
                    if let Some(rt) = block.rich_text_mut() {
                        let rest = rt.split_at(end.offset).1;
                        *rt = rest.clone();
                        tail = Some(rest);
                    }
                }
            }
        }
        // 首块：去掉选中的结尾部分，能合并就把尾块剩下的接上
        let mut merged = false;
        if let LeafAddr::Block(_) = start.leaf {
            match &mut self.blocks[sb] {
                RichBlock::CodeBlock { code, .. } | RichBlock::Frontmatter { yaml: code, .. } | RichBlock::MathBlock { tex: code, .. } | RichBlock::HtmlBlock { html: code, .. } | RichBlock::Definition { text: code, .. } => {
                    let s = clamp_str_boundary(code, start.offset);
                    code.truncate(s);
                }
                block => {
                    if let Some(rt) = block.rich_text_mut() {
                        let mut left = rt.split_at(start.offset).0;
                        if let Some(rest) = tail.take() {
                            left.append(rest);
                            merged = true;
                        }
                        *rt = left;
                    }
                }
            }
        }
        let upper = if merged { eb + 1 } else { eb };
        if sb + 1 < upper {
            for removed in self.blocks.drain(sb + 1..upper) {
                let rid = removed.id();
                self.nest.remove(&rid);
                meta.remove(&rid);
            }
        }
        // 若删掉跨块选区后紧随其后的块成了无父列表项的孤儿续行，按外层作用域自动解除孤儿嵌套
        if let Some(next_idx) = (sb + 1 < self.blocks.len()).then_some(sb + 1) {
            let next_path = self.nest_of(next_idx).to_vec();
            if let Some(&Ctn::Item(orphan_level)) = next_path.last() {
                let scope = &next_path[..next_path.len() - 1];
                let covered = self
                    .item_level_in_scope(sb, scope)
                    .is_some_and(|l| l >= orphan_level);
                if !covered {
                    self.detach_orphaned_list_children_from(next_idx, orphan_level, scope, &mut meta);
                }
            }
        }
        self.restore_ordered_runs(&meta);
        self.refresh_defs();
        start
    }

    /// 给跨块选区统一设置行内样式：都已是这种样式就取消，否则全部加上。代码块、Frontmatter 不变。
    pub fn toggle_format_across(&mut self, start: DocPos, end: DocPos, format: InlineFormat) {
        let spans: Vec<(LeafAddr, Range<usize>)> = self
            .selection_spans(start, end)
            .into_iter()
            .filter(|(_, addr, range)| !range.is_empty() && self.leaf_rich_text(*addr).is_some())
            .map(|(_, addr, range)| (addr, range))
            .collect();
        if spans.is_empty() {
            return;
        }
        // 每一段都要重新解析，全选很长的文档时分给几个线程
        let texts = spans.iter().map(|(addr, range)| (self.leaf_rich_text(*addr), range)).collect();
        let all_on = parallel_map(texts, |(rt, range): (Option<&RichText>, &Range<usize>)| {
            rt.is_some_and(|rt| rt.has_format(range.clone(), format))
        })
        .into_iter()
        .all(|on| on);
        self.push_undo();
        self.dirty = true;
        let taken = spans
            .into_iter()
            .filter_map(|(addr, range)| Some((addr, range, std::mem::take(self.leaf_rich_text_mut(addr)?))))
            .collect();
        let changed = parallel_map(taken, |(addr, range, mut rt): (LeafAddr, Range<usize>, RichText)| {
            rt.set_format(range, format, !all_on);
            (addr, rt)
        });
        for (addr, rt) in changed {
            if let Some(place) = self.leaf_rich_text_mut(addr) {
                *place = rt;
            }
        }
    }

    /// `caret` 是刚输入完的光标位置（显示偏移）。只有光标正好停在前缀末尾才转换，
    /// 也就是用户刚把前缀敲完；段落里本来就以 `[x] ` 之类开头时，在别处打字不能把它改掉。
    /// `typed` 是这次输入的文字：整段正好是 `[]` / `【】` 时，只有这次输入以右括号结尾才转换
    /// （删掉后面的字剩下 `[]` 不算）。
    fn try_paragraph_block_shortcut(&mut self, idx: usize, caret: usize, typed: &str) -> Option<usize> {
        // 无序列表项内输入 `[]` / `[ ] ` / `[x] ` / `【】` 直接转为任务复选框（保留当前缩进层级）
        if let Some(RichBlock::BulletListItem {
            id,
            indent,
            content,
        }) = self.blocks.get(idx)
        {
            let plain = content.rendered_text();
            let id = *id;
            let indent = *indent;
            let task_match: Option<(usize, bool)> = if plain == "[]" && typed.ends_with(']') {
                Some((2, false))
            } else if plain == "【】" && typed.ends_with('】') {
                Some(("【】".len(), false))
            } else if plain.starts_with("[] ") {
                Some((3, false))
            } else if plain.starts_with("【】 ") {
                Some(("【】 ".len(), false))
            } else if plain.starts_with("[ ] ") {
                Some((4, false))
            } else if plain.starts_with("[x] ") || plain.starts_with("[X] ") {
                Some((4, true))
            } else {
                None
            }
            .filter(|&(prefix_len, _)| prefix_len == caret);
            if let Some((prefix_len, checked)) = task_match {
                let mut rt = content.clone();
                rt.delete_range(0..prefix_len);
                self.blocks[idx] = RichBlock::TaskListItem {
                    id,
                    indent,
                    checked,
                    content: rt,
                };
                return Some(0);
            }
            return None;
        }

        // 引用里输入 `[!TIP] ` 转为提示块：逐字敲 `> [!TIP] ` 时，敲完 `> ` 就已经是引用了
        if let Some(RichBlock::Blockquote { id, content }) = self.blocks.get(idx) {
            if !typed.ends_with(' ') {
                return None;
            }
            let plain = content.rendered_text();
            let tag = plain.get(..caret)?.strip_suffix(' ')?;
            if tag.contains(char::is_whitespace) {
                return None;
            }
            let kind = AlertKind::parse_tag(tag)?;
            let id = *id;
            let mut rt = content.clone();
            rt.delete_range(0..caret);
            self.blocks[idx] = RichBlock::Alert { id, kind, emoji: None, content: rt };
            return Some(0);
        }

        let RichBlock::Paragraph { id, content } = self.blocks.get(idx)? else {
            return None;
        };
        let plain = content.rendered_text();
        let id = *id;

        // Heading: "# " .. "###### "
        let hashes = plain.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && caret == hashes + 1
            && let Some(rest) = plain[hashes..].strip_prefix(' ')
        {
            let mut rt = content.clone();
            rt.delete_range(0..hashes + 1);
            let _ = rest;
            self.blocks[idx] = RichBlock::Heading {
                id,
                level: hashes as u8,
                content: rt,
            };
            return Some(0);
        }
        // Task list: `[]` / `[] ` / `[ ] ` / `[x] ` / `- [] ` / `- [ ] ` / `- [x] ` / `【】`
        let task_prefix: Option<(usize, bool)> = if plain == "[]" && typed.ends_with(']') {
            Some((2, false))
        } else if plain == "【】" && typed.ends_with('】') {
            Some(("【】".len(), false))
        } else if plain.starts_with("[] ") {
            Some((3, false))
        } else if plain.starts_with("【】 ") {
            Some(("【】 ".len(), false))
        } else if plain.starts_with("[ ] ") {
            Some((4, false))
        } else if plain.starts_with("[x] ") || plain.starts_with("[X] ") {
            Some((4, true))
        } else if plain.starts_with("- [] ") || plain.starts_with("* [] ") || plain.starts_with("+ [] ") {
            Some((5, false))
        } else if plain.starts_with("- [ ] ") || plain.starts_with("* [ ] ") || plain.starts_with("+ [ ] ") {
            Some((6, false))
        } else if plain.starts_with("- [x] ")
            || plain.starts_with("- [X] ")
            || plain.starts_with("* [x] ")
            || plain.starts_with("* [X] ")
            || plain.starts_with("+ [x] ")
            || plain.starts_with("+ [X] ")
        {
            Some((6, true))
        } else {
            None
        }
        .filter(|&(prefix_len, _)| prefix_len == caret);
        if let Some((prefix_len, checked)) = task_prefix {
            let mut rt = content.clone();
            rt.delete_range(0..prefix_len);
            // 若当前段落是列表项下的续行子内容，剥离末尾 `Ctn::Item(level)` 并升为下一层子列表项
            let indent = self
                .pop_trailing_item_nest(id)
                .map_or(0, |l| (l + 1).min(5));
            self.blocks[idx] = RichBlock::TaskListItem {
                id,
                indent,
                checked,
                content: rt,
            };
            return Some(0);
        }
        // Bullet list: "- " / "* " / "+ "
        if caret == 2 && (plain.starts_with("- ") || plain.starts_with("* ") || plain.starts_with("+ ")) {
            let mut rt = content.clone();
            rt.delete_range(0..2);
            let indent = self
                .pop_trailing_item_nest(id)
                .map_or(0, |l| (l + 1).min(5));
            self.blocks[idx] = RichBlock::BulletListItem {
                id,
                indent,
                content: rt,
            };
            return Some(0);
        }
        // Ordered list: "1. "
        let digits = plain.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=4).contains(&digits) && caret == digits + 2 && plain[digits..].starts_with(". ")
            && let Ok(number) = plain[..digits].parse::<u32>()
        {
            let mut rt = content.clone();
            rt.delete_range(0..digits + 2);
            let indent = self
                .pop_trailing_item_nest(id)
                .map_or(0, |l| (l + 1).min(5));
            self.blocks[idx] = RichBlock::OrderedListItem {
                id,
                indent,
                number,
                content: rt,
            };
            return Some(0);
        }
        // Alert shortcut: "> [!TIP] " etc.
        if let Some(after_gt) = plain.strip_prefix("> ") {
            if let Some(tag_end) = after_gt.find(' ').filter(|&t| caret == 2 + t + 1)
                && let Some(kind) = AlertKind::parse_tag(&after_gt[..tag_end])
            {
                let mut rt = content.clone();
                rt.delete_range(0..2 + tag_end + 1);
                self.blocks[idx] = RichBlock::Alert {
                    id,
                    kind,
                    emoji: None,
                    content: rt,
                };
                return Some(0);
            }
            if caret != 2 {
                return None;
            }
            let mut rt = content.clone();
            rt.delete_range(0..2);
            self.blocks[idx] = RichBlock::Blockquote { id, content: rt };
            return Some(0);
        }
        None
    }

}
