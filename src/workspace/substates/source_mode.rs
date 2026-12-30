//! 源码模式的同步、后台解析调度、跳转定位信标与大纲跟随状态。
//!
//! 源码编辑器本身（`EditorState` 实体）留在工作区上；这里放纯数据和调度判断，不依赖 GPUI 就能测。

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{
    LineDecoration, LineDecorationProvider, OverviewRulerDecorationCollection,
};
use gpui_kit::{App, Hsla, rgb};

use crate::ui::theme;

/// 切入源码 / 切回所见即所得 / 大纲跳转后的目标行信标高亮持续时间（820ms 柔和淡出）。
pub(in crate::workspace) const JUMP_BEACON_DURATION: Duration = Duration::from_millis(820);
/// 开启「减弱动态效果」时改用静默定格淡色提示，不做脉冲过渡。
pub(in crate::workspace) const JUMP_BEACON_REDUCED_DURATION: Duration = Duration::from_millis(450);

/// 统一的跳转信标淡出包络（0..55ms 柔和浮现 → 55..220ms 稳定锁定 → 220..820ms 三次方缓出归零）。
pub(in crate::workspace) fn jump_beacon_intensity(
    elapsed: Duration,
    reduced_motion: bool,
) -> f32 {
    if reduced_motion {
        return if elapsed < JUMP_BEACON_REDUCED_DURATION {
            0.75
        } else {
            0.0
        };
    }
    let secs = elapsed.as_secs_f32();
    let total = JUMP_BEACON_DURATION.as_secs_f32();
    if secs < 0.0 || secs >= total {
        return 0.0;
    }
    if secs < 0.055 {
        (secs / 0.055).clamp(0.0, 1.0)
    } else if secs < 0.220 {
        1.0
    } else {
        let u = ((secs - 0.220) / (total - 0.220)).clamp(0.0, 1.0);
        let rem = 1.0 - u;
        rem * rem * rem
    }
}

/// 源码模式切换/跳转后的瞬时目标行与所属块信标状态（共享给 `LineDecorationProvider` 零分配逐帧渲染）。
#[derive(Clone, Debug)]
pub(in crate::workspace) struct SourceJumpBeacon {
    pub(in crate::workspace) target_line: usize,
    pub(in crate::workspace) block_lines: Range<usize>,
    pub(in crate::workspace) started: Instant,
    pub(in crate::workspace) reduced_motion: bool,
}

impl SourceJumpBeacon {
    pub(in crate::workspace) fn intensity_at(&self, now: Instant) -> f32 {
        jump_beacon_intensity(now.saturating_duration_since(self.started), self.reduced_motion)
    }

    pub(in crate::workspace) fn is_active_at(&self, now: Instant) -> bool {
        self.intensity_at(now) > 0.002
    }
}

/// 源码模式下的跳转信标整行装饰器：
/// - `target_line` 铺一层高辨识度主题蓝柔和色带，切入瞬间把视线直接吸到对应行；
/// - 若目标块跨越多行（如代码块、表格、公式、引用），同块其余行铺更轻的底色框出完整上下文；
/// - 淡出归零后直接返回空切片，空闲零开销。
struct SourceBeaconLineProvider {
    beacon: Rc<RefCell<Option<SourceJumpBeacon>>>,
}

impl LineDecorationProvider for SourceBeaconLineProvider {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let guard = self.beacon.borrow();
        let Some(beacon) = guard.as_ref() else {
            return Vec::new();
        };
        let intensity = beacon.intensity_at(Instant::now());
        if intensity <= 0.002 || rows.is_empty() {
            return Vec::new();
        }
        let dark = theme::is_dark(cx);
        let accent = Hsla::from(rgb(0x006cca));
        let start = rows.start.max(beacon.block_lines.start.min(beacon.target_line));
        let end = rows.end.min(beacon.block_lines.end.max(beacon.target_line + 1));
        if start >= end {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(end - start);
        for row in start..end {
            let alpha = if row == beacon.target_line {
                (if dark { 0.30 } else { 0.21 }) * intensity
            } else {
                (if dark { 0.11 } else { 0.075 }) * intensity
            };
            out.push(LineDecoration::new(row).with_background(accent.opacity(alpha)));
        }
        out
    }
}

