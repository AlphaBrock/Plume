//! 表格行列/尺寸/对齐编辑，以及大纲、统计、搜索替换、`editor_host` 节点与有序列表编号查询。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui_kit::base::text::editor_host::BlockNode;

use crate::markdown::blocks::Ctn;
use crate::markdown::{DocStats, OutlineItem, TableAlign};
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::{RichDoc, SearchHit};
use crate::markdown::richtext::text_util::{block_stats, parallel_map};

/// 仅当文本中每个字符转为小写后的 UTF-8 字节总长均与原字符一致时，小写串字节偏移才严格等于原串字节偏移。
fn lowercase_preserves_byte_offsets(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii() || c.to_lowercase().map(char::len_utf8).sum::<usize>() == c.len_utf8())
}

impl RichDoc {
    /// 在表格末尾加一行（最后一行按回车时用）。
    pub fn table_add_row(&mut self, block_index: usize) {
        let at = match self.blocks.get(block_index) {
            Some(RichBlock::Table { rows, .. }) => rows.len(),
            _ => return,
        };
        self.table_insert_row(block_index, at);
    }

    /// 在第 `at` 个数据行的位置插入空行（at 等于行数时加在末尾）。
    pub fn table_insert_row(&mut self, block_index: usize, at: usize) {
        if !matches!(self.blocks.get(block_index), Some(RichBlock::Table { .. })) {
            return;
        }
        self.push_undo();
        if let Some(RichBlock::Table { headers, rows, .. }) = self.blocks.get_mut(block_index) {
            let at = at.min(rows.len());
            rows.insert(at, vec![RichText::default(); headers.len()]);
        }
        self.dirty = true;
    }

    /// 在第 `at` 列的位置插入一列（表头写 Column N，对齐方式默认）。
    pub fn table_insert_col(&mut self, block_index: usize, at: usize) {
        if !matches!(self.blocks.get(block_index), Some(RichBlock::Table { .. })) {
            return;
        }
        self.push_undo();
        if let Some(RichBlock::Table {
            alignments,
            headers,
            rows,
            ..
        }) = self.blocks.get_mut(block_index)
        {
            let at = at.min(headers.len());
            alignments.insert(at.min(alignments.len()), TableAlign::None);
            headers.insert(at, RichText::plain(format!("Column {}", headers.len() + 1)));
            for row in rows.iter_mut() {
                let at = at.min(row.len());
                row.insert(at, RichText::default());
            }
        }
        self.dirty = true;
    }

    /// 删掉第 `row` 个数据行；只剩一行时不删。返回是否删了。
    pub fn table_remove_row(&mut self, block_index: usize, row: usize) -> bool {
        match self.blocks.get(block_index) {
            Some(RichBlock::Table { rows, .. }) if rows.len() > 1 && row < rows.len() => {}
            _ => return false,
        }
        self.push_undo();
        if let Some(RichBlock::Table { rows, .. }) = self.blocks.get_mut(block_index) {
            rows.remove(row);
        }
        self.dirty = true;
        true
    }

    /// 删掉第 `col` 列；只剩一列时不删。返回是否删了。
    pub fn table_remove_col(&mut self, block_index: usize, col: usize) -> bool {
        match self.blocks.get(block_index) {
            Some(RichBlock::Table { headers, .. }) if headers.len() > 1 && col < headers.len() => {}
            _ => return false,
        }
        self.push_undo();
        if let Some(RichBlock::Table {
            alignments,
            headers,
            rows,
            ..
        }) = self.blocks.get_mut(block_index)
        {
            if col < alignments.len() {
                alignments.remove(col);
            }
            headers.remove(col);
            for row in rows.iter_mut() {
                if col < row.len() {
                    row.remove(col);
                }
            }
        }
        self.dirty = true;
        true
    }

