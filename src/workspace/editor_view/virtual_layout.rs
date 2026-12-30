//! 虚拟滚动的计算：哪些块要画、每块按多高算、折叠块藏起哪些内容、高度变化后滚动位置怎么补。不依赖窗口。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::markdown::richtext::{RichBlock, RichDoc, RichText};
use crate::workspace::types::{
    DetailsSpan, MeasureCache, PlanKey, PlanMemo, TextKey, block_has_async_content, estimate_block_height,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetailsBlockRole {
    None,
    Open {
        close_idx: usize,
        is_open: bool,
    },
    Inner {
        depth: usize,
    },
    Close {
        open_id: u64,
        open_idx: usize,
    },
    Hidden,
}

/// 扫描文档块配对跨块 `<details> ... </details>`（只由文档内容决定，按文档版本缓存），按开块下标排序。
pub(in crate::workspace) fn multiblock_details_spans(doc: &RichDoc) -> Vec<DetailsSpan> {
    let mut stack: Vec<(usize, u64, bool)> = Vec::new();
    let mut spans: Vec<DetailsSpan> = Vec::new();
    for (idx, block) in doc.blocks.iter().enumerate() {
        let RichBlock::HtmlBlock { html, .. } = block else {
            continue;
        };
        if block.video_src().is_some() {
            continue;
        }
        if crate::markdown::html_ast::is_multiblock_details_open(html) {
            let default_open = crate::markdown::html_ast::parse_multiblock_details_open(html)
                .map(|(o, ..)| o)
                .unwrap_or(false);
            stack.push((idx, block.id(), default_open));
        } else if crate::markdown::html_ast::is_multiblock_details_close(html)
            && let Some((open_idx, open_id, default_open)) = stack.pop()
        {
            spans.push(DetailsSpan {
                open_idx,
                close_idx: idx,
                open_id,
                default_open,
                pure_close: crate::markdown::html_ast::is_pure_details_close(html),
            });
        }
    }
    // 外层优先处理，避免内层覆盖外层的隐藏状态
    spans.sort_by_key(|span| span.open_idx);
    spans
}

/// 返回每块在本帧的跨块 `<details>` 折叠显示角色（不改动底层 `RichDoc`）。
#[cfg(test)]
fn compute_multiblock_details_roles(
    doc: &RichDoc,
    open_states: &HashMap<(u64, usize), bool>,
    cur_block: usize,
    editing_html_id: Option<u64>,
) -> Vec<DetailsBlockRole> {
    details_roles_from_spans(doc, &multiblock_details_spans(doc), open_states, cur_block, editing_html_id)
}

/// 由（缓存的）`<details>` 分组和当前展开状态、光标位置算出每块的折叠显示角色。
pub(super) fn details_roles_from_spans(
    doc: &RichDoc,
    spans: &[DetailsSpan],
    open_states: &HashMap<(u64, usize), bool>,
    cur_block: usize,
    editing_html_id: Option<u64>,
) -> Vec<DetailsBlockRole> {
    let mut roles = vec![DetailsBlockRole::None; doc.blocks.len()];
    for &DetailsSpan { open_idx, close_idx, open_id, default_open, pure_close } in spans {
        if matches!(roles[open_idx], DetailsBlockRole::Hidden) {
            continue;
        }
        let close_id = doc.blocks[close_idx].id();
        let mut is_open = open_states
            .get(&(open_id, 0))
            .copied()
            .unwrap_or(default_open);
        // 搜索命中或光标直接落入折叠块内部/闭合块（或正在编辑闭合 HTML 标签）时自动视为展开，防止光标落入不可见区域
        if (cur_block > open_idx && cur_block <= close_idx)
            || editing_html_id == Some(close_id)
        {
            is_open = true;
        }
        roles[open_idx] = DetailsBlockRole::Open { close_idx, is_open };
        if !is_open {
            for role in &mut roles[open_idx + 1..=close_idx] {
                *role = DetailsBlockRole::Hidden;
            }
        } else {
            for role in &mut roles[open_idx + 1..close_idx] {
                match role {
                    DetailsBlockRole::None => *role = DetailsBlockRole::Inner { depth: 1 },
                    DetailsBlockRole::Inner { depth } => *depth += 1,
                    _ => {}
                }
            }
            if pure_close {
                roles[close_idx] = DetailsBlockRole::Close { open_id, open_idx };
            }
        }
    }
    roles
}

/// 每帧最多顺带首测多少个从没测过的离屏文本块。
///
/// 打开文档时所有块都没测过；以前首帧把它们一次全画出来量高度，等于整篇不做虚拟化：
/// 1MB 文档首帧要排版上万个块、卡住数秒，那一帧冲出的 GB 级缓冲高水位之后也不回落。
/// 现在每帧只多量一小批（离视口近的优先），其余先用估算高度，滚动锚点补偿负责修正位置。
/// 虚拟化每帧离屏首测上限：空闲后台首测取 48 块/帧（与基准一致，大幅减少大文档总渲染帧数）；
/// 动画进行期间由调用方传 0 完全让路，手动滚轮期间降至 4 块/帧保障 120–180Hz 零掉帧。
pub(super) const FIRST_MEASURE_PER_FRAME: usize = 48;

/// 虚拟化上下预渲染缓冲带（0.45 屏、夹在 260..=520px）：
/// 兼顾快速滚轮不露白与高刷屏（144/180Hz）低每帧排版/绘制开销。
pub(super) fn virtual_overscan_px(view_h: f32) -> f32 {
    (view_h * 0.45).clamp(260.0, 520.0)
}

/// 计算本帧虚拟化渲染掩码与各块纵向累计位置 `tops`，返回 `(各块是否要画, tops, 是否还有没首测完的块)`：
/// - 普通文本块：从没测过的分批首测（每帧最多 `first_measure_budget` 个），之后状态变更时按需重测、否则复用缓存高度；
/// - 含图片/Mermaid/公式/视频的异步块：开启虚拟化后仅在进入视口上下 1 屏窗口（或被光标/选区钉住）时渲染，
///   彻底避免单张图片加载触发全局 `REFRESH_EPOCH` 递增后把全篇离屏大图全部拉起下载与重排。
///
/// 规划只取决于各块的实测记录（有就用实测高度，没有就用估算并排队首测）、文档内容、估算行高和折叠隐藏；
/// 在屏块每帧排版后都会重量，记录过期的离屏块继续沿用旧高度，进视口后自然重量。
/// 遍历全文（大文档十几万块）的结果记在 `cache.plan` 里：上述输入没变时只重算上一帧以来实测记录有变的那几块，
/// 可见窗口用二分查找定位，纯滚动帧因此与文档大小基本无关。
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_virtual_blocks(
    doc: &RichDoc,
    cache: &mut MeasureCache,
    env: (u32, TextKey, u8, u32),
    scroll_top: f32,
    view_h: f32,
    virtual_on: bool,
    line_height: f32,
    pinned_blocks: &[Option<usize>],
    hidden_blocks: &[bool],
    first_measure_budget: usize,
) -> (Vec<bool>, Arc<Vec<f32>>, bool) {
    let total = doc.blocks.len();
    let is_hidden = |i: usize| hidden_blocks.get(i).copied().unwrap_or(false);

    if cache.env != env {
        // 不清空已有实测高度，仅递增 env_gen：离屏块继续沿用旧实测高度作稳定回退，
        // 避免最大化/缩放瞬间全篇退回粗估高度导致滚动条剧烈跳动，也避免离屏 500 块同时全量重排。
        cache.env = env;
        cache.env_gen = cache.env_gen.wrapping_add(1);
    }

    if cache.blocks.len() > total * 2 + 64 {
        let live: HashSet<u64> = doc.blocks.iter().map(RichBlock::id).collect();
        cache.blocks.prune(|id| live.contains(id));
    }

    let key = PlanKey {
        doc: (
            doc.revision,
            doc.defs_revision,
            total,
            doc.blocks.first().map_or(0, RichBlock::id),
            doc.blocks.last().map_or(0, RichBlock::id),
        ),
        line_height: line_height.to_bits(),
        virtual_on,
        hidden_sig: hidden_signature(hidden_blocks),
    };
    let dirty = cache.blocks.take_dirty();
    let reusable = match (&cache.plan, &dirty) {
        (Some(memo), Some(_)) => memo.key == key,
        _ => false,
    };

    if reusable {
        // 只有个别块的实测记录变了：重算这几块，再重做前缀和
        let mut memo = cache.plan.take().expect("checked above");
        let mut changed = false;
        let mut stale = false;
        for &(id, idx) in dirty.iter().flatten() {
            let Some(b) = doc.blocks.get(idx).filter(|b| b.id() == id) else {
                stale = true;
                break;
            };
            if is_hidden(idx) {
                continue;
            }
            let (height, first) = resolve_block_height(cache, b, line_height, virtual_on);
            if memo.heights[idx].to_bits() != height.to_bits() || memo.first_measure[idx] != first {
                memo.heights[idx] = height;
                memo.first_measure[idx] = first;
                changed = true;
            }
        }
        if !stale {
            if changed {
                fill_tops(&memo.heights, Arc::make_mut(&mut memo.tops));
                let first_measure = &memo.first_measure;
                memo.unmeasured.retain(|&i| first_measure[i]);
            }
            cache.plan = Some(memo);
        }
    } else {
        cache.plan = None;
    }

    if cache.plan.is_none() {
        let mut heights = Vec::with_capacity(total);
        let mut first_measure = Vec::with_capacity(total);
        let mut unmeasured = Vec::new();
        for (i, b) in doc.blocks.iter().enumerate() {
            let (height, first) = if is_hidden(i) {
                (0.0, false)
            } else {
                resolve_block_height(cache, b, line_height, virtual_on)
            };
            if first {
                unmeasured.push(i);
            }
            heights.push(height);
            first_measure.push(first);
        }
        let mut tops = Vec::with_capacity(total + 1);
        fill_tops(&heights, &mut tops);
        cache.plan = Some(PlanMemo { key, heights, tops: Arc::new(tops), first_measure, unmeasured });
    }
    let memo = cache.plan.as_ref().expect("plan filled above");
    // 共享而不是复制：大文档的这份表有几百 KB，每帧重新分配时系统可能每次都要重新给内存
    let tops = Arc::clone(&memo.tops);
    let mut render_flags = vec![!virtual_on; total];
    if !virtual_on {
        for (flag, &hidden) in render_flags.iter_mut().zip(hidden_blocks) {
            *flag = !hidden;
        }
    }

    if virtual_on {
        let overscan = virtual_overscan_px(view_h);
        let (lo, hi) = (scroll_top - overscan, scroll_top + view_h + overscan);
        // tops 单调不减：满足 `tops[i + 1] >= lo && tops[i] <= hi` 的块是连续一段
        let start = tops[1..].partition_point(|&bottom| bottom < lo);
        let end = tops[..total].partition_point(|&top| top <= hi);
        for (i, flag) in render_flags.iter_mut().enumerate().take(end).skip(start) {
            *flag = !is_hidden(i);
        }
        // 光标块和它前后一块（上下键要用到它们的排版）、选区锚点块总是画
        for i in pinned_blocks.iter().copied().flatten() {
            if !is_hidden(i)
                && let Some(flag) = render_flags.get_mut(i)
            {
                *flag = true;
            }
        }
        if first_measure_budget == 0 {
            let left = memo.unmeasured.iter().any(|&i| !render_flags[i]);
            return (render_flags, tops, left);
        }
        // 视口附近本来就要画的不占名额；剩下的按离虚拟窗口的距离挑一批顺带首测
        let mut unmeasured: Vec<usize> =
            memo.unmeasured.iter().copied().filter(|&i| !render_flags[i]).collect();
        let distance = |i: usize| {
            let (top, bottom) = (tops[i], tops[i + 1]);
            if bottom < lo { lo - bottom } else if top > hi { top - hi } else { 0.0 }
        };
        if unmeasured.len() > first_measure_budget {
            unmeasured.select_nth_unstable_by(first_measure_budget, |&a, &b| {
                distance(a).total_cmp(&distance(b))
            });
        }
        let left = unmeasured.len() > first_measure_budget;
        for &i in unmeasured.iter().take(first_measure_budget) {
            render_flags[i] = true;
        }
        return (render_flags, tops, left);
    }

    (render_flags, tops, false)
}

/// 单个（未被折叠隐藏的）块本帧采用的高度，以及它是否从没测过、需要首测：
/// 有实测记录就用（哪怕因状态、缩放或出图进度过期——离屏块沿用旧高度最稳，进视口后会重量），否则用估算。
/// 只有从没测过的文本块需要首测（分批进行，见 `FIRST_MEASURE_PER_FRAME`）；异步块只随虚拟窗口按需测。
fn resolve_block_height(
    cache: &MeasureCache,
    b: &RichBlock,
    line_height: f32,
    virtual_on: bool,
) -> (f32, bool) {
    match cache.blocks.get(&b.id()) {
        Some(m) => (m.height, false),
        None => (
            estimate_block_height(b, line_height),
            virtual_on && !block_has_async_content(b),
        ),
    }
}

/// 由各块高度算累计位置：内容列顶部留白 32px，块的位置从这里算起；末尾多一项是总高
fn fill_tops(heights: &[f32], tops: &mut Vec<f32>) {
    tops.clear();
    let mut acc = 32.0f32;
    for &h in heights {
        tops.push(acc);
        acc += h;
    }
    tops.push(acc);
}

/// 折叠隐藏情况的指纹（隐藏块的下标）
fn hidden_signature(hidden_blocks: &[bool]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (i, _) in hidden_blocks.iter().enumerate().filter(|(_, hidden)| **hidden) {
        h = (h ^ i as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^ hidden_blocks.len() as u64
}

/// 含脚注/引用式链接或本身是定义块时绑定 `doc.defs_revision`，确保定义增删改后布局缓存即时失效。
pub(super) fn block_defs_rev(block: &RichBlock, defs_rev: u64) -> u64 {
    let has_ref = |rt: &RichText| rt.facts().has_ref;
    let depends = match block {
        RichBlock::FootnoteDef { .. } | RichBlock::Definition { .. } => true,
        RichBlock::Table { headers, rows, .. } => {
            headers.iter().chain(rows.iter().flatten()).any(has_ref)
        }
        other => other.rich_text().is_some_and(has_ref),
    };
    if depends { defs_rev } else { 0 }
}

/// 滚动锚定这一帧要挪多少：锚点上方有块高度变了、且偏差超过一个设备像素才挪。
/// 取整留下的零头不随滚动变化，挪了下一帧还在，不能拿它修正，否则会一直往一个方向漂。
pub(super) fn anchor_correction(delta: f32, above_resized: bool, scale_factor: f32) -> Option<f32> {
    let device_px = 1.0 / scale_factor.max(0.5);
    (above_resized && delta.is_finite() && delta.abs() > device_px.max(0.5) + 0.01).then_some(delta)
}

/// 当上方展开态的 HTML/公式块收起时，提前计算补偿后的目标 `scroll_top`，
/// 保证当前视口内的锚点位置像素级不动、仅刷新滚动条。
pub(in crate::workspace) fn compensated_scroll_top_on_collapse(
    scroll_top: f32,
    expanded_height: f32,
    collapsed_height: f32,
    is_above_anchor: bool,
) -> Option<f32> {
    if !is_above_anchor || scroll_top <= 0.5 {
        return None;
    }
    let delta = collapsed_height - expanded_height;
    if !delta.is_finite() || delta.abs() <= 0.5 {
        return None;
    }
    let next = (scroll_top + delta).max(0.0);
    ((next - scroll_top).abs() > 0.5).then_some(next)
}

/// 整段由 `<sub>...</sub>` 包裹的说明/脚注段落（如 GitHub README 常见的基准环境小字说明），
/// 渲染时应用紧凑小号字号与行高，并随正文列宽自动折行，避免单行原子溢出右边界。
pub(super) fn is_sub_caption_paragraph(src: &str) -> bool {
    let t = src.trim();
    let bytes = t.as_bytes();
    if bytes.len() < 11 {
        return false;
    }
    if !bytes[..4].eq_ignore_ascii_case(b"<sub") {
        return false;
    }
    let Some(after_tag) = bytes.get(4).copied() else {
        return false;
    };
    if !matches!(after_tag, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
        return false;
    }
    let close_start = bytes.len() - 6;
    if !bytes[close_start..].eq_ignore_ascii_case(b"</sub>") {
        return false;
    }
    let Some(open_end) = t.find('>') else {
        return false;
    };
    if open_end >= close_start {
        return false;
    }
    !t[open_end + 1..close_start]
        .to_ascii_lowercase()
        .contains("</sub>")
}

/// 计算窗口最大化/还原/缩放后锚点在新视口中应保持的纵向距离（距视口顶部，px）：
/// - 原来就在顶部附近（≤ 80px，包括跨顶边的大块）：保持原顶部距离，放大/最大化后依然稳居原位不跳动；
/// - 原来在视口中部且仍能放进新视口安全区：保持原绝对像素距离，零跳动；
/// - 窗口被拉矮导致原绝对位置落到新视口底边之外：按原相对比例 `rel_y * new_view_h` 温和映射进可视安全区，绝不丢失光标。
pub(super) fn desired_resize_offset(prev_offset_from_top: f32, prev_rel_y: f32, new_view_h: f32) -> f32 {
    if new_view_h <= 40.0 {
        return 0.0;
    }
    let safe_bottom = (new_view_h - 64.0).max(24.0);
    if prev_offset_from_top <= 80.0 {
        prev_offset_from_top.min((new_view_h * 0.45).max(12.0))
    } else if prev_offset_from_top <= safe_bottom {
        prev_offset_from_top
    } else {
        (prev_rel_y.clamp(0.0, 1.0) * new_view_h).clamp(24.0, safe_bottom)
    }
}

#[cfg(test)]
mod virtual_tests {
    use super::*;
    use crate::workspace::types::{MeasureKey, Measured, quote_edges};

    /// 默认字号、行高、字重
    const TEXT: TextKey = (15.5f32.to_bits(), 25.0f32.to_bits(), 400.0f32.to_bits());

    /// 行高变了：没测过的块按新行高估，测过的沿用旧高度并记为过期，进视口后重量
    #[test]
    fn changing_the_line_height_reestimates_blocks_and_marks_measured_ones_stale() {
        use crate::markdown::style::{BODY_FONT_SIZE, body_line_height};

        let doc = RichDoc::from_markdown("# T\n\npara\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n```rs\nx\n```\n", None);
        let table = doc.blocks.iter().position(|b| matches!(b, RichBlock::Table { .. })).unwrap();
        let code = doc.blocks.iter().position(|b| matches!(b, RichBlock::CodeBlock { .. })).unwrap();
        let est = |ratio: f32| {
            let lh = body_line_height(BODY_FONT_SIZE, ratio);
            move |i: usize| estimate_block_height(&doc.blocks[i], lh)
        };
        let (low, default, high) = (est.clone()(1.3), est.clone()(1.6), est(2.2));
        assert_eq!(default(table), 143.0, "默认行高下和以前一样：20 + 3 行 × 41");
        for i in [1, table] {
            assert!(low(i) < default(i) && default(i) < high(i), "block {i}");
        }
        assert_eq!(low(code), high(code), "代码块不跟着变");

        let doc = RichDoc::from_markdown("one\n\ntwo\n", None);
        let mut cache = MeasureCache::default();
        let mut plan = |lh: f32, weight: f32| {
            let env = (820, (15.5f32.to_bits(), lh.to_bits(), weight.to_bits()), 0, 1.0f32.to_bits());
            let _ = plan_virtual_blocks(&doc, &mut cache, env, 0.0, 700.0, true, lh, &[], &[], 0);
            cache.env_gen
        };
        let first = plan(25.0, 400.0);
        assert_eq!(plan(25.0, 400.0), first, "没变就不重量");
        let taller = plan(34.0, 400.0);
        assert_ne!(taller, first);
        assert_ne!(plan(34.0, 300.0), taller, "字重会影响折行，也要重量");
    }

    #[test]
    fn scroll_anchor_ignores_rounding_leftovers_that_would_make_an_idle_page_creep() {
        // 125% 缩放下占位取整后和预计位置差一个设备像素（0.8px）：静止时每次光标闪烁都会走到这里
        assert_eq!(anchor_correction(-0.8, false, 1.25), None, "nothing above resized: leave the scroll alone");
        assert_eq!(anchor_correction(-0.8, true, 1.25), None, "one device pixel is rounding, not a layout change");
        assert_eq!(anchor_correction(-1.0, true, 1.0), None);
        assert_eq!(anchor_correction(0.5, true, 2.0), None);
        // 上方的块从估算换成实测、真的变高变矮了：照常修正
        assert_eq!(anchor_correction(-18.4, true, 1.25), Some(-18.4));
        assert_eq!(anchor_correction(2.0, true, 1.0), Some(2.0));
        assert_eq!(anchor_correction(f32::NAN, true, 1.0), None);
        // 同样的偏差如果上方没变化，说明不是排版变化引起的，挪了下一帧还会在
        assert_eq!(anchor_correction(-18.4, false, 1.25), None);
    }

    #[test]
    fn collapsing_html_block_above_viewport_compensates_scroll_without_jumping_anchor() {
        // 上方 HTML 块从 220px 回缩到 55px（-165px），当前滚在 2000px 处单击下方段落：
        // 滚动位置提前调整到 1835px，使视口锚点纹丝不动，仅滚动条长度变化
        assert_eq!(
            compensated_scroll_top_on_collapse(2000.0, 220.0, 55.0, true),
            Some(1835.0)
        );
        // 若滚动条距顶部不足 165px，钳制到 0 不出现负滚动
        assert_eq!(
            compensated_scroll_top_on_collapse(80.0, 220.0, 55.0, true),
            Some(0.0)
        );
        // 回缩块在目标下方时无需改动滚动位置
        assert_eq!(
            compensated_scroll_top_on_collapse(2000.0, 220.0, 55.0, false),
            None
        );
        // 已在顶部时不补偿
        assert_eq!(
            compensated_scroll_top_on_collapse(0.0, 220.0, 55.0, true),
            None
        );
    }

    #[test]
    fn offscreen_async_image_blocks_do_not_rerender_on_refresh_epoch() {
        let mut md = String::from("# Multi-Image Document\n\n");
        for i in 0..20 {
            md.push_str(&format!(
                "## Section {i}\n\nParagraph {i} text.\n\n![shot-{i}](https://example.com/{i}.png)\n\n"
            ));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let env = (1000, TEXT, 0, 1.0f32.to_bits());
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1), None, None];

        // Frame 0 (scroll_top = 0, view_h = 800): 离屏图片块不得被强制渲染
        let (flags0, tops0, _) = plan_virtual_blocks(
            &doc, &mut cache, env, 0.0, 800.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME,
        );
        let image_indices: Vec<usize> = doc
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| block_has_async_content(b).then_some(i))
            .collect();
        assert_eq!(image_indices.len(), 20);
        assert!(flags0[image_indices[0]], "top visible image must render");
        assert!(
            !flags0[*image_indices.last().unwrap()],
            "far off-screen image must NOT render on cold open"
        );

        // 假设最后一个图片块之前被测过（真实高度 450px），且现在用户在顶部（scroll_top = 0）
        let last_idx = *image_indices.last().unwrap();
        let last_block = &doc.blocks[last_idx];
        cache.blocks.insert(
            last_block.id(),
            Measured {
                key: MeasureKey {
                    block_fp: last_block.content_fingerprint(),
                    nest: doc.nest_of(last_idx).to_vec(),
                    edges: quote_edges(&doc, last_idx),
                    state: state_fn(last_idx, last_block.id()),
                    is_collapsible_raw: false,
                    epoch: 1,
                    defs_rev: 0,
                },
                env_gen: cache.env_gen,
                height: 450.0,
            },
        );

        // 顶部某张图解码完成 -> 全局 REFRESH_EPOCH 从 1 增至 2
        let (flags1, tops1, _) = plan_virtual_blocks(
            &doc, &mut cache, env, 0.0, 800.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME,
        );
        assert!(
            !flags1[last_idx],
            "off-screen image block must NOT re-render when global refresh_epoch increments"
        );
        // 离屏块即使 epoch 过期也必须沿用上次实测高度 450px，绝不退回估算值导致文档总高跳动
        assert!(
            ((tops1[last_idx + 1] - tops1[last_idx]) - 450.0).abs() < 0.01,
            "off-screen image block must preserve measured height across epoch bumps (got {}, prev {})",
            tops1[last_idx + 1] - tops1[last_idx],
            tops0[last_idx + 1] - tops0[last_idx]
        );
    }

    #[test]
    fn resize_preserves_top_line_and_offscreen_measured_heights() {
        // 1) 光标原在视口第一行（距顶 24px），最大化后视口增高到 1020px：仍牢牢锚定在距顶 24px
        assert_eq!(desired_resize_offset(24.0, 24.0 / 650.0, 1020.0), 24.0);
        // 2) 窗口高度缩小到 420px，原来在距顶 560px（rel_y = 0.7）的编辑行不会掉出底边，而是温和映射至安全区
        let shrunk = desired_resize_offset(560.0, 0.7, 420.0);
        assert!((24.0..=356.0).contains(&shrunk), "shrunk offset {shrunk} must remain visible");
        // 3) 排版列宽变化时仅递增 env_gen，离屏块保留旧实测高度且不会全篇同时强制重渲染
        let mut md = String::new();
        for i in 0..40 {
            md.push_str(&format!("## Heading {i}\n\nParagraph content line {i} for resize test.\n\n"));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1), None, None];
        let env_narrow = (760, TEXT, 0, 1.0f32.to_bits());
        let env_wide = (820, TEXT, 0, 1.0f32.to_bits());
        let _ = plan_virtual_blocks(&doc, &mut cache, env_narrow, 0.0, 700.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME);
        let far_idx = doc.blocks.len() - 1;
        let far_block = &doc.blocks[far_idx];
        cache.blocks.insert(
            far_block.id(),
            Measured {
                key: MeasureKey {
                    block_fp: far_block.content_fingerprint(),
                    nest: doc.nest_of(far_idx).to_vec(),
                    edges: quote_edges(&doc, far_idx),
                    state: state_fn(far_idx, far_block.id()),
                    is_collapsible_raw: false,
                    epoch: 0,
                    defs_rev: 0,
                },
                env_gen: cache.env_gen,
                height: 220.0,
            },
        );
        let prev_gen = cache.env_gen;
        let (flags_wide, tops_wide, _) =
            plan_virtual_blocks(&doc, &mut cache, env_wide, 0.0, 700.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME);
        assert_eq!(cache.env_gen, prev_gen + 1);
        assert!(
            !flags_wide[far_idx],
            "far off-screen previously-measured block must not force-rerender during resize"
        );
        assert!(
            ((tops_wide[far_idx + 1] - tops_wide[far_idx]) - 220.0).abs() < 0.01,
            "off-screen block must keep prior measured height as stable fallback across resize"
        );
    }

    #[test]
    fn cold_open_measures_offscreen_text_blocks_in_bounded_batches_nearest_first() {
        let mut md = String::new();
        for i in 0..400 {
            md.push_str(&format!("Paragraph {i} with some words to wrap.\n\n"));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let total = doc.blocks.len();
        let mut cache = MeasureCache::default();
        let env = (800, TEXT, 0, 1.0f32.to_bits());
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1)];
        let budget = 48;
        let mut frames = 0;
        loop {
            let (flags, _, left) = plan_virtual_blocks(
                &doc, &mut cache, env, 0.0, 800.0, true, 25.0, &pinned, &[], budget,
            );
            frames += 1;
            let rendered: Vec<usize> = (0..total).filter(|&i| flags[i]).collect();
            // 首帧：视口附近之外最多再画 budget 个，且挑的是紧接着虚拟窗口的那一批
            if frames == 1 {
                assert!(left, "a 400-block document cannot be fully measured in one frame");
                assert!(
                    rendered.windows(2).all(|p| p[1] == p[0] + 1),
                    "first batch must be contiguous with the viewport: {rendered:?}"
                );
                assert!(rendered.len() < 200, "cold open must not render the whole document ({})", rendered.len());
            }
            for i in rendered {
                let b = &doc.blocks[i];
                cache.blocks.insert(
                    b.id(),
                    Measured {
                        key: MeasureKey {
                            block_fp: b.content_fingerprint(),
                            nest: doc.nest_of(i).to_vec(),
                            edges: quote_edges(&doc, i),
                            state: state_fn(i, b.id()),
                            is_collapsible_raw: false,
                            epoch: 0,
                            defs_rev: block_defs_rev(b, doc.defs_revision),
                        },
                        env_gen: cache.env_gen,
                        height: 30.0,
                    },
                );
            }
            if !left {
                break;
            }
            assert!(frames <= total / budget + 2, "progressive measuring must converge");
        }
        assert!(doc.blocks.iter().all(|b| cache.blocks.contains_key(&b.id())));
    }

    #[test]
    fn memoized_plan_matches_full_recompute_across_scrolls_measurements_and_hiding() {
        let mut md = String::new();
        for i in 0..300 {
            md.push_str(&format!("Paragraph {i} with some words to wrap.

"));
            if i % 50 == 7 {
                md.push_str(&format!("![img-{i}](https://example.com/{i}.png)

"));
            }
        }
        let doc = RichDoc::from_markdown(&md, None);
        let total = doc.blocks.len();
        let env = (800, TEXT, 0, 1.0f32.to_bits());
        let key_for = |i: usize| MeasureKey {
            block_fp: doc.blocks[i].content_fingerprint(),
            nest: doc.nest_of(i).to_vec(),
            edges: quote_edges(&doc, i),
            state: [false; 10],
            is_collapsible_raw: false,
            epoch: 0,
            defs_rev: 0,
        };
        let mut cache = MeasureCache::default();
        let mut hidden = vec![false; total];
        // 一串帧：滚动、量出新高度、改已有高度、删记录、折叠隐藏切换
        for frame in 0..60usize {
            let scroll_top = (frame * 997 % 9000) as f32;
            if frame == 30 {
                hidden[10] = true;
                hidden[11] = true;
            }
            if frame == 45 {
                hidden[10] = false;
            }
            let pinned = [Some(frame % total), None];
            let got = plan_virtual_blocks(
                &doc, &mut cache, env, scroll_top, 700.0, true, 25.0, &pinned, &hidden, 16,
            );
            // 对照：同一份实测记录，丢掉规划缓存从头算
            let memo = cache.plan.take();
            let want = plan_virtual_blocks(
                &doc, &mut cache, env, scroll_top, 700.0, true, 25.0, &pinned, &hidden, 16,
            );
            if frame % 3 != 0 {
                cache.plan = memo;
            }
            assert_eq!(got.1, want.1, "tops differ at frame {frame}");
            assert_eq!(got.0, want.0, "render flags differ at frame {frame}");
            assert_eq!(got.2, want.2, "unmeasured-left differs at frame {frame}");
            // 模拟排版回写：画出来的块记下实测高度（随帧变化一点，部分块不变）
            for i in (0..total).filter(|&i| got.0[i]) {
                let height = 20.0 + ((i * 7 + frame / 10) % 13) as f32;
                cache.blocks.insert_at(
                    i,
                    doc.blocks[i].id(),
                    Measured { key: key_for(i), env_gen: cache.env_gen, height },
                );
            }
            if frame == 20 {
                cache.blocks.remove(&doc.blocks[3].id());
            }
        }
        // 纯滚动且所有块都测过：不再有改动，规划被复用
        let tops_before = cache.plan.as_ref().map(|m| m.tops.clone());
        let _ = plan_virtual_blocks(&doc, &mut cache, env, 4321.0, 700.0, true, 25.0, &[], &hidden, 16);
        assert_eq!(cache.plan.as_ref().map(|m| m.tops.clone()), tops_before);
    }

    /// 复杂度回归：首次规划（打开文档）随块数线性增长，滚动帧不能退化成每帧重扫全文再叠加别的开销。
    /// 默认忽略，`cargo test --release -- --ignored scaling_ --test-threads=1` 单独跑。
    #[test]
    #[ignore]
    fn scaling_plan_virtual_blocks_cold_open_and_scroll() {
        use crate::tests::scaling_tests::{assert_scales_linearly, best_of};
        let make = |sections: usize| {
            let mut md = String::new();
            for i in 0..sections {
                md.push_str(&format!("## H{i}\n\nParagraph {i} **b** [l](u).\n\n- item {i}\n\n"));
            }
            RichDoc::from_markdown(&md, None)
        };
        let env = (1000, TEXT, 0, 1.0f32.to_bits());
        let plan = |doc: &RichDoc, cache: &mut MeasureCache, top: f32| {
            let _ = plan_virtual_blocks(doc, cache, env, top, 800.0, true, 25.0, &[], &[], FIRST_MEASURE_PER_FRAME);
        };
        let cold = |doc: &RichDoc| {
            best_of(3, || {
                let mut cache = MeasureCache::default();
                plan(doc, &mut cache, 0.0);
            })
        };
        // 滚动帧：每块都已有实测高度（打开一会儿之后的常态），规划缓存命中，只剩二分定位可见窗口
        let scroll = |doc: &RichDoc| {
            let mut cache = MeasureCache::default();
            plan(doc, &mut cache, 0.0);
            for i in 0..doc.blocks.len() {
                let key = MeasureKey {
                    block_fp: doc.blocks[i].content_fingerprint(),
                    nest: doc.nest_of(i).to_vec(),
                    edges: quote_edges(doc, i),
                    state: [false; 10],
                    is_collapsible_raw: false,
                    epoch: 0,
                    defs_rev: 0,
                };
                let env_gen = cache.env_gen;
                cache.blocks.insert_at(i, doc.blocks[i].id(), Measured { key, env_gen, height: 24.0 });
            }
            plan(doc, &mut cache, 0.0);
            best_of(3, || {
                for f in 0..200usize {
                    plan(doc, &mut cache, (f * 7919 % 50_000) as f32);
                }
            })
        };
        let small = make(5_000);
        let large = make(20_000);
        let cold_large = cold(&large);
        assert_scales_linearly("plan_virtual_blocks cold open", cold(&small), cold_large);
        // 纯滚动帧走规划缓存：只剩二分定位和拷一份结果，应比整篇重新规划便宜得多。
        // 跟同一台机器上的冷规划比，不卡绝对时间；每帧退回整篇重算时两者会差不多。
        let per_frame = scroll(&large) / 200;
        eprintln!("plan_virtual_blocks at 20k sections: cold={cold_large:?} scroll frame={per_frame:?}");
        assert!(
            per_frame * 20 < cold_large,
            "scroll frame {per_frame:?} is not much cheaper than a cold plan {cold_large:?}: the plan memo is not being reused"
        );
    }

    #[test]
    fn multiblock_details_hides_inner_table_and_closer_when_collapsed_and_reveals_when_open() {
        let md = "# Demo\n\n<details>\n<summary>完整基准测试数据</summary>\n\n| A | B |\n| :--- | ---: |\n| x | 1 |\n\n</details>\n\nAfter.\n";
        let doc = RichDoc::from_markdown(md, None);
        // blocks: 0=Heading, 1=Html(<details>), 2=Table, 3=Html(</details>), 4=Paragraph(After.)
        assert_eq!(doc.blocks.len(), 5);
        let open_id = doc.blocks[1].id();
        let mut states = HashMap::new();

        // 默认折叠态：块 2（表格）与块 3（</details>）均隐藏且占 0 高度
        let collapsed_roles = compute_multiblock_details_roles(&doc, &states, 0, None);
        assert_eq!(
            collapsed_roles[1],
            DetailsBlockRole::Open {
                close_idx: 3,
                is_open: false
            }
        );
        assert_eq!(collapsed_roles[2], DetailsBlockRole::Hidden);
        assert_eq!(collapsed_roles[3], DetailsBlockRole::Hidden);
        let hidden: Vec<bool> = collapsed_roles
            .iter()
            .map(|r| matches!(r, DetailsBlockRole::Hidden))
            .collect();
        let mut cache = MeasureCache::default();
        let env = (820, TEXT, 0, 1.0f32.to_bits());
        let (flags, tops, _) =
            plan_virtual_blocks(&doc, &mut cache, env, 0.0, 800.0, true, 25.0, &[Some(0)], &hidden, FIRST_MEASURE_PER_FRAME);
        assert!(flags[1], "details header must render");
        assert!(!flags[2], "collapsed inner table must not render");
        assert!(!flags[3], "collapsed </details> closer must not render");
        assert_eq!(tops[3] - tops[2], 0.0, "collapsed table must occupy 0 height");
        assert_eq!(tops[4] - tops[3], 0.0, "collapsed closer must occupy 0 height");

        // 点击展开态：块 2 为 Inner，块 3 为 Close，两者都渲染并拥有正高度
        states.insert((open_id, 0), true);
        let open_roles = compute_multiblock_details_roles(&doc, &states, 0, None);
        assert_eq!(
            open_roles[1],
            DetailsBlockRole::Open {
                close_idx: 3,
                is_open: true
            }
        );
        assert_eq!(open_roles[2], DetailsBlockRole::Inner { depth: 1 });
        assert_eq!(
            open_roles[3],
            DetailsBlockRole::Close {
                open_id,
                open_idx: 1
            }
        );
    }

    #[test]
    fn sub_caption_detection_and_top_overlap_resize_offset() {
        assert!(is_sub_caption_paragraph(
            "<sub>Intel Core i5-12600KF / 31.8 GB RAM，复现命令：`cargo test`</sub>"
        ));
        assert!(is_sub_caption_paragraph("  <SUB>Caption text</SUB>  "));
        assert!(!is_sub_caption_paragraph("H<sub>2</sub>O is water"));
        assert!(!is_sub_caption_paragraph("<sub>a</sub> middle <sub>b</sub>"));
        // 多字节中文与 4 字节 Emoji 落在第 4 字节或末尾 6 字节边界上时绝不可 panic
        assert!(!is_sub_caption_paragraph("**📁 工作区目录与相对路径**"));
        assert!(!is_sub_caption_paragraph("你好世界，这是一个普通中文段落。"));
        assert!(!is_sub_caption_paragraph("<sub🎉多字节末尾测试📁"));
        assert!(!is_sub_caption_paragraph("<sub>未闭合的中文测试说明段落"));
        // 跨视口顶边的大块（负偏移）与贴顶 0px 锚点不再被错误抬升到 +12px 引起跳动
        assert_eq!(desired_resize_offset(0.0, 0.0, 720.0), 0.0);
        assert_eq!(desired_resize_offset(-36.0, 0.0, 720.0), -36.0);
    }

    #[test]
    fn zero_measure_budget_pauses_offscreen_premeasure_during_animations() {
        let mut md = String::new();
        for i in 0..300 {
            md.push_str(&format!("Paragraph {i} with sample text for animation frame budget.\n\n"));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let env = (820, TEXT, 0, 1.0f32.to_bits());
        let pinned = [Some(0), None, Some(1)];
        let (flags_paused, _, left_paused) =
            plan_virtual_blocks(&doc, &mut cache, env, 0.0, 900.0, true, 25.0, &pinned, &[], 0);
        let (flags_idle, _, _) = plan_virtual_blocks(
            &doc,
            &mut cache,
            env,
            0.0,
            900.0,
            true,
            25.0,
            &pinned,
            &[],
            FIRST_MEASURE_PER_FRAME,
        );
        let paused_count = flags_paused.iter().filter(|&&f| f).count();
        let idle_count = flags_idle.iter().filter(|&&f| f).count();
        assert!(left_paused, "unmeasured blocks must stay queued for resume after animation");
        assert_eq!(
            idle_count - paused_count,
            FIRST_MEASURE_PER_FRAME,
            "zero budget must skip all offscreen pre-measure blocks during active animation"
        );
    }
}