/// 构造源码模式跳转定位信标的 `LineDecorationProvider`。
pub(in crate::workspace) fn source_beacon_line_decoration_provider(
    beacon: Rc<RefCell<Option<SourceJumpBeacon>>>,
) -> Rc<dyn LineDecorationProvider> {
    Rc::new(SourceBeaconLineProvider { beacon })
}

/// 在已缓存的 `(block_index, source_line)` 标题行表中，用二分查找 `probe_line` 所处的最近章节标题块下标。
pub(in crate::workspace) fn resolve_source_outline_heading(
    heading_lines: &[(usize, usize)],
    probe_line: usize,
) -> Option<usize> {
    if heading_lines.is_empty() {
        return None;
    }
    let pos = heading_lines.partition_point(|&(_, line)| line <= probe_line);
    if pos == 0 {
        Some(heading_lines[0].0)
    } else {
        Some(heading_lines[pos - 1].0)
    }
}

/// 主页久置回收清空源码编辑器前记下的光标、选区和滚动位置，重新载入时放回去
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::workspace) struct ParkedSourceView {
    /// 与 `EditorState::selections` 相同：字节区间和光标是否在选区开头，第一个是活动选区
    pub(in crate::workspace) selections: Vec<(Range<usize>, bool)>,
    pub(in crate::workspace) scroll_y: f64,
    /// 记下 `scroll_y` 时的行高设置（字号的倍数），0 为没有记
    pub(in crate::workspace) line_ratio: f32,
}

/// 行高从 `from` 改成 `to`（字号的倍数）后，让顶部那一行留在顶部的滚动位置。
/// 源码编辑器的行高按整像素取整，要用取整后的行高换算，长文档才不会差出很多行
pub(in crate::workspace) fn rescaled_source_scroll(scroll_y: f64, font_size: f32, from: f32, to: f32) -> f64 {
    let (old, new) = ((font_size * from).round(), (font_size * to).round());
    if old < 1.0 { scroll_y } else { scroll_y / f64::from(old) * f64::from(new) }
}