    /// 自由调整表格行列尺寸（`new_total_rows` 包含表头行，最少 1 列 2 行；保留已有单元格内容）。
    pub fn table_resize(&mut self, block_index: usize, new_cols: usize, new_total_rows: usize) -> bool {
        let cols = new_cols.clamp(1, 20);
        let body_rows = new_total_rows.clamp(2, 50) - 1;
        let same = match self.blocks.get(block_index) {
            Some(RichBlock::Table { headers, rows, .. }) => {
                headers.len() == cols && rows.len() == body_rows
            }
            _ => return false,
        };
        if same {
            return false;
        }
        self.push_undo();
        if let Some(RichBlock::Table {
            alignments,
            headers,
            rows,
            ..
        }) = self.blocks.get_mut(block_index)
        {
            alignments.resize(cols, TableAlign::None);
            headers.resize_with(cols, RichText::default);
            for row in rows.iter_mut() {
                row.resize_with(cols, RichText::default);
            }
            rows.resize_with(body_rows, || vec![RichText::default(); cols]);
        }
        self.dirty = true;
        true
    }

    /// 把数据行 `from`（左闭右开）整体挪到插入点 `to`（按挪动前的行序，取值 `0..=行数`）。
    /// 落点在原区间内（含两端）时不动；返回挪动后这几行的新起始下标。
    pub fn table_move_rows(&mut self, block_index: usize, from: Range<usize>, to: usize) -> Option<usize> {
        let len = match self.blocks.get(block_index) {
            Some(RichBlock::Table { rows, .. }) => rows.len(),
            _ => return None,
        };
        if from.is_empty() || from.end > len || to > len || (from.start..=from.end).contains(&to) {
            return None;
        }
        self.push_undo();
        let Some(RichBlock::Table { rows, .. }) = self.blocks.get_mut(block_index) else {
            return None;
        };
        let start = move_span(rows, from, to);
        self.dirty = true;
        Some(start)
    }

    /// 把列 `from`（左闭右开）整体挪到插入点 `to`（`0..=列数`），对齐方式跟着列走；返回新起始列。
    pub fn table_move_cols(&mut self, block_index: usize, from: Range<usize>, to: usize) -> Option<usize> {
        let len = match self.blocks.get(block_index) {
            Some(RichBlock::Table { headers, .. }) => headers.len(),
            _ => return None,
        };
        if from.is_empty() || from.end > len || to > len || (from.start..=from.end).contains(&to) {
            return None;
        }
        self.push_undo();
        let Some(RichBlock::Table {
            alignments,
            headers,
            rows,
            ..
        }) = self.blocks.get_mut(block_index)
        else {
            return None;
        };
        alignments.resize(len, TableAlign::None);
        let start = move_span(alignments, from.clone(), to);
        move_span(headers, from.clone(), to);
        for row in rows.iter_mut() {
            row.resize_with(len, RichText::default);
            move_span(row, from.clone(), to);
        }
        self.dirty = true;
        Some(start)
    }

    /// 一次删掉多行数据行（单步撤销），至少留一行；返回是否删了。
    pub fn table_remove_rows(&mut self, block_index: usize, range: Range<usize>) -> bool {
        match self.blocks.get(block_index) {
            Some(RichBlock::Table { rows, .. })
                if !range.is_empty() && range.end <= rows.len() && rows.len() > range.len() => {}
            _ => return false,
        }
        self.push_undo();
        if let Some(RichBlock::Table { rows, .. }) = self.blocks.get_mut(block_index) {
            rows.drain(range);
        }
        self.dirty = true;
        true
    }

    /// 一次删掉多列（单步撤销），至少留一列；返回是否删了。
    pub fn table_remove_cols(&mut self, block_index: usize, range: Range<usize>) -> bool {
        match self.blocks.get(block_index) {
            Some(RichBlock::Table { headers, .. })
                if !range.is_empty() && range.end <= headers.len() && headers.len() > range.len() => {}
            _ => return false,
        }
        self.push_undo();
        if let Some(RichBlock::Table {
            alignments,
            headers,
            rows,
            ..
        }) = self.blocks.get_mut(block_index)
        {
            let clip = |len: usize| range.start.min(len)..range.end.min(len);
            alignments.drain(clip(alignments.len()));
            headers.drain(range.clone());
            for row in rows.iter_mut() {
                row.drain(clip(row.len()));
            }
        }
        self.dirty = true;
        true
    }

