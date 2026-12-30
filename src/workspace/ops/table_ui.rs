//! 表格行列把手、插入点与单元格区域选择：
//! - 光标在表格里时，表格上方画列把手、左侧画行把手；点一段选中整列/整行，Shift 点（或按住 Shift 拖）扩选
//! - 按住把手拖动，整行/整列挪到新位置；选中了多行多列就一起挪（见 table_drag.rs）。表头不参与挪行，从它拖起是扩选
//! - 把手段与段之间的小圆点是插入点，悬停变成「+」并画出插入线，点击就在那条线的位置插入行/列
//! - 从一个单元格拖到另一个单元格（或 Shift 点）选中矩形区域；Delete 清空/删除、Ctrl+C/X 复制成 Markdown 表格、Esc 取消
//!
//! 合并单元格、单元格底色、列宽拖动这些 GFM 存不下，不做。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::{
    App, Bounds, Context, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollHandle, Window, point, px, rgb, rgba, size,
};
use gpui_kit::base::text::editor_host::Caret;

use crate::markdown::richtext::{LeafAddr, RichBlock, RichText};
use crate::ui::motion;
use super::block_drag::neutral;
use super::table_drag::{self, MotionChrome};
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, TableEdit};
use crate::ui::wysiwyg::{SurfaceOverlay, TableEdges, table_edges};
use gpui_kit::{CursorStyle, fill};

/// 把手离表格外框的距离与粗细
const BAR_GAP: f32 = 4.0;
const BAR_W: f32 = 6.0;
/// 把手的命中范围：从外框往外这么宽（不超出表格上方的块间距，不抢上一行文字的点击）
const BAR_HIT: f32 = 13.0;
/// 插入点就在把手条上、两段之间的缝里；离分割线这么近算点在插入点上
const DOT_OFF: f32 = BAR_GAP + BAR_W / 2.0;
const DOT_HIT: f32 = 4.5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SelKind {
    Rows,
    Cols,
    Range,
}

/// 单元格选区。行号按表格网格算：0 是表头，`k` 是第 `k - 1` 个数据行。
/// `Rows` 只看行号，`Cols` 只看列号，`Range` 是 anchor 到 head 的矩形。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct CellSel {
    pub block_id: u64,
    pub kind: SelKind,
    pub anchor: (usize, usize),
    pub head: (usize, usize),
}

impl CellSel {
    fn span(a: usize, b: usize) -> Range<usize> {
        a.min(b)..a.max(b) + 1
    }

    /// 选区覆盖的行区间与列区间
    pub(crate) fn rect(&self, nrows: usize, ncols: usize) -> (Range<usize>, Range<usize>) {
        let rows = Self::span(self.anchor.0, self.head.0);
        let cols = Self::span(self.anchor.1, self.head.1);
        match self.kind {
            SelKind::Rows => (rows, 0..ncols),
            SelKind::Cols => (0..nrows, cols),
            SelKind::Range => (rows, cols),
        }
    }

    /// 选区是否已经覆盖整张表
    pub(crate) fn covers_all(&self, nrows: usize, ncols: usize) -> bool {
        self.rect(nrows, ncols) == (0..nrows, 0..ncols)
    }

    /// 行把手/列把手方向上选中的区间
    fn line_span(&self, cols: bool) -> Range<usize> {
        if cols {
            Self::span(self.anchor.1, self.head.1)
        } else {
            Self::span(self.anchor.0, self.head.0)
        }
    }

    pub(crate) fn line(block_id: u64, cols: bool, anchor: usize, head: usize) -> Self {
        let (kind, a, h) = if cols {
            (SelKind::Cols, (0, anchor), (0, head))
        } else {
            (SelKind::Rows, (anchor, 0), (head, 0))
        };
        Self {
            block_id,
            kind,
            anchor: a,
            head: h,
        }
    }
}

/// 选中的部分在窗口里的位置
#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::workspace) struct SelSpot {
    pub left: f32,
    pub top: f32,
    pub bottom: f32,
    /// 含表头那一行
    pub first_row: bool,
}

impl SelSpot {
    fn of(sel: &CellSel, nrows: usize, ncols: usize, edges: &TableEdges) -> Option<Self> {
        let (rows, cols) = sel.rect(nrows, ncols);
        Some(Self {
            left: *edges.cols.get(cols.start)?,
            top: *edges.rows.get(rows.start)?,
            bottom: *edges.rows.get(rows.end)?,
            first_row: rows.start == 0,
        })
    }
}

/// 表格操作的作用范围。行号同 [`CellSel`]：0 是表头。
#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::workspace) struct TableSpot {
    pub block_id: u64,
    pub idx: usize,
    pub rows: Range<usize>,
    pub cols: Range<usize>,
    pub nrows: usize,
    pub ncols: usize,
    /// `None`：没有单元格选区，就是光标所在的那一格
    pub kind: Option<SelKind>,
}

impl TableSpot {
    /// 不含表头，且删完至少还剩一行数据
    pub(in crate::workspace) fn can_remove_rows(&self) -> bool {
        self.rows.start >= 1 && self.rows.len() < self.nrows - 1
    }

    pub(in crate::workspace) fn can_remove_cols(&self) -> bool {
        self.cols.len() < self.ncols
    }

    /// 只按一列排序，而且至少要有两行数据
    pub(in crate::workspace) fn can_sort(&self) -> bool {
        self.cols.len() == 1 && self.nrows > 2
    }

