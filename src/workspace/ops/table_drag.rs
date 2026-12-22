//! 按住表格行列把手拖动，整行/整列换位置（选中了几行几列就一起搬）。观感和块拖拽（block_drag.rs）一致：
//! - 拖起来的行列浮成一张卡片贴着指针走；落点处一块浅灰空位；中间的行列用弹簧滑开让位
//! - 松手后卡片滑进空位；按 Esc、拖离表格太远或落在原处则滑回去，文档不变
//! - 拖行时指针停在编辑区上下边缘会自动滚动，滚到表格两头为止
//! - 表头行不能拖，数据行也不能拖到表头上面（和「上移一行」「下移一行」同一套规则）
//!
//! 只在松手时改一次文档。拖动期间整张表换成这里的预览层：行高、列宽、每格文字的位置都在拖起来那一刻记下，
//! 只画视口里看得见的行，不再逐帧量整张表。动画停稳后换回正常的表格。

use std::ops::Range;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::{BlockNode, FlowPosition, RenderContext};
use gpui_kit::base::{StyledExt as _, Theme as BaseTheme};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement, IntoElement, MouseMoveEvent, ParentElement,
    Bounds, Pixels, Point, Rgba, Styled, TextStyleRefinement, Window, deferred, div, px, rgb,
};

use super::block_drag::{Fade, card_shadow, fade, neutral, slide, unit};
use super::table_ui::{CellSel, TableDrag, cell_addr};
use crate::markdown::TableAlign;
use crate::markdown::richtext::RichBlock;
use crate::markdown::style::TABLE_CELL_PAD_X;
use crate::ui::motion::{self, FrameSpring};
use crate::ui::theme::Palette;
use crate::ui::wysiwyg::TableEdges;
use crate::workspace::MarkdownWorkspace;
use gpui_kit::base::text::editor_host::Caret;

/// 按下后挪动超过这个距离才算开始拖
const MOVE_THRESHOLD: f32 = 3.0;
/// 指针离表格外框超过这么远就算拖到了表格外面，松手不挪
const LEAVE_DIST: f32 = 120.0;
/// 卡片在另一个方向上最多跟着指针偏这么多（越往外越拖不动）
const CROSS_LIMIT: f32 = 14.0;
/// 预览只画视口上下各多出这么多的行
const OVERSCAN: f32 = 80.0;
/// 一列至少这么宽（和 gpui-base 的表格一致）
const TABLE_COL_MIN: f32 = 48.0;
/// 表格文字比正文小一号（和 gpui-base 的表格一致）
const TABLE_FONT_SCALE: f32 = 14.0 / 15.0;

/// 把 `v[from]` 整段挪到插入点 `to`（按挪动前的下标）
fn move_span<T>(v: &mut [T], from: &Range<usize>, to: usize) {
    if to > from.end {
        v[from.start..to].rotate_left(from.len());
    } else if to < from.start {
        v[to..from.end].rotate_right(from.len());
    }
}

/// 挪到 `to` 以后这一段的新起始下标
fn moved_start(from: &Range<usize>, to: usize) -> usize {
    if to > from.start { to - from.len() } else { to }
}

/// 落点：把拖走的行列拿掉以后，离卡片前沿 `lead` 最近的那条分割线（`lo` 是最小的落点，行从 1 起，不越过表头）。
/// 分割线的位置不随当前落点变化，不会在两个落点之间来回跳。落在原处时为 None。
fn drop_at(lines: &[f32], span: &Range<usize>, lo: usize, lead: f32) -> Option<usize> {
    let size = lines[span.end] - lines[span.start];
    let gap = |k: usize| if k <= span.start { lines[k] } else { lines[k] - size };
    let k = (lo..=span.start)
        .chain(span.end..lines.len())
        .min_by(|&a, &b| (gap(a) - lead).abs().total_cmp(&(gap(b) - lead).abs()))?;
    (k != span.start && k != span.end).then_some(k)
}

/// 落在 `drop` 时第 `i` 行/列该滑开多少
fn line_shift(i: usize, span: &Range<usize>, drop: Option<usize>, size: f32) -> f32 {
    match drop {
        Some(d) if d > span.end && (span.end..d).contains(&i) => -size,
        Some(d) if d < span.start && (d..span.start).contains(&i) => size,
        _ => 0.0,
    }
}

/// 选中的行列能不能整段搬家：表头不动，全部选中时没有别处可去
pub(super) fn movable(cols: bool, span: &Range<usize>, nrows: usize, ncols: usize) -> bool {
    if cols {
        span.len() < ncols
    } else {
        span.start >= 1 && span.len() < nrows - 1
    }
}

