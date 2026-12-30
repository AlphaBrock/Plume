//! 块排版的测量缓存与估高：每块的高度、边距和虚拟滚动计划用到的数据。

use std::collections::HashMap;
use std::sync::Arc;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, RichText};

/// 决定正文排版的文字参数：字号、行高（均为 px 的 `f32` 位）和字重
pub(in crate::workspace) type TextKey = (u32, u32, u32);

/// 虚拟化的高度缓存：环境（有效排版列宽、文字参数、宽版、界面缩放）变了递增 `env_gen`，
/// 保留旧实测高度作离屏回退，避免缩放/最大化瞬间把全篇退回粗估高度导致滚动条剧烈跳动。
#[derive(Default)]
pub(in crate::workspace) struct MeasureCache {
    pub(in crate::workspace) env: (u32, TextKey, u8, u32),
    pub(in crate::workspace) env_gen: u64,
    pub(in crate::workspace) blocks: MeasuredBlocks,
    /// 上一帧的虚拟化规划（各块高度与累计位置），纯滚动帧直接复用，见 `plan_virtual_blocks`
    pub(in crate::workspace) plan: Option<PlanMemo>,
}

/// 块 ID → 实测高度。改动都经过这里，好让虚拟化规划知道哪些块的高度要重算：
/// 单块改动记进 `dirty`（附带块下标），批量或就地修改记成 `all_dirty`，下一帧全量重算。
#[derive(Default)]
pub(in crate::workspace) struct MeasuredBlocks {
    map: HashMap<u64, Measured>,
    dirty: Vec<(u64, usize)>,
    all_dirty: bool,
}

/// 单帧累积的逐块改动超过这么多就干脆全量重算
const MAX_TRACKED_DIRTY: usize = 4096;

impl MeasuredBlocks {
    pub(in crate::workspace) fn get(&self, id: &u64) -> Option<&Measured> {
        self.map.get(id)
    }

    #[cfg(test)]
    pub(in crate::workspace) fn contains_key(&self, id: &u64) -> bool {
        self.map.contains_key(id)
    }

    pub(in crate::workspace) fn len(&self) -> usize {
        self.map.len()
    }

    /// 写入实测结果，返回原来的高度。不知道块下标，下一帧全量重算。
    #[cfg(test)]
    pub(in crate::workspace) fn insert(&mut self, id: u64, m: Measured) -> Option<f32> {
        self.store(id, None, m)
    }

    /// 写入第 `idx` 块的实测结果，返回原来的高度。键没变、高度差不到 0.01px 时保留旧记录不动，
    /// 这样滚动时每帧重量在屏块不会让规划失效（排版坐标带着滚动偏移，相减有末位浮点误差）。
    pub(in crate::workspace) fn insert_at(&mut self, idx: usize, id: u64, m: Measured) -> Option<f32> {
        self.store(id, Some(idx), m)
    }

    fn store(&mut self, id: u64, idx: Option<usize>, m: Measured) -> Option<f32> {
        if let Some(old) = self.map.get(&id)
            && old.env_gen == m.env_gen
            && old.key == m.key
            && (old.height - m.height).abs() <= 0.01
        {
            return Some(old.height);
        }
        let old = self.map.insert(id, m).map(|o| o.height);
        self.mark(id, idx);
        old
    }

    pub(in crate::workspace) fn remove(&mut self, id: &u64) -> Option<Measured> {
        let old = self.map.remove(id);
        if old.is_some() {
            self.mark(*id, None);
        }
        old
    }

    /// 就地改一块的记录（下一帧全量重算）
    pub(in crate::workspace) fn get_mut(&mut self, id: &u64) -> Option<&mut Measured> {
        self.all_dirty = true;
        self.map.get_mut(id)
    }

    /// 就地改全部记录（下一帧全量重算）
    pub(in crate::workspace) fn values_mut(&mut self) -> impl Iterator<Item = &mut Measured> {
        self.all_dirty = true;
        self.map.values_mut()
    }

    pub(in crate::workspace) fn clear(&mut self) {
        self.map.clear();
        self.dirty.clear();
        self.all_dirty = true;
    }

