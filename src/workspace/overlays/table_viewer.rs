//! 放大查看表格：和看图同一套缩放、拖动，内容是真正的文字，多大都清楚，链接能点。
//! 列宽和行高在 100% 时量一次，之后整张按倍率等比放大：缩放时不重新断行，指针下面的格子不会漂走；
//! 只画看得见的格子，几千行也不慢。

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::base::text::editor_host::{BlockNode, FlowPosition, RenderContext};
use gpui_kit::base::{ScrollbarHandle, StyledExt as _, Theme as BaseTheme};
use gpui_kit::component::scroll::{ScrollableElement, ScrollbarAxis};
use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AvailableSpace, Bounds, Context, FocusHandle, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Point, Render, ScrollEvent, Size, Styled, TextStyleRefinement, WeakEntity, Window, div, point, px, size,
};

use crate::Shell;
use crate::markdown::TableAlign;
use crate::markdown::richtext::{RichBlock, RichText, encode_table_cell_key};
use crate::markdown::style::{BodyWeight, TABLE_CELL_PAD_X, TABLE_CELL_PAD_Y};
use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::{motion, theme};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::table_drag::{TABLE_COL_MIN, TABLE_FONT_SCALE};

use super::image_lightbox::{LbColors, lb_bar, lb_deck_nav, lb_divider, lb_fullscreen_btn, lb_header, lb_icon_btn, lb_title, request_step};
use super::page_viewer::{HEADER_H, KEY_SCROLL, PAD_X};
use super::pan_zoom::{
    FitToggle, PanZoom, Pose, ZOOM_STEP, ZoomView, content_bounds, on_press, on_scroll, stage_events, zoom_controls,
};

const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 5.0;
/// 表格上下的留白，下面让出控件条
const PAD_TOP: f32 = 8.;
const PAD_BOTTOM: f32 = 84.;
/// 每列至少、最好有多宽（正文 100% 缩放时）
const COL_MIN: f32 = 130.;
const COL_WANT: f32 = 360.;
const TABLE_MIN: f32 = 720.;
/// 放不下时一列最多压到这么窄（和 gpui-base 的表格一致）
const COL_SQUEEZED: f32 = 64.;
/// 放大后线最粗到多少，再粗就抢眼了
const MAX_LINE: f32 = 2.;
/// 行内代码左右的内边距（和 gpui-base 一致），缩放时要跟着变
const CODE_PAD: f32 = 4.;
/// 字号每翻一倍分这么多档：动画每帧都换一个字号的话，字形缓存会撑得很大
const TEXT_STEPS: f32 = 48.;

/// 排表格要用的字号、行高等，工作区每帧同步过来
#[derive(Clone)]
pub(in crate::workspace) struct TableEnv {
    pub(in crate::workspace) rcx: RenderContext,
    pub(in crate::workspace) font_size: f32,
    pub(in crate::workspace) line_height: f32,
    pub(in crate::workspace) weight: BodyWeight,
    pub(in crate::workspace) base_dir: Option<PathBuf>,
    pub(in crate::workspace) zoom: f32,
}

impl TableEnv {
    /// 文字放大 `scale` 倍时的渲染设置；其余几项仍是 100% 时的
    fn scaled(&self, scale: f32) -> Self {
        let mut code = self.rcx.style().inline_code_style().clone();
        code.padding.left = Some(px(CODE_PAD * scale).into());
        code.padding.right = Some(px(CODE_PAD * scale).into());
        let style = self.rcx.style().clone().with_inline_code_style(code);
        let rcx = self.rcx.clone().with_style(style).with_body_font_size(px(self.font_size * scale));
        Self { rcx, ..self.clone() }
    }
}

/// 表格放大后的宽度：地方够就铺开，每列保留最小宽度，列太多时超出画布
fn table_width(columns: usize, avail: f32, zoom: f32) -> f32 {
    let n = columns.max(1) as f32;
    (n * COL_WANT * zoom).max(TABLE_MIN * zoom).min(avail).max(n * COL_MIN * zoom)
}