#[derive(Default)]
pub(in crate::workspace) struct SourceModeState {
    /// 源码模式输入防抖序列号（避免逐键全量重解析与推送整文档撤销快照）
    pub(in crate::workspace) sync_seq: u64,
    /// 源码模式后台整篇解析正在跑（同一时间只跑一个）
    pub(in crate::workspace) parse_running: bool,
    /// 后台解析期间赶上一次输入停顿（记下当时的输入序号）：跑完若之后没再输入，立刻用最新源码补一次
    pub(in crate::workspace) parse_pending: Option<u64>,
    /// 上一次后台整篇解析的耗时（持续打字时强制解析的间隔按它放大）
    pub(in crate::workspace) parse_last: Duration,
    /// 源码里第一笔尚未同步进文档的编辑时间（或上次采用过期结果的时间）
    pub(in crate::workspace) unsynced_since: Option<Instant>,
    /// 源码模式上次文档字节长度（用于精确识别单键输入 `</` 触发 HTML 闭合标签自动补全）
    pub(in crate::workspace) prev_len: Cell<usize>,
    /// 源码编辑器已同步的 `(tab_id, doc.revision)`；未改文档反复切源码时跳过冗余 `set_value`
    pub(in crate::workspace) synced_key: Option<(u64, u64)>,
    /// 自上次同步入源码模式后用户是否实际编辑过源码；未编辑时切回 WYSIWYG 跳过整篇重解析
    pub(in crate::workspace) edited_since_sync: bool,
    /// 这次进源码模式之后，是否已经为“切进来之前的内容”记过一步撤销
    undo_marked: bool,
    /// 仍是源码模式、但源码编辑器在主页上被清空省内存了。此时编辑器里的空文本不是正文，
    /// 一切读写以 `doc` 为准，回到编辑区前由 `ensure_source_loaded` 重新载入
    pub(in crate::workspace) parked: Option<ParkedSourceView>,
    /// 进入源码模式的时间戳：停留超过 6 秒后延迟释放 WYSIWYG 图片 GPU 纹理，既保短时秒切又不常驻显存/系统内存
    pub(in crate::workspace) mode_entered_at: Option<Instant>,
    /// 源码编辑器上一帧用的行高（字号的倍数）；0 表示还没画过，或刚换了内容、滚动位置另有安排
    pub(in crate::workspace) drawn_line_ratio: Cell<f32>,
    /// 源码模式跳转定位信标（与 `EditorState` 的 `LineDecorationProvider` 共享）
    pub(in crate::workspace) beacon: Rc<RefCell<Option<SourceJumpBeacon>>>,
    /// 源码编辑器滚动条概览标尺上的定位标记集合（切入源码/跳转后在滚动条上标出目标块位置）
    pub(in crate::workspace) overview_ruler: OverviewRulerDecorationCollection,
    /// 概览标尺标记自动清除截止时间（比信标高亮略长，短时滚动也能一眼在滚动条找回原位）
    pub(in crate::workspace) ruler_clear_at: Option<Instant>,
    /// 软换行排版完成后对齐滚动的防重入序列号（快速连切/跳转时丢弃过期回调）
    pub(in crate::workspace) scroll_align_seq: u64,
    /// 全篇标题块对应的 `(block_index, 0-based source_line)` 缓存（供源码模式大纲 O(log H) 实时 Scroll-Spy）
    pub(in crate::workspace) heading_lines: Vec<(usize, usize)>,
    /// 上一次在源码编辑器中观测到的纵向滚动偏移与光标行，用于区分滚动与光标移动以驱动大纲跟随
    pub(in crate::workspace) last_observed_scroll_y: Cell<f64>,
    pub(in crate::workspace) last_observed_cursor_line: Cell<usize>,
}

impl SourceModeState {
    /// 刚切进源码模式（或换了文档）：之后第一次把源码采用进文档前要记一步撤销
    pub(in crate::workspace) fn start_undo_session(&mut self) {
        self.undo_marked = false;
    }

    /// 把源码采用进文档之前调用，返回这次要不要先记撤销。每次进源码模式只记一步：
    /// 不记的话，回到所见即所得按一次撤销，会连同切换之前的最后一次输入一起撤掉。
    pub(in crate::workspace) fn needs_undo_mark(&mut self) -> bool {
        !std::mem::replace(&mut self.undo_marked, true)
    }

    /// 记下一次源码编辑，返回这次编辑的输入序号（停顿计时器凭它判断期间有没有再输入）
    pub(in crate::workspace) fn note_edit(&mut self, now: Instant) -> u64 {
        if !self.edited_since_sync {
            self.unsynced_since = Some(now);
        }
        self.edited_since_sync = true;
        self.synced_key = None;
        self.sync_seq = self.sync_seq.wrapping_add(1);
        self.sync_seq
    }

    /// 编辑器已清空：正文改由文档持有，没有未同步的编辑，在等的停顿解析也不必再跑
    pub(in crate::workspace) fn park(&mut self, view: ParkedSourceView) {
        self.parked = Some(view);
        self.note_cleared();
    }

    /// 编辑器清空后复位同步状态
    pub(in crate::workspace) fn note_cleared(&mut self) {
        self.prev_len.set(0);
        self.heading_lines.clear();
        self.synced_key = None;
        self.edited_since_sync = false;
        self.unsynced_since = None;
        self.parse_pending = None;
    }

    /// 编辑器已换成文档版本 `key` 的全文，返回清空前记下的视图位置（没有清空过为 `None`）
    pub(in crate::workspace) fn note_loaded(&mut self, key: (u64, u64)) -> Option<ParkedSourceView> {
        self.synced_key = Some(key);
        self.edited_since_sync = false;
        self.parked.take()
    }