    /// 丢掉已不在文档里的块的记录：它们不影响规划，不算改动
    pub(in crate::workspace) fn prune(&mut self, live: impl Fn(&u64) -> bool) {
        self.map.retain(|id, _| live(id));
    }

    fn mark(&mut self, id: u64, idx: Option<usize>) {
        if self.all_dirty {
            return;
        }
        match idx {
            Some(idx) if self.dirty.len() < MAX_TRACKED_DIRTY => self.dirty.push((id, idx)),
            _ => {
                self.all_dirty = true;
                self.dirty.clear();
            }
        }
    }

    /// 取走自上次以来的改动：`None` 表示要全量重算，否则是改过的 `(块 ID, 块下标)`
    pub(in crate::workspace) fn take_dirty(&mut self) -> Option<Vec<(u64, usize)>> {
        let dirty = std::mem::take(&mut self.dirty);
        if std::mem::take(&mut self.all_dirty) { None } else { Some(dirty) }
    }
}

/// 决定上一帧规划能否复用的输入（实测记录的改动另由 `MeasuredBlocks` 逐块追踪）：
/// 文档（版本号、块数、首尾块 ID）、估算行高、是否虚拟化与 `<details>` 折叠隐藏情况。纯滚动时这些都不变。
#[derive(Clone, Copy, PartialEq)]
pub(in crate::workspace) struct PlanKey {
    pub(in crate::workspace) doc: (u64, u64, usize, u64, u64),
    pub(in crate::workspace) line_height: u32,
    pub(in crate::workspace) virtual_on: bool,
    pub(in crate::workspace) hidden_sig: u64,
}

/// 一组跨块 `<details> ... </details>`：开、闭块的下标，开块 ID，默认是否展开，闭块是否只有 `</details>`
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::workspace) struct DetailsSpan {
    pub(in crate::workspace) open_idx: usize,
    pub(in crate::workspace) close_idx: usize,
    pub(in crate::workspace) open_id: u64,
    pub(in crate::workspace) default_open: bool,
    pub(in crate::workspace) pure_close: bool,
}

/// 每帧都要用、只由文档内容决定的块索引，按 `(标签页, 文档版本)` 缓存，免得每帧扫全文
#[derive(Default)]
pub(in crate::workspace) struct DocBlockIndex {
    /// 标题块下标（大纲高亮跟随滚动用）
    pub(in crate::workspace) headings: Vec<usize>,
    /// 跨块 `<details>` 分组，按开块下标排序
    pub(in crate::workspace) details_spans: Vec<DetailsSpan>,
}

/// 上一帧的规划结果
pub(in crate::workspace) struct PlanMemo {
    pub(in crate::workspace) key: PlanKey,
    /// 各块本帧采用的高度（被 `<details>` 折叠隐藏的块为 0）
    pub(in crate::workspace) heights: Vec<f32>,
    /// `heights` 的前缀和：第 i 块的顶部，末尾多一项是文档总高
    pub(in crate::workspace) tops: Arc<Vec<f32>>,
    /// 各块是否还从没测过（需要首测）
    pub(in crate::workspace) first_measure: Vec<bool>,
    /// `first_measure` 为真的块下标
    pub(in crate::workspace) unmeasured: Vec<usize>,
}

pub(in crate::workspace) struct Measured {
    pub(in crate::workspace) key: MeasureKey,
    pub(in crate::workspace) env_gen: u64,
    pub(in crate::workspace) height: f32,
}

/// 窗口缩放、最大化/还原、界面缩放或排版宽度变化前捕获的阅读/编辑位置锚点。
#[derive(Clone, Copy, Debug)]
pub(in crate::workspace) struct ViewportAnchor {
    /// `(view_w, view_h, text_key, page_width, scale_bits)`
    pub(in crate::workspace) layout_key: (u32, u32, TextKey, u8, u32),
    pub(in crate::workspace) doc_rev: u64,
    pub(in crate::workspace) block_idx: usize,
    pub(in crate::workspace) leaf_addr: Option<LeafAddr>,
    pub(in crate::workspace) caret_offset: Option<usize>,
    /// 光标行离所在块顶部的距离；没锁光标时是 0
    pub(in crate::workspace) caret_in_block: f32,
    /// 缩放前锚点距离视口顶部的逻辑像素偏移
    pub(in crate::workspace) offset_from_top: f32,
    /// 缩放前锚点在视口中的相对纵向比例（`0.0..=1.0`）
    pub(in crate::workspace) rel_y: f32,
}