/// 按表格的排版规则把列的起点算准：左对齐的文字离列左边 12px，右对齐的离下一条 1px 分割线 12px，居中的左右对称。
/// 夹在左对齐和右对齐之间、文字上看不出来的线，按各列内容宽度的比例估（富余的宽度就是这么分的）。
/// 传入的外侧两条线必须已经是准的。
pub(super) fn exact_cols(cells: &[(usize, Bounds<Pixels>)], aligns: &[TableAlign], cols: &mut Vec<f32>) {
    let n = cols.len() - 1;
    let align = |c: usize| aligns.get(c).copied().unwrap_or(TableAlign::None);
    let mut left = vec![f32::INFINITY; n];
    let mut right = vec![f32::NEG_INFINITY; n];
    let mut centers = vec![Vec::new(); n];
    for &(c, b) in cells {
        left[c] = left[c].min(f32::from(b.left()));
        right[c] = right[c].max(f32::from(b.right()));
        centers[c].push(f32::from(b.center().x));
    }
    if centers.iter().any(Vec::is_empty) {
        return;
    }
    let mid: Vec<f32> = centers
        .into_iter()
        .map(|mut v| {
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        })
        .collect();
    let mut known = vec![None; n + 1];
    (known[0], known[n]) = (Some(cols[0]), Some(cols[n]));
    for c in 1..n {
        if matches!(align(c), TableAlign::None | TableAlign::Left) {
            known[c] = Some(left[c] - TABLE_CELL_PAD_X);
        } else if align(c - 1) == TableAlign::Right {
            known[c] = Some(right[c - 1] + TABLE_CELL_PAD_X + 1.0);
        }
    }
    let centered = |c: usize| align(c) == TableAlign::Center;
    for c in (0..n - 1).filter(|&c| centered(c)) {
        if let (Some(l), None) = (known[c], known[c + 1]) {
            known[c + 1] = Some(2.0 * mid[c] - l + 1.0);
        }
    }
    for c in (1..n).rev().filter(|&c| centered(c)) {
        if let (None, Some(r)) = (known[c], known[c + 1]) {
            known[c] = Some(2.0 * mid[c] - r + if c + 1 < n { 1.0 } else { 0.0 });
        }
    }
    let content = |c: usize| (right[c] - left[c] + 2.0 * TABLE_CELL_PAD_X).max(TABLE_COL_MIN);
    let mut next = Vec::with_capacity(n + 1);
    let mut from = 0;
    for (to, end) in known.into_iter().enumerate() {
        let Some(end) = end else {
            continue;
        };
        if to > from {
            let start: f32 = next[from];
            let total: f32 = (from..to).map(content).sum();
            let mut x = start;
            for c in from..to - 1 {
                x += (end - start) * content(c) / total;
                let (lo, hi) = (right[c] + TABLE_CELL_PAD_X + 1.0, left[c + 1] - TABLE_CELL_PAD_X);
                next.push(if lo <= hi { x.clamp(lo, hi) } else { 0.5 * (lo + hi) });
            }
        }
        next.push(end);
        from = to;
    }
    if next.windows(2).all(|w| w[0] < w[1]) {
        *cols = next;
    }
}

/// 拖动和落位的动画状态。坐标都相对表格外框左上角。
pub(crate) struct TableMotion {
    block_id: u64,
    /// 对应的文档版本：文档在别处被改了就作废，直接画正常的表格
    rev: u64,
    cols: bool,
    /// 行列分割线，顺序和文档一致；每条线正好是下一行/列的起点
    edges: TableEdges,
    /// 每列的对齐方式
    aligns: Vec<TableAlign>,
    /// 每列内容至少要这么宽才折得和正常表格一样：(现有内容的最大宽度, 是不是都只有一行)。列太多挤不下时，
    /// 最后几列的内容比露出来的部分宽。整列都只有一行字时多给一点，取整误差不会让文字多折一行；有折行的列不能多给
    widths: Vec<(f32, bool)>,
    /// 表格外框的宽高
    frame: (f32, f32),
    /// 外框左上角在内容里的位置（窗口坐标减去滚动）
    origin: [f32; 2],
    /// 浮起来的行/列
    span: Range<usize>,
    /// 按下点到卡片前沿的距离
    grab: f32,
    /// 各行/列让位的位移
    shifts: Vec<FrameSpring<1>>,
    /// 松手后卡片的位置（主方向、另一个方向）
    card: FrameSpring<2>,
    lift: Fade,
    slot: FrameSpring<1>,
    slot_alpha: Fade,
    last: Option<Instant>,
}

impl TableMotion {
    fn lines(&self) -> &[f32] {
        if self.cols { &self.edges.cols } else { &self.edges.rows }
    }

    fn size(&self) -> f32 {
        let l = self.lines();
        l[self.span.end] - l[self.span.start]
    }

    fn drop_for(&self, lead: f32) -> Option<usize> {
        drop_at(self.lines(), &self.span, usize::from(!self.cols), lead)
    }

    /// 落点换了：中间的行列滑开，空位滑过去
    fn aim(&mut self, drop: Option<usize>) {
        let size = self.size();
        for (i, s) in self.shifts.iter_mut().enumerate() {
            s.target = [line_shift(i, &self.span, drop, size)];
        }
        let lines = self.lines();
        self.slot.target = [match drop {
            Some(d) if d > self.span.end => lines[d] - size,
            Some(d) => lines[d],
            None => lines[self.span.start],
        }];
    }

    /// 松手：`to` 是新位置（None 为取消）。换成新顺序，画面上的位置不变，再各自滑到位
    fn settle(&mut self, to: Option<usize>, card: [f32; 2]) {
        if let Some(to) = to {
            let from = self.span.clone();
            let mut seen: Vec<f32> = self.lines().iter().zip(&self.shifts).map(|(l, s)| l + s.pos[0]).collect();
            move_span(&mut seen, &from, to);
            move_span(&mut self.shifts, &from, to);
            let lines = if self.cols { &mut self.edges.cols } else { &mut self.edges.rows };
            let mut sizes: Vec<f32> = lines.windows(2).map(|w| w[1] - w[0]).collect();
            move_span(&mut sizes, &from, to);
            for (i, s) in sizes.iter().enumerate() {
                lines[i + 1] = lines[i] + s;
            }
            for (i, s) in self.shifts.iter_mut().enumerate() {
                s.pos = [seen[i] - lines[i]];
            }
            if self.cols {
                move_span(&mut self.aligns, &from, to);
                move_span(&mut self.widths, &from, to);
            }
            let start = moved_start(&from, to);
            self.span = start..start + from.len();
        }
        for (i, s) in self.shifts.iter_mut().enumerate() {
            s.target = [0.0];
            if self.span.contains(&i) {
                (s.pos, s.vel) = ([0.0], [0.0]);
            }
        }
        let home = self.lines()[self.span.start];
        self.card = slide(card, [home, 0.0]);
        self.slot.target = [home];
        self.slot_alpha.target = [0.0];
        self.lift.target = [0.0];
    }