    /// 换了文档：清空前记下的位置属于旧文档，不能放到新文档上（编辑器仍是空的，标记要留着）
    pub(in crate::workspace) fn forget_parked_view(&mut self) {
        if let Some(view) = &mut self.parked {
            *view = ParkedSourceView::default();
        }
    }

    /// 持续打字（一直等不到 350ms 停顿）时，距第一笔未同步编辑或上次采用过期结果
    /// 已过 max(1s, 2 × 上次解析耗时)，就该强制解析一次，让大纲和统计跟上。
    pub(in crate::workspace) fn parse_due(&self, now: Instant) -> bool {
        let gap = Duration::from_secs(1).max(self.parse_last * 2);
        self.unsynced_since
            .is_some_and(|t| now.saturating_duration_since(t) >= gap)
    }

    /// 决定这次要不要开一个后台解析；要开就记为在跑并返回本次解析对应的输入序号。
    ///
    /// 编辑器里不是正文（`not_live`：已切回所见即所得，或在主页上清空了）或源码已全部同步时清掉补跑请求；解析在跑时，
    /// 停顿触发（`force == false`）只记一笔补跑，定时强制触发直接放弃。
    pub(in crate::workspace) fn begin_parse(&mut self, force: bool, not_live: bool) -> Option<u64> {
        if not_live || !self.edited_since_sync {
            self.parse_pending = None;
            return None;
        }
        if self.parse_running {
            if !force {
                self.parse_pending = Some(self.sync_seq);
            }
            return None;
        }
        self.parse_running = true;
        self.parse_pending = None;
        Some(self.sync_seq)
    }

    /// 后台解析回到 UI 线程：记为不在跑，并记下耗时
    pub(in crate::workspace) fn finish_parse(&mut self, elapsed: Duration) {
        self.parse_running = false;
        self.parse_last = elapsed;
    }

    /// 解析结果已采用进文档。期间没有新输入就记为已同步（`synced_key` 为采用后的文档缓存键），
    /// 否则仍记着源码有未同步的编辑，从 `now` 重新计时。
    pub(in crate::workspace) fn mark_adopted(&mut self, seq: u64, synced_key: (u64, u64), now: Instant) {
        if self.sync_seq == seq {
            self.edited_since_sync = false;
            self.synced_key = Some(synced_key);
            self.unsynced_since = None;
        } else {
            self.unsynced_since = Some(now);
        }
    }

    /// 取走补跑请求：停顿之后没再输入（序号没变）才需要立刻补一次解析
    pub(in crate::workspace) fn take_rerun(&mut self) -> bool {
        self.parse_pending.take() == Some(self.sync_seq)
    }

    /// 触发源码模式目标行/目标块定位信标高亮。
    pub(in crate::workspace) fn trigger_beacon(
        &mut self,
        target_line: usize,
        block_lines: Range<usize>,
        reduced_motion: bool,
    ) {
        let now = Instant::now();
        *self.beacon.borrow_mut() = Some(SourceJumpBeacon {
            target_line,
            block_lines,
            started: now,
            reduced_motion,
        });
        self.ruler_clear_at = Some(now + Duration::from_millis(2400));
    }

    /// 立即清除源码模式跳转信标与滚动条标尺标记。
    pub(in crate::workspace) fn clear_beacon(&mut self, cx: &mut App) {
        self.beacon.borrow_mut().take();
        self.ruler_clear_at = None;
        self.overview_ruler.clear(cx);
    }