/// 把 `room` 分给各列：每列从零一起变宽，宽到放得下内容（`max`）就停，不窄于 `min`；
/// 都放得下还有剩余时按内容宽度的比例分。和 gpui-base 的表格一致。
fn share_width(columns: &[(f32, f32)], room: f32) -> Vec<f32> {
    let total: f32 = columns.iter().map(|c| c.1).sum();
    if total <= room {
        let spare = (room - total) / total.max(1.);
        return columns.iter().map(|(_, max)| max + max * spare).collect();
    }
    let at = |level: f32| columns.iter().map(move |(min, max)| level.clamp(*min, *max));
    let (mut lo, mut hi) = (0., columns.iter().fold(0f32, |a, c| a.max(c.1)));
    for _ in 0..40 {
        let mid = (lo + hi) / 2.;
        if at(mid).sum::<f32>() > room { hi = mid } else { lo = mid }
    }
    at(lo).collect()
}

/// 画 `zoom` 倍时文字用几倍：取不超过它的最近一档，正好 100% 时是 1
fn text_scale(zoom: f32) -> f32 {
    ((zoom.log2() * TEXT_STEPS + 0.01).floor() / TEXT_STEPS).exp2()
}

/// `edges[i]..edges[i + 1]` 里和 `seen` 有重叠的那些 `i`
fn overlapping(edges: &[f32], seen: Range<f32>) -> Range<usize> {
    let n = edges.len().saturating_sub(1);
    let first = edges.partition_point(|e| *e <= seen.start).saturating_sub(1).min(n);
    let last = edges.partition_point(|e| *e < seen.end).min(n);
    first..last.max(first)
}

/// 100% 时的列宽和行高
#[derive(Default)]
struct Grid {
    key: Option<[u32; 4]>,
    epoch: u64,
    /// 每一格不换行时的宽（含内边距）和高
    natural: Vec<(f32, f32)>,
    cols: Vec<f32>,
    heights: Vec<f32>,
    /// 各列、各行内容的起点；最后一个是表格的右边、下边再过一条线
    lefts: Vec<f32>,
    tops: Vec<f32>,
}

impl Grid {
    fn size(&self) -> (f32, f32) {
        (self.lefts.last().copied().unwrap_or(1.), self.tops.last().copied().unwrap_or(1.))
    }
}

/// 线宽 1px：外框一条，列、行之间各一条
fn edges(sizes: &[f32]) -> Vec<f32> {
    let mut at = 1.;
    std::iter::once(at)
        .chain(sizes.iter().map(|s| {
            at += s + 1.;
            at
        }))
        .collect()
}

/// 滚动条读写画布的位置：拖滚动条只记下来，下一帧再移动画布
#[derive(Clone, Default)]
struct PanScroll {
    viewport: Rc<Cell<Bounds<Pixels>>>,
    offset: Rc<Cell<Point<Pixels>>>,
    content: Rc<Cell<Size<Pixels>>>,
    wanted: Rc<Cell<Option<Point<Pixels>>>>,
}

impl ScrollbarHandle for PanScroll {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.viewport.get()
    }

    fn offset(&self) -> Point<Pixels> {
        self.wanted.get().unwrap_or(self.offset.get())
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.wanted.set(Some(offset));
    }

    fn content_size(&self) -> Size<Pixels> {
        self.content.get()
    }
}

pub(super) struct TableView {
    workspace: WeakEntity<MarkdownWorkspace>,
    pub(super) focus: FocusHandle,
    block: RichBlock,
    columns: usize,
    /// 每一行有没有图片、公式这类要等加载的内容
    atom_rows: Vec<bool>,
    canvas: PanZoom,
    /// 默认位置是「整张都看得见」，否则是 100%
    overview: bool,
    grid: Grid,
    /// 单元格排好的内容；带图片、公式的跟着倍率和加载情况换
    cells: HashMap<usize, (u64, Rc<BlockNode>)>,
    scroll: PanScroll,
    // 工作区每帧同步过来
    env: Option<TableEnv>,
    size: Size<Pixels>,
    settled: Size<Pixels>,
    fullscreen: bool,
    corner_radius: f32,
    /// 这张表是轮播图的一页：`(第几页, 共几页)`
    deck: Option<(usize, usize)>,
    /// 翻页进来的：`(第几次翻, 方向)`，按它滑入
    enter: Option<(u64, motion::ViewDirection)>,
}