    /// 走一帧；还有东西在动时返回 true
    fn step(&mut self, now: Instant, reduce: bool) -> bool {
        let dt = self
            .last
            .replace(now)
            .map_or(1.0 / 120.0, |l| now.saturating_duration_since(l).as_secs_f32().min(0.032));
        // 开了「减少动画」：各就各位，不滑动
        let dt = if reduce { 60.0 } else { dt };
        let mut moving = false;
        for s in self.shifts.iter_mut().filter(|s| !s.resting()) {
            moving |= s.step(dt);
        }
        moving |= self.card.step(dt) | self.lift.step(dt) | self.slot.step(dt) | self.slot_alpha.step(dt);
        if !moving {
            self.last = None;
        }
        moving
    }
}

/// 预览期间画行列把手要的东西
pub(super) struct MotionChrome {
    pub edges: TableEdges,
    pub cols: bool,
    /// 每行/列现在挪了多少（主方向、另一个方向）
    pub offsets: Vec<(f32, f32)>,
    pub lifted: Range<usize>,
}

impl MarkdownWorkspace {
    fn scroll_origin(&self) -> [f32; 2] {
        let (b, off) = (self.scroll_handle.bounds(), self.scroll_handle.offset());
        [f32::from(b.left() + off.x), f32::from(b.top() + off.y)]
    }

    /// 正拖着行列，或者松手后还没停稳
    pub(in crate::workspace) fn table_motion_active(&self) -> bool {
        self.table_motion.borrow().is_some()
    }

    /// 正拖着整行或整列
    pub(in crate::workspace) fn table_dragging(&self) -> bool {
        matches!(self.table_ui.drag, Some(TableDrag::Move { started: true, .. }))
    }

    /// 卡片现在的位置（主方向、另一个方向，相对表格外框）：拖着时贴着指针，松手后按弹簧
    fn table_card_pos(&self, m: &TableMotion) -> [f32; 2] {
        let Some(TableDrag::Move { origin, pointer, started: true, .. }) = self.table_ui.drag else {
            return m.card.pos;
        };
        let base = self.scroll_origin();
        let (x, y) = (f32::from(pointer.x), f32::from(pointer.y));
        let (dx, dy) = (x - f32::from(origin.x), y - f32::from(origin.y));
        let cross = |d: f32| motion::rubber_band(d, CROSS_LIMIT, 0.35);
        if m.cols {
            [x - base[0] - m.origin[0] - m.grab, cross(dy)]
        } else {
            [y - base[1] - m.origin[1] - m.grab, cross(dx)]
        }
    }

    /// 拖起来的那一刻：记下行列和每格文字的位置。上一帧画的还是预览、几何不全时返回 None，等下一次移动再试
    fn capture_table_motion(&self, cols: bool, span: Range<usize>, press: Point<Pixels>) -> Option<TableMotion> {
        let (idx, sel, nrows, ncols) = self.valid_table_sel()?;
        let RichBlock::Table { alignments, .. } = &self.doc.blocks[idx] else {
            return None;
        };
        let geom = self.table_geom.borrow();
        let geom = geom.as_ref().filter(|g| g.block_id == sel.block_id && g.live)?;
        let frame = *self.table_frames.borrow().get(&sel.block_id)?;
        let (fx, fy) = (f32::from(frame.left()), f32::from(frame.top()));
        let mut edges = geom.edges.clone();
        if edges.rows.len() != nrows + 1 || edges.cols.len() != ncols + 1 || span.end >= if cols { ncols + 1 } else { nrows + 1 } {
            return None;
        }
        // 列线已经是下一列的起点；行间 1px 的线原来取在正中，也挪到下一行的起点
        for y in &mut edges.rows[1..nrows] {
            *y += 0.5;
        }
        let aligns = (0..ncols).map(|c| alignments.get(c).copied().unwrap_or(TableAlign::None)).collect();
        let geoms = self.view_cache.geometries.borrow();
        let widths = (0..ncols)
            .map(|c| {
                (0..nrows)
                    .filter_map(|g| geoms.get(&self.doc.leaf_key_for(cell_addr(idx, g, c))?))
                    .fold((0.0, true), |(w, single): (f32, bool), g| {
                        let size = g.bounds().size;
                        let one_line = size.height < g.line_height() * 1.5;
                        (w.max(f32::from(size.width)), single && one_line)
                    })
            })
            .collect();
        let press = if cols { f32::from(press.x) } else { f32::from(press.y) };
        let grab = press - if cols { edges.cols[span.start] } else { edges.rows[span.start] };
        edges.rows.iter_mut().for_each(|y| *y -= fy);
        edges.cols.iter_mut().for_each(|x| *x -= fx);
        let start = if cols { edges.cols[span.start] } else { edges.rows[span.start] };
        Some(TableMotion {
            block_id: sel.block_id,
            rev: self.doc.revision,
            cols,
            shifts: vec![slide([0.0], [0.0]); if cols { ncols } else { nrows }],
            edges,
            aligns,
            widths,
            frame: (f32::from(frame.size.width), f32::from(frame.size.height)),
            origin: [fx - geom.scroll[0], fy - geom.scroll[1]],
            span,
            grab,
            card: slide([start, 0.0], [start, 0.0]),
            lift: fade(0.0, 1.0, motion::SPRING_LIFT),
            slot: slide([start], [start]),
            slot_alpha: fade(0.0, 1.0, motion::SPRING_SLOT_FADE),
            last: None,
        })
    }