/// 窗口尺寸/缩放变更后正在收敛对齐的视口锚点。
#[derive(Clone, Copy, Debug)]
pub(in crate::workspace) struct ResizeAnchor {
    pub(in crate::workspace) anchor: ViewportAnchor,
    pub(in crate::workspace) remaining_frames: u8,
    /// 变更后上一帧排出来的锚点块顶部。排版时只拿得到上一帧的光标坐标，减去它才是光标在块里的位置
    pub(in crate::workspace) painted_block_top: Option<f32>,
}

/// 块的高度取决于这些：内容指纹、所在容器、交互状态（光标在不在里面、是否在编辑等）、异步内容的出图进度。
#[derive(Clone, PartialEq)]
pub(in crate::workspace) struct MeasureKey {
    pub(in crate::workspace) block_fp: u128,
    pub(in crate::workspace) nest: Vec<Ctn>,
    /// 是不是引用的第一块 / 最后一块（决定进出引用时多留的那段空白）
    pub(in crate::workspace) edges: (bool, bool),
    pub(in crate::workspace) state: [bool; 10],
    /// 是否为可折叠源码块（HTML / 公式块，收起态缓存高度供展开→收起滚动补偿使用）
    pub(in crate::workspace) is_collapsible_raw: bool,
    pub(in crate::workspace) epoch: u64,
    pub(in crate::workspace) defs_rev: u64,
}

/// 设了 PLUME_NO_VIRTUAL 时每块都画（对照截图、排查问题用）。
pub(in crate::workspace) fn virtualization_disabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLED.get_or_init(|| std::env::var_os("PLUME_NO_VIRTUAL").is_some_and(|v| !v.is_empty()))
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// 块里有没有要异步出图的东西（图片、Mermaid、公式、视频封面、含图片/picture 的 HTML 块）：有的话出图后高度会变。
pub(in crate::workspace) fn block_has_async_content(block: &RichBlock) -> bool {
    if block.video_src().is_some() {
        return true;
    }
    let text_async = |rt: &RichText| rt.facts().has_async;
    match block {
        RichBlock::MathBlock { .. } => true,
        RichBlock::CodeBlock { .. } => block.is_card_block(),
        RichBlock::HtmlBlock { html, .. } => {
            contains_ascii_ci(html, "<img")
                || contains_ascii_ci(html, "<picture")
                || contains_ascii_ci(html, "<source")
                || contains_ascii_ci(html, "<svg")
        }
        RichBlock::Table { headers, rows, .. } => {
            headers.iter().chain(rows.iter().flatten()).any(text_async)
        }
        _ => block.rich_text().is_some_and(text_async),
    }
}

/// 没量过的块的粗估高度（只影响第一帧之前的滚动条和跳转估算；没量过的块在进入虚拟窗口后会实测更新）。
pub(in crate::workspace) fn estimate_block_height(block: &RichBlock, line_height: f32) -> f32 {
    if let Some(src) = block.video_src() {
        return if crate::media::video_player::is_audio_extension_uri(&src) {
            128.0
        } else {
            410.0
        };
    }
    let has_img = |rt: &RichText| rt.facts().has_image_hint;
    match block {
        RichBlock::CodeBlock { .. } if block.is_mermaid() => 320.0,
        RichBlock::CodeBlock { .. } if block.is_whiteboard() => 300.0,
        RichBlock::CodeBlock { .. } if block.is_carousel() => 480.0,
        RichBlock::CodeBlock { code, .. } => 58.0 + code.lines().count().max(1) as f32 * 20.0,
        RichBlock::Table { headers, rows, .. } => {
            // 单行的一行表格：行高加上下内边距和分割线（默认字号、行高下 41px）
            let row_h = line_height + 16.0;
            let mut h = 20.0 + if headers.iter().any(has_img) { 200.0 } else { row_h };
            for row in rows {
                h += if row.iter().any(has_img) { 220.0 } else { row_h };
            }
            h
        }
        RichBlock::MathBlock { .. } => 80.0,
        RichBlock::HtmlBlock { html, .. } => {
            if contains_ascii_ci(html, "100%") && contains_ascii_ci(html, "<img") {
                360.0
            } else if contains_ascii_ci(html, "<img") || contains_ascii_ci(html, "<picture") {
                84.0
            } else {
                10.0 + html.lines().count().clamp(1, 6) as f32 * line_height
            }
        }
        RichBlock::ThematicBreak { .. } => 28.0,
        _ => {
            if block.rich_text().is_some_and(has_img) {
                return 340.0;
            }
            // 用字节长度与显式换行粗估行数（零解析、按源码缓存），避免冷启动或改窗宽时触发全文档 to_mdast
            let est_lines = block.rich_text().map_or(1.0f32, |rt| rt.facts().est_lines);
            10.0 + est_lines * line_height
        }
    }
}