    /// 清空矩形区域里的单元格内容（行号 0 是表头，`k` 是第 `k - 1` 个数据行）；全空时不记撤销。
    pub fn table_clear_cells(&mut self, block_index: usize, rows_rng: Range<usize>, cols_rng: Range<usize>) -> bool {
        let any = match self.blocks.get(block_index) {
            Some(RichBlock::Table { headers, rows, .. }) => rows_rng.clone().any(|r| {
                let line = if r == 0 { Some(headers) } else { rows.get(r - 1) };
                line.is_some_and(|line| cols_rng.clone().any(|c| line.get(c).is_some_and(|t| !t.is_empty())))
            }),
            _ => false,
        };
        if !any {
            return false;
        }
        self.push_undo();
        if let Some(RichBlock::Table { headers, rows, .. }) = self.blocks.get_mut(block_index) {
            for r in rows_rng {
                let line = if r == 0 { Some(&mut *headers) } else { rows.get_mut(r - 1) };
                if let Some(line) = line {
                    for c in cols_rng.clone() {
                        if let Some(cell) = line.get_mut(c) {
                            *cell = RichText::default();
                        }
                    }
                }
            }
        }
        self.dirty = true;
        true
    }

    /// 矩形区域单元格转成一张 GFM 表格（选区不含表头时第一行当表头），对齐方式跟着列走。
    pub fn table_cells_markdown(&self, block_index: usize, rows_rng: Range<usize>, cols_rng: Range<usize>) -> Option<String> {
        let Some(RichBlock::Table {
            id,
            alignments,
            headers,
            rows,
        }) = self.blocks.get(block_index)
        else {
            return None;
        };
        let pick = |line: &Vec<RichText>| -> Vec<RichText> {
            cols_rng.clone().map(|c| line.get(c).cloned().unwrap_or_default()).collect()
        };
        let mut lines: Vec<Vec<RichText>> = rows_rng
            .filter_map(|r| if r == 0 { Some(headers) } else { rows.get(r - 1) })
            .map(pick)
            .collect();
        if lines.is_empty() {
            return None;
        }
        let head = lines.remove(0);
        let sub = RichBlock::Table {
            id: *id,
            alignments: cols_rng
                .clone()
                .map(|c| alignments.get(c).copied().unwrap_or(TableAlign::None))
                .collect(),
            headers: head,
            rows: lines,
        };
        Some(sub.to_markdown())
    }

    /// 批量设置表格多列的对齐方式（单步撤销；所选列全部已为该对齐时统一恢复默认 `None`）。
    pub fn table_set_cols_align(
        &mut self,
        block_index: usize,
        cols: &[usize],
        align: TableAlign,
    ) -> bool {
        let Some(RichBlock::Table {
            alignments,
            headers,
            ..
        }) = self.blocks.get(block_index)
        else {
            return false;
        };
        let ncols = headers.len();
        let mut target: Vec<usize> = cols.iter().copied().filter(|&c| c < ncols).collect();
        target.sort_unstable();
        target.dedup();
        if target.is_empty() {
            return false;
        }
        let all_same = target
            .iter()
            .all(|&c| alignments.get(c).copied().unwrap_or(TableAlign::None) == align);
        let next = if all_same { TableAlign::None } else { align };
        self.push_undo();
        if let Some(RichBlock::Table {
            alignments,
            headers,
            ..
        }) = self.blocks.get_mut(block_index)
        {
            if alignments.len() < headers.len() {
                alignments.resize(headers.len(), TableAlign::None);
            }
            for col in target {
                alignments[col] = next;
            }
        }
        self.dirty = true;
        true
    }

