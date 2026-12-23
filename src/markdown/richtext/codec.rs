//! 文档解析（`from_markdown`）、往返保真序列化（`emit` / `to_markdown`）与引用定义同步。

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use crate::markdown::{Block, leading_spaces, list_content_column};
use crate::markdown::blocks::{Ctn, parse_blocks};
use crate::markdown::richtext::{
    BlockOrigin, CursorSnapshot, ReplacedContent, RichDoc, SourceMap, next_global_block_id,
};
use crate::markdown::richtext::block::RichBlock;
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::text_util::with_prefix;
use crate::markdown::style::parse_alert_blockquote_source_with_emoji;
use crate::storage::fileio::FileFormat;

/// 新写出的嵌套列表每层缩进的空格数
pub(super) const LIST_INDENT: usize = 4;

impl RichDoc {
    pub fn alloc_id(&mut self) -> u64 {
        next_global_block_id()
    }

    #[inline]
    /// 只有当前内容、不带撤销历史的一份拷贝，拿到后台线程改了再序列化用
    pub fn copy_without_history(&mut self) -> Self {
        let undo = std::mem::take(&mut self.undo_stack);
        let redo = std::mem::take(&mut self.redo_stack);
        let copy = self.clone();
        (self.undo_stack, self.redo_stack) = (undo, redo);
        copy
    }