    /// 能不能往前（上/左）或往后（下/右）挪一格；表头行不参与挪动
    pub(in crate::workspace) fn can_shift(&self, cols: bool, forward: bool) -> bool {
        match (cols, forward) {
            (true, false) => self.cols.start > 0,
            (true, true) => self.cols.end < self.ncols,
            (false, false) => self.rows.start >= 2,
            (false, true) => self.rows.start >= 1 && self.rows.end < self.nrows,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Zone {
    /// 第 `idx` 列/行的把手
    Bar { cols: bool, idx: usize },
    /// 第 `at` 条分割线上的插入点（列 `0..=列数`；行 `1..=总行数`，表头上面不能插）
    Insert { cols: bool, at: usize },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum TableDrag {
    /// 沿把手拖动扩选
    Bars { cols: bool },
    /// 按住能搬家的把手：没挪动松开就是单选这一段，挪动了就是整段搬家
    Move {
        cols: bool,
        span: (usize, usize),
        origin: Point<Pixels>,
        pointer: Point<Pixels>,
        started: bool,
        drop: Option<usize>,
        click_idx: usize,
    },
}

/// 表格单元格选区框的亚像素平滑过渡状态（内容坐标系，滚动零滞后）。
pub(crate) struct TableSelAnim {
    block_id: u64,
    l: Option<motion::Spring>,
    t: Option<motion::Spring>,
    r: Option<motion::Spring>,
    b: Option<motion::Spring>,
    alpha: motion::Spring,
}

impl Default for TableSelAnim {
    fn default() -> Self {
        Self {
            block_id: 0,
            l: None,
            t: None,
            r: None,
            b: None,
            alpha: motion::Spring::new(0.0, motion::SPRING_POPOVER),
        }
    }
}

#[derive(Default)]
pub(crate) struct TableUi {
    pub sel: Option<CellSel>,
    pub hover: Option<Zone>,
    pub drag: Option<TableDrag>,
    /// 在单元格里按下鼠标的位置：拖到别的格子就变成区域选择
    pub press_cell: Option<(LeafAddr, Caret)>,
    /// 选区蓝色外框的亚像素滑移与柔和显隐弹簧
    pub sel_anim: Rc<RefCell<TableSelAnim>>,
}

/// 上一帧画出来的表格行列分割线（窗口坐标）
pub(crate) struct TableGeom {
    pub block_id: u64,
    pub edges: TableEdges,
    /// 画这一帧时内容原点在窗口里的位置（随滚动变）
    pub scroll: [f32; 2],
    /// 画的是真正的表格，不是拖动预览
    pub live: bool,
}

pub(crate) type TableGeomSlot = Rc<RefCell<Option<TableGeom>>>;
/// 各表格块外框（含 1px 边框）的窗口坐标，排版时写入
pub(crate) type TableFrames = Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>;

pub(in crate::workspace) fn grid_row(row: Option<usize>) -> usize {
    row.map_or(0, |r| r + 1)
}

pub(in crate::workspace) fn cell_addr(block: usize, grow: usize, col: usize) -> LeafAddr {
    LeafAddr::TableCell {
        block,
        row: grow.checked_sub(1),
        col,
    }
}

/// `v` 落在 `edges` 的第几段（两头夹住）
fn seg_index(edges: &[f32], v: f32) -> usize {
    let n = edges.len().saturating_sub(1).max(1);
    (1..n).take_while(|&i| v >= edges[i]).count().min(n - 1)
}

/// 坐标落在哪个把手或插入点上
fn zone_at(edges: &TableEdges, p: Point<Pixels>) -> Option<Zone> {
    let (x, y) = (f32::from(p.x), f32::from(p.y));
    let nrows = edges.rows.len().checked_sub(1)?;
    let ncols = edges.cols.len().checked_sub(1)?;
    let (l, t) = (edges.cols[0], edges.rows[0]);
    let (r, b) = (edges.cols[ncols], edges.rows[nrows]);
    let in_col_strip = y >= t - BAR_HIT && y < t;
    let in_row_strip = x >= l - BAR_HIT && x < l;
    if in_col_strip && x >= l - DOT_HIT && x <= r + DOT_HIT
        && let Some(k) = (0..=ncols).find(|&k| (x - edges.cols[k]).abs() <= DOT_HIT)
    {
        return Some(Zone::Insert { cols: true, at: k });
    }
    if in_row_strip && y > t + DOT_HIT && y <= b + DOT_HIT
        && let Some(k) = (1..=nrows).find(|&k| (y - edges.rows[k]).abs() <= DOT_HIT)
    {
        return Some(Zone::Insert { cols: false, at: k });
    }
    if in_col_strip && x >= l && x <= r {
        return Some(Zone::Bar {
            cols: true,
            idx: seg_index(&edges.cols, x),
        });
    }
    if in_row_strip && y >= t && y <= b {
        return Some(Zone::Bar {
            cols: false,
            idx: seg_index(&edges.rows, y),
        });
    }
    None
}

struct ChromeColors {
    accent: Hsla,
    bar: Hsla,
    bar_hover: Hsla,
    dot: Hsla,
    on_accent: Hsla,
    /// 悬停在把手上时整行/整列的浅灰底
    wash: Hsla,
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(l), px(t)), size(px((r - l).max(0.0)), px((b - t).max(0.0))))
}

#[allow(clippy::too_many_arguments)]
fn paint_chrome(
    block_id: u64,
    edges: &TableEdges,
    sel: Option<CellSel>,
    hover: Option<Zone>,
    moving: Option<&MotionChrome>,
    sel_anim: &Rc<RefCell<TableSelAnim>>,
    scroll: &ScrollHandle,
    reduce_motion: bool,
    colors: &ChromeColors,
    window: &mut Window,
) {
    let nrows = edges.rows.len() - 1;
    let ncols = edges.cols.len() - 1;
    let (l, t) = (edges.cols[0], edges.rows[0]);
    let (r, b) = (edges.cols[ncols], edges.rows[nrows]);

    // 选区底色和描边：内容坐标系下亚像素弹簧滑移与柔和淡出，滚动页面零滞后
    let sb = scroll.bounds();
    let off = scroll.offset();
    let ox = f32::from(sb.origin.x + off.x);
    let oy = f32::from(sb.origin.y + off.y);
    {
        let mut anim = sel_anim.borrow_mut();
        if let Some(sel) = sel {
            let (rr, cc) = sel.rect(nrows, ncols);
            let tl = edges.cols[cc.start] - ox;
            let tt = edges.rows[rr.start] - oy;
            let tr = edges.cols[cc.end] - ox;
            let tb = edges.rows[rr.end] - oy;
            let snap = reduce_motion
                || anim.block_id != block_id
                || anim.alpha.value() < 0.02
                || anim.l.is_none();
            anim.block_id = block_id;
            if snap {
                anim.l = Some(motion::Spring::new(tl, motion::SPRING_CARET).with_rest(motion::PIXEL_REST));
                anim.t = Some(motion::Spring::new(tt, motion::SPRING_CARET).with_rest(motion::PIXEL_REST));
                anim.r = Some(motion::Spring::new(tr, motion::SPRING_CARET).with_rest(motion::PIXEL_REST));
                anim.b = Some(motion::Spring::new(tb, motion::SPRING_CARET).with_rest(motion::PIXEL_REST));
            } else {
                if let Some(s) = anim.l.as_mut() && (s.target() - tl).abs() > 0.25 {
                    s.animate_to_with(tl, motion::SPRING_CARET);
                }
                if let Some(s) = anim.t.as_mut() && (s.target() - tt).abs() > 0.25 {
                    s.animate_to_with(tt, motion::SPRING_CARET);
                }
                if let Some(s) = anim.r.as_mut() && (s.target() - tr).abs() > 0.25 {
                    s.animate_to_with(tr, motion::SPRING_CARET);
                }
                if let Some(s) = anim.b.as_mut() && (s.target() - tb).abs() > 0.25 {
                    s.animate_to_with(tb, motion::SPRING_CARET);
                }
            }
            if reduce_motion {
                anim.alpha.jump(1.0);
            } else if (anim.alpha.target() - 1.0).abs() > 0.01 {
                anim.alpha.animate_to_with(1.0, motion::SPRING_POPOVER);
            }
        } else if anim.block_id == block_id && anim.alpha.target() > 0.01 {
            if reduce_motion {
                anim.alpha.jump(0.0);
            } else {
                anim.alpha.animate_to_with(0.0, motion::SPRING_LEAVE);
            }
        }

        let alpha = anim.alpha.value().clamp(0.0, 1.0);
        let moving = anim.alpha.is_moving()
            || anim.l.as_ref().is_some_and(|s| s.is_moving())
            || anim.t.as_ref().is_some_and(|s| s.is_moving())
            || anim.r.as_ref().is_some_and(|s| s.is_moving())
            || anim.b.as_ref().is_some_and(|s| s.is_moving());
        if moving {
            window.request_animation_frame();
        }
        if anim.block_id == block_id
            && alpha > 0.01
            && let (Some(sl), Some(st), Some(sr), Some(sb_s)) = (&anim.l, &anim.t, &anim.r, &anim.b)
        {
            let area = rect(sl.value() + ox, st.value() + oy, sr.value() + ox, sb_s.value() + oy);
            window.paint_quad(
                fill(area, colors.accent.opacity(0.10 * alpha))
                    .border_widths(px(1.5))
                    .border_color(colors.accent.opacity(alpha)),
            );
        }
    }

    let selected = |cols: bool, i: usize| {
        sel.is_some_and(|s| {
            let kind_ok = match s.kind {
                SelKind::Cols => cols,
                SelKind::Rows => !cols,
                SelKind::Range => false,
            };
            kind_ok && s.line_span(cols).contains(&i)
        })
    };
    let bar_color = |cols: bool, i: usize| {
        if selected(cols, i) {
            colors.accent
        } else if hover == Some(Zone::Bar { cols, idx: i }) {
            colors.bar_hover
        } else {
            colors.bar
        }
    };
    // 指着没选中的把手：先用浅灰底标出按下去会选中、会拖走的是哪一行/列
    if let Some(Zone::Bar { cols, idx }) = hover
        && moving.is_none()
        && !selected(cols, idx)
        && idx < if cols { ncols } else { nrows }
    {
        let area = if cols {
            rect(edges.cols[idx], t, edges.cols[idx + 1], b)
        } else {
            rect(l, edges.rows[idx], r, edges.rows[idx + 1])
        };
        window.paint_quad(fill(area, colors.wash));
    }
    // 拖动行列时把手跟着各自的行列走：(主方向, 另一个方向)
    let shift = |cols: bool, i: usize| {
        moving
            .filter(|m| m.cols == cols)
            .and_then(|m| m.offsets.get(i).copied())
            .unwrap_or((0.0, 0.0))
    };
    let bar_color = |cols: bool, i: usize| match moving {
        Some(m) if m.cols == cols && m.lifted.contains(&i) => colors.accent,
        _ => bar_color(cols, i),
    };
    let radius = px(BAR_W / 2.0);
    // 拖着的那几段画在别的上面
    let order = |cols: bool, n: usize| {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|i| moving.is_some_and(|m| m.cols == cols && m.lifted.contains(i)));
        order
    };
    // 列把手：每列一段，段与段之间留 2px
    for c in order(true, ncols) {
        let (dx, dy) = shift(true, c);
        let seg = rect(
            edges.cols[c] + 1.0 + dx,
            t - BAR_GAP - BAR_W + dy,
            edges.cols[c + 1] - 1.0 + dx,
            t - BAR_GAP + dy,
        );
        window.paint_quad(fill(seg, bar_color(true, c)).corner_radii(radius));
    }
    for g in order(false, nrows) {
        let (dy, dx) = shift(false, g);
        let seg = rect(
            l - BAR_GAP - BAR_W + dx,
            edges.rows[g] + 1.0 + dy,
            l - BAR_GAP + dx,
            edges.rows[g + 1] - 1.0 + dy,
        );
        window.paint_quad(fill(seg, bar_color(false, g)).corner_radii(radius));
    }

    // 插入点：平时是小圆点，悬停变成带「+」的圆钮并画出插入线
    let dot = |cx: f32, cy: f32, active: bool, window: &mut Window| {
        if active {
            let rad = 8.0;
            window.paint_quad(fill(rect(cx - rad, cy - rad, cx + rad, cy + rad), colors.accent).corner_radii(px(rad)));
            window.paint_quad(fill(rect(cx - 4.0, cy - 0.75, cx + 4.0, cy + 0.75), colors.on_accent));
            window.paint_quad(fill(rect(cx - 0.75, cy - 4.0, cx + 0.75, cy + 4.0), colors.on_accent));
        } else {
            let rad = 1.5;
            window.paint_quad(fill(rect(cx - rad, cy - rad, cx + rad, cy + rad), colors.dot).corner_radii(px(rad)));
        }
    };
    if moving.is_none() {
        for (k, &x) in edges.cols.iter().enumerate().take(ncols + 1) {
            let active = hover == Some(Zone::Insert { cols: true, at: k });
            dot(x, t - DOT_OFF, active, window);
            if active {
                window.paint_quad(fill(rect(x - 1.0, t, x + 1.0, b), colors.accent));
            }
        }
        for (g, &y) in edges.rows.iter().enumerate().take(nrows + 1).skip(1) {
            let active = hover == Some(Zone::Insert { cols: false, at: g });
            dot(l - DOT_OFF, y, active, window);
            if active {
                window.paint_quad(fill(rect(l, y - 1.0, r, y + 1.0), colors.accent));
            }
        }
    }
}

impl MarkdownWorkspace {
    /// 单元格选区还对得上文档（撤销、外部改动后可能对不上）时返回 `(块下标, 选区, 总行数, 列数)`
    pub(in crate::workspace) fn valid_table_sel(&self) -> Option<(usize, CellSel, usize, usize)> {
        let sel = self.table_ui.sel?;
        let idx = self.doc.blocks.iter().position(|b| b.id() == sel.block_id)?;
        let RichBlock::Table { headers, rows, .. } = &self.doc.blocks[idx] else {
            return None;
        };
        let (nrows, ncols) = (rows.len() + 1, headers.len());
        let max_r = sel.anchor.0.max(sel.head.0);
        let max_c = sel.anchor.1.max(sel.head.1);
        let ok = match sel.kind {
            SelKind::Rows => max_r < nrows,
            SelKind::Cols => max_c < ncols,
            SelKind::Range => max_r < nrows && max_c < ncols,
        };
        ok.then_some((idx, sel, nrows, ncols))
    }