    /// 按住能搬家的把手时的鼠标移动
    pub(super) fn table_move_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(TableDrag::Move { cols, span, origin, started, drop, click_idx, .. }) = self.table_ui.drag else {
            return;
        };
        let mut next = started;
        if !started {
            let moved = (event.position.x - origin.x).abs().max((event.position.y - origin.y).abs());
            if f32::from(moved) > MOVE_THRESHOLD
                && let Some(m) = self.capture_table_motion(cols, span.0..span.1 + 1, origin)
            {
                *self.table_motion.borrow_mut() = Some(m);
                self.table_ui.hover = None;
                next = true;
            }
        } else if !self.table_motion_active() {
            // 拖到一半文档或排版变了，预览已经作废
            self.table_ui.drag = None;
            cx.notify();
            return;
        }
        self.table_ui.drag =
            Some(TableDrag::Move { cols, span, origin, pointer: event.position, started: next, drop, click_idx });
        if next {
            self.refresh_table_drop();
            if !started {
                self.spawn_table_autoscroll(cx);
            }
            cx.notify();
        }
    }

    /// 正拖着时把指针挪到 `at`，重算落点
    pub(super) fn table_drag_point(&mut self, at: Point<Pixels>) {
        if let Some(TableDrag::Move { pointer, started: true, .. }) = &mut self.table_ui.drag {
            *pointer = at;
            self.refresh_table_drop();
        }
    }

    /// 按指针现在的位置重算落点
    fn refresh_table_drop(&mut self) {
        let Some(TableDrag::Move { pointer, drop, started: true, .. }) = self.table_ui.drag else {
            return;
        };
        let slot = self.table_motion.borrow();
        let Some(m) = slot.as_ref() else {
            return;
        };
        let base = self.scroll_origin();
        let (l, t) = (base[0] + m.origin[0], base[1] + m.origin[1]);
        let (x, y) = (f32::from(pointer.x), f32::from(pointer.y));
        let outside = (l - x).max(x - l - m.frame.0).max(t - y).max(y - t - m.frame.1);
        let next = if outside > LEAVE_DIST { None } else { m.drop_for(self.table_card_pos(m)[0]) };
        std::mem::drop(slot);
        if next == drop {
            return;
        }
        if let Some(TableDrag::Move { drop, .. }) = &mut self.table_ui.drag {
            *drop = next;
        }
        if let Some(m) = self.table_motion.borrow_mut().as_mut() {
            m.aim(next);
        }
    }

    /// 松手：到了新位置就把整行整列搬过去（一步撤销），否则滑回原处
    pub(super) fn drop_table_lines(&mut self, cols: bool, (a, b): (usize, usize), to: Option<usize>, cx: &mut Context<Self>) {
        let live = {
            let m = self.table_motion.borrow();
            m.as_ref().is_some_and(|m| m.rev == self.doc.revision)
        };
        let Some((idx, sel, ..)) = self.valid_table_sel().filter(|_| live) else {
            *self.table_motion.borrow_mut() = None;
            return;
        };
        let moved = to.and_then(|to| {
            if cols {
                self.doc.table_move_cols(idx, a..b + 1, to)
            } else {
                self.doc.table_move_rows(idx, a - 1..b, to - 1).map(|s| s + 1)
            }
        });
        if let Some(start) = moved {
            self.table_ui.sel = Some(CellSel::line(sel.block_id, cols, start, start + (b - a)));
            let addr = if cols { cell_addr(idx, 0, start) } else { cell_addr(idx, start, 0) };
            self.place_caret(addr, Caret::new(0), false);
        }
        self.settle_table_motion(to.filter(|_| moved.is_some()), cx);
    }

    /// 预览接着把卡片送到位。调用时 `table_ui.drag` 必须还在（卡片从指针处出发）
    fn settle_table_motion(&mut self, to: Option<usize>, cx: &mut Context<Self>) {
        let card = self.table_motion.borrow().as_ref().map(|m| self.table_card_pos(m));
        if let (Some(card), Some(m)) = (card, self.table_motion.borrow_mut().as_mut()) {
            m.settle(to, card);
            m.rev = self.doc.revision;
        }
        self.table_ui.drag = None;
        cx.notify();
    }

    /// 取消正在进行的把手拖动，选区留着。没在拖时返回 false
    pub(in crate::workspace) fn cancel_table_drag(&mut self, cx: &mut Context<Self>) -> bool {
        if !matches!(self.table_ui.drag, Some(TableDrag::Move { .. })) {
            return false;
        }
        self.settle_table_motion(None, cx);
        true
    }

    /// 拖动期间定时检查：指针停在编辑区上下边缘就滚动；滚过之后落点也要重算
    fn spawn_table_autoscroll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                if !this.update(cx, |ws, cx| ws.table_autoscroll_tick(cx)).unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn table_autoscroll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(TableDrag::Move { cols, pointer, started: true, drop, .. }) = self.table_ui.drag else {
            return false;
        };
        let Some((origin_y, h)) = self.table_motion.borrow().as_ref().map(|m| (m.origin[1], m.frame.1)) else {
            return false;
        };
        let mut scrolled = false;
        if !cols {
            // 表格那一头已经露出来了就不再滚
            let top = self.scroll_origin()[1] + origin_y;
            let view = self.scroll_handle.bounds();
            let y = f32::from(pointer.y);
            let up = y < f32::from(view.center().y);
            let more = if up { top < f32::from(view.top()) + 24.0 } else { top + h > f32::from(view.bottom()) - 24.0 };
            scrolled = more && self.edge_scroll_step(y);
        }
        self.refresh_table_drop();
        let changed = matches!(self.table_ui.drag, Some(TableDrag::Move { drop: now, .. }) if now != drop);
        if scrolled || changed {
            cx.notify();
        }
        true
    }

    /// 渲染开始时走一帧；停稳了或者对不上文档了就收掉预览，这一帧起画正常的表格
    pub(in crate::workspace) fn tick_table_motion(&self, window: &mut Window) {
        let mut slot = self.table_motion.borrow_mut();
        let Some(m) = slot.as_mut() else {
            return;
        };
        let same_width = self
            .table_frames
            .borrow()
            .get(&m.block_id)
            .is_some_and(|f| (f32::from(f.size.width) - m.frame.0).abs() < 0.6);
        if m.rev != self.doc.revision || !same_width {
            *slot = None;
            return;
        }
        if m.step(Instant::now(), self.last_reduce_motion) {
            window.request_animation_frame();
        } else if !self.table_dragging() {
            *slot = None;
        }
    }

    /// 预览期间行列把手跟着各自的行列走
    pub(super) fn table_motion_chrome(&self, block_id: u64) -> Option<MotionChrome> {
        let slot = self.table_motion.borrow();
        let m = slot.as_ref().filter(|m| m.block_id == block_id)?;
        let card = self.table_card_pos(m);
        let lead = card[0] - m.lines()[m.span.start];
        let offsets = m
            .shifts
            .iter()
            .enumerate()
            .map(|(i, s)| if m.span.contains(&i) { (lead, card[1]) } else { (s.pos[0], 0.0) })
            .collect();
        Some(MotionChrome { edges: m.edges.clone(), cols: m.cols, offsets, lifted: m.span.clone() })
    }

    /// 拖动和落位期间代替整张表的预览；没有动画时返回 None，照常画表格
    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace) fn render_table_motion(
        &self,
        block_id: u64,
        node: &BlockNode,
        rcx: &RenderContext,
        font_size: f32,
        pal: Palette,
        dark: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let slot = self.table_motion.borrow();
        let m = slot.as_ref().filter(|m| m.block_id == block_id)?;
        let BlockNode::Table(table) = node else {
            return None;
        };
        let (nrows, ncols) = (m.edges.rows.len() - 1, m.edges.cols.len() - 1);
        let card = self.table_card_pos(m);
        let border = rcx.style().border();
        let surface = BaseTheme::global(cx).tokens.colors.surface;
        let (fw, fh) = m.frame;
        // 视口在表格里的上下界
        let view = self.scroll_handle.bounds();
        let frame_top = self.scroll_origin()[1] + m.origin[1];
        let seen = f32::from(view.top()) - frame_top - OVERSCAN..f32::from(view.bottom()) - frame_top + OVERSCAN;
        let in_view = |top: f32, bottom: f32| bottom > seen.start && top < seen.end;

        let text_size = px(font_size * TABLE_FONT_SCALE);
        let rows: Vec<Vec<_>> = table.rows().map(Iterator::collect).collect();
        // 一格内容。`left`、`top` 是这一格在父元素里的位置
        let cell = |r: usize, c: usize, left: f32, top: f32, window: &mut Window, cx: &mut App| -> Option<AnyElement> {
            let para = BlockNode::Paragraph((*rows.get(r)?.get(c)?).clone());
            let line = if c + 1 < ncols { 1.0 } else { 0.0 };
            let w = m.edges.cols[c + 1] - m.edges.cols[c] - line - 2.0 * TABLE_CELL_PAD_X;
            // 多出来的宽度往外伸，对齐的那一边不动；按整个设备像素给，取整后文字不会偏
            let extra = if m.widths[c].1 { 2.0 / window.scale_factor() } else { 0.05 };
            let wide = w.max(m.widths[c].0) + extra;
            let out = match m.aligns[c] {
                TableAlign::Center => 0.5 * extra,
                TableAlign::Right => wide - w,
                TableAlign::None | TableAlign::Left => 0.0,
            };
            let h = m.edges.rows[r + 1] - m.edges.rows[r] - if r + 1 < nrows { 1.0 } else { 0.0 };
            let flow = FlowPosition::at(&[&para], 0, true);
            let content = window.with_text_style(
                Some(TextStyleRefinement { font_size: Some(text_size.into()), ..Default::default() }),
                |window| para.render_with_id(("tbl-drag-cell", r * ncols + c), flow, rcx, window, cx),
            );
            let mut el = div()
                .absolute()
                .left(px(left + TABLE_CELL_PAD_X - out))
                .top(px(top))
                .w(px(wide))
                .h(px(h))
                .flex()
                .flex_col()
                .justify_center()
                .child(content);
            el = match m.aligns[c] {
                TableAlign::Center => el.items_center(),
                TableAlign::Right => el.items_end(),
                TableAlign::None | TableAlign::Left => el,
            };
            if r == 0 {
                el = el.text_color(rcx.style().foreground()).refine_style(rcx.style().table_head());
            }
            Some(el.into_any_element())
        };
        let rule = |l: f32, t: f32, w: f32, h: f32| {
            div().absolute().left(px(l)).top(px(t)).w(px(w)).h(px(h)).bg(border).into_any_element()
        };

        // 贴着表格外框圆角的那几个角（左上、右上、左下、右下）
        let radius = rcx.style().table().corner_radii.top_left.map_or(0.0, |r| f32::from(r.to_pixels(window.rem_size())) - 1.0);
        let corners = |at: f32, size: f32| {
            let (first, last) = (at < 1.5, at + size > if m.cols { fw } else { fh } - 1.5);
            let r = |on: bool| if on { radius } else { 0.0 };
            if m.cols { [r(first), r(last), r(first), r(last)] } else { [r(first), r(first), r(last), r(last)] }
        };

        // 底层：不动的那个方向的分割线、落点空位、没被拖的行列
        let mut layer: Vec<AnyElement> = Vec::new();
        let (y0, y1) = (m.edges.rows[0], m.edges.rows[nrows]);
        let slot_a = unit(&m.slot_alpha);
        let (pos, size) = (m.slot.pos[0], m.size());
        let [tl, tr, bl, br] = corners(pos, size).map(px);
        let pad = div()
            .absolute()
            .bg(neutral(dark, 0.055 * slot_a))
            .rounded_tl(tl)
            .rounded_tr(tr)
            .rounded_bl(bl)
            .rounded_br(br);
        layer.push(if m.cols {
            pad.left(px(pos)).top(px(y0)).w(px(size)).h(px(y1 - y0)).into_any_element()
        } else {
            pad.left(px(1.0)).top(px(pos)).w(px(fw - 2.0)).h(px(size)).into_any_element()
        });
        if m.cols {
            for y in &m.edges.rows[1..nrows] {
                if in_view(*y, *y) {
                    layer.push(rule(1.0, y - 1.0, fw - 2.0, 1.0));
                }
            }
            // 空位尾边的线，跟着空位走
            if pos + size < fw - 1.5 {
                layer.push(motion::offset(pos + size - 1.0, 0.0, rule(0.0, y0, 1.0, y1 - y0)));
            }
            for c in (0..ncols).filter(|c| !m.span.contains(c)) {
                let (left, w) = (m.edges.cols[c], m.edges.cols[c + 1] - m.edges.cols[c]);
                let dx = m.shifts[c].pos[0];
                let mut strip = div().absolute().left(px(left)).top_0().w(px(w)).h(px(fh)).overflow_hidden();
                for r in 0..nrows {
                    if in_view(m.edges.rows[r], m.edges.rows[r + 1]) {
                        strip = strip.children(cell(r, c, 0.0, m.edges.rows[r], window, cx));
                    }
                }
                if left + w + dx < fw - 1.5 {
                    strip = strip.child(rule(w - 1.0, y0, 1.0, y1 - y0));
                }
                layer.push(motion::offset(dx, 0.0, strip));
            }
        } else {
            for x in &m.edges.cols[1..ncols] {
                layer.push(rule(x - 1.0, y0, 1.0, y1 - y0));
            }
            if pos + size < fh - 1.5 {
                layer.push(motion::offset(0.0, pos + size - 1.0, rule(1.0, 0.0, fw - 2.0, 1.0)));
            }
            for r in (0..nrows).filter(|r| !m.span.contains(r)) {
                let (top, h) = (m.edges.rows[r], m.edges.rows[r + 1] - m.edges.rows[r]);
                let dy = m.shifts[r].pos[0];
                if !in_view(top + dy, top + h + dy) {
                    continue;
                }
                let mut strip = div().absolute().left_0().top(px(top)).w(px(fw)).h(px(h));
                for (c, x) in m.edges.cols[..ncols].iter().enumerate() {
                    strip = strip.children(cell(r, c, *x, 0.0, window, cx));
                }
                if top + h + dy < fh - 1.5 {
                    strip = strip.child(rule(1.0, h - 1.0, fw - 2.0, 1.0));
                }
                layer.push(motion::offset(0.0, dy, strip));
            }
        }

        // 浮起来的卡片：底板随浮起略微放大、阴影渐显，画在最上层
        let l = m.lift.pos[0].max(0.0);
        let a = unit(&m.lift);
        let start = m.lines()[m.span.start];
        let (cw, ch) = if m.cols { (size, y1 - y0) } else { (fw - 2.0, size) };
        let raised: Hsla = if dark { rgb(0x2b2e34).into() } else { pal.paper_bg };
        let [tl, tr, bl, br] = corners(card[0], size).map(|r| px(r.max(8.0 * a)));
        let plate = div()
            .absolute()
            .top(px(-2.0 * l))
            .bottom(px(-2.0 * l))
            .left(px(-3.0 * l))
            .right(px(-3.0 * l))
            .rounded_tl(tl)
            .rounded_tr(tr)
            .rounded_bl(bl)
            .rounded_br(br)
            .border_1()
            .border_color(border.opacity(a))
            .bg(mix(surface, raised, a))
            .shadow(card_shadow(dark, a));
        let mut body = div().absolute().inset_0().overflow_hidden();
        for i in m.span.clone() {
            let at = m.lines()[i] - start;
            let end = m.lines()[i + 1] - start;
            // 多行多列之间的线照画；整张卡片的尾边只在落回表格中间时才有线
            let last = i + 1 == m.span.end;
            let tail = !last || start + end < if m.cols { fw } else { fh } - 1.5;
            let line_color = border.opacity(if last { 1.0 - a } else { 1.0 });
            if m.cols {
                for r in 0..nrows {
                    if in_view(m.edges.rows[r], m.edges.rows[r + 1]) {
                        body = body.children(cell(r, i, at, m.edges.rows[r] - y0, window, cx));
                    }
                }
                if tail {
                    body = body.child(div().absolute().left(px(end - 1.0)).top_0().w(px(1.0)).h(px(ch)).bg(line_color));
                }
            } else {
                for (c, x) in m.edges.cols[..ncols].iter().enumerate() {
                    body = body.children(cell(i, c, x - 1.0, at, window, cx));
                }
                if tail {
                    body = body.child(div().absolute().left_0().top(px(end - 1.0)).w(px(cw)).h(px(1.0)).bg(line_color));
                }
            }
        }
        if m.cols {
            for y in &m.edges.rows[1..nrows] {
                if in_view(*y, *y) {
                    body = body.child(rule(0.0, y - y0 - 1.0, cw, 1.0));
                }
            }
        } else {
            for x in &m.edges.cols[1..ncols] {
                body = body.child(rule(x - 2.0, 0.0, 1.0, ch));
            }
        }
        let (dx, dy) = if m.cols { (card[0], y0 + card[1]) } else { (1.0 + card[1], card[0]) };
        let clip = (f32::from(view.left()) - self.scroll_origin()[0] - m.origin[0], f32::from(view.top()) - frame_top);
        let card = div().absolute().left_0().top_0().w(px(cw)).h(px(ch)).child(plate).child(body);

        Some(
            div()
                .id(("tbl-drag", block_id))
                .relative()
                .w_full()
                .h(px(fh))
                .text_size(text_size)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(surface)
                        .border_1()
                        .border_color(border)
                        .refine_style(rcx.style().table()),
                )
                .child(div().absolute().inset_0().overflow_hidden().children(layer))
                // 卡片画在最上层，但不画出编辑区
                .child(
                    deferred(
                        div()
                            .absolute()
                            .left(px(clip.0))
                            .top(px(clip.1))
                            .w(view.size.width)
                            .h(view.size.height)
                            .overflow_hidden()
                            .child(motion::offset(dx - clip.0, dy - clip.1, card)),
                    )
                    .with_priority(1),
                )
                .into_any_element(),
        )
    }
}