    pub fn outline(&self) -> Vec<OutlineItem> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(block_index, block)| match block {
                RichBlock::Heading { level, content, .. } => Some(OutlineItem {
                    block_index,
                    level: *level,
                    title: content.plain_text().trim().to_string(),
                }),
                _ => None,
            })
            .collect()
    }

    /// 字数统计。每块的结果按不含块 ID 的 128 位内容指纹缓存在 `cache` 里（块没变就不重算），
    /// 打字时只重算光标所在块；源码模式重新解析出整篇新块（ID 全换）时，内容没变的块照样命中。
    pub fn stats_with(&self, cache: &mut HashMap<u128, (usize, usize)>) -> DocStats {
        let mut words = 0usize;
        let mut chars = 0usize;
        let prints: Vec<u128> = self.blocks.iter().map(RichBlock::content_fingerprint_ignoring_id).collect();
        // 刚打开大文档时每块都没算过，一块块解析要零点几秒，分给几个线程
        let mut wanted = HashSet::new();
        let missing: Vec<(u128, &RichBlock)> =
            prints.iter().copied().zip(&self.blocks).filter(|(fp, _)| !cache.contains_key(fp) && wanted.insert(*fp)).collect();
        cache.extend(parallel_map(missing, |(fp, block)| (fp, block_stats(block))));
        for fp in &prints {
            let (w, c) = cache[fp];
            words += w;
            chars += c;
        }
        if cache.len() > self.blocks.len() * 2 + 64 {
            let live: HashSet<u128> = prints.into_iter().collect();
            cache.retain(|fp, _| live.contains(fp));
        }
        DocStats {
            words,
            chars,
            lines: self.blocks.len(),
        }
    }

    /// 大小写不敏感查找。查询词原样使用（不去首尾空白），这样才能搜带首尾空格的内容。
    #[cfg(test)]
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        self.search_with(query, false)
    }

    /// 同 [`Self::search`]；`whole_word` 为真时只保留整词命中（前后紧挨着的字符都不是字母、数字或下划线，
    /// 和源码编辑器 `SearchMatcher::set_whole_word` 的规则一致）。
    pub fn search_with(&self, query: &str, whole_word: bool) -> Vec<SearchHit> {
        let q = query.to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for (leaf_key, addr) in self.ordered_leaves() {
            let block_index = addr.block_index();
            let text = self.leaf_rendered_text(addr);
            let lower = text.to_lowercase();
            // 逐字符确认大小写转换不改变任何单字符 UTF-8 字节长，避免增短抵消（如 `İ` + `ẞ`）导致总长相等但内部偏移错位 panic
            if lowercase_preserves_byte_offsets(&text) {
                let mut from = 0usize;
                while let Some(rel) = lower[from..].find(&q) {
                    let start = from + rel;
                    let end = start + q.len();
                    if whole_word && !is_whole_word_at(&text, start, end) {
                        // 从下一个字符接着找，不吞掉后面紧挨着的整词命中
                        from = start + lower[start..].chars().next().map_or(1, char::len_utf8);
                        continue;
                    }
                    if text.is_char_boundary(start) && text.is_char_boundary(end) {
                        hits.push(SearchHit {
                            block_index,
                            leaf_key,
                            addr,
                            byte_range: start..end,
                        });
                    }
                    from = end;
                }
            } else if !whole_word && lower.contains(&q) {
                hits.push(SearchHit {
                    block_index,
                    leaf_key,
                    addr,
                    byte_range: 0..text.len(),
                });
            }
        }
        hits
    }

    /// 替换查找栏高亮的那些匹配（看得见的文字，规则和 [`Self::search`] 一样），
    /// 不碰链接地址、图片路径和 Markdown 语法；替换后的文字沿用被替换文字的样式。整次替换算一步撤销。
    #[cfg(test)]
    pub fn replace_all(&mut self, query: &str, replacement: &str) -> usize {
        self.replace_all_with(query, replacement, false)
    }

    /// 同 [`Self::replace_all`]，`whole_word` 的含义见 [`Self::search_with`]。
    pub fn replace_all_with(&mut self, query: &str, replacement: &str, whole_word: bool) -> usize {
        // 先收起光标处露出的符号，免得把露出的链接地址、语法符号也当成文字替换
        self.clear_reveal();
        let hits: Vec<SearchHit> = self
            .search_with(query, whole_word)
            .into_iter()
            .filter(|hit| {
                // 大小写转换会改变字节长度的文字无法精确定位，search 给的是整段范围，不替换
                let text = self.leaf_rendered_text(hit.addr);
                lowercase_preserves_byte_offsets(&text)
                    && text.is_char_boundary(hit.byte_range.start)
                    && text.is_char_boundary(hit.byte_range.end)
            })
            .collect();
        if hits.is_empty() {
            return 0;
        }
        self.push_undo();
        // 同一段里从后往前替换，前面匹配的位置不受影响
        for hit in hits.iter().rev() {
            let range = hit.byte_range.clone();
            if let LeafAddr::Block(idx) = hit.addr
                && let Some(RichBlock::CodeBlock { code: raw, .. } | RichBlock::Frontmatter { yaml: raw, .. } | RichBlock::MathBlock { tex: raw, .. } | RichBlock::HtmlBlock { html: raw, .. } | RichBlock::Definition { text: raw, .. }) =
                self.blocks.get_mut(idx)
            {
                raw.replace_range(range, replacement);
                continue;
            }
            if let Some(rt) = self.leaf_rich_text_mut(hit.addr) {
                rt.replace_keep_style(range, replacement);
            }
        }
        self.dirty = true;
        self.bump_revision();
        self.refresh_defs();
        hits.len()
    }

    /// 供 `editor_host` 渲染用的 `Vec<(block_index, BlockNode)>`（不含 Mermaid 特殊块）。
    /// 只给要画的块（`render[i]` 为真）建编辑器节点。
    #[cfg(test)]
    pub fn build_editor_host_blocks(&self, render: &[bool]) -> Vec<(usize, Option<BlockNode>)> {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(i, _)| render.get(*i).copied().unwrap_or(true))
            .map(|(i, b)| (i, b.to_gpui_block()))
            .collect()
    }

    /// 同 [`Self::build_editor_host_blocks`]，但在渲染时查询图片缓存状态，将加载中/失败的图片
    /// 转为原生 GPUI `Skeleton`/`Spinner` 占位原子节点。
    pub fn build_editor_host_blocks_for_render(
        &self,
        render: &[bool],
        base_dir: Option<&std::path::Path>,
        zoom: f32,
    ) -> Vec<(usize, Option<BlockNode>)> {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(i, _)| render.get(*i).copied().unwrap_or(true))
            .map(|(i, b)| (i, b.to_gpui_block_with_images(Some(base_dir), zoom)))
            .collect()
    }

    /// 有序列表各项显示的编号：第一项用自己的编号，后面依次加一（和 CommonMark 一样），
    /// 中间插入、删除一项或包含续行子内容后编号自动接上，且不同引用容器/更深子列表之间互不串号。
    pub fn display_numbers(&self) -> HashMap<usize, u32> {
        let mut out = HashMap::new();
        // (外层容器路径, 列表缩进层级, 当前编号)
        let mut open: Vec<(Vec<Ctn>, u8, u32)> = Vec::new();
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
                open.pop();
            }
            if let RichBlock::OrderedListItem { indent, number, .. } = b {
                let n = match open.last_mut() {
                    Some((scope, level, count)) if scope.as_slice() == path && *level == *indent => {
                        *count = count.saturating_add(1);
                        *count
                    }
                    _ => {
                        open.push((path.to_vec(), *indent, *number));
                        *number
                    }
                };
                out.insert(i, n);
            }
        }
        out
    }
}

/// 把 `v[from]` 整段挪到插入点 `to`（按挪动前的下标），返回这段的新起始下标。
pub(super) fn move_span<T>(v: &mut Vec<T>, from: Range<usize>, to: usize) -> usize {
    let n = from.len();
    let moved: Vec<T> = v.drain(from.clone()).collect();
    let at = if to > from.start { to - n } else { to };
    v.splice(at..at, moved);
    at
}

/// `start..end` 前后紧挨着的字符都不是单词字符（字母、数字、下划线）
fn is_whole_word_at(text: &str, start: usize, end: usize) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let before = text.get(..start).and_then(|s| s.chars().next_back());
    let after = text.get(end..).and_then(|s| s.chars().next());
    !before.is_some_and(is_word) && !after.is_some_and(is_word)
}
