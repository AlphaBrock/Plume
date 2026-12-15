//! 所见即所得富文本画布元素（基于 gpui_kit::base::text::editor_host）：
//! - 在 `prepaint` 阶段通过 `collect_leaf_geometry` 收集全文档所有可编辑叶子（标题/段落/列表/提示块/代码块/表格单元格）的精确排版几何
//! - 在 `paint` 阶段注册 GPUI 原生 `EntityInputHandler`（支持 Windows 中文拼音输入法 IME）并在渲染好的富文本字符处直接绘制 2px 光标
//! - 彻底消除“点击弹出 Markdown 源码”与“切入编辑闪动跳动”

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::text::editor_host::{Caret, LeafGeometry, collect_leaf_geometry};
use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    FocusHandle, GlobalElementId, Hsla, InspectorElementId, LayoutId, Pixels, Point, ScrollHandle,
    Window, fill, px, size,
};

use crate::markdown::TableAlign;
use crate::markdown::style::{TABLE_CELL_PAD_X, TABLE_CELL_PAD_Y};
use crate::markdown::richtext::LeafAddr;
use crate::ui::motion;

pub type LeafGeometries = Rc<RefCell<HashMap<u64, LeafGeometry>>>;
/// 画完正文之后、画光标之前调用的附加绘制（表格行列把手等），拿到的是本帧刚量好的叶子几何
pub type SurfaceOverlay = Box<dyn FnOnce(&HashMap<u64, LeafGeometry>, &mut Window, &mut App)>;

/// 编辑区光标的亚像素滑行与柔和呼吸状态（内容坐标系存储：滚动页面时零滞后紧贴正文）。
pub struct CaretMotion {
    x: Option<motion::Spring>,
    y: Option<motion::Spring>,
    h: Option<motion::Spring>,
    alpha: motion::Spring,
    last_blink_on: bool,
    last_tab_id: u64,
    /// 在这个时刻之前的下一次光标位置变化直接落位、不滑行（见 [`CaretMotion::snap_next_move`]）
    snap_until: Option<std::time::Instant>,
}

impl Default for CaretMotion {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            h: None,
            alpha: motion::Spring::new(1.0, motion::SPRING_BLINK),
            last_blink_on: true,
            last_tab_id: 0,
            snap_until: None,
        }
    }
}

impl CaretMotion {
    pub fn reset(&mut self) {
        self.x = None;
        self.y = None;
        self.h = None;
        self.alpha.jump(1.0);
        self.last_blink_on = true;
    }

    pub fn snap_full_brightness(&mut self) {
        self.alpha.jump(1.0);
        self.last_blink_on = true;
    }

    /// 编辑文字（输入、输入法组合、删除、粘贴）引起的下一次光标移动直接落位。
    ///
    /// 打字时光标每次只前进一个字宽，滑行几乎看不出来，却要为每个键连画约 20 帧整个工作区
    /// （180 Hz 屏上持续 ~160 帧/秒，单核 30%+）。方向键、点击、撤销仍然滑行。
    /// 编辑没有移动光标时，这个请求 150 ms 后作废，不会让之后的方向键也跳过滑行。
    pub fn snap_next_move(&mut self) {
        self.snap_until = Some(std::time::Instant::now() + std::time::Duration::from_millis(150));
    }
}

pub struct WysiwygSurface<V: EntityInputHandler + 'static> {
    child: Option<AnyElement>,
    entity: Entity<V>,
    focus_handle: FocusHandle,
    decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>>,
    geometries: LeafGeometries,
    caret: Option<(u64, Caret)>,
    caret_color: Hsla,
    caret_visible: bool,
    caret_blink_on: bool,
    caret_motion: Option<Rc<RefCell<CaretMotion>>>,
    scroll_handle: Option<ScrollHandle>,
    caret_tab_id: u64,
    overlay: Option<SurfaceOverlay>,
}