impl TableView {
    pub(super) fn new(
        workspace: WeakEntity<MarkdownWorkspace>,
        mut block: RichBlock,
        deck: Option<(usize, usize)>,
        enter: Option<(u64, motion::ViewDirection)>,
        cx: &mut Context<Self>,
    ) -> Self {
        // 光标所在的格子在正文里露着 Markdown 符号，这里只读，不用露
        if let RichBlock::Table { headers, rows, .. } = &mut block {
            headers.iter_mut().chain(rows.iter_mut().flatten()).for_each(|cell| cell.set_reveal(None));
        }
        let atoms = |row: &[RichText]| row.iter().any(RichText::has_atoms);
        let atom_rows = match &block {
            RichBlock::Table { headers, rows, .. } => std::iter::once(atoms(headers)).chain(rows.iter().map(|r| atoms(r))).collect(),
            _ => Vec::new(),
        };
        let columns = match &block {
            RichBlock::Table { headers, rows, .. } => rows.iter().map(Vec::len).chain([headers.len()]).max().unwrap_or(1).max(1),
            _ => 1,
        };
        Self {
            columns,
            workspace,
            focus: cx.focus_handle(),
            block,
            atom_rows,
            canvas: PanZoom::new(MIN_ZOOM, MAX_ZOOM),
            overview: false,
            grid: Grid::default(),
            cells: HashMap::new(),
            scroll: PanScroll::default(),
            env: None,
            size: Size::default(),
            settled: Size::default(),
            fullscreen: false,
            corner_radius: theme::PANEL_RADIUS,
            deck: deck.filter(|(_, total)| *total > 1),
            enter,
        }
    }

    /// `size` 是浮层这一帧的大小，`settled` 是动画停下来以后的大小：按后者排，展开、收起时不用每帧重排
    pub(super) fn sync(&mut self, env: TableEnv, size: Size<Pixels>, settled: Size<Pixels>, fullscreen: bool, radius: f32) {
        self.env = Some(env);
        (self.size, self.settled, self.fullscreen, self.corner_radius) = (size, settled, fullscreen, radius);
    }

    /// 刚才那次按下之后拖动过画布，松手不算点了链接
    pub(super) fn dragged(&self) -> bool {
        self.canvas.dragged()
    }

    fn stage(&self) -> (f32, f32) {
        (f32::from(self.settled.width), (f32::from(self.settled.height) - HEADER_H).max(1.))
    }

    fn cell(&self, row: usize, col: usize) -> Option<&RichText> {
        let RichBlock::Table { headers, rows, .. } = &self.block else { return None };
        match row.checked_sub(1) {
            None => headers.get(col),
            Some(r) => rows.get(r)?.get(col),
        }
    }

    fn align(&self, col: usize) -> TableAlign {
        match &self.block {
            RichBlock::Table { alignments, .. } => alignments.get(col).copied().unwrap_or(TableAlign::None),
            _ => TableAlign::None,
        }
    }

    /// 一格的内容，文字是 100% 时的 `scale` 倍，`env` 是 [`TableEnv::scaled`] 过的；`settled` 为假时正在缩放，图片先不重新解码
    fn content(
        &mut self,
        (row, col): (usize, usize),
        env: &TableEnv,
        scale: f32,
        settled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (index, rcx) = (row * self.columns + col, &env.rcx);
        let cell = self.cell(row, col)?;
        // 只有文字的格子和倍率无关，排一次一直用
        let stamp = if cell.has_atoms() {
            (u64::from(scale.to_bits()) << 32) ^ (image_cache::refresh_epoch() << 1) ^ u64::from(settled)
        } else {
            0
        };
        let node = match self.cells.get(&index) {
            Some((at, node)) if *at == stamp => node.clone(),
            _ => {
                let key = encode_table_cell_key(self.block.id(), row.checked_sub(1), col);
                let node = Rc::new(BlockNode::Paragraph(cell.to_enlarged_cell(key, env.base_dir.as_deref(), env.zoom * scale, settled)));
                self.cells.insert(index, (stamp, node.clone()));
                node
            }
        };
        let font = px(env.font_size * TABLE_FONT_SCALE * scale);
        let flow = FlowPosition::at(&[&*node], 0, true);
        let style = TextStyleRefinement { font_size: Some(font.into()), ..Default::default() };
        let content = window.with_text_style(Some(style), |window| node.render_with_id(("table-view-cell", index), flow, rcx, window, cx));
        // 行高取整会差出半个像素：往小取，一格里多少行都不会超出按比例放大的行高
        let line = (env.line_height.round() * scale + 0.01).floor().max(1.);
        let mut el = env.weight.apply(div()).text_size(font).line_height(px(line)).flex().flex_col().justify_center().child(content);
        el = match self.align(col) {
            TableAlign::Center => el.items_center(),
            TableAlign::Right => el.items_end(),
            TableAlign::None | TableAlign::Left => el,
        };
        if row == 0 {
            // 表头的底色由整行画，这里只要文字的样子
            let mut head = rcx.style().table_head().clone();
            head.background = None;
            el = el.text_color(rcx.style().foreground()).refine_style(&head);
        }
        Some(el.into_any_element())
    }