    /// 要显示行列把手的表格：有单元格选区的那张，否则是光标所在的那张
    pub(in crate::workspace) fn active_table(&self) -> Option<(usize, u64)> {
        if self.mode != EditorViewMode::Wysiwyg || self.show_home {
            return None;
        }
        if let Some((idx, sel, ..)) = self.valid_table_sel() {
            return Some((idx, sel.block_id));
        }
        let Some(LeafAddr::TableCell { block, .. }) = self.cursor_leaf else {
            return None;
        };
        match self.doc.blocks.get(block)? {
            RichBlock::Table { id, .. } => Some((block, *id)),
            _ => None,
        }
    }

    fn table_dims(&self, idx: usize) -> Option<(usize, usize)> {
        match self.doc.blocks.get(idx)? {
            RichBlock::Table { headers, rows, .. } => Some((rows.len() + 1, headers.len())),
            _ => None,
        }
    }

    /// 坐标落在当前表格的哪个把手/插入点上（用上一帧画出来的位置）
    pub(in crate::workspace) fn table_zone_at(&self, p: Point<Pixels>) -> Option<(usize, u64, Zone)> {
        let (idx, block_id) = self.active_table()?;
        let geom = self.table_geom.borrow();
        let geom = geom.as_ref().filter(|g| g.block_id == block_id)?;
        zone_at(&geom.edges, p).map(|z| (idx, block_id, z))
    }

