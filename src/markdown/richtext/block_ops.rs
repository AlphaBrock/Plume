//! 块级插入、类型转换、块移动/复制/删除与多行 Markdown 粘贴。

use std::ops::Range;

use crate::markdown::blocks::Ctn;
use crate::markdown::html_ast::image_srcs;
use crate::markdown::richtext::block::{LeafAddr, RichBlock};
use crate::markdown::richtext::rich_text::{RichText, SrcEdit, shift_offset};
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

    /// 丢掉 `keep` 以外各块缓存的行内解析结果（不算修改，不动版本号），返回丢掉了几份
    pub fn release_inline_views(&mut self, keep: impl Fn(usize) -> bool) -> usize {
        self.blocks
            .iter_mut()
            .enumerate()
            .filter(|(idx, _)| !keep(*idx))
            .map(|(_, b)| b.release_inline_views())
            .sum()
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

    /// 引用里只写了 `[!TIP]` 这样的标记时，按回车转换为空的提示块。
    pub fn convert_alert_tag_on_enter(&mut self, index: usize) -> bool {
        let Some(RichBlock::Blockquote { content, .. }) = self.blocks.get(index) else {
            return false;
        };
        let Some(kind) = AlertKind::parse_tag(&content.rendered_text()) else {
            return false;
        };
        self.convert_to_alert(index, kind, None);
        if let Some(RichBlock::Alert { content, .. }) = self.blocks.get_mut(index) {
            *content = RichText::default();
        }
        true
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

    /// 正文里全部图片的地址，按出现顺序，范围和 `replace_image_url` 一致
    pub fn image_urls(&self) -> Vec<String> {
        let mut out = Vec::new();
        for block in &self.blocks {
            match block {
                RichBlock::Paragraph { content, .. }
                | RichBlock::Heading { content, .. }
                | RichBlock::Blockquote { content, .. }
                | RichBlock::Alert { content, .. }
                | RichBlock::BulletListItem { content, .. }
                | RichBlock::OrderedListItem { content, .. }
                | RichBlock::TaskListItem { content, .. }
                | RichBlock::FootnoteDef { content, .. } => out.extend(content.image_urls()),
                RichBlock::Table { headers, rows, .. } => {
                    out.extend(headers.iter().chain(rows.iter().flatten()).flat_map(RichText::image_urls));
                }
                RichBlock::HtmlBlock { html, .. } => out.extend(image_srcs(html).into_iter().map(|src| src.url)),
                _ => {}
            }
        }
        out
    }

    /// 将文档中所有图片地址精确等于 `old_url` 的图片替换为 `new_url`（用于图床上传完成后替换占位路径）。
    /// `marks` 是要跟着平移的位置：所在的叶子和其中的源码偏移（光标、选区锚点等）。
    pub fn replace_image_url(&mut self, old_url: &str, new_url: &str, marks: &mut [(LeafAddr, usize)]) -> bool {
        let mut changed = false;
        let mut note = |leaf: LeafAddr, edits: Vec<SrcEdit>| {
            changed |= !edits.is_empty();
            for (_, at) in marks.iter_mut().filter(|(on, _)| *on == leaf) {
                *at = shift_offset(*at, &edits);
            }
        };
        for (idx, block) in self.blocks.iter_mut().enumerate() {
            match block {
                RichBlock::Paragraph { content, .. }
                | RichBlock::Heading { content, .. }
                | RichBlock::Blockquote { content, .. }
                | RichBlock::Alert { content, .. }
                | RichBlock::BulletListItem { content, .. }
                | RichBlock::OrderedListItem { content, .. }
                | RichBlock::TaskListItem { content, .. }
                | RichBlock::FootnoteDef { content, .. } => {
                    note(LeafAddr::Block(idx), content.replace_image_url(old_url, new_url));
                }
                RichBlock::Table { headers, rows, .. } => {
                    let header = headers.iter_mut().enumerate().map(|(col, cell)| (None, col, cell));
                    let body = rows.iter_mut().enumerate().flat_map(|(row, cells)| {
                        cells.iter_mut().enumerate().map(move |(col, cell)| (Some(row), col, cell))
                    });
                    for (row, col, cell) in header.chain(body) {
                        note(LeafAddr::TableCell { block: idx, row, col }, cell.replace_image_url(old_url, new_url));
                    }
                }
                RichBlock::HtmlBlock { html, .. } => {
                    let mut edits: Vec<SrcEdit> = Vec::new();
                    for src in image_srcs(html).into_iter().rev().filter(|src| src.url == old_url) {
                        let written = src.written(new_url);
                        html.replace_range(src.range.clone(), &written);
                        edits.insert(0, (src.range, written.len()));
                    }
                    note(LeafAddr::Block(idx), edits);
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
}