    /// 量 100% 时的列宽和行高。只有字号、宽度变了才整张重量；图片、公式加载好时只重量它们所在的行
    fn measure(&mut self, env: &TableEnv, width: f32, window: &mut Window, cx: &mut Context<Self>) {
        let (rows, cols) = (self.atom_rows.len(), self.columns);
        let epoch = image_cache::refresh_epoch();
        let key = [env.font_size, env.line_height, env.weight.weight.0, window.scale_factor()].map(f32::to_bits);
        let all = self.grid.key != Some(key);
        let atoms = epoch != self.grid.epoch && self.atom_rows.contains(&true);
        let dpr = window.scale_factor();
        if all {
            self.grid = Grid { key: Some(key), natural: vec![(TABLE_COL_MIN, 0.); rows * cols], heights: vec![0.; rows], ..Default::default() };
        }
        self.grid.epoch = epoch;
        let env = &env.scaled(1.);
        if all || atoms {
            for row in 0..rows {
                if !all && !self.atom_rows[row] {
                    continue;
                }
                for col in 0..cols {
                    let Some(mut el) = self.content((row, col), env, 1., false, window, cx) else { continue };
                    let open = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
                    let took = el.layout_as_root(open, window, cx);
                    let w = f32::from(took.width) + 2. * TABLE_CELL_PAD_X;
                    self.grid.natural[row * cols + col] = (w.max(TABLE_COL_MIN), f32::from(took.height));
                }
            }
        }
        let shares: Vec<(f32, f32)> = (0..cols)
            .map(|c| {
                let w = (0..rows).fold(TABLE_COL_MIN, |a, r| a.max(self.grid.natural[r * cols + c].0));
                // 往上取整到整个屏幕像素，正好放得下的文字不会差一点点就换行
                let max = (w * dpr).ceil() / dpr;
                (max.min(COL_SQUEEZED), max)
            })
            .collect();
        let room = width - 1. - cols as f32;
        let widths: Vec<f32> = share_width(&shares, room).iter().map(|w| (w * dpr + 0.01).floor() / dpr).collect();
        let moved = widths != self.grid.cols;
        self.grid.cols = widths;
        if !(all || atoms || moved) {
            return;
        }
        for row in 0..rows {
            if !(all || moved || self.atom_rows[row]) {
                continue;
            }
            let mut height = env.line_height.round();
            for col in 0..cols {
                // 不用换行的文字，高度刚才已经量到了
                let (wide, high) = self.grid.natural[row * cols + col];
                if wide <= self.grid.cols[col] && self.cell(row, col).is_none_or(|cell| !cell.has_atoms()) {
                    height = height.max(high);
                    continue;
                }
                let Some(content) = self.content((row, col), env, 1., false, window, cx) else { continue };
                let w = px(self.grid.cols[col] - 2. * TABLE_CELL_PAD_X);
                let mut el = div().w(w).flex().flex_col().child(content).into_any_element();
                let given = size(AvailableSpace::Definite(w), AvailableSpace::MaxContent);
                height = height.max(f32::from(el.layout_as_root(given, window, cx).height));
            }
            self.grid.heights[row] = height + 2. * TABLE_CELL_PAD_Y;
        }
        self.grid.lefts = edges(&self.grid.cols);
        self.grid.tops = edges(&self.grid.heights);
    }