    /// 换文档、切模式时清掉表格交互状态
    pub(in crate::workspace) fn reset_table_ui(&mut self) {
        self.table_ui = TableUi::default();
        *self.table_motion.borrow_mut() = None;
        *self.table_geom.borrow_mut() = None;
        self.table_frames.borrow_mut().clear();
    }

    /// 编辑区鼠标样式：能拖的把手上是张开的手，拖动整行整列时握住；插入点和表头行把手是手形
    pub(in crate::workspace) fn table_ui_cursor(&self) -> Option<CursorStyle> {
        match self.table_ui.drag {
            Some(TableDrag::Move { started: true, .. }) => Some(CursorStyle::ClosedHand),
            Some(_) => Some(CursorStyle::PointingHand),
            None => self.table_ui.hover.map(|z| match z {
                Zone::Bar { cols, idx } if cols || idx > 0 => CursorStyle::OpenHand,
                _ => CursorStyle::PointingHand,
            }),
        }
    }

    /// 本帧要画的表格把手。没有活动表格时顺便清掉上一帧的几何，鼠标就不会点到看不见的把手
    pub(in crate::workspace) fn table_chrome_overlay(&self, pal: Palette, dark: bool) -> Option<SurfaceOverlay> {
        let slot = self.table_geom.clone();
        let Some((idx, block_id)) = self.active_table() else {
            *slot.borrow_mut() = None;
            return None;
        };
        let Some(RichBlock::Table { alignments, headers, rows, .. }) = self.doc.blocks.get(idx) else {
            *slot.borrow_mut() = None;
            return None;
        };
        let (nrows, ncols) = (rows.len() + 1, headers.len());
        let mut cells = Vec::with_capacity(nrows * ncols);
        for g in 0..nrows {
            for c in 0..ncols {
                let addr = cell_addr(idx, g, c);
                if let Some(key) = self.doc.leaf_key_for(addr) {
                    cells.push((g.checked_sub(1), c, key));
                }
            }
        }
        let aligns = alignments.clone();
        let frames = self.table_frames.clone();
        let moving = self.table_motion_chrome(block_id);
        // 选区框等卡片落稳了再画
        let sel = self.valid_table_sel().map(|(_, s, ..)| s).filter(|_| moving.is_none());
        let hover = self.table_ui.hover;
        let sel_anim = self.table_ui.sel_anim.clone();
        let scroll = self.scroll_handle.clone();
        let reduce_motion = self.last_reduce_motion;
        let colors = ChromeColors {
            accent: pal.accent,
            bar: if dark { rgba(0xffffff1f).into() } else { rgb(0xe2e8f0).into() },
            bar_hover: if dark { rgba(0xffffff40).into() } else { rgb(0xc4cdd8).into() },
            dot: if dark { rgba(0xffffff38).into() } else { rgb(0xcbd5e1).into() },
            on_accent: rgb(0xffffff).into(),
            wash: neutral(dark, 0.045),
        };
        Some(Box::new(move |geoms, window, _cx| {
            let (sb, off) = (scroll.bounds(), scroll.offset());
            let origin = [f32::from(sb.left() + off.x), f32::from(sb.top() + off.y)];
            // 拖动预览只画了看得见的格子，行列位置用拖起来时记下的
            if let Some(m) = moving {
                let frame = frames.borrow().get(&block_id).map(|f| (f32::from(f.left()), f32::from(f.top())));
                *slot.borrow_mut() = frame.map(|(x, y)| {
                    let edges = TableEdges {
                        rows: m.edges.rows.iter().map(|v| v + y).collect(),
                        cols: m.edges.cols.iter().map(|v| v + x).collect(),
                    };
                    paint_chrome(
                        block_id, &edges, None, None, Some(&m), &sel_anim, &scroll, reduce_motion, &colors, window,
                    );
                    TableGeom { block_id, edges, scroll: origin, live: false }
                });
                return;
            }
            let entries: Vec<_> = cells
                .iter()
                .filter_map(|&(row, col, key)| geoms.get(&key).map(|g| (row, col, key, g.bounds())))
                .collect();
            let frame_x = frames
                .borrow()
                .get(&block_id)
                .map(|f| (f32::from(f.left()), f32::from(f.right())));
            let edges = (entries.len() == cells.len())
                .then(|| table_edges(&entries, &aligns, frame_x))
                .flatten()
                .filter(|e| e.rows.len() == nrows + 1 && e.cols.len() == ncols + 1);
            let Some(mut edges) = edges else {
                *slot.borrow_mut() = None;
                return;
            };
            if frame_x.is_some() {
                let cells: Vec<_> = entries.iter().map(|e| (e.1, e.3)).collect();
                table_drag::exact_cols(&cells, &aligns, &mut edges.cols);
            }
            paint_chrome(
                block_id,
                &edges,
                sel,
                hover,
                None,
                &sel_anim,
                &scroll,
                reduce_motion,
                &colors,
                window,
            );
            *slot.borrow_mut() = Some(TableGeom { block_id, edges, scroll: origin, live: true });
        }))
    }