    pub fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn from_markdown(source: &str, file_path: Option<PathBuf>) -> Self {
        let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
        // 第 k 行从 line_starts[k] 开始，到下一行开头的换行符之前结束
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(normalized.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_end = |line: usize| {
            line_starts
                .get(line + 1)
                .map_or(normalized.len(), |next| next - 1)
        };
        let alloc = next_global_block_id;
        let mut blocks = Vec::new();
        let mut source_map = SourceMap::default();
        let mut prev_end = 0usize;
        let mut nest: HashMap<u64, Vec<Ctn>> = HashMap::new();
        for parsed in parse_blocks(&normalized) {
            let (b, span, path) = (parsed.block, Some(parsed.lines), parsed.path);
            let block = match b {
                Block::Frontmatter { yaml } => RichBlock::Frontmatter { id: alloc(), yaml },
                Block::Heading { level, text } => RichBlock::Heading {
                    id: alloc(),
                    level,
                    content: RichText::from_markdown(&text),
                },
                Block::Paragraph { text } => RichBlock::Paragraph {
                    id: alloc(),
                    content: RichText::from_markdown(&text),
                },
                Block::Blockquote { text } => {
                    let quote_src = text
                        .split('\n')
                        .map(|l| format!("> {l}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if let Some((kind, emoji, _, body)) =
                        parse_alert_blockquote_source_with_emoji(&quote_src)
                    {
                        RichBlock::Alert {
                            id: alloc(),
                            kind,
                            emoji,
                            content: RichText::from_markdown(&body),
                        }
                    } else {
                        RichBlock::Blockquote {
                            id: alloc(),
                            content: RichText::from_markdown(&text),
                        }
                    }
                }
                Block::BulletListItem { indent, text } => RichBlock::BulletListItem {
                    id: alloc(),
                    indent,
                    content: RichText::from_markdown(&text),
                },
                Block::OrderedListItem {
                    indent,
                    number,
                    text,
                } => RichBlock::OrderedListItem {
                    id: alloc(),
                    indent,
                    number,
                    content: RichText::from_markdown(&text),
                },
                Block::TaskListItem {
                    indent,
                    checked,
                    text,
                } => RichBlock::TaskListItem {
                    id: alloc(),
                    indent,
                    checked,
                    content: RichText::from_markdown(&text),
                },
                Block::CodeBlock { lang, code } => RichBlock::CodeBlock {
                    id: alloc(),
                    lang,
                    code,
                },
                Block::Table {
                    alignments,
                    headers,
                    rows,
                } => RichBlock::Table {
                    id: alloc(),
                    alignments,
                    headers: headers.iter().map(|h| RichText::from_markdown(h)).collect(),
                    rows: rows
                        .iter()
                        .map(|r| r.iter().map(|c| RichText::from_markdown(c)).collect())
                        .collect(),
                },
                Block::ThematicBreak => RichBlock::ThematicBreak { id: alloc() },
                Block::MathBlock { tex } => RichBlock::MathBlock { id: alloc(), tex },
                Block::HtmlBlock { html } => RichBlock::HtmlBlock { id: alloc(), html },
                Block::Definition { text } => RichBlock::Definition { id: alloc(), text },
                Block::FootnoteDef { label, text } => RichBlock::FootnoteDef {
                    id: alloc(),
                    label,
                    content: RichText::from_markdown(&text),
                },
                Block::Toc => RichBlock::Toc { id: alloc() },
            };
            let origin_nest = path.clone();
            if !path.is_empty() {
                nest.insert(block.id(), path);
            }
            if let Some(span) = span {
                let start = line_starts[span.start];
                let end = line_end(span.end - 1);
                source_map.origins.push(Arc::new(BlockOrigin {
                    id: block.id(),
                    parsed_fp: block.content_fingerprint(),
                    parsed_kind: std::mem::discriminant(&block),
                    parsed_is_list_item: block.is_list_item(),
                    nest: origin_nest,
                    text: normalized[start..end].to_string(),
                    gap_before: normalized[prev_end..start].to_string(),
                }));
                prev_end = end;
            }
            blocks.push(block);
        }
        source_map.trailing = normalized[prev_end..].to_string();
        // 文档里至少有一个可以输入的段落
        if blocks.is_empty() {
            blocks.push(RichBlock::Paragraph {
                id: alloc(),
                content: RichText::default(),
            });
        }

        let mut doc = Self {
            blocks,
            file_path,
            dirty: false,
            revision: 0,
            defs_revision: 0,
            file_format: FileFormat::default(),
            source: Arc::new(source_map),
            cursor_snapshot: CursorSnapshot::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            typing: None,
            undo_pushes: 0,
            defs: Arc::from(""),
            revealed: None,
            nest,
            indent_width: LIST_INDENT,
            align_indent: false,
        };
        doc.refresh_defs();
        doc
    }

    /// 生成 Markdown，同时给出每块在结果中的起始字节位置。
    /// 没改过的块写原文；原来相邻的两块之间保留原来的空行，哪怕其中一块改过，
    /// 这样列表项下的续行、缩进的代码块不会因为上一项被编辑而脱离列表。
    /// 返回完整 Markdown 文本与每个块在结果中的字节区间 `start..end`（不含块间空行与结尾换行）。
    pub(crate) fn emit_with_spans(&self) -> (String, Vec<Range<usize>>) {
        let mut out = String::new();
        let mut spans: Vec<Range<usize>> = Vec::with_capacity(self.blocks.len());
        let origins: HashMap<u64, (usize, &BlockOrigin)> =
            self.source.origins.iter().enumerate().map(|(order, o)| (o.id, (order, &**o))).collect();
        // (上一块引用, 上一块在原文里是第几块和它的原文)
        type PrevOrigin<'a> = Option<(usize, &'a BlockOrigin)>;
        let mut prev: Option<(&RichBlock, PrevOrigin)> = None;
        // 当前这串列表的 (层级, 内容列, 无序标记, 行首空格)：新写的子项每层缩进 4 个空格
        // （夹在上级内容列和内容列 + 3 之间，有序列表下也不会脱离父项或变成代码块），同级沿用上一项的缩进；
        // 无序标记沿用原文或同级上一项的（CommonMark 里换了 - * + 就是另一个列表）
        let mut list_stack: Vec<(u8, usize, char, usize)> = Vec::new();
        let empty: Vec<Ctn> = Vec::new();
        let mut prev_path: &[Ctn] = &empty;
        let mut cur_quotes = 0usize;
        // 这串列表里（或它前面紧挨着的地方）有没有块被改过、挪过：没有就照抄原文；
        // 有的话，照抄之前要核对原来的缩进在新的上级下面还合不合法，否则子项会脱离父项、甚至变成代码块
        let mut list_disturbed = false;
        // 文末的空段落只是给光标落脚的位置（点文档底部空白处会追加一个），没有内容，不写进文件
        let written = self.blocks.len()
            - self
                .blocks
                .iter()
                .rev()
                .take_while(|b| {
                    matches!(b, RichBlock::Paragraph { content, .. } if content.is_empty())
                        && self.nest.get(&b.id()).is_none_or(Vec::is_empty)
                })
                .count();
        for block in &self.blocks[..written] {
            let found = origins.get(&block.id()).copied();
            let (order, origin) = found.unzip();
            let path: &[Ctn] = self.nest.get(&block.id()).map_or(&empty, Vec::as_slice);
            let quotes = path.iter().filter(|c| **c == Ctn::Quote).count();
            if quotes != cur_quotes {
                // 进出引用就是另一串列表
                list_stack.clear();
                cur_quotes = quotes;
            }
            let common = path.iter().zip(prev_path.iter()).take_while(|(a, b)| a == b).count();
            let indent_step = self.indent_width;
            let align_indent = self.align_indent;
            let item_col = |stack: &[(u8, usize, char, usize)], level: u8| {
                stack
                    .iter()
                    .rev()
                    .find(|(l, ..)| *l == level)
                    .map_or(usize::from(level) * indent_step + 2, |&(_, col, ..)| col)
            };
            match prev {
                None => {
                    if let Some(o) = origin.filter(|_| order == Some(0)) {
                        out.push_str(&o.gap_before);
                    }
                }
                Some((prev_block, prev_meta)) => {
                    let adjacent = matches!((prev_meta, order), (Some((p, _)), Some(c)) if c == p + 1);
                    // 相邻两块容器路径都没变才沿用原文间隔；中间只有一个换行时，两块的种类也都不能变
                    // （列表项之间互换不算），否则引用、标题改成的段落会贴着上一块，重新打开就并成一段。
                    let same_kind = |b: &RichBlock, o: &BlockOrigin| {
                        o.parsed_kind == std::mem::discriminant(b) || (o.parsed_is_list_item && b.is_list_item())
                    };
                    let reuse_gap = match (prev_meta, origin) {
                        (Some((_, p)), Some(o))
                            if adjacent && o.nest.as_slice() == path && p.nest.as_slice() == prev_path =>
                        {
                            o.gap_before.matches('\n').count() >= 2
                                || (same_kind(prev_block, p) && same_kind(block, o))
                        }
                        _ => false,
                    };
                    if reuse_gap {
                        if let Some(o) = origin {
                            out.push_str(&o.gap_before);
                        }
                    } else {
                        // 仅当两块处于相同容器路径（避免引用内列表后接顶层列表误合并）时才紧凑换行
                        let tight =
                            prev_block.is_list_item() && block.is_list_item() && path == prev_path;
                        if tight {
                            out.push('\n');
                        } else {
                            // 空行也要带上两块共同的容器前缀，否则引用会断成两个
                            let blank = with_prefix("", &path[..common], |l| item_col(&list_stack, l));
                            out.push('\n');
                            out.push_str(&blank);
                            out.push('\n');
                        }
                    }
                }
            }
            let block_start = out.len();
            let pristine =
                origin.filter(|o| o.parsed_fp == block.content_fingerprint() && o.nest.as_slice() == path);
            let in_original_place = match prev {
                None => order == Some(0),
                Some((_, p)) => matches!((p, order), (Some((p, _)), Some(c)) if c == p + 1),
            };
            if pristine.is_none() || !in_original_place {
                list_disturbed = true;
            } else if !block.is_list_item() && !path.iter().any(|c| matches!(c, Ctn::Item(_))) {
                list_disturbed = false;
            }
            // 测量原文列宽/前导空格前先剥离 `quotes` 层 `> ` 引用前缀，避免引用内嵌套列表缩进被误算成 0 级
            fn strip_quote_prefixes(mut r: &str, quotes: usize) -> &str {
                for _ in 0..quotes {
                    let t = r.trim_start_matches(' ');
                    if let Some(after) = t.strip_prefix('>') {
                        r = after.strip_prefix(' ').unwrap_or(after);
                    } else {
                        break;
                    }
                }
                r
            }
            if let Some(level) = block.list_indent() {
                let mut sibling = None;
                while let Some(&(l, _, bullet, lead)) = list_stack.last() {
                    if l < level {
                        break;
                    }
                    if l == level {
                        sibling = Some((bullet, lead));
                    }
                    list_stack.pop();
                }
                let sibling_bullet = sibling.map(|(b, _)| b);
                let original_bullet = origin.and_then(|o| {
                    strip_quote_prefixes(&o.text, quotes)
                        .trim_start()
                        .chars()
                        .next()
                        .filter(|c| matches!(c, '-' | '*' | '+'))
                });
                let bullet = original_bullet.or(sibling_bullet).unwrap_or('-');
                // 行首空格在当前上级下面的合法范围：最外层 0–3 格，子项从上级内容列起最多再多 3 格
                let parent_col = list_stack.last().map(|&(_, col, ..)| col);
                let fits = |lead: usize| (parent_col.unwrap_or(0)..=parent_col.unwrap_or(0) + 3).contains(&lead);
                let verbatim = pristine.filter(|o| {
                    !list_disturbed || fits(leading_spaces(strip_quote_prefixes(&o.text, quotes)))
                });
                let (content_col, leading) = if let Some(o) = verbatim {
                    out.push_str(&o.text);
                    let inner = strip_quote_prefixes(&o.text, quotes);
                    (list_content_column(inner), leading_spaces(inner))
                } else {
                    let leading = match sibling {
                        Some((_, lead)) => lead,
                        // 原文里就有的项，原来的缩进在上级下面仍然合法就照旧（原样写着的子项才还挂在它下面）；
                        // 新写的、换了层级的或上级没了的才重新算
                        None => origin
                            .map(|o| leading_spaces(strip_quote_prefixes(&o.text, quotes)))
                            .filter(|&l| fits(l))
                            .unwrap_or_else(|| match parent_col {
                                Some(col) if align_indent => col,
                                Some(col) => (usize::from(level) * indent_step).clamp(col, col + 3),
                                // 上面没有上级项：缩进到 4 格以上会变成代码块
                                None => 0,
                            }),
                    };
                    let (text, col) = block.to_markdown_at(leading, bullet);
                    out.push_str(&with_prefix(&text, path, |l| item_col(&list_stack, l)));
                    (col, leading)
                };
                list_stack.push((level, content_col, bullet, leading));
            } else {
                let in_item = path.iter().any(|c| matches!(c, Ctn::Item(_)));
                if !in_item {
                    list_stack.clear();
                }
                match pristine {
                    Some(o) => out.push_str(&o.text),
                    None => {
                        // 列表项里缩进的代码块（旧写法没记容器），改过之后照原来的缩进写回
                        let leading = match (block, origin) {
                            (RichBlock::CodeBlock { .. }, Some(o)) if path.is_empty() => leading_spaces(&o.text),
                            _ => 0,
                        };
                        let text = block.to_markdown_at(leading, '-').0;
                        out.push_str(&with_prefix(&text, path, |l| item_col(&list_stack, l)));
                    }
                }
            }
            spans.push(block_start..out.len());
            prev = Some((block, found));
            prev_path = path;
        }
        let ends_original =
            matches!(prev, Some((_, Some((order, _)))) if order + 1 == origins.len());
        if ends_original || origins.is_empty() {
            out.push_str(&self.source.trailing);
        } else if self.source.trailing.contains('\n') {
            out.push('\n');
        }
        let tail = out.len();
        spans.resize(self.blocks.len(), tail..tail);
        (out, spans)
    }

    fn emit(&self) -> (String, Vec<usize>) {
        let (out, spans) = self.emit_with_spans();
        let starts = spans.into_iter().map(|r| r.start).collect();
        (out, starts)
    }

    /// 测试用：假装第 `idx` 块被改过（内容不变但不再用原文），其余块照常，返回保存结果和这块的原文。
    #[cfg(test)]
    pub fn regenerate_block(&self, idx: usize) -> Option<(String, String)> {
        let mut doc = self.clone();
        let id = doc.blocks.get(idx)?.id();
        let origin = Arc::make_mut(&mut doc.source).origins.iter_mut().find(|o| o.id == id)?;
        let origin = Arc::make_mut(origin);
        let original = origin.text.clone();
        origin.parsed_fp = origin.parsed_fp.wrapping_add(1);
        Some((doc.emit().0, original))
    }

    /// 测试用：忽略原文，全部重新生成，检查“解析 → 生成 → 解析”不丢东西。
    #[cfg(test)]
    pub fn regenerate_all(&self) -> String {
        let mut doc = self.clone();
        doc.source = Arc::default();
        doc.emit().0
    }

    /// 更新编辑器「默认缩进宽度（2/4）」与「对齐缩进」偏好，影响后续新增或改层的列表序列化。
    pub fn set_indent_prefs(&mut self, spaces: u8, align: bool) {
        self.indent_width = if spaces == 2 { 2 } else { 4 };
        self.align_indent = align;
    }

    pub fn to_markdown(&self) -> String {
        self.emit().0
    }

    pub fn replace_from_markdown(&mut self, source: &str) {
        self.push_undo();
        let rebuilt = Self::from_markdown(source, self.file_path.clone());
        self.blocks = rebuilt.blocks;
        self.nest = rebuilt.nest;
        self.source = rebuilt.source;
        self.revealed = None;
        self.refresh_defs();
        self.dirty = true;
        self.bump_revision();
    }

    /// 刚重新解析出的文档沿用旧文档里内容没变的块的 ID，原文也没变的连原文一起共用。`pairs` 是 `(旧序号, 新序号)`。
    /// 块 ID 不变，按 ID 缓存的排版、Mermaid / 公式 / 图片预览都不失效，界面不闪。
    /// 新块的 ID 都是刚从全局计数器分配的，比任何旧 ID 都大，换过来不会撞车。
    pub fn reuse_block_ids(&mut self, old: &RichDoc, pairs: &[(usize, usize)]) {
        let old_origins: HashMap<u64, &Arc<BlockOrigin>> = old.source.origins.iter().map(|o| (o.id, o)).collect();
        let source = Arc::make_mut(&mut self.source);
        for &(o, n) in pairs {
            let (Some(old_block), Some(new_block)) = (old.blocks.get(o), self.blocks.get_mut(n)) else {
                continue;
            };
            let (old_id, new_id) = (old_block.id(), new_block.id());
            if old_id == new_id {
                continue;
            }
            let unchanged_fp = new_block.content_fingerprint();
            new_block.set_id(old_id);
            let renamed_fp = new_block.content_fingerprint();
            if let Some(path) = self.nest.remove(&new_id) {
                self.nest.insert(old_id, path);
            }
            // 刚解析出来，第几块的原文就在第几条
            if let Some(slot) = source.origins.get_mut(n).filter(|o| o.id == new_id) {
                let origin = Arc::make_mut(slot);
                origin.id = old_id;
                // 原文指纹含块 ID：换了 ID 也要跟着换，否则会被当成改过的块重新序列化，丢掉原写法
                if origin.parsed_fp == unchanged_fp {
                    origin.parsed_fp = renamed_fp;
                }
                if let Some(same) = old_origins.get(&old_id).filter(|same| ***same == *slot) {
                    *slot = Arc::clone(same);
                }
            }
        }
    }

    /// 源码模式切回所见即所得时用：换上重新解析的内容、容器嵌套和原文划分，保留路径、格式、修改状态与撤销历史。
    /// 返回换下来的旧内容，调用方可以挪到别的线程去释放（大文档逐块析构不便宜）。
    pub fn adopt_content(&mut self, rebuilt: RichDoc) -> ReplacedContent {
        let blocks = std::mem::replace(&mut self.blocks, rebuilt.blocks);
        let nest = std::mem::replace(&mut self.nest, rebuilt.nest);
        let source = std::mem::replace(&mut self.source, rebuilt.source);
        self.revealed = None;
        self.refresh_defs();
        self.bump_revision();
        ReplacedContent { _blocks: blocks, _nest: nest, _source: source }
    }

    /// 同步工作区当前光标位置到文档快照中，确保每次 `push_undo` 与 `undo/redo` 均能精确还原光标所在行与字节偏移。
    /// 文档里的链接定义和脚注定义原文（引用式链接、脚注编号解析用），变了才下发给每个叶子
    pub fn refresh_defs(&mut self) {
        let mut defs = String::new();
        for b in &self.blocks {
            match b {
                RichBlock::Definition { text, .. } => {
                    defs.push_str(text);
                    defs.push('\n');
                    continue;
                }
                RichBlock::FootnoteDef { label, content, .. } => {
                    defs.push_str(&format!("[^{label}]: {}\n", content.src().replace('\n', " ")));
                    continue;
                }
                _ => {}
            }
            let Some(rt) = b.rich_text() else { continue };
            for line in rt.src().lines() {
                let t = line.trim_start();
                if t.starts_with('[') && t.contains("]:") {
                    defs.push_str(t);
                    defs.push('\n');
                }
            }
        }
        if *self.defs == *defs {
            return;
        }
        self.defs = Arc::from(defs.as_str());
        self.defs_revision = self.defs_revision.wrapping_add(1);
        let defs = self.defs.clone();
        for b in &mut self.blocks {
            match b {
                RichBlock::Table { headers, rows, .. } => {
                    for c in headers.iter_mut().chain(rows.iter_mut().flatten()) {
                        c.set_defs(&defs);
                    }
                }
                other => {
                    if let Some(rt) = other.rich_text_mut() {
                        rt.set_defs(&defs);
                    }
                }
            }
        }
    }
}