/// 块的上下外边距（px）。画块时用它，量高度时也用它，两边必须一致。
/// Mermaid 卡片、视频卡片和目录不走普通段落间距，它们自己的外边距也写在这里。
/// 进出引用块时多留的空白：引用不和前后的列表、表格挤在一起
const QUOTE_EDGE: f32 = 6.0;

/// 第 `i` 块是不是一段引用的开头 / 结尾（前 / 后一块不在引用里）
pub(in crate::workspace) fn quote_edges(doc: &RichDoc, i: usize) -> (bool, bool) {
    let quoted = |k: usize| {
        matches!(doc.blocks.get(k), Some(RichBlock::Blockquote { .. })) || doc.nest_of(k).contains(&Ctn::Quote)
    };
    if !quoted(i) {
        return (false, false);
    }
    (i > 0 && !quoted(i - 1), i + 1 < doc.blocks.len() && !quoted(i + 1))
}

/// 第 `i` 块在文档流里的上下外边距：块本身的边距，加上列表子内容紧贴排布与进出引用的空白
pub(in crate::workspace) fn flow_margins(doc: &RichDoc, i: usize) -> (f32, f32) {
    let Some(block) = doc.blocks.get(i) else {
        return (0.0, 0.0);
    };
    let (mut mt, mut mb) = if matches!(block, RichBlock::Paragraph { .. })
        && matches!(doc.nest_of(i).last(), Some(Ctn::Item(_)))
    {
        // 列表项下的子内容段落：比顶层正文段落更紧凑，视觉上归属父列表项（与 Typora 列表子段一致）
        (2.0, 4.0)
    } else {
        block_margins(block)
    };
    let (first, last) = quote_edges(doc, i);
    if first {
        mt += QUOTE_EDGE;
    }
    if last {
        mb += QUOTE_EDGE;
    }
    (mt, mb)
}

/// 分割线行的高度：与左侧块手柄（24px + 边框）同高，让手柄整个落在行内
pub(in crate::workspace) const RULE_ROW_HEIGHT: f32 = 26.0;
/// 分割线上下外边距：原先 20px 外边距 + 约 2px 的线，现在行本身撑高后相应扣掉
const RULE_MARGIN: f32 = 20.0 - (RULE_ROW_HEIGHT - 2.0) / 2.0;

pub(in crate::workspace) fn block_margins(block: &RichBlock) -> (f32, f32) {
    if block.video_src().is_some() {
        return (8.0, 10.0);
    }
    match block {
        RichBlock::CodeBlock { .. } if block.is_card_block() => (8.0, 8.0),
        RichBlock::Toc { .. } => (6.0, 10.0),
        RichBlock::Heading { level: 1, .. } => (22.0, 10.0),
        RichBlock::Heading { level: 2, .. } => (20.0, 8.0),
        RichBlock::Heading { .. } => (14.0, 4.0),
        RichBlock::BulletListItem { .. }
        | RichBlock::OrderedListItem { .. }
        | RichBlock::TaskListItem { .. } => (2.0, 2.0),
        RichBlock::CodeBlock { .. } | RichBlock::Table { .. } => (8.0, 10.0),
        // 行高 RULE_ROW_HEIGHT（线居中）已经占掉一部分间距，上下各少 (行高 - 2) / 2，视觉间距不变
        RichBlock::ThematicBreak { .. } => (RULE_MARGIN, RULE_MARGIN),
        _ => (4.0, 8.0),
    }
}