    /// 鼠标按下先看是不是点在表格把手/插入点上，是的话处理完返回 true
    pub(in crate::workspace) fn table_ui_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((idx, block_id, zone)) = self.table_zone_at(event.position) else {
            return false;
        };
        let Some((nrows, ncols)) = self.table_dims(idx) else {
            return false;
        };
        self.dragging = false;
        self.table_ui.press_cell = None;
        self.selected_image = None;
        // 上一次拖动还在落位：直接到位
        *self.table_motion.borrow_mut() = None;
        match zone {
            Zone::Insert { cols: true, at } => {
                self.doc.table_insert_col(idx, at);
                let grow = match self.cursor_leaf {
                    Some(LeafAddr::TableCell { block, row, .. }) if block == idx => grid_row(row),
                    _ => 0,
                };
                self.table_ui.sel = None;
                self.table_ui.hover = None;
                self.place_caret(cell_addr(idx, grow, at), Caret::new(0), false);
            }
            Zone::Insert { cols: false, at } => {
                self.doc.table_insert_row(idx, at - 1);
                self.trigger_flow_expand(idx + 1, None, cx);
                let col = match self.cursor_leaf {
                    Some(LeafAddr::TableCell { block, col, .. }) if block == idx => col.min(ncols - 1),
                    _ => 0,
                };
                self.table_ui.sel = None;
                self.table_ui.hover = None;
                self.place_caret(cell_addr(idx, at, col), Caret::new(0), false);
            }
            Zone::Bar { cols, idx: i } => {
                let kind = if cols { SelKind::Cols } else { SelKind::Rows };
                let same = self
                    .valid_table_sel()
                    .map(|(_, s, ..)| s)
                    .filter(|s| s.block_id == block_id && s.kind == kind);
                if let Some(s) = same.filter(|_| event.modifiers.shift) {
                    let anchor = if cols { s.anchor.1 } else { s.anchor.0 };
                    self.table_ui.sel = Some(CellSel::line(block_id, cols, anchor, i));
                    self.table_ui.drag = Some(TableDrag::Bars { cols });
                } else {
                    // 按在选区里就连同选区一起拖；没选中的（或选区带着表头、选了全部，整个搬不动）先单选这一段，接着拖就是搬它
                    let span = same
                        .map(|s| s.line_span(cols))
                        .filter(|s| s.contains(&i) && table_drag::movable(cols, s, nrows, ncols));
                    let movable = span.is_some() || table_drag::movable(cols, &(i..i + 1), nrows, ncols);
                    if span.is_none() {
                        self.table_ui.sel = Some(CellSel::line(block_id, cols, i, i));
                    }
                    let span = span.map_or((i, i), |s| (s.start, s.end - 1));
                    self.table_ui.drag = Some(if movable {
                        TableDrag::Move {
                            cols,
                            span,
                            origin: event.position,
                            pointer: event.position,
                            started: false,
                            drop: None,
                            click_idx: i,
                        }
                    } else {
                        TableDrag::Bars { cols }
                    });
                }
                // 光标放进选区第一格，当前块就是这张表（工具条、撤销都按它来）
                let (rr, cc) = self.table_ui.sel.map_or((0..1, 0..1), |s| s.rect(nrows, ncols));
                self.place_caret(cell_addr(idx, rr.start, cc.start), Caret::new(0), false);
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
        true
    }

    /// 拖动把手、整行整列搬家，以及悬停高亮；拖动中返回 true（调用方不再处理文字拖选）
    pub(in crate::workspace) fn table_ui_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        if let Some(drag) = self.table_ui.drag {
            if event.pressed_button != Some(MouseButton::Left) {
                // 在编辑区外松开了鼠标，没收到抬起事件：当作取消
                if !self.cancel_table_drag(cx) {
                    self.table_ui.drag = None;
                    cx.notify();
                }
                return true;
            }
            if matches!(drag, TableDrag::Move { .. }) {
                self.table_move_drag(event, cx);
                return true;
            }
            let geom = self.table_geom.borrow();
            let Some(edges) = geom.as_ref().map(|g| g.edges.clone()) else {
                return true;
            };
            drop(geom);
            match drag {
                TableDrag::Bars { cols } => {
                    let i = if cols {
                        seg_index(&edges.cols, f32::from(event.position.x))
                    } else {
                        seg_index(&edges.rows, f32::from(event.position.y))
                    };
                    if let Some(mut s) = self.table_ui.sel {
                        let next = if cols { (s.head.0, i) } else { (i, s.head.1) };
                        if s.head != next {
                            s.head = next;
                            self.table_ui.sel = Some(s);
                            cx.notify();
                        }
                    }
                }
                TableDrag::Move { .. } => {}
            }
            return true;
        }
        if event.pressed_button.is_some() {
            return false;
        }
        let hover = self.table_zone_at(event.position).map(|(_, _, z)| z);
        if hover != self.table_ui.hover {
            self.table_ui.hover = hover;
            cx.notify();
        }
        false
    }

    /// 松开鼠标：结束把手拖动；整行整列拖到了新位置就真正挪过去
    pub(in crate::workspace) fn table_ui_mouse_up(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.table_ui.drag else {
            self.table_ui.press_cell = None;
            return false;
        };
        if let TableDrag::Move { cols, span, started, drop, click_idx, .. } = drag {
            if started {
                self.drop_table_lines(cols, span, drop, cx);
            } else if let Some((_, sel, ..)) = self.valid_table_sel() {
                self.table_ui.sel = Some(CellSel::line(sel.block_id, cols, click_idx, click_idx));
            }
        }
        self.table_ui.drag = None;
        cx.notify();
        true
    }

    /// 在编辑区外面（标题栏、状态栏、侧边栏）松开鼠标：拖着的把手也要收尾，离表格太远照样算取消
    pub(in crate::workspace) fn table_ui_mouse_up_out(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        self.table_drag_point(event.position);
        if self.table_ui.drag.is_some() && self.table_ui_mouse_up(cx) {
            self.dragging = false;
        }
    }

    /// 拖选文字时跨到同一张表的另一个格子：改成单元格区域选择。处理了返回 true
    pub(in crate::workspace) fn table_drag_into_cell(&mut self, addr: LeafAddr, cx: &mut Context<Self>) -> bool {
        let Some((press_addr, press_caret)) = self.table_ui.press_cell else {
            return false;
        };
        if let (
            LeafAddr::TableCell { block: b0, row: r0, col: c0 },
            LeafAddr::TableCell { block: b1, row: r1, col: c1 },
        ) = (press_addr, addr)
            && b0 == b1 && (r0, c0) != (r1, c1)
        {
            let Some(block_id) = self.doc.blocks.get(b0).map(|b| b.id()) else {
                return false;
            };
            let sel = CellSel {
                block_id,
                kind: SelKind::Range,
                anchor: (grid_row(r0), c0),
                head: (grid_row(r1), c1),
            };
            if self.table_ui.sel != Some(sel) {
                self.table_ui.sel = Some(sel);
                self.place_caret(press_addr, press_caret, false);
                cx.notify();
            }
            return true;
        }
        // 回到起点格子或拖出了表格：恢复成普通文字选区
        if self.table_ui.sel.take().is_some() {
            cx.notify();
        }
        false
    }

    /// 选中整张表的所有单元格；光标留在原处，原来的文字选区收起
    pub(in crate::workspace) fn select_whole_table(&mut self, idx: usize) {
        let Some(RichBlock::Table { headers, rows, .. }) = self.doc.blocks.get(idx) else {
            return;
        };
        let (nrows, ncols) = (rows.len() + 1, headers.len());
        if ncols == 0 {
            return;
        }
        let block_id = self.doc.blocks[idx].id();
        if let Some(addr) = self.cursor_leaf {
            self.place_caret(addr, self.cursor_head, false);
        }
        self.table_ui.sel = Some(CellSel {
            block_id,
            kind: SelKind::Range,
            anchor: (0, 0),
            head: (nrows - 1, ncols - 1),
        });
    }