impl<V: EntityInputHandler + 'static> WysiwygSurface<V> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        child: AnyElement,
        entity: Entity<V>,
        focus_handle: FocusHandle,
        decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>>,
        geometries: LeafGeometries,
        caret: Option<(u64, Caret)>,
        caret_color: Hsla,
        caret_visible: bool,
    ) -> Self {
        Self {
            child: Some(child),
            entity,
            focus_handle,
            decorations,
            geometries,
            caret,
            caret_color,
            caret_visible,
            caret_blink_on: true,
            caret_motion: None,
            scroll_handle: None,
            caret_tab_id: 0,
            overlay: None,
        }
    }

    pub fn smooth_caret(
        mut self,
        motion: Rc<RefCell<CaretMotion>>,
        scroll_handle: ScrollHandle,
        blink_on: bool,
        tab_id: u64,
    ) -> Self {
        self.caret_motion = Some(motion);
        self.scroll_handle = Some(scroll_handle);
        self.caret_blink_on = blink_on;
        self.caret_tab_id = tab_id;
        self
    }

    pub fn overlay(mut self, overlay: Option<SurfaceOverlay>) -> Self {
        self.overlay = overlay;
        self
    }
}

impl<V: EntityInputHandler + 'static> Element for WysiwygSurface<V> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child = self.child.take().expect("WysiwygSurface child present");
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let decorations = std::mem::take(&mut self.decorations);
        let (_, collected) = collect_leaf_geometry(decorations, || child.prepaint(window, cx));
        *self.geometries.borrow_mut() = collected;
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.handle_input(
            &self.focus_handle,
            ElementInputHandler::new(bounds, self.entity.clone()),
            cx,
        );
        child.paint(window, cx);

        if let Some(overlay) = self.overlay.take() {
            let geoms = self.geometries.borrow();
            overlay(&geoms, window, cx);
        }

        if self.caret_visible
            && let Some((leaf_key, caret)) = self.caret
        {
            let geoms = self.geometries.borrow();
            if let Some(geom) = geoms.get(&leaf_key) {
                let pos = geom.position_for_caret(caret);
                let line_h = geom.line_height().max(px(16.0));
                let caret_h = geom.caret_height().max(px(14.0)).min(line_h);
                let y_pad = ((line_h - caret_h) * 0.5).max(px(0.0));
                let target_win_x = f32::from(pos.x);
                let target_win_y = f32::from(pos.y + y_pad);
                let target_h = f32::from(caret_h);

                if let (Some(motion_rc), Some(scroll)) = (&self.caret_motion, &self.scroll_handle) {
                    let sb = scroll.bounds();
                    let off = scroll.offset();
                    let origin_x = f32::from(sb.origin.x + off.x);
                    let origin_y = f32::from(sb.origin.y + off.y);
                    let view_h = f32::from(sb.size.height).max(400.0);
                    let tx = target_win_x - origin_x;
                    let ty = target_win_y - origin_y;
                    let reduce = cx.reduce_motion();

                    let mut m = motion_rc.borrow_mut();
                    if m.last_tab_id != self.caret_tab_id {
                        m.reset();
                        m.last_tab_id = self.caret_tab_id;
                    }
                    if self.caret_blink_on != m.last_blink_on {
                        m.last_blink_on = self.caret_blink_on;
                        // 静置闪烁保持原生干脆切换（约 1.9fps），避免 `SPRING_BLINK` 每次闪烁连续请求 ~40 帧
                        // 全工作区重绘导致大文档空闲 CPU 飙升至 15–20%；方向键、点击移标仍保留亚像素滑行（打字、删除直接落位，见 `CaretMotion::snap_next_move`）。
                        m.alpha.jump(if self.caret_blink_on { 1.0 } else { 0.0 });
                    }

                    // 光标目标变了才消费「直接落位」：编辑后的布局可能晚一帧才给出新位置
                    let target_moved = match (&m.x, &m.y, &m.h) {
                        (Some(sx), Some(sy), Some(sh)) => {
                            (sx.target() - tx).abs() > 0.25
                                || (sy.target() - ty).abs() > 0.25
                                || (sh.target() - target_h).abs() > 0.25
                        }
                        _ => true,
                    };
                    let snap = target_moved
                        && m.snap_until.is_some_and(|until| std::time::Instant::now() < until);
                    if target_moved {
                        m.snap_until = None;
                    }
                    let far_jump = match (&m.x, &m.y) {
                        (Some(sx), Some(sy)) => {
                            reduce
                                || snap
                                || (ty - sy.value()).abs() > view_h * 0.45
                                || (tx - sx.value()).abs() > 800.0
                        }
                        _ => true,
                    };
                    if far_jump {
                        m.x = Some(
                            motion::Spring::new(tx, motion::SPRING_CARET)
                                .with_rest(motion::PIXEL_REST),
                        );
                        m.y = Some(
                            motion::Spring::new(ty, motion::SPRING_CARET)
                                .with_rest(motion::PIXEL_REST),
                        );
                        m.h = Some(
                            motion::Spring::new(target_h, motion::SPRING_CARET)
                                .with_rest(motion::PIXEL_REST),
                        );
                    } else {
                        if let Some(sx) = m.x.as_mut()
                            && (sx.target() - tx).abs() > 0.25
                        {
                            sx.animate_to_with(tx, motion::SPRING_CARET);
                        }
                        if let Some(sy) = m.y.as_mut()
                            && (sy.target() - ty).abs() > 0.25
                        {
                            sy.animate_to_with(ty, motion::SPRING_CARET);
                        }
                        if let Some(sh) = m.h.as_mut()
                            && (sh.target() - target_h).abs() > 0.25
                        {
                            sh.animate_to_with(target_h, motion::SPRING_CARET);
                        }
                    }

                    if let Some(sx) = m.x.as_mut() {
                        sx.on_frame_render();
                    }
                    if let Some(sy) = m.y.as_mut() {
                        sy.on_frame_render();
                    }
                    if let Some(sh) = m.h.as_mut() {
                        sh.on_frame_render();
                    }
                    m.alpha.on_frame_render();
                    let (cx_pos, cy_pos, ch_val) = match (&m.x, &m.y, &m.h) {
                        (Some(sx), Some(sy), Some(sh)) => (sx.value(), sy.value(), sh.value()),
                        _ => (tx, ty, target_h),
                    };
                    let alpha = m.alpha.value().clamp(0.0, 1.0);
                    let moving = m.x.as_ref().is_some_and(|s| s.is_moving())
                        || m.y.as_ref().is_some_and(|s| s.is_moving())
                        || m.h.as_ref().is_some_and(|s| s.is_moving())
                        || m.alpha.is_moving();
                    if moving {
                        window.request_animation_frame();
                    }
                    if alpha > 0.01 {
                        let caret_bounds = Bounds::new(
                            Point::new(px(cx_pos + origin_x), px(cy_pos + origin_y)),
                            size(px(2.0), px(ch_val.max(12.0))),
                        );
                        window.paint_quad(
                            fill(caret_bounds, self.caret_color.opacity(alpha))
                                .corner_radii(px(1.0)),
                        );
                    }
                } else if self.caret_blink_on {
                    let caret_bounds = Bounds::new(
                        Point::new(pos.x, pos.y + y_pad),
                        size(px(2.0), caret_h),
                    );
                    window.paint_quad(fill(caret_bounds, self.caret_color).corner_radii(px(1.0)));
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LeafBox {
    key: u64,
    addr: LeafAddr,
    bounds: Bounds<Pixels>,
}

struct TableGrid {
    /// 各行垂直区间 `[top, bottom]`（已包含单元格上下内边距并无缝衔接行分割线）。
    row_ranges: Vec<(f32, f32)>,
    /// 各列竖向分割线 X 坐标，长度 `num_cols + 1`，第 `c` 列覆盖 `[col_borders[c], col_borders[c + 1]]`。
    col_borders: Vec<f32>,
    /// `cells[r][c]` 对应的 `leaf_key`（稀疏行容错用 `Option`）。
    cells: Vec<Vec<Option<u64>>>,
}

impl TableGrid {
    fn build<F>(
        block_idx: usize,
        entries: &[(Option<usize>, usize, u64, Bounds<Pixels>)],
        table_col_align: &F,
    ) -> Option<Self>
    where
        F: Fn(usize, usize) -> TableAlign,
    {
        if entries.is_empty() {
            return None;
        }
        let mut max_row = 0usize;
        let mut max_col = 0usize;
        for &(row, col, _, _) in entries {
            let r = row.map_or(0, |i| i + 1);
            max_row = max_row.max(r);
            max_col = max_col.max(col);
        }
        let num_rows = max_row + 1;
        let num_cols = max_col + 1;

        let mut cells = vec![vec![None; num_cols]; num_rows];
        let mut row_top = vec![f32::INFINITY; num_rows];
        let mut row_bottom = vec![f32::NEG_INFINITY; num_rows];
        let mut col_min_l = vec![f32::INFINITY; num_cols];
        let mut col_max_r = vec![f32::NEG_INFINITY; num_cols];
        let mut col_center_sum = vec![0.0f32; num_cols];
        let mut col_center_cnt = vec![0usize; num_cols];

        for &(row, col, key, b) in entries {
            let r = row.map_or(0, |i| i + 1);
            cells[r][col] = Some(key);
            let l = f32::from(b.left());
            let ri = f32::from(b.right());
            let t = f32::from(b.top());
            let bt = f32::from(b.bottom());
            row_top[r] = row_top[r].min(t - TABLE_CELL_PAD_Y);
            row_bottom[r] = row_bottom[r].max(bt + TABLE_CELL_PAD_Y);
            col_min_l[col] = col_min_l[col].min(l);
            col_max_r[col] = col_max_r[col].max(ri);
            col_center_sum[col] += 0.5 * (l + ri);
            col_center_cnt[col] += 1;
        }

        // 校验每行与每列都有有效几何，缺失行按邻行兜底
        for r in 0..num_rows {
            if !row_top[r].is_finite() || !row_bottom[r].is_finite() {
                return None;
            }
        }
        for c in 0..num_cols {
            if !col_min_l[c].is_finite() || !col_max_r[c].is_finite() {
                return None;
            }
        }

        // 合并相邻行之间的 1px 分割线缝隙，确保行内任意 Y 坐标零缝隙命中
        let mut row_ranges: Vec<(f32, f32)> = row_top
            .into_iter()
            .zip(row_bottom)
            .collect();
        for r in 0..num_rows.saturating_sub(1) {
            let mid = 0.5 * (row_ranges[r].1 + row_ranges[r + 1].0);
            row_ranges[r].1 = mid;
            row_ranges[r + 1].0 = mid;
        }

        let aligns: Vec<TableAlign> = (0..num_cols)
            .map(|c| table_col_align(block_idx, c))
            .collect();
        let col_center: Vec<f32> = (0..num_cols)
            .map(|c| col_center_sum[c] / col_center_cnt[c].max(1) as f32)
            .collect();

        // 根据 gpui-base 表格列对齐规则反推精确的列竖向分割线：
        // - Left / None：所有单元格内容均紧贴 `border[c] + 12px`
        // - Right：所有单元格内容均紧贴 `border[c + 1] - 12px`
        // - Center：内容中点位于 `(border[c] + border[c + 1]) / 2`
        let mut borders: Vec<Option<f32>> = vec![None; num_cols + 1];
        let mut pin = |idx: usize, val: f32| {
            borders[idx] = Some(match borders[idx] {
                Some(prev) => 0.5 * (prev + val),
                None => val,
            });
        };
        for c in 0..num_cols {
            match aligns[c] {
                TableAlign::None | TableAlign::Left => pin(c, col_min_l[c] - TABLE_CELL_PAD_X),
                TableAlign::Right => pin(c + 1, col_max_r[c] + TABLE_CELL_PAD_X),
                TableAlign::Center => {}
            }
        }

        // 正向与反向利用 Center 列对称中点推导相邻列边界
        for c in 0..num_cols {
            if aligns[c] == TableAlign::Center
                && let (Some(l), None) = (borders[c], borders[c + 1])
            {
                let cand = 2.0 * col_center[c] - l;
                let valid_lo = cand >= col_max_r[c];
                let valid_hi = c + 1 >= num_cols || cand <= col_min_l[c + 1];
                if valid_lo && valid_hi {
                    borders[c + 1] = Some(cand);
                }
            }
        }
        for c in (0..num_cols).rev() {
            if aligns[c] == TableAlign::Center
                && let (None, Some(r)) = (borders[c], borders[c + 1])
            {
                let cand = 2.0 * col_center[c] - r;
                let valid_hi = cand <= col_min_l[c];
                let valid_lo = c == 0 || cand >= col_max_r[c - 1];
                if valid_lo && valid_hi {
                    borders[c] = Some(cand);
                }
            }
        }

        // 兜底填补尚未确定的外边界与内部边界（如 Left 紧邻 Right）
        let mut resolved = vec![0.0f32; num_cols + 1];
        resolved[0] = borders[0].unwrap_or(col_min_l[0] - TABLE_CELL_PAD_X);
        resolved[num_cols] = borders[num_cols].unwrap_or(col_max_r[num_cols - 1] + TABLE_CELL_PAD_X);
        for k in 1..num_cols {
            resolved[k] = borders[k].unwrap_or_else(|| {
                let lo = col_max_r[k - 1] + TABLE_CELL_PAD_X;
                let hi = col_min_l[k] - TABLE_CELL_PAD_X;
                if lo <= hi {
                    0.5 * (lo + hi)
                } else {
                    0.5 * (col_max_r[k - 1] + col_min_l[k])
                }
            });
            if resolved[k] < resolved[k - 1] {
                resolved[k] = 0.5 * (col_max_r[k - 1] + col_min_l[k]);
            }
        }
        if resolved[num_cols] < resolved[num_cols - 1] {
            resolved[num_cols] = col_max_r[num_cols - 1] + TABLE_CELL_PAD_X;
        }

        Some(Self {
            row_ranges,
            col_borders: resolved,
            cells,
        })
    }

    fn hit_cell(&self, at: Point<Pixels>) -> Option<u64> {
        let y = f32::from(at.y);
        let top = self.row_ranges.first()?.0;
        let bottom = self.row_ranges.last()?.1;
        if y < top || y > bottom {
            return None;
        }
        let row_idx = self
            .row_ranges
            .iter()
            .position(|&(t, b)| y >= t && y <= b)
            .unwrap_or_else(|| self.row_ranges.len() - 1);

        let x = f32::from(at.x);
        let num_cols = self.col_borders.len() - 1;
        let mut col_idx = 0usize;
        while col_idx + 1 < num_cols && x >= self.col_borders[col_idx + 1] {
            col_idx += 1;
        }

        if let Some(key) = self.cells[row_idx][col_idx] {
            return Some(key);
        }
        // 稀疏行容错：向两侧找最近的现存单元格
        for delta in 1..num_cols {
            if col_idx >= delta
                && let Some(key) = self.cells[row_idx][col_idx - delta]
            {
                return Some(key);
            }
            if col_idx + delta < num_cols
                && let Some(key) = self.cells[row_idx][col_idx + delta]
            {
                return Some(key);
            }
        }
        None
    }

    fn cell_rect(&self, row: Option<usize>, col: usize) -> Option<(f32, f32, f32, f32)> {
        let r = row.map_or(0, |i| i + 1);
        let &(top, bottom) = self.row_ranges.get(r)?;
        let &left = self.col_borders.get(col)?;
        let &right = self.col_borders.get(col + 1)?;
        Some((left, top, right, bottom))
    }
}

/// 一张表格的行列分割线（窗口坐标）：`rows` 长度为总行数 + 1（第 0 行是表头），`cols` 长度为列数 + 1。
#[derive(Clone, Debug, PartialEq)]
pub struct TableEdges {
    pub rows: Vec<f32>,
    pub cols: Vec<f32>,
}

/// 由单元格叶子几何反推表格行列分割线；`frame_x` 给出表格外框左右边（含 1px 边框）时用它做外侧两条竖线，
/// 比按文字反推更准（首列居中/右对齐时左边界推不出来）。
pub fn table_edges(
    entries: &[(Option<usize>, usize, u64, Bounds<Pixels>)],
    aligns: &[TableAlign],
    frame_x: Option<(f32, f32)>,
) -> Option<TableEdges> {
    let align = |_: usize, c: usize| aligns.get(c).copied().unwrap_or(TableAlign::None);
    let grid = TableGrid::build(0, entries, &align)?;
    let mut rows = Vec::with_capacity(grid.row_ranges.len() + 1);
    rows.push(grid.row_ranges.first()?.0);
    rows.extend(grid.row_ranges.iter().map(|&(_, b)| b));
    let mut cols = grid.col_borders;
    if let Some((l, r)) = frame_x {
        let n = cols.len() - 1;
        if r - l > 2.0 {
            cols[0] = l + 1.0;
            cols[n] = r - 1.0;
            // 外框比反推的内侧分割线还窄说明几何是旧的，不用它
            if cols.windows(2).any(|w| w[1] < w[0]) {
                return table_edges(entries, aligns, None);
            }
        }
    }
    Some(TableEdges { rows, cols })
}

/// 纯几何命中核心：先精确命中文字边界，再按表格完整行列网格命中（避免空单元格或短单元格下半留白
/// 被同行多行高单元格抢走光标），最后按垂直优先距离兜底块间空白。
fn pick_hit_leaf<F>(leaves: &[LeafBox], table_col_align: &F, at: Point<Pixels>) -> Option<u64>
where
    F: Fn(usize, usize) -> TableAlign,
{
    // 1. 精确命中文字自身边界框（点在字符上必定落在该叶子内）
    for leaf in leaves {
        if leaf.bounds.contains(&at) {
            return Some(leaf.key);
        }
    }

    // 2. 构建当前视口内所有表格的完整行列网格并命中测试：
    //    解决同一行某列多行折行撑高行高时，点击右侧空单元格或短单元格下方留白误跳到高单元格的问题。
    type TableCellHit = (Option<usize>, usize, u64, Bounds<Pixels>);
    let mut table_groups: BTreeMap<usize, Vec<TableCellHit>> = BTreeMap::new();
    for leaf in leaves {
        if let LeafAddr::TableCell { block, row, col } = leaf.addr {
            table_groups
                .entry(block)
                .or_default()
                .push((row, col, leaf.key, leaf.bounds));
        }
    }
    let mut grids: HashMap<usize, TableGrid> = HashMap::new();
    for (block_idx, entries) in table_groups {
        if let Some(grid) = TableGrid::build(block_idx, &entries, table_col_align) {
            if let Some(key) = grid.hit_cell(at) {
                return Some(key);
            }
            grids.insert(block_idx, grid);
        }
    }

    // 3. 落在块间间隙或正文左右留白处：表格单元格使用完整单元格矩形参与距离计算，防止表尾下方点击横向偏移
    let ax = f32::from(at.x);
    let ay = f32::from(at.y);
    let mut best: Option<(u64, f32)> = None;
    for leaf in leaves {
        let (l, t, r, bt) = match leaf.addr {
            LeafAddr::TableCell { block, row, col } => grids
                .get(&block)
                .and_then(|g| g.cell_rect(row, col))
                .unwrap_or_else(|| {
                    (
                        f32::from(leaf.bounds.left()),
                        f32::from(leaf.bounds.top()),
                        f32::from(leaf.bounds.right()),
                        f32::from(leaf.bounds.bottom()),
                    )
                }),
            LeafAddr::Block(_) => (
                f32::from(leaf.bounds.left()),
                f32::from(leaf.bounds.top()),
                f32::from(leaf.bounds.right()),
                f32::from(leaf.bounds.bottom()),
            ),
        };
        let dy = if ay < t {
            t - ay
        } else if ay > bt {
            ay - bt
        } else {
            0.0
        };
        let dx = if ax < l {
            l - ax
        } else if ax > r {
            ax - r
        } else {
            0.0
        };
        // 垂直距离权重远大于水平距离，点击行尾空白不会误跳到上下行
        let score = dy * 100.0 + dx;
        if best.is_none_or(|(_, best_score)| score < best_score) {
            best = Some((leaf.key, score));
        }
    }
    best.map(|(key, _)| key)
}

/// 在全文档所有叶子中命中测试坐标 `at`，返回命中的 `(leaf_key, Caret)`。
/// 优先精确命中边界框内的叶子；在表格区域按完整行列网格命中对应单元格；
/// 若点在块间距空白处，选择垂直距离最近的叶子。
pub fn hit_test_leaves<F>(
    geometries: &HashMap<u64, LeafGeometry>,
    ordered: &[(u64, LeafAddr)],
    table_col_align: F,
    at: Point<Pixels>,
) -> Option<(u64, Caret)>
where
    F: Fn(usize, usize) -> TableAlign,
{
    let mut leaves = Vec::with_capacity(ordered.len());
    for &(key, addr) in ordered {
        if let Some(geom) = geometries.get(&key) {
            leaves.push(LeafBox {
                key,
                addr,
                bounds: geom.bounds(),
            });
        }
    }
    let key = pick_hit_leaf(&leaves, &table_col_align, at)?;
    let geom = geometries.get(&key)?;
    Some((key, geom.caret_for_position(at)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(Point::new(px(x), px(y)), size(px(w), px(h)))
    }

    fn cell(block: usize, row: Option<usize>, col: usize, key: u64, b: Bounds<Pixels>) -> LeafBox {
        LeafBox {
            key,
            addr: LeafAddr::TableCell { block, row, col },
            bounds: b,
        }
    }

    #[test]
    fn clicking_empty_cell_beside_tall_multiline_cell_hits_empty_cell() {
        // 复现真实场景：4 列表格，第 2 行第 1 列折成 4 行（高 88px），第 2/3 列为空（仅首行 22px 高度）。
        // 点击第 2 行第 3 列下半空白处 (810, 195)，必须命中第 3 列而非横向跳进第 1 列。
        let leaves = vec![
            // 表头 (y = 100..122)
            cell(1, None, 0, 100, rect(262.0, 100.0, 40.0, 22.0)),
            cell(1, None, 1, 101, rect(484.0, 100.0, 64.0, 22.0)),
            cell(1, None, 2, 102, rect(704.0, 100.0, 16.0, 22.0)),
            cell(1, None, 3, 103, rect(744.0, 100.0, 16.0, 22.0)),
            // 数据行 0 (y = 137..181)
            cell(1, Some(0), 0, 110, rect(262.0, 137.0, 180.0, 44.0)),
            cell(1, Some(0), 1, 111, rect(484.0, 137.0, 190.0, 44.0)),
            cell(1, Some(0), 2, 112, rect(704.0, 137.0, 30.0, 22.0)),
            cell(1, Some(0), 3, 113, rect(744.0, 137.0, 180.0, 22.0)),
            // 数据行 1：Col 1 高 4 行 (y = 196..284)，Col 2 / Col 3 为空 (width = 0, y = 196..218)
            cell(1, Some(1), 0, 120, rect(262.0, 196.0, 180.0, 44.0)),
            cell(1, Some(1), 1, 121, rect(484.0, 196.0, 196.0, 88.0)),
            cell(1, Some(1), 2, 122, rect(704.0, 196.0, 0.0, 22.0)),
            cell(1, Some(1), 3, 123, rect(744.0, 196.0, 0.0, 22.0)),
        ];
        let align = |_, _| TableAlign::None;

        // 点击第 2 行第 3 列中部偏下空区 -> 必须命中 key=123（而不是 key=121）
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(810.0), px(245.0))),
            Some(123)
        );
        // 点击第 2 行第 2 列中部偏下空区 -> 必须命中 key=122
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(712.0), px(250.0))),
            Some(122)
        );
        // 点击第 2 行第 0 列下半留白 -> 必须命中 key=120
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(320.0), px(265.0))),
            Some(120)
        );
        // 点击第 2 行第 1 列文字区域 -> 必须命中 key=121
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(550.0), px(245.0))),
            Some(121)
        );
        // 点击第 2 行第 3 列左内边距 (734..744) -> 必须命中 key=123
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(736.0), px(210.0))),
            Some(123)
        );
    }

    #[test]
    fn table_hit_test_handles_left_center_right_alignments() {
        // Col 0 (Left): [100, 300], Col 1 (Center): [300, 500] (center=400), Col 2 (Right): [500, 700]
        let leaves = vec![
            cell(0, None, 0, 10, rect(112.0, 50.0, 60.0, 22.0)),
            cell(0, None, 1, 11, rect(380.0, 50.0, 40.0, 22.0)),
            cell(0, None, 2, 12, rect(648.0, 50.0, 40.0, 22.0)),
            // Row 0: Col 0 多行高 66px，Col 1 居中空，Col 2 右对齐空
            cell(0, Some(0), 0, 20, rect(112.0, 87.0, 160.0, 66.0)),
            cell(0, Some(0), 1, 21, rect(400.0, 87.0, 0.0, 22.0)),
            cell(0, Some(0), 2, 22, rect(688.0, 87.0, 0.0, 22.0)),
        ];
        let align = |_, col| match col {
            0 => TableAlign::Left,
            1 => TableAlign::Center,
            _ => TableAlign::Right,
        };

        // 点击居中列左半空白下半部 (330, 140) -> key=21
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(330.0), px(140.0))),
            Some(21)
        );
        // 点击右对齐列左半空白下半部 (540, 140) -> key=22
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(540.0), px(140.0))),
            Some(22)
        );
        // 点击表格下方紧邻右对齐列下方空白 -> 落在 Col 2 (key=22)，不跳到 Col 0
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(620.0), px(170.0))),
            Some(22)
        );
    }

    #[test]
    fn non_table_paragraphs_keep_vertical_nearest_behavior() {
        let leaves = vec![
            LeafBox {
                key: 1,
                addr: LeafAddr::Block(0),
                bounds: rect(100.0, 40.0, 200.0, 24.0),
            },
            LeafBox {
                key: 2,
                addr: LeafAddr::Block(1),
                bounds: rect(100.0, 84.0, 120.0, 24.0),
            },
        ];
        let align = |_, _| TableAlign::None;
        // 点击第二段行尾远处空白 -> 命中第二段
        assert_eq!(
            pick_hit_leaf(&leaves, &align, Point::new(px(500.0), px(96.0))),
            Some(2)
        );
    }
}