/// 两个颜色按 `t` 混合
fn mix(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let (f, g) = (Rgba::from(from), Rgba::from(to));
    let at = |a: f32, b: f32| a + (b - a) * t;
    Rgba { r: at(f.r, g.r), g: at(f.g, g.g), b: at(f.b, g.b), a: at(f.a, g.a) }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表头 30，数据行 30、60、30、30（行高不等）
    const ROWS: [f32; 6] = [0.0, 30.0, 60.0, 120.0, 150.0, 180.0];

    fn motion(span: Range<usize>) -> TableMotion {
        let n = ROWS.len() - 1;
        let start = ROWS[span.start];
        TableMotion {
            block_id: 1,
            rev: 0,
            cols: false,
            edges: TableEdges { rows: ROWS.to_vec(), cols: vec![0.0, 100.0] },
            aligns: vec![TableAlign::None],
            widths: vec![(10.0, true)],
            frame: (100.0, 180.0),
            origin: [0.0; 2],
            span,
            grab: 0.0,
            shifts: vec![slide([0.0], [0.0]); n],
            card: slide([start, 0.0], [start, 0.0]),
            lift: fade(0.0, 1.0, motion::SPRING_LIFT),
            slot: slide([start], [start]),
            slot_alpha: fade(0.0, 1.0, motion::SPRING_SLOT_FADE),
            last: None,
        }
    }

    fn run(m: &mut TableMotion) {
        let mut now = Instant::now();
        for _ in 0..600 {
            now += Duration::from_millis(16);
            if !m.step(now, false) {
                return;
            }
        }
        panic!("never comes to rest");
    }

    #[test]
    fn drop_follows_the_card_and_ignores_the_original_place() {
        // 拖第 1 行（高 30）：卡片前沿离哪条缝近就落在哪
        assert_eq!(drop_at(&ROWS, &(1..2), 1, 30.0), None);
        assert_eq!(drop_at(&ROWS, &(1..2), 1, 59.0), None);
        assert_eq!(drop_at(&ROWS, &(1..2), 1, 61.0), Some(3));
        assert_eq!(drop_at(&ROWS, &(1..2), 1, 500.0), Some(5));
        // 数据行到不了表头上面
        assert_eq!(drop_at(&ROWS, &(3..4), 1, -200.0), Some(1));
        // 列可以拖到最前
        assert_eq!(drop_at(&ROWS, &(3..4), 0, -200.0), Some(0));
        // 多行一起拖
        assert_eq!(drop_at(&ROWS, &(1..3), 1, 65.0), Some(4));
        assert_eq!(drop_at(&ROWS, &(3..5), 1, 40.0), Some(1));
    }

    #[test]
    fn header_and_whole_selections_do_not_move() {
        assert!(!movable(false, &(0..1), 4, 3));
        assert!(!movable(false, &(0..2), 4, 3));
        assert!(movable(false, &(1..3), 4, 3));
        assert!(!movable(false, &(1..4), 4, 3));
        assert!(!movable(false, &(1..2), 2, 3));
        assert!(movable(true, &(0..1), 4, 3));
        assert!(!movable(true, &(0..3), 4, 3));
        assert!(!movable(true, &(0..1), 4, 1));
    }

    #[test]
    fn lines_between_make_room_and_the_slot_lands_where_the_row_will_be() {
        for (span, to) in [(1..2, 4), (1..2, 5), (4..5, 1), (3..4, 2), (1..3, 5), (3..5, 1)] {
            let mut m = motion(span.clone());
            m.aim(Some(to));
            run(&mut m);
            let seen: Vec<f32> = (0..5).map(|i| ROWS[i] + m.shifts[i].pos[0]).collect();
            let slot = m.slot.pos[0];
            m.settle(Some(to), [slot, 0.0]);
            // 换成新顺序以后，每行正好已经在自己的位置上
            assert!(m.shifts.iter().all(|s| s.pos[0].abs() < 0.01), "{span:?} -> {to}");
            assert!((m.edges.rows[m.span.start] - slot).abs() < 0.01);
            assert_eq!(m.edges.rows[5], 180.0);
            // 没被拖的行画面上不动
            let mut order: Vec<usize> = (0..5).collect();
            move_span(&mut order, &span, to);
            for (new, &old) in order.iter().enumerate().filter(|(_, old)| !span.contains(old)) {
                assert!((m.edges.rows[new] - seen[old]).abs() < 0.01);
            }
            assert_eq!(order[m.span.clone()], span.collect::<Vec<_>>());
        }
    }

    #[test]
    fn columns_are_exact_for_every_alignment() {
        use TableAlign::{Center, Left, None as Plain, Right};
        // 四列的起点 1、101、181、301，外框内侧到 400；每列两格宽窄不同的文字，按对齐方式摆好
        let truth = [1.0f32, 101.0, 181.0, 301.0, 400.0];
        let all = [Left, Center, Right, Plain];
        for code in 0..256usize {
            let aligns: Vec<TableAlign> = (0..4).map(|c| all[(code >> (2 * c)) & 3]).collect();
            let mut cells = Vec::new();
            for c in 0..4 {
                let (l, r) = (truth[c] + 12.0, truth[c + 1] - if c < 3 { 13.0 } else { 12.0 });
                // 窄的一格和正好占满的一格
                for w in [20.0, r - l] {
                    let x = match aligns[c] {
                        Center => 0.5 * (l + r - w),
                        Right => r - w,
                        _ => l,
                    };
                    cells.push((c, Bounds::new(gpui_kit::point(px(x), px(0.0)), gpui_kit::size(px(w), px(20.0)))));
                }
            }
            let mut cols = vec![1.0, 90.0, 190.0, 300.0, 400.0];
            exact_cols(&cells, &aligns, &mut cols);
            for (got, want) in cols.iter().zip(truth) {
                assert!((got - want).abs() < 0.01, "{aligns:?}: {cols:?}");
            }
        }
    }

    #[test]
    fn cancelling_brings_everything_home_in_the_old_order() {
        let mut m = motion(2..3);
        m.aim(Some(5));
        let mut now = Instant::now();
        for _ in 0..5 {
            now += Duration::from_millis(16);
            m.step(now, false);
        }
        m.settle(None, [140.0, 6.0]);
        run(&mut m);
        assert_eq!(m.edges.rows, ROWS);
        assert_eq!(m.span, 2..3);
        assert_eq!(m.card.pos, [60.0, 0.0]);
        assert!(m.shifts.iter().all(|s| s.pos == [0.0]) && m.lift.pos == [0.0] && m.slot_alpha.pos == [0.0]);
    }

    #[test]
    fn reduced_motion_settles_in_one_frame() {
        let mut m = motion(1..2);
        m.aim(Some(4));
        m.step(Instant::now(), true);
        assert!(!m.step(Instant::now(), true));
        assert_eq!(m.shifts[2].pos, [-30.0]);
        assert_eq!(m.lift.pos, [1.0]);
    }

    /// 预览用的重排和文档真正的挪动必须是同一个顺序
    #[test]
    fn preview_order_matches_the_document() {
        use crate::markdown::richtext::RichDoc;
        let md = "| h |\n| --- |\n| 1 |\n| 2 |\n| 3 |\n| 4 |\n";
        for a in 1..5usize {
            for b in a + 1..=5 {
                for to in 1..=5 {
                    let mut doc = RichDoc::from_markdown(md, None);
                    let depth = doc.undo_depth();
                    let moved = doc.table_move_rows(0, a - 1..b - 1, to - 1);
                    if (a..=b).contains(&to) {
                        assert!(moved.is_none() && doc.undo_depth() == depth);
                        continue;
                    }
                    let mut order: Vec<usize> = (0..5).collect();
                    move_span(&mut order, &(a..b), to);
                    assert_eq!(moved.map(|s| s + 1), Some(moved_start(&(a..b), to)));
                    let RichBlock::Table { rows, .. } = &doc.blocks[0] else { unreachable!() };
                    let texts: Vec<usize> = rows.iter().map(|r| r[0].to_markdown().parse().unwrap()).collect();
                    assert_eq!(order[1..], texts);
                    assert_eq!(doc.undo_depth(), depth + 1);
                    doc.undo();
                    assert_eq!(doc.to_markdown().trim(), md.trim());
                }
            }
        }
    }
}