    /// Shift 点同一张表的另一个格子：从光标所在格（或已有区域的起点）到这里选成矩形
    pub(in crate::workspace) fn table_shift_click(&mut self, prev: Option<CellSel>, addr: LeafAddr) -> bool {
        let LeafAddr::TableCell { block, row, col } = addr else {
            return false;
        };
        let Some(block_id) = self.doc.blocks.get(block).map(|b| b.id()) else {
            return false;
        };
        let anchor = match (prev, self.cursor_leaf) {
            (Some(s), _) if s.block_id == block_id && s.kind == SelKind::Range => s.anchor,
            (_, Some(LeafAddr::TableCell { block: b, row: r, col: c })) if b == block => (grid_row(r), c),
            _ => return false,
        };
        let head = (grid_row(row), col);
        if anchor == head {
            return false;
        }
        self.table_ui.sel = Some(CellSel {
            block_id,
            kind: SelKind::Range,
            anchor,
            head,
        });
        self.place_caret(cell_addr(block, anchor.0, anchor.1), Caret::new(0), false);
        true
    }

    /// 有单元格选区时的按键；处理了返回 true。其他按键先取消选区再照常处理
    pub(in crate::workspace) fn table_ui_key(
        &mut self,
        key: &str,
        ctrl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.valid_table_sel().is_none() {
            self.table_ui.sel = None;
            return false;
        }
        match (key, ctrl) {
            ("escape", _) => {
                self.table_ui.sel = None;
                cx.notify();
                true
            }
            ("delete" | "backspace", false) => {
                self.delete_table_selection(cx);
                true
            }
            ("c", true) => {
                self.copy_table_selection(window, cx);
                true
            }
            ("x", true) => {
                self.copy_table_selection(window, cx);
                self.delete_table_selection(cx);
                true
            }
            ("a", true) => {
                // 区域选择时 Ctrl+A 先选满整张表，整张表已经选满再按一次就全选整篇文档
                if let Some((idx, sel, nrows, ncols)) = self.valid_table_sel() {
                    if sel.covers_all(nrows, ncols) {
                        self.select_whole_document();
                    } else {
                        self.select_whole_table(idx);
                    }
                    cx.notify();
                }
                true
            }
            ("v", true) => {
                // 粘贴从选区左上角开始，接着按平常的粘贴处理
                self.collapse_table_selection();
                cx.notify();
                false
            }
            _ => {
                self.table_ui.sel = None;
                cx.notify();
                false
            }
        }
    }

    /// 选中的单元格复制成 Markdown 表格
    pub(in crate::workspace) fn copy_table_selection(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((idx, sel, nrows, ncols)) = self.valid_table_sel() else {
            return;
        };
        let (rr, cc) = sel.rect(nrows, ncols);
        if let Some(md) = self.doc.table_cells_markdown(idx, rr, cc) {
            Self::copy_with_notice(md, window, cx);
        }
    }

    /// 表格操作作用在哪几行哪几列：有单元格选区按选区，否则是光标所在的那一格
    pub(in crate::workspace) fn table_spot(&self) -> Option<TableSpot> {
        if let Some((idx, sel, nrows, ncols)) = self.valid_table_sel() {
            let (rows, cols) = sel.rect(nrows, ncols);
            return Some(TableSpot { block_id: sel.block_id, idx, rows, cols, nrows, ncols, kind: Some(sel.kind) });
        }
        let Some(LeafAddr::TableCell { block: idx, row, col }) = self.cursor_leaf else {
            return None;
        };
        let (nrows, ncols) = self.table_dims(idx)?;
        let r = grid_row(row);
        if r >= nrows || col >= ncols {
            return None;
        }
        Some(TableSpot {
            block_id: self.doc.blocks[idx].id(),
            idx,
            rows: r..r + 1,
            cols: col..col + 1,
            nrows,
            ncols,
            kind: None,
        })
    }

    /// 在 `spot` 旁边插入和它一样多的行或列，光标跟到新插入的第一行/列
    pub(in crate::workspace) fn table_insert_beside(&mut self, spot: &TableSpot, edit: TableEdit, cx: &mut Context<Self>) {
        let Some(idx) = self.table_idx(spot.block_id) else {
            return;
        };
        let addr = match edit {
            TableEdit::RowAbove | TableEdit::RowBelow => {
                // 行号 0 是表头，上面不能插
                let at = if matches!(edit, TableEdit::RowAbove) { spot.rows.start.max(1) } else { spot.rows.end };
                let n = spot.rows.len();
                self.doc.table_insert_rows(idx, at - 1, n);
                self.trigger_flow_expand(idx + 1, (n > 1).then_some(n as f32 * 32.0), cx);
                cell_addr(idx, at, spot.cols.start)
            }
            TableEdit::ColLeft | TableEdit::ColRight => {
                let at = if matches!(edit, TableEdit::ColLeft) { spot.cols.start } else { spot.cols.end };
                self.doc.table_insert_cols(idx, at, spot.cols.len());
                cell_addr(idx, spot.rows.start, at)
            }
        };
        self.finish_table_edit(addr, cx);
    }

    /// 删掉 `spot` 覆盖的整行或整列；表头行和最后剩下的行列删不了，什么都不做
    pub(in crate::workspace) fn table_remove_lines(&mut self, spot: &TableSpot, cols: bool, cx: &mut Context<Self>) {
        let Some(idx) = self.table_idx(spot.block_id) else {
            return;
        };
        let addr = if cols {
            if !self.doc.table_remove_cols(idx, spot.cols.clone()) {
                return;
            }
            let left = spot.ncols - spot.cols.len();
            cell_addr(idx, spot.rows.start, spot.cols.start.min(left - 1))
        } else {
            if !spot.can_remove_rows() || !self.doc.table_remove_rows(idx, spot.rows.start - 1..spot.rows.end - 1) {
                return;
            }
            self.trigger_flow_collapse(idx + 1, Some(spot.rows.len() as f32 * 32.0), cx);
            let left = spot.nrows - spot.rows.len();
            cell_addr(idx, spot.rows.start.min(left - 1), spot.cols.start)
        };
        self.finish_table_edit(addr, cx);
    }

    /// `spot` 覆盖的整行或整列往前/往后挪一格；整行整列选区跟着走
    pub(in crate::workspace) fn table_shift_lines(&mut self, spot: &TableSpot, cols: bool, forward: bool, cx: &mut Context<Self>) {
        if !spot.can_shift(cols, forward) {
            return;
        }
        let Some(idx) = self.table_idx(spot.block_id) else {
            return;
        };
        let span = if cols { spot.cols.clone() } else { spot.rows.clone() };
        let to = if forward { span.end + 1 } else { span.start - 1 };
        let moved = if cols {
            self.doc.table_move_cols(idx, span.clone(), to)
        } else {
            self.doc.table_move_rows(idx, span.start - 1..span.end - 1, to - 1).map(|s| s + 1)
        };
        let Some(start) = moved else {
            return;
        };
        let addr = if cols { cell_addr(idx, spot.rows.start, start) } else { cell_addr(idx, start, spot.cols.start) };
        self.finish_table_edit(addr, cx);
        if matches!(spot.kind, Some(SelKind::Rows | SelKind::Cols)) {
            self.table_ui.sel = Some(CellSel::line(spot.block_id, cols, start, start + span.len() - 1));
        }
    }