    /// `zoom` 倍时的默认位置：放得下就居中，放不下从左上角开始
    fn pose_at(&self, zoom: f32) -> Pose {
        let (natural, stage) = (self.grid.size(), self.stage());
        let (w, h) = (natural.0 * zoom, natural.1 * zoom);
        let left = if w <= stage.0 - 2. * PAD_X + 0.5 { (stage.0 - w) / 2. } else { PAD_X };
        let top = if h <= stage.1 - PAD_TOP - PAD_BOTTOM + 0.5 { (stage.1 - PAD_BOTTOM + PAD_TOP - h) / 2. } else { PAD_TOP };
        Pose::at_origin(zoom, (left, top), natural, stage)
    }

    /// 整张都看得见要缩到多少；本来就放得下时是 1
    fn fit_zoom(&self) -> f32 {
        let (natural, stage) = (self.grid.size(), self.stage());
        let (w, h) = ((stage.0 - 2. * PAD_X).max(120.), (stage.1 - PAD_TOP - PAD_BOTTOM).max(90.));
        self.canvas.clamp_zoom((w / natural.0).min(h / natural.1).min(1.))
    }

    fn rest(&self) -> Pose {
        self.pose_at(if self.overview { self.fit_zoom() } else { 1. })
    }

    fn reset(&mut self, overview: bool, cx: &mut Context<Self>) {
        self.overview = overview;
        let rest = self.rest();
        self.canvas.reset(rest, cx);
        cx.notify();
    }

    /// 滚动一段距离：放得下的方向不动，另一个方向不滚出表格的边
    fn scroll_by(&mut self, dx: f32, dy: f32, smooth: bool, cx: &mut Context<Self>) {
        let (zoom, natural, stage) = (self.canvas.zoom(), self.grid.size(), self.stage());
        let at = Pose { zoom, pan: self.canvas.pan() }.origin(natural, stage);
        let along = |at: f32, by: f32, content: f32, stage: f32, before: f32, after: f32| {
            let end = stage - after - content;
            if end >= before {
                return at;
            }
            // 已经拖到边外面的不拽回来，只是不再往外走
            (at + by).clamp(end.min(at), before.max(at))
        };
        let left = along(at.0, dx, natural.0 * zoom, stage.0, PAD_X, PAD_X);
        let top = along(at.1, dy, natural.1 * zoom, stage.1, PAD_TOP, PAD_BOTTOM);
        let pan = Pose::at_origin(zoom, (left, top), natural, stage).pan;
        self.canvas.pan_to(pan, (smooth && !cx.reduce_motion()).then_some(motion::SPRING_SCROLL));
        cx.notify();
    }

    fn copy(&self, window: &mut Window, cx: &mut Context<Self>) {
        MarkdownWorkspace::copy_with_notice(self.block.to_markdown(), window, cx);
    }