    /// 源码跳转信标当前是否仍在缓出动画期间（供 120fps+ 动画帧驱动与内存调度退让检查）。
    pub(in crate::workspace) fn beacon_active(&self) -> bool {
        self.beacon
            .borrow()
            .as_ref()
            .is_some_and(|b| b.is_active_at(Instant::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_session_is_one_undo_step() {
        use crate::markdown::richtext::{LeafAddr, RichDoc};
        let src = "* a\n* b\n";
        let mut doc = RichDoc::from_markdown(src, None);
        doc.replace_in_leaf(LeafAddr::Block(0), 1..1, "1");
        let typed = doc.to_markdown();
        let mut s = SourceModeState::default();
        s.start_undo_session();
        // 源码模式里停顿了两次，各采用一次
        for md in ["* a1\n* b\n\nx\n", "* a1\n* b\n\nxy\n"] {
            if s.needs_undo_mark() {
                doc.push_undo();
            }
            doc.adopt_content(RichDoc::from_markdown(md, None));
        }
        doc.undo();
        assert_eq!(doc.to_markdown(), typed, "source edits go first, earlier typing stays");
        doc.undo();
        assert_eq!(doc.to_markdown(), src);
        s.start_undo_session();
        assert!(s.needs_undo_mark());
    }

    #[test]
    fn note_edit_starts_unsynced_clock_once() {
        let mut s = SourceModeState {
            synced_key: Some((1, 1)),
            ..Default::default()
        };
        let t0 = Instant::now();
        assert_eq!(s.note_edit(t0), 1);
        assert_eq!(s.unsynced_since, Some(t0));
        assert!(s.edited_since_sync && s.synced_key.is_none());
        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(s.note_edit(t1), 2);
        assert_eq!(s.unsynced_since, Some(t0), "第二笔编辑不重置计时起点");
    }

    #[test]
    fn parse_due_scales_with_last_parse_time() {
        let t0 = Instant::now();
        let mut s = SourceModeState::default();
        assert!(!s.parse_due(t0 + Duration::from_secs(10)), "没有未同步编辑");
        s.unsynced_since = Some(t0);
        assert!(!s.parse_due(t0 + Duration::from_millis(999)));
        assert!(s.parse_due(t0 + Duration::from_secs(1)));
        s.parse_last = Duration::from_millis(1500);
        assert!(!s.parse_due(t0 + Duration::from_millis(2999)));
        assert!(s.parse_due(t0 + Duration::from_secs(3)));
    }

    #[test]
    fn begin_parse_runs_one_at_a_time() {
        let mut s = SourceModeState::default();
        assert_eq!(s.begin_parse(false, false), None, "没编辑过不解析");
        let seq = s.note_edit(Instant::now());
        s.parse_pending = Some(0);
        assert_eq!(s.begin_parse(false, true), None, "所见即所得下不解析");
        assert_eq!(s.parse_pending, None);

        assert_eq!(s.begin_parse(false, false), Some(seq));
        assert!(s.parse_running);
        assert_eq!(s.begin_parse(true, false), None);
        assert_eq!(s.parse_pending, None, "强制触发赶上在跑直接放弃");
        assert_eq!(s.begin_parse(false, false), None);
        assert_eq!(s.parse_pending, Some(seq), "停顿触发赶上在跑记一笔补跑");

        s.finish_parse(Duration::from_millis(300));
        assert!(!s.parse_running);
        assert_eq!(s.parse_last, Duration::from_millis(300));
        assert!(s.take_rerun(), "之后没再输入：补跑");
        assert!(!s.take_rerun(), "补跑请求只取一次");
    }

    #[test]
    fn rerun_skipped_when_typing_continued() {
        let mut s = SourceModeState::default();
        s.note_edit(Instant::now());
        s.begin_parse(false, false);
        s.begin_parse(false, false);
        s.note_edit(Instant::now());
        s.finish_parse(Duration::ZERO);
        assert!(!s.take_rerun());
    }

    #[test]
    fn mark_adopted_syncs_only_without_newer_input() {
        let t0 = Instant::now();
        let mut s = SourceModeState::default();
        let seq = s.note_edit(t0);
        let later = t0 + Duration::from_secs(2);
        s.note_edit(t0 + Duration::from_secs(1));
        s.mark_adopted(seq, (1, 5), later);
        assert!(s.edited_since_sync && s.synced_key.is_none());
        assert_eq!(s.unsynced_since, Some(later), "过期结果从采用时重新计时");

        let seq = s.sync_seq;
        s.mark_adopted(seq, (1, 6), later);
        assert!(!s.edited_since_sync);
        assert_eq!(s.synced_key, Some((1, 6)));
        assert_eq!(s.unsynced_since, None);
    }

    #[test]
    fn park_marks_editor_empty_until_reloaded() {
        let mut s = SourceModeState { heading_lines: vec![(0, 0)], ..Default::default() };
        s.note_edit(Instant::now());
        s.begin_parse(false, false);
        s.begin_parse(false, false);
        let view = ParkedSourceView { selections: vec![(3..5, true)], scroll_y: -120.0, line_ratio: 1.65 };
        s.park(view.clone());
        assert!(s.parked.is_some() && s.synced_key.is_none() && !s.edited_since_sync);
        assert!(s.heading_lines.is_empty());
        assert!(!s.take_rerun(), "清空后不能再拿空编辑器去解析");
        assert_eq!(s.begin_parse(false, false), None);

        assert_eq!(s.note_loaded((1, 7)), Some(view), "重新载入时交还清空前的位置");
        assert_eq!(s.synced_key, Some((1, 7)));
        assert!(s.parked.is_none());
        assert_eq!(s.note_loaded((1, 8)), None, "位置只还一次");
    }

    #[test]
    fn changing_the_line_height_keeps_the_top_source_row() {
        // 15.5px：1.65 倍取整后每行 26px，2.2 倍行高对应源码 2.26875 倍、35px
        let to = 1.65 * (2.2 / 1.6);
        assert_eq!(rescaled_source_scroll(-26.0 * 9000.0, 15.5, 1.65, to), -35.0 * 9000.0);
        assert_eq!(rescaled_source_scroll(-26.0 * 9000.0, 15.5, 1.65, 1.65), -26.0 * 9000.0);
        // 没记下行高的（刚载入就停在主页）原样放回
        assert_eq!(rescaled_source_scroll(-40.0, 15.5, 0.0, to), -40.0);
    }

    #[test]
    fn switching_document_forgets_view_but_stays_parked() {
        let mut s = SourceModeState::default();
        s.forget_parked_view();
        assert!(s.parked.is_none(), "没清空过不会凭空标记成已清空");
        s.park(ParkedSourceView { selections: vec![(3..3, false)], scroll_y: -40.0, line_ratio: 1.65 });
        s.forget_parked_view();
        assert_eq!(s.parked, Some(ParkedSourceView::default()));
    }

    #[test]
    fn jump_beacon_envelope_rises_holds_fades_and_respects_reduce_motion() {
        assert_eq!(jump_beacon_intensity(Duration::ZERO, false), 0.0);
        assert!(jump_beacon_intensity(Duration::from_millis(30), false) > 0.4);
        assert_eq!(jump_beacon_intensity(Duration::from_millis(120), false), 1.0);
        let mid_fade = jump_beacon_intensity(Duration::from_millis(520), false);
        assert!(mid_fade > 0.05 && mid_fade < 0.5, "got {mid_fade}");
        assert_eq!(jump_beacon_intensity(JUMP_BEACON_DURATION, false), 0.0);

        assert!(jump_beacon_intensity(Duration::from_millis(100), true) > 0.5);
        assert_eq!(jump_beacon_intensity(JUMP_BEACON_REDUCED_DURATION, true), 0.0);
    }

    #[test]
    fn resolve_source_outline_heading_finds_nearest_preceding_heading() {
        let headings = vec![(0, 0), (4, 18), (9, 45), (15, 120)];
        assert_eq!(resolve_source_outline_heading(&[], 10), None);
        assert_eq!(resolve_source_outline_heading(&headings, 0), Some(0));
        assert_eq!(resolve_source_outline_heading(&headings, 17), Some(0));
        assert_eq!(resolve_source_outline_heading(&headings, 18), Some(4));
        assert_eq!(resolve_source_outline_heading(&headings, 44), Some(4));
        assert_eq!(resolve_source_outline_heading(&headings, 45), Some(9));
        assert_eq!(resolve_source_outline_heading(&headings, 999), Some(15));
    }
}