    /// 把 `spot` 覆盖的整行或整列复制一份放在后面（下方/右侧），光标和整行整列选区落到副本上；表头行不能复制
    pub(in crate::workspace) fn table_duplicate_lines(&mut self, spot: &TableSpot, cols: bool, cx: &mut Context<Self>) {
        let Some(idx) = self.table_idx(spot.block_id) else {
            return;
        };
        let copy = if cols {
            self.doc.table_duplicate_cols(idx, spot.cols.clone())
        } else if spot.rows.start >= 1 {
            self.doc.table_duplicate_rows(idx, spot.rows.start - 1..spot.rows.end - 1).map(|s| s + 1)
        } else {
            None
        };
        let Some(start) = copy else {
            return;
        };
        let (count, addr) = if cols {
            (spot.cols.len(), cell_addr(idx, spot.rows.start, start))
        } else {
            self.trigger_flow_expand(idx + 1, Some(spot.rows.len() as f32 * 32.0), cx);
            (spot.rows.len(), cell_addr(idx, start, spot.cols.start))
        };
        self.finish_table_edit(addr, cx);
        if matches!(spot.kind, Some(SelKind::Rows | SelKind::Cols)) {
            self.table_ui.sel = Some(CellSel::line(spot.block_id, cols, start, start + count - 1));
        }
    }

    /// 按 `spot` 那一列给数据行排序；光标跟着它原来那一行走，整列选区不变
    pub(in crate::workspace) fn table_sort_by_col(&mut self, spot: &TableSpot, descending: bool, cx: &mut Context<Self>) {
        let Some(idx) = self.table_idx(spot.block_id).filter(|_| spot.can_sort()) else {
            return;
        };
        #[cfg(windows)]
        let text_key = |text: &str| crate::platform::text_sort_key(text);
        #[cfg(not(windows))]
        let text_key = |text: &str| text.to_lowercase().into_bytes();
        let Some(order) = self.doc.table_sort_rows(idx, spot.cols.start, descending, &text_key) else {
            return;
        };
        let sel = self.table_ui.sel;
        let row = match spot.rows.start.checked_sub(1) {
            Some(old) if spot.kind.is_none() => order.iter().position(|&r| r == old).map_or(0, |r| r + 1),
            _ => spot.rows.start,
        };
        self.finish_table_edit(cell_addr(idx, row, spot.cols.start), cx);
        self.table_ui.sel = sel;
    }

    /// 粘贴前收起单元格选区，光标落到它左上角那一格
    pub(in crate::workspace) fn collapse_table_selection(&mut self) {
        if let Some(spot) = self.table_spot().filter(|spot| spot.kind.is_some()) {
            self.place_caret(cell_addr(spot.idx, spot.rows.start, spot.cols.start), Caret::new(0), false);
        }
        self.table_ui.sel = None;
    }

    /// 从光标所在的格子起按格填入 `grid`，填完选中填到的区域。光标不在表格里时什么都不做，返回 `false`
    pub(in crate::workspace) fn paste_cells(&mut self, grid: &[Vec<RichText>], cx: &mut Context<Self>) -> bool {
        let Some(LeafAddr::TableCell { block: idx, row, col }) = self.cursor_leaf else {
            return false;
        };
        let Some((old_rows, _)) = self.table_dims(idx) else {
            return false;
        };
        let Some((rows, cols)) = self.doc.table_paste_cells(idx, grid_row(row), col, grid) else {
            return false;
        };
        let added = rows.end.saturating_sub(old_rows);
        if added > 0 {
            self.trigger_flow_expand(idx + 1, Some(added as f32 * 32.0), cx);
        }
        self.finish_table_edit(cell_addr(idx, rows.start, cols.start), cx);
        self.table_ui.sel = Some(CellSel {
            block_id: self.doc.blocks[idx].id(),
            kind: SelKind::Range,
            anchor: (rows.start, cols.start),
            head: (rows.end - 1, cols.end - 1),
        });
        true
    }

    /// 选中 `spot` 所在的整行或整列
    pub(in crate::workspace) fn table_select_lines(&mut self, spot: &TableSpot, cols: bool, cx: &mut Context<Self>) {
        let Some(idx) = self.table_idx(spot.block_id) else {
            return;
        };
        let (span, addr) = if cols {
            (&spot.cols, cell_addr(idx, 0, spot.cols.start))
        } else {
            (&spot.rows, cell_addr(idx, spot.rows.start, 0))
        };
        self.place_caret(addr, Caret::new(0), false);
        self.table_ui.sel = Some(CellSel::line(spot.block_id, cols, span.start, span.end - 1));
        cx.notify();
    }

    /// 清空选中单元格的内容，选区保留
    pub(in crate::workspace) fn table_clear_spot(&mut self, spot: &TableSpot, cx: &mut Context<Self>) {
        let Some(idx) = self.table_idx(spot.block_id) else {
            return;
        };
        self.doc.table_clear_cells(idx, spot.rows.clone(), spot.cols.clone());
        self.place_caret(cell_addr(idx, spot.rows.start, spot.cols.start), Caret::new(0), false);
        cx.notify();
    }

    fn table_idx(&self, block_id: u64) -> Option<usize> {
        self.doc
            .blocks
            .iter()
            .position(|b| b.id() == block_id && matches!(b, RichBlock::Table { .. }))
    }

    fn finish_table_edit(&mut self, addr: LeafAddr, cx: &mut Context<Self>) {
        self.table_ui.sel = None;
        self.table_ui.hover = None;
        self.place_caret(addr, Caret::new(0), false);
        self.clamp_cursor_after_doc_change();
        cx.notify();
    }

    /// 删除选区：整行/整列直接删掉（表头和最后剩下的行列删不了，改成清空），区域选择清空内容
    pub(in crate::workspace) fn delete_table_selection(&mut self, cx: &mut Context<Self>) {
        let Some((idx, sel, nrows, ncols)) = self.valid_table_sel() else {
            return;
        };
        let (rr, cc) = sel.rect(nrows, ncols);
        let target = match sel.kind {
            SelKind::Rows if rr.start >= 1 && self.doc.table_remove_rows(idx, rr.start - 1..rr.end - 1) => {
                self.trigger_flow_collapse(idx + 1, Some((rr.len() as f32) * 32.0), cx);
                let left = nrows - rr.len();
                Some(cell_addr(idx, rr.start.min(left - 1), 0))
            }
            SelKind::Cols if self.doc.table_remove_cols(idx, cc.clone()) => {
                let left = ncols - cc.len();
                Some(cell_addr(idx, 0, cc.start.min(left - 1)))
            }
            _ => {
                self.doc.table_clear_cells(idx, rr.clone(), cc.clone());
                Some(cell_addr(idx, rr.start, cc.start))
            }
        };
        self.table_ui.sel = None;
        self.table_ui.hover = None;
        if let Some(addr) = target {
            self.place_caret(addr, Caret::new(0), false);
        }
        self.clamp_cursor_after_doc_change();
        cx.notify();
    }