    fn request_fullscreen_toggle(&self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |ws, cx| ws.toggle_image_viewer_fullscreen(window, cx));
        });
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let ctrl = modifiers.control || modifiers.platform;
        if modifiers.alt {
            return;
        }
        let page = (self.stage().1 - PAD_BOTTOM - KEY_SCROLL).max(KEY_SCROLL);
        match event.keystroke.key.as_str() {
            "+" | "=" => self.canvas.zoom_by(ZOOM_STEP, None, false, cx),
            "-" | "_" => self.canvas.zoom_by(1. / ZOOM_STEP, None, false, cx),
            "0" => self.reset(true, cx),
            "1" => self.reset(false, cx),
            "c" if ctrl => self.copy(window, cx),
            _ if ctrl => return,
            "escape" if self.fullscreen => self.request_fullscreen_toggle(window, cx),
            "escape" => self.request_close(window, cx),
            "f" | "f11" => self.request_fullscreen_toggle(window, cx),
            key @ ("left" | "right") if self.deck.is_some() => request_step(&self.workspace, key == "right", window, cx),
            "left" => self.scroll_by(KEY_SCROLL, 0., true, cx),
            "right" => self.scroll_by(-KEY_SCROLL, 0., true, cx),
            "up" => self.scroll_by(0., KEY_SCROLL, true, cx),
            "down" => self.scroll_by(0., -KEY_SCROLL, true, cx),
            "pageup" => self.scroll_by(0., page, true, cx),
            "pagedown" | "space" => self.scroll_by(0., -page, true, cx),
            "home" => self.scroll_by(0., 1e7, true, cx),
            "end" => self.scroll_by(0., -1e7, true, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// 看得见的那部分表格，左上角在画布的 `origin`
    fn render_table(&mut self, env: &TableEnv, pose: Pose, origin: (f32, f32), window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let z = pose.zoom;
        let (scale, settled) = (text_scale(z), !self.canvas.moving());
        let env = &env.scaled(scale);
        let rcx = &env.rcx;
        let natural = self.grid.size();
        let stage = self.stage();
        let rows = overlapping(&self.grid.tops, -origin.1 / z..(stage.1 - origin.1) / z);
        let cols = overlapping(&self.grid.lefts, -origin.0 / z..(stage.0 - origin.0) / z);
        let line = z.clamp(1., MAX_LINE);
        let border = rcx.style().border();
        let surface = BaseTheme::global(cx).tokens.colors.surface;
        let rule = |l: f32, t: f32, w: f32, h: f32| div().absolute().left(px(l)).top(px(t)).w(px(w)).h(px(h)).bg(border);

        let mut layer: Vec<AnyElement> = Vec::new();
        if rows.start == 0 {
            let radius = rcx.style().table().corner_radii.top_left.map_or(0., |r| f32::from(r.to_pixels(window.rem_size())) - 1.).max(0.);
            layer.push(
                div()
                    .absolute()
                    .left(px(line))
                    .top(px(line))
                    .w(px(natural.0 * z - 2. * line))
                    .h(px(self.grid.heights.first().copied().unwrap_or(0.) * z))
                    .bg(rcx.style().code_background())
                    .refine_style(rcx.style().table_head())
                    .rounded_t(px(radius))
                    .into_any_element(),
            );
        }
        for row in rows.clone().filter(|r| r + 1 < self.grid.heights.len()) {
            layer.push(rule(line, (self.grid.tops[row + 1] - 1.) * z, natural.0 * z - 2. * line, line).into_any_element());
        }
        for row in rows {
            let (top, height) = (self.grid.tops[row] * z, self.grid.heights[row] * z);
            // 竖线一行一段，不和横线叠在一起：线是半透明的，叠起来会深一块
            let above = if row == 0 { line } else { (self.grid.tops[row] - 1.) * z + line };
            let below = if row + 1 < self.grid.heights.len() { top + height } else { natural.1 * z - line };
            for col in cols.clone().filter(|c| c + 1 < self.grid.cols.len()) {
                layer.push(rule((self.grid.lefts[col + 1] - 1.) * z, above, line, below - above).into_any_element());
            }
            for col in cols.clone() {
                let Some(content) = self.content((row, col), env, scale, settled, window, cx) else { continue };
                let width = self.grid.cols[col];
                let pad = TABLE_CELL_PAD_X * z;
                // 文字取整可能多出不到一个像素：多给一点，断行和 100% 时一样
                let slack = if z == 1. { 0.05 } else { 0.5 + 0.5 * scale };
                let inner = (width - 2. * TABLE_CELL_PAD_X) * scale + slack;
                let left = match self.align(col) {
                    TableAlign::Center => (width * z - inner) / 2.,
                    TableAlign::Right => width * z - pad - inner,
                    TableAlign::None | TableAlign::Left => pad,
                };
                layer.push(
                    div()
                        .absolute()
                        .left(px(self.grid.lefts[col] * z))
                        .top(px(top))
                        .w(px(width * z))
                        .h(px(height))
                        .overflow_hidden()
                        .child(div().absolute().left(px(left)).top_0().w(px(inner)).h_full().flex().flex_col().justify_center().child(content))
                        .into_any_element(),
                );
            }
        }
        div()
            .absolute()
            .left(px(origin.0))
            .top(px(origin.1))
            .w(px(natural.0 * z))
            .h(px(natural.1 * z))
            .child(div().absolute().inset_0().bg(surface).border(px(line)).border_color(border).refine_style(rcx.style().table()))
            .children(layer)
            .into_any_element()
    }
}

impl ZoomView for TableView {
    fn pan_zoom(&mut self) -> &mut PanZoom {
        &mut self.canvas
    }

    fn request_close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |ws, cx| ws.close_image_viewer(window, cx));
        });
    }
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(env) = self.env.clone() else { return div().into_any_element() };
        let locale = cx.try_global::<Shell>().map_or(Locale::English, |s| s.locale);
        let c = LbColors::for_theme(cx.theme().mode.is_dark(), theme::palette(cx).paper_bg);
        let stage = self.stage();
        self.measure(&env, table_width(self.columns, (stage.0 - PAD_X * 2.).max(120.), env.zoom), window, cx);
        let natural = self.grid.size();
        if let Some(offset) = self.scroll.wanted.take() {
            let origin = (f32::from(offset.x) + PAD_X, f32::from(offset.y) + PAD_TOP);
            let zoom = self.canvas.zoom();
            let was = Pose { zoom, pan: self.canvas.pan() }.origin(natural, stage);
            // 只动真的滚了的方向：放得下的那个方向可能是居中的，或者被拖到了别处
            let shown = self.scroll.offset.get();
            let pick = |new: Pixels, old: Pixels, to: f32, was: f32| if (new - old).abs() > px(0.01) { to } else { was };
            let origin = (pick(offset.x, shown.x, origin.0, was.0), pick(offset.y, shown.y, origin.1, was.1));
            self.canvas.pan_to(Pose::at_origin(zoom, origin, natural, stage).pan, None);
        }
        let rest = self.rest();
        let pose = self.canvas.frame(Some(natural), stage, rest, window);
        let origin = pose.origin(natural, stage);
        let shown = (natural.0 * pose.zoom, natural.1 * pose.zoom);
        let content = content_bounds(self.canvas.stage_bounds(), origin, shown);

        let content_size = (shown.0 + 2. * PAD_X, shown.1 + PAD_TOP + PAD_BOTTOM);
        let offset = |at: f32, pad: f32, content: f32, stage: f32| px((at - pad).clamp((stage - content).min(0.), 0.));
        self.scroll.viewport.set(self.canvas.stage_bounds());
        self.scroll.content.set(size(px(content_size.0), px(content_size.1)));
        self.scroll.offset.set(point(offset(origin.0, PAD_X, content_size.0, stage.0), offset(origin.1, PAD_TOP, content_size.1, stage.1)));

        let table = self.render_table(&env, pose, origin, window, cx);
        let table = match self.enter {
            Some((turn, dir)) => {
                motion::animate_view_dir(div().absolute().inset_0().child(table), ("table-viewer-turn", turn), dir).into_any_element()
            }
            None => table,
        };
        let stage_el = div()
            .id("table-viewer-stage")
            .absolute()
            .top(px(HEADER_H))
            .left(px((f32::from(self.size.width) - stage.0) * 0.5))
            .w(px(stage.0))
            .h(px(stage.1))
            .overflow_hidden()
            .cursor(self.canvas.cursor())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    if on_press(this, ev, content.contains(&ev.position), cx) {
                        // 双击：放大到 2 倍，已经缩放过就回到 100%，都以指针为中心
                        let target = if (this.canvas.zoom() - 1.).abs() < 0.005 { 2. } else { 1. };
                        this.canvas.zoom_to(target, Some(ev.position), false, cx);
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                if let Some((dx, dy)) = on_scroll(this, ev, cx) {
                    this.scroll_by(dx, dy, false, cx);
                }
            }))
            .child(stage_events(self, cx))
            .child(table)
            .scrollbar(&self.scroll, ScrollbarAxis::Both);

        let toggle = if self.canvas.at_rest() && self.overview { FitToggle::ToActual } else { FitToggle::ToFit };
        let controls = zoom_controls(
            self.canvas.percent(),
            toggle,
            locale,
            c,
            (locale.text("image_zoom_actual"), |this: &mut Self, cx: &mut Context<Self>| this.reset(false, cx)),
            move |this, cx| {
                // 本来就整张放得下：两个位置是同一个，不来回切
                let overview = toggle == FitToggle::ToFit && this.fit_zoom() < 0.995;
                this.reset(overview, cx);
            },
            cx,
        );
        let nav = self.deck.map(|deck| lb_deck_nav(deck, self.workspace.clone(), locale, c));
        let split = nav.is_some();
        let bar = lb_bar(c, h_flex().items_center().gap(px(2.)).children(nav).when(split, |bar| bar.child(lb_divider(c))).child(controls));
        let header = lb_header(c, self.corner_radius)
            .child(h_flex().min_w_0().flex_1().pl(px(4.)).child(lb_title(locale.text("ctx_table"), c)))
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        lb_icon_btn("img-lb-copy", "icons/copy.svg", locale.text("table_copy_all"), c)
                            .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
                    )
                    .child(
                        lb_fullscreen_btn(self.fullscreen, locale, c)
                            .on_click(cx.listener(|this, _, window, cx| this.request_fullscreen_toggle(window, cx))),
                    )
                    .child(
                        lb_icon_btn("img-lb-close", "icons/x.svg", locale.text("tab_close"), c)
                            .on_click(cx.listener(|this, _, window, cx| this.request_close(window, cx))),
                    ),
            );
        div()
            .id("table-viewer")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(self.corner_radius))
            .bg(c.canvas)
            .text_color(c.fg)
            .on_key_down(cx.listener(Self::on_key))
            .child(stage_el)
            .child(header)
            .child(bar)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_spread_out_when_there_is_room() {
        // 两三列：不铺满整个大屏
        assert_eq!(table_width(2, 1800., 1.), 720.);
        assert_eq!(table_width(3, 1800., 1.), 1080.);
        // 列多：用满能用的宽度
        assert_eq!(table_width(8, 1800., 1.), 1800.);
        // 再多就保住每列的最小宽度，超出画布
        assert_eq!(table_width(20, 1800., 1.), 2600.);
        // 窄窗口：两列不超出窗口
        assert_eq!(table_width(2, 400., 1.), 400.);
    }

    #[test]
    fn narrow_columns_fit_and_wide_ones_share_the_rest() {
        // 放得下：多出来的按内容宽度的比例分
        assert_eq!(share_width(&[(64., 100.), (64., 300.)], 800.), [200., 600.]);
        // 放不下：短的一列不动，剩下的平分
        let shared = share_width(&[(50., 50.), (64., 900.), (64., 400.)], 650.);
        assert!((shared[0] - 50.).abs() < 0.1 && (shared[1] - 300.).abs() < 0.1 && (shared[2] - 300.).abs() < 0.1, "{shared:?}");
        // 再窄也不低于最小宽度
        assert!(share_width(&[(64., 200.), (64., 200.)], 60.).iter().all(|w| *w >= 64.));
    }

    #[test]
    fn text_sizes_come_from_a_fixed_ladder_just_below_the_zoom() {
        assert_eq!(text_scale(1.), 1.);
        assert_eq!(text_scale(2.), 2.);
        let mut sizes = std::collections::HashSet::new();
        for i in 0..4000 {
            let zoom = 0.1 + i as f32 * 0.001;
            let scale = text_scale(zoom);
            assert!(scale <= zoom * 1.0003 && scale > zoom * 0.98, "{zoom} {scale}");
            sizes.insert(scale.to_bits());
        }
        assert!(sizes.len() < 300, "{}", sizes.len());
    }

    #[test]
    fn only_rows_on_screen_are_drawn() {
        let tops = edges(&[10., 20., 30., 40.]);
        assert_eq!(tops, [1., 12., 33., 64., 105.]);
        assert_eq!(overlapping(&tops, -50.0..500.), 0..4);
        assert_eq!(overlapping(&tops, 13.0..40.), 1..3);
        assert_eq!(overlapping(&tops, 70.0..80.), 3..4);
        assert!(overlapping(&tops, 300.0..400.).len() <= 1);
        assert!(overlapping(&tops, -90.0..-10.).is_empty());
    }
}