    /// 工具条用：选区覆盖的列（没有选区时是光标所在列）
    pub(in crate::workspace) fn table_target_cols(&self, idx: usize) -> Option<Vec<usize>> {
        let (i, sel, nrows, ncols) = self.valid_table_sel()?;
        (i == idx).then(|| sel.rect(nrows, ncols).1.collect())
    }

    /// 工具条锚点用：选中的部分上一帧画在哪
    pub(in crate::workspace) fn table_sel_spot(&self, block_id: u64) -> Option<SelSpot> {
        let (_, sel, nrows, ncols) = self.valid_table_sel()?;
        let geom = self.table_geom.borrow();
        let geom = geom.as_ref().filter(|g| g.block_id == block_id && sel.block_id == block_id)?;
        SelSpot::of(&sel, nrows, ncols, &geom.edges)
    }

    /// 工具条「删除」按钮的文案，以及它是不是只清空内容
    pub(in crate::workspace) fn table_delete_label(&self, cx: &App) -> (&'static str, bool) {
        let locale = Self::locale(cx);
        // 和 delete_table_selection 同一套条件：含表头、或要删光全部数据行/列时只清空
        let removes = self.valid_table_sel().map(|(_, s, nrows, ncols)| {
            let (rr, cc) = s.rect(nrows, ncols);
            match s.kind {
                SelKind::Rows if rr.start >= 1 && rr.len() < nrows - 1 => Some(false),
                SelKind::Cols if cc.len() < ncols => Some(true),
                _ => None,
            }
        });
        match removes.flatten() {
            Some(false) => (locale.text("table_del_row"), false),
            Some(true) => (locale.text("table_del_col"), false),
            None => (locale.text("table_clear_cells"), true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges() -> TableEdges {
        // 3 列 3 行（含表头）：外框 x 100..400，y 200..290
        TableEdges {
            rows: vec![200.0, 230.0, 260.0, 290.0],
            cols: vec![100.0, 200.0, 300.0, 400.0],
        }
    }

    fn at(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn covers_all_only_when_every_cell_is_selected() {
        let range = |anchor, head| CellSel { block_id: 1, kind: SelKind::Range, anchor, head };
        // 3 行（含表头）× 2 列
        assert!(range((0, 0), (2, 1)).covers_all(3, 2));
        assert!(range((2, 1), (0, 0)).covers_all(3, 2));
        assert!(!range((0, 0), (1, 1)).covers_all(3, 2));
        assert!(!range((0, 0), (2, 0)).covers_all(3, 2));
        // 选满全部行或全部列的把手选区也算整张表
        assert!(CellSel::line(1, false, 0, 2).covers_all(3, 2));
        assert!(CellSel::line(1, true, 1, 0).covers_all(3, 2));
        assert!(!CellSel::line(1, false, 1, 2).covers_all(3, 2));
    }

    #[test]
    fn header_row_can_be_neither_removed_nor_moved() {
        // 3 行（含表头）× 2 列
        let spot = |rows: Range<usize>, cols: Range<usize>| TableSpot {
            block_id: 1,
            idx: 0,
            rows,
            cols,
            nrows: 3,
            ncols: 2,
            kind: None,
        };
        let header = spot(0..1, 0..1);
        assert!(!header.can_remove_rows() && !header.can_shift(false, true) && !header.can_shift(false, false));
        assert!(header.can_remove_cols() && header.can_shift(true, true) && !header.can_shift(true, false));
        // 第一行数据不能越过表头，最后一行不能再往下
        let first = spot(1..2, 1..2);
        assert!(first.can_remove_rows() && !first.can_shift(false, false) && first.can_shift(false, true));
        let last = spot(2..3, 1..2);
        assert!(last.can_shift(false, false) && !last.can_shift(false, true) && !last.can_shift(true, true));
        // 不能把数据行或列删光
        assert!(!spot(1..3, 0..2).can_remove_rows() && !spot(1..3, 0..2).can_remove_cols());
    }

    #[test]
    fn zones_hit_bars_and_insert_points() {
        let e = edges();
        assert_eq!(zone_at(&e, at(250.0, 193.0)), Some(Zone::Bar { cols: true, idx: 1 }));
        assert_eq!(zone_at(&e, at(93.0, 270.0)), Some(Zone::Bar { cols: false, idx: 2 }));
        // 插入点在把手条上两段之间的缝里，表头上方没有行插入点
        assert_eq!(zone_at(&e, at(302.0, 193.0)), Some(Zone::Insert { cols: true, at: 2 }));
        assert_eq!(zone_at(&e, at(97.0, 193.0)), Some(Zone::Insert { cols: true, at: 0 }));
        assert_eq!(zone_at(&e, at(93.0, 229.0)), Some(Zone::Insert { cols: false, at: 1 }));
        assert_eq!(zone_at(&e, at(93.0, 202.0)), Some(Zone::Bar { cols: false, idx: 0 }));
        // 表格里面、把手条外面（上一行文字的位置）都不算
        assert_eq!(zone_at(&e, at(250.0, 240.0)), None);
        assert_eq!(zone_at(&e, at(300.0, 180.0)), None);
        assert_eq!(zone_at(&e, at(80.0, 230.0)), None);
    }

    #[test]
    fn the_toolbar_follows_the_selected_part_of_a_tall_table() {
        let edges = TableEdges { cols: vec![100., 200., 300., 400.], rows: vec![50., 90., 130., 170., 900.] };
        let spot = |sel: CellSel| SelSpot::of(&sel, 4, 3, &edges).unwrap();
        // 选中最后一行：贴着这一行，不是贴着表头
        assert_eq!(spot(CellSel::line(7, false, 3, 3)), SelSpot { left: 100., top: 170., bottom: 900., first_row: false });
        // 选中一列：在表格上方，和这一列对齐
        assert_eq!(spot(CellSel::line(7, true, 2, 2)), SelSpot { left: 300., top: 50., bottom: 900., first_row: true });
        // 倒着拖出来的区域也从左上角算
        let range = CellSel { block_id: 7, kind: SelKind::Range, anchor: (3, 2), head: (2, 1) };
        assert_eq!(spot(range), SelSpot { left: 200., top: 130., bottom: 900., first_row: false });
        // 表格刚少了几行、位置还是旧的：先不画
        assert_eq!(SelSpot::of(&CellSel::line(7, false, 8, 8), 9, 3, &edges), None);
    }

    #[test]
    fn selection_rect_covers_whole_rows_and_columns() {
        let rows = CellSel::line(1, false, 2, 1);
        assert_eq!(rows.rect(4, 3), (1..3, 0..3));
        let cols = CellSel::line(1, true, 0, 1);
        assert_eq!(cols.rect(4, 3), (0..4, 0..2));
        let range = CellSel {
            block_id: 1,
            kind: SelKind::Range,
            anchor: (2, 2),
            head: (0, 1),
        };
        assert_eq!(range.rect(4, 3), (0..3, 1..3));
    }
}
