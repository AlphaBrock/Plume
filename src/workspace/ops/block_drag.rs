//! 按住块左侧的手柄拖动，调整块在文档里的位置（段落、标题、列表项、代码块、整张表格……都能拖）。
//! 块级拖拽动效：
//! - 按下不动松开还是原来的块菜单；挪动超过几像素才算开始拖，菜单随即收起
//! - 拖起来的块本身变成一张浮起的卡片（页面底色 + 渐显的阴影，略微放大一圈），按住的位置始终贴着指针
//! - 落点处开出一块和它一样大的浅灰空位，中间的块用弹簧滑开让位；空位换地方时也是弹簧滑过去
//! - 松手后块从卡片的位置滑进空位，阴影收回，落点处一层淡淡的灰色慢慢褪掉；取消则滑回原处
//! - 列表项连同缩进更深的子项一起搬；拖到编辑区上下边缘自动滚动
//!
//! 位移都只挪画的位置不改排版（量块高度时扣掉），弹簧每帧在渲染开始时走一步。
//! 只调换块的先后顺序，不改变块本身是不是在引用/列表里（和 Alt+↑/↓ 一样）。

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, App, Bounds, Context, Hsla, IntoElement, MouseButton, MouseMoveEvent, Pixels,
    Point, Styled, Window, div, point, px, rgb, size,
};
use gpui_kit::base::text::editor_host::Caret;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::ui::motion::{self, FrameSpring, SpringParams};
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{BlockMenuState, EditorViewMode, OverlayKind, flow_margins};
use gpui_kit::{BoxShadow, CursorStyle};

/// 按下后挪动超过这个距离才算开始拖
const DRAG_THRESHOLD: f32 = 4.0;
/// 离编辑区上下边缘这么近时自动滚动
const EDGE: f32 = 56.0;
/// 自动滚动最快每秒滚多少像素
const EDGE_SPEED: f32 = 650.0;
/// 两帧隔得再久，自动滚动也只按这么久算，卡顿之后不会突然跳一大段
const EDGE_MAX_STEP: Duration = Duration::from_millis(50);
/// 卡片和空位比块左右各宽出、上下各高出这么多
const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 4.0;
/// 一二级标题下方分隔线连同上面的留白：卡片和空位不包它，标题字才在中间
const HEADING_RULE: f32 = 7.0;

/// 块的位移（x, y），单位是像素
type Shift = FrameSpring<2>;
/// 0 到 1 之间的程度：浮起、透明度
pub(super) type Fade = FrameSpring<1>;

pub(super) fn slide<const N: usize>(from: [f32; N], to: [f32; N]) -> FrameSpring<N> {
    FrameSpring::new(from, to, motion::SPRING_DRAG).with_rest(0.05)
}

/// 从 `from` 弹回原位，沿用 `prev` 现在的速度：连着触发时不会一顿一顿
fn slide_home(from: [f32; 2], prev: Option<&Shift>) -> Shift {
    let mut s = slide(from, [0.0; 2]);
    s.vel = prev.map_or([0.0; 2], |p| p.vel);
    s
}

pub(super) fn fade(from: f32, to: f32, params: SpringParams) -> Fade {
    FrameSpring::new([from], [to], params)
}

pub(super) fn unit(f: &Fade) -> f32 {
    f.pos[0].clamp(0.0, 1.0)
}

/// 落点处的空位（内容坐标）
#[derive(Clone, Copy, Debug)]
struct Slot {
    /// 空位顶边（块正文顶部）
    y: FrameSpring<1>,
    h: f32,
    indent: f32,
    alpha: Fade,
}

/// 拖动相关的所有动画状态。渲染是 `&self`，放在 RefCell 里每帧走一步。
#[derive(Default)]
pub(crate) struct BlockMotion {
    last: Option<Instant>,
    /// 每块画的时候挪多少（x, y），向右向下为正
    shifts: HashMap<u64, Shift>,
    /// 浮成卡片的块（第一个是卡片底板画在它身上的块）和浮起程度
    lift: Option<(Vec<u64>, Fade)>,
    slot: Option<Slot>,
    glow: Option<(Vec<u64>, Fade)>,
}

impl BlockMotion {
    /// 走一帧；还有东西在动时返回 true（要再请求一帧）
    fn step(&mut self, now: Instant) -> bool {
        let dt = self
            .last
            .replace(now)
            .map_or(1.0 / 120.0, |l| now.saturating_duration_since(l).as_secs_f32().min(0.032));
        let mut moving = false;
        self.shifts.retain(|_, s| {
            moving |= s.step(dt);
            !(s.target == [0.0; 2] && s.resting())
        });
        if let Some((_, f)) = &mut self.lift {
            moving |= f.step(dt);
            if f.target == [0.0] && f.resting() {
                self.lift = None;
            }
        }
        if let Some(slot) = &mut self.slot {
            moving |= slot.y.step(dt) | slot.alpha.step(dt);
            if slot.alpha.target == [0.0] && slot.alpha.resting() {
                self.slot = None;
            }
        }
        if let Some((_, f)) = &mut self.glow {
            moving |= f.step(dt);
            if f.resting() {
                self.glow = None;
            }
        }
        if !moving {
            self.last = None;
        }
        moving
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockDrag {
    pub block_id: u64,
    pub origin: Point<Pixels>,
    pub pointer: Point<Pixels>,
    pub started: bool,
    /// 按下点到块外框顶部的距离：卡片按住哪里就一直贴着指针的哪里
    pub grab: f32,
    /// 插入点（按挪动前的块下标，`0..=块数`）；落在原位置时为 None
    pub drop: Option<usize>,
}

impl MarkdownWorkspace {
    /// 在块手柄上按下：先记下来，挪动够远才真正开始拖
    pub(in crate::workspace) fn begin_block_drag(&mut self, block_id: u64, at: Point<Pixels>) {
        if self.mode != EditorViewMode::Wysiwyg {
            return;
        }
        self.block_drag = Some(BlockDrag { block_id, origin: at, pointer: at, started: false, grab: 0.0, drop: None });
    }

    /// 正在拖的块（含跟着走的列表子项）的下标区间；还没开始拖时为 None
    pub(in crate::workspace) fn block_drag_span(&self) -> Option<Range<usize>> {
        let drag = self.block_drag.filter(|d| d.started)?;
        let idx = self.doc.blocks.iter().position(|b| b.id() == drag.block_id)?;
        Some(self.doc.drag_span(idx))
    }

    pub(in crate::workspace) fn block_drag_cursor(&self) -> Option<CursorStyle> {
        self.block_drag.filter(|d| d.started).map(|_| CursorStyle::ClosedHand)
    }

    /// 内容列原点（第 0 块外框顶部在窗口里的 y 减去它在内容里的位置）
    fn content_origin_y(&self) -> f32 {
        f32::from(self.scroll_handle.bounds().top()) + f32::from(self.scroll_handle.offset().y)
    }

    /// 卡片相对块原位置挪了多少（x, y）
    fn card_offset(&self, drag: &BlockDrag, start: usize) -> (f32, f32) {
        let top = self.view_cache.block_top(start);
        let dy = f32::from(drag.pointer.y) - drag.grab - self.content_origin_y() - top;
        (f32::from(drag.pointer.x - drag.origin.x), dy)
    }

    /// 块的列表/嵌套缩进（和编辑区排版一致），空位和卡片按它对齐正文左边
    fn list_marker_col(&self) -> f32 {
        (self.font_size() * 1.6).round()
    }

    fn block_indent(&self, idx: usize) -> f32 {
        let marker_col = self.list_marker_col();
        let item = self
            .doc
            .nest_of(idx)
            .iter()
            .filter_map(|c| match c {
                Ctn::Item(level) => Some((f32::from(*level) + 1.0) * marker_col),
                Ctn::Quote => None,
            })
            .fold(0.0, f32::max);
        let own = match self.doc.blocks.get(idx) {
            Some(
                RichBlock::BulletListItem { indent, .. }
                | RichBlock::OrderedListItem { indent, .. }
                | RichBlock::TaskListItem { indent, .. },
            ) => (*indent as f32) * marker_col,
            _ => 0.0,
        };
        own + item
    }

    /// 一组块正文的总高度（不含首块上边距、末块下边距；单个一二级标题不含下面的分隔线）
    fn span_body_height(&self, span: &Range<usize>) -> f32 {
        let tops = self.view_cache.block_tops.borrow();
        let (Some(a), Some(b)) = (tops.get(span.start), tops.get(span.end)) else {
            return 0.0;
        };
        let rule = if span.len() == 1 && heading_with_rule(&self.doc.blocks[span.start]) { HEADING_RULE } else { 0.0 };
        let mt = flow_margins(&self.doc, span.start).0;
        let mb = flow_margins(&self.doc, span.end - 1).1;
        (b - a - mt - mb - rule).max(0.0)
    }

    /// 落点：把拖走的块从文档里拿掉以后，离卡片顶边最近的那条块间缝。
    /// 缝的位置不随当前落点变化，所以不会在两个落点之间来回跳。
    fn block_drop_at(&self, pointer_y: f32, grab: f32, span: &Range<usize>) -> Option<usize> {
        let tops = self.view_cache.block_tops.borrow();
        let n = self.doc.blocks.len();
        if tops.len() < n + 1 || span.end > n {
            return None;
        }
        let h = tops[span.end] - tops[span.start];
        let top = pointer_y - grab - self.content_origin_y();
        let gap = |k: usize| if k <= span.start { tops[k] } else { tops[k] - h };
        let k = (0..=span.start)
            .chain(span.end..=n)
            .min_by(|&a, &b| (gap(a) - top).abs().total_cmp(&(gap(b) - top).abs()))?;
        (k != span.start && k != span.end).then_some(k)
    }

    /// 落在 `drop` 时：中间每块该往哪挪（滑开一个拖走块的高度），以及拖走的块整体挪多少
    fn shift_targets(&self, span: &Range<usize>, drop: Option<usize>) -> (HashMap<u64, f32>, f32) {
        let mut out = HashMap::new();
        let tops = self.view_cache.block_tops.borrow();
        let (Some(d), true) = (drop, tops.len() > self.doc.blocks.len()) else {
            return (out, 0.0);
        };
        let id = |i: usize| self.doc.blocks[i].id();
        let h = tops[span.end] - tops[span.start];
        let moved = if d > span.end {
            for i in span.end..d {
                out.insert(id(i), -h);
            }
            tops[d] - tops[span.end]
        } else {
            for i in d..span.start {
                out.insert(id(i), h);
            }
            tops[d] - tops[span.start]
        };
        (out, moved)
    }

    fn refresh_block_drop(&mut self) {
        let Some(mut drag) = self.block_drag else {
            return;
        };
        let Some(span) = self.block_drag_span() else {
            return;
        };
        let drop = self.block_drop_at(f32::from(drag.pointer.y), drag.grab, &span);
        if drop == drag.drop {
            return;
        }
        drag.drop = drop;
        self.block_drag = Some(drag);
        let (targets, moved) = self.shift_targets(&span, drop);
        let body_top = self.view_cache.block_top(span.start) + flow_margins(&self.doc, span.start).0;
        // 列表项落下后会换到新邻居的层级：空位先按新层级的缩进画出来
        let level_delta = drop.map_or(0, |to| self.doc.drop_level_delta(&span, to));
        let slot_indent = (self.block_indent(span.start) + f32::from(level_delta) * self.list_marker_col()).max(0.0);
        let mut m = self.block_motion.borrow_mut();
        for (id, s) in m.shifts.iter_mut() {
            s.target = [0.0, targets.get(id).copied().unwrap_or(0.0)];
        }
        for (id, ty) in targets {
            m.shifts.entry(id).or_insert(slide([0.0; 2], [0.0; 2])).target = [0.0, ty];
        }
        if let Some(slot) = &mut m.slot {
            slot.y.target = [body_top + moved];
            slot.indent = slot_indent;
        }
    }

    /// 渲染开始时走一帧动画
    pub(in crate::workspace) fn tick_block_motion(&self, window: &mut Window) {
        if self.block_motion.borrow_mut().step(Instant::now()) {
            window.request_animation_frame();
        }
    }

    /// 这一帧某块画的时候挪多少（x, y）：拖着的块贴着指针，其余按弹簧
    pub(in crate::workspace) fn block_draw_offset(&self, block_id: u64, is_source: bool) -> (f32, f32) {
        if is_source
            && let (Some(drag), Some(span)) = (self.block_drag, self.block_drag_span())
        {
            return self.card_offset(&drag, span.start);
        }
        self.block_motion.borrow().shifts.get(&block_id).map_or((0.0, 0.0), |s| (s.pos[0], s.pos[1]))
    }

    /// 块浮成卡片的程度（0 表示照常）：浮着的块画在最上层
    pub(in crate::workspace) fn block_card_lift(&self, block_id: u64) -> f32 {
        self.block_motion
            .borrow()
            .lift
            .as_ref()
            .filter(|(ids, _)| ids.contains(&block_id))
            .map_or(0.0, |(_, f)| f.pos[0].max(0.0))
    }

    /// 计算块当前视觉左缩进（列表层级 + 嵌套引用竖线留白），供缩进/反缩进横向弹簧计算精确位移差。
    pub(in crate::workspace) fn block_visual_indent(&self, idx: usize) -> f32 {
        let base = self.block_indent(idx);
        let quote_depth = self
            .doc
            .nest_of(idx)
            .iter()
            .filter(|c| **c == Ctn::Quote)
            .count() as f32;
        let own_quote = matches!(
            self.doc.blocks.get(idx),
            Some(RichBlock::Blockquote { .. })
        ) as u8 as f32;
        base + (quote_depth + own_quote) * 17.0
    }

    /// 键盘 `Alt+↑/↓` 交换块时的双向物理弹簧滑移与落位柔和光晕（与拖拽放手手感一致）。
    pub(in crate::workspace) fn animate_block_swap(
        &self,
        moved_id: u64,
        moved_dy: f32,
        displaced_id: u64,
        displaced_dy: f32,
        cx: &App,
    ) {
        if cx.reduce_motion() {
            return;
        }
        let mut m = self.block_motion.borrow_mut();
        let accum = |shifts: &mut HashMap<u64, Shift>, id: u64, dy: f32| {
            let prev = shifts.get(&id).copied();
            let [x, y] = prev.map_or([0.0, 0.0], |s| s.pos);
            let next_y = (y + dy).clamp(-260.0, 260.0);
            shifts.insert(id, slide_home([x, next_y], prev.as_ref()));
        };
        if moved_dy.abs() > 0.5 {
            accum(&mut m.shifts, moved_id, moved_dy);
        }
        if displaced_dy.abs() > 0.5 {
            accum(&mut m.shifts, displaced_id, displaced_dy);
        }
        m.glow = Some((vec![moved_id], fade(0.85, 0.0, motion::SPRING_GLOW)));
    }

    /// 列表缩进/反缩进或退出引用/列表时的横向亚像素弹簧滑移。
    pub(in crate::workspace) fn animate_block_horizontal(
        &self,
        block_id: u64,
        start_dx: f32,
        cx: &App,
    ) {
        if cx.reduce_motion() || start_dx.abs() < 0.5 {
            return;
        }
        let mut m = self.block_motion.borrow_mut();
        let prev = m.shifts.get(&block_id).copied();
        let [x, y] = prev.map_or([0.0, 0.0], |s| s.pos);
        let next_x = (x + start_dx).clamp(-72.0, 72.0);
        m.shifts.insert(block_id, slide_home([next_x, y], prev.as_ref()));
    }

    /// 还有块被拖拽浮起成卡片（拖拽期间先不画光标，键盘交换/缩进时仍保持光滑光标可见）
    pub(in crate::workspace) fn block_motion_busy(&self) -> bool {
        self.block_motion.borrow().lift.is_some()
    }

    /// 块拖拽/换序/缩进/落点微光、表格行列拖动是否有任意动画仍在推进（用于暂停离屏首测以保障动画帧率）
    pub(in crate::workspace) fn block_motion_animating(&self) -> bool {
        let m = self.block_motion.borrow();
        !m.shifts.is_empty() || m.lift.is_some() || m.slot.is_some() || m.glow.is_some() || self.table_motion_active()
    }

    /// 卡片底板：页面底色 + 随浮起渐显的阴影，比块略宽一圈；画在一组块的第一块身上、盖住整组
    pub(in crate::workspace) fn block_card_backdrop(&self, idx: usize, block_id: u64, pal: Palette, dark: bool) -> Option<AnyElement> {
        let m = self.block_motion.borrow();
        let (ids, lift) = m.lift.as_ref()?;
        if ids.first() != Some(&block_id) {
            return None;
        }
        let l = lift.pos[0].max(0.0);
        let a = unit(lift);
        drop(m);
        let span = idx..(idx + self.block_motion.borrow().lift.as_ref().map_or(1, |(ids, _)| ids.len()));
        let h = self.span_body_height(&span);
        let bg: Hsla = if dark { rgb(0x2b2e34).into() } else { pal.paper_bg };
        Some(
            div()
                .absolute()
                .top(px(-PAD_Y - l))
                .h(px(h + PAD_Y * 2.0 + l * 2.0))
                .left(px(46.0 + self.block_indent(idx) - PAD_X - 3.0 * l))
                .right(px(-PAD_X - 3.0 * l))
                .rounded(px(8.0))
                .bg(bg)
                .shadow(card_shadow(dark, a))
                .into_any_element(),
        )
    }

    /// 落下后那层淡灰色（不挡鼠标）
    pub(in crate::workspace) fn block_glow_overlay(&self, block: &RichBlock, dark: bool) -> Option<AnyElement> {
        let m = self.block_motion.borrow();
        let (ids, f) = m.glow.as_ref()?;
        if !ids.contains(&block.id()) || unit(f) <= 0.003 {
            return None;
        }
        let rule = if heading_with_rule(block) { HEADING_RULE } else { 0.0 };
        Some(
            div()
                .absolute()
                .top(px(-PAD_Y))
                .bottom(px(rule - PAD_Y))
                .left(px(46.0 - PAD_X))
                .right(px(-PAD_X))
                .rounded(px(8.0))
                .bg(neutral(dark, 0.05 * unit(f)))
                .into_any_element(),
        )
    }

    /// 空位在窗口里的位置和颜色（画在编辑区内容上面、卡片下面）
    pub(in crate::workspace) fn block_slot_paint(&self, dark: bool) -> Option<(Bounds<Pixels>, Hsla)> {
        let slot = self.block_motion.borrow().slot?;
        let a = unit(&slot.alpha);
        if a <= 0.003 {
            return None;
        }
        let left = self.content_left.get() + slot.indent - PAD_X;
        let right = self.content_right.get() + PAD_X;
        let top = self.content_origin_y() + slot.y.pos[0] - PAD_Y;
        Some((
            Bounds::new(point(px(left), px(top)), size(px((right - left).max(0.0)), px(slot.h + PAD_Y * 2.0))),
            neutral(dark, 0.055 * a),
        ))
    }

    /// 拖动中的鼠标移动；在拖块时返回 true（调用方不再处理文字拖选和表格把手）
    pub(in crate::workspace) fn block_drag_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(mut drag) = self.block_drag else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // 在编辑区外松开了鼠标，没收到抬起事件：当作取消
            self.cancel_block_drag(cx);
            return true;
        }
        drag.pointer = event.position;
        if !drag.started {
            let moved = (event.position.x - drag.origin.x)
                .abs()
                .max((event.position.y - drag.origin.y).abs());
            if f32::from(moved) <= DRAG_THRESHOLD {
                self.block_drag = Some(drag);
                return true;
            }
            let Some(idx) = self.doc.blocks.iter().position(|b| b.id() == drag.block_id) else {
                self.block_drag = None;
                return true;
            };
            let span = self.doc.drag_span(idx);
            let top = self.view_cache.block_top(idx);
            drag.grab = f32::from(drag.origin.y) - self.content_origin_y() - top;
            drag.started = true;
            self.overlay.block_menu = None;
            self.dragging = false;
            self.table_ui.hover = None;
            self.block_drag = Some(drag);
            let ids: Vec<u64> = self.doc.blocks[span.clone()].iter().map(|b| b.id()).collect();
            let body_top = top + flow_margins(&self.doc, idx).0;
            let slot = Slot {
                y: slide([body_top], [body_top]),
                h: self.span_body_height(&span),
                indent: self.block_indent(idx),
                alpha: fade(0.0, 1.0, motion::SPRING_SLOT_FADE),
            };
            let mut m = self.block_motion.borrow_mut();
            for id in &ids {
                m.shifts.remove(id);
            }
            m.lift = Some((ids, fade(0.0, 1.0, motion::SPRING_LIFT)));
            m.slot = Some(slot);
            m.glow = None;
            drop(m);
            self.edge_scroll_at.set(None);
        } else {
            self.block_drag = Some(drag);
        }
        self.refresh_block_drop();
        cx.notify();
        true
    }

    /// 松开鼠标：拖到了新位置就把块搬过去。有拖动状态（哪怕没拖起来）都返回 true
    pub(in crate::workspace) fn block_drag_up(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.block_drag else {
            return false;
        };
        if !drag.started {
            self.block_drag = None;
            self.toggle_block_menu(drag.block_id, drag.origin);
            cx.notify();
            return true;
        }
        let (Some(span), Some(to)) = (self.block_drag_span(), drag.drop) else {
            self.cancel_block_drag(cx);
            return true;
        };
        let (dx, dy) = self.card_offset(&drag, span.start);
        let (_, moved) = self.shift_targets(&span, Some(to));
        let count = span.len();
        let old_indent = self.block_indent(span.start);
        self.block_drag = None;
        let Some(start) = self.doc.move_blocks(span, to) else {
            self.cancel_block_drag(cx);
            return true;
        };
        // 列表项换了层级，排版里的左边也跟着变了：从卡片原来的横向位置滑进新缩进
        let dx = dx - (self.block_indent(start) - old_indent);
        let ids: Vec<u64> = self.doc.blocks[start..start + count].iter().map(|b| b.id()).collect();
        {
            // 搬完以后块就排在新位置上了：其余块剩下没滑完的那一截接着收回；
            // 搬过去的块从卡片的位置滑进来，阴影跟着收回，落点处的淡灰色慢慢褪掉
            let mut m = self.block_motion.borrow_mut();
            for s in m.shifts.values_mut() {
                s.pos[1] -= s.target[1];
                s.target = [0.0; 2];
            }
            for id in &ids {
                m.shifts.insert(*id, slide([dx, dy - moved], [0.0; 2]));
            }
            if let Some((lift_ids, f)) = &mut m.lift {
                *lift_ids = ids.clone();
                f.target = [0.0];
            }
            m.slot = None;
            m.glow = Some((ids, fade(1.0, 0.0, motion::SPRING_GLOW)));
        }
        self.after_block_move(start, window, cx);
        cx.notify();
        true
    }

    /// 拖着块或表格行列时按 Esc：取消拖动。没在拖时返回 false，按键照常处理
    pub(in crate::workspace) fn block_drag_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.cancel_table_drag(cx) {
            return true;
        }
        let dragging = self.block_drag.is_some();
        self.cancel_block_drag(cx);
        dragging
    }

    /// 取消拖动：卡片滑回原处、阴影收回，让位的块滑回去，空位淡出
    fn cancel_block_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.block_drag.take() else {
            return;
        };
        if drag.started
            && let Some(idx) = self.doc.blocks.iter().position(|b| b.id() == drag.block_id)
        {
            let span = self.doc.drag_span(idx);
            let (dx, dy) = self.card_offset(&drag, idx);
            let body_top = self.view_cache.block_top(idx) + flow_margins(&self.doc, idx).0;
            let mut m = self.block_motion.borrow_mut();
            for s in m.shifts.values_mut() {
                s.target = [0.0; 2];
            }
            for b in &self.doc.blocks[span] {
                m.shifts.insert(b.id(), slide([dx, dy], [0.0; 2]));
            }
            if let Some((_, f)) = &mut m.lift {
                f.target = [0.0];
            }
            if let Some(slot) = &mut m.slot {
                slot.y.target = [body_top];
                slot.alpha.target = [0.0];
            }
        }
        cx.notify();
    }

/// 点块手柄：打开/收起这个块的菜单
    fn toggle_block_menu(&mut self, block_id: u64, at: Point<Pixels>) {
        let already = self.overlay.block_menu.as_ref().is_some_and(|m| m.block_id == block_id);
        if already {
            self.overlay.block_menu = None;
        } else if self.just_dismissed(OverlayKind::Block(block_id)) {
            // 同一次点击已经把这个块的菜单收起了，当作关闭
        } else if let Some(block_idx) = self.doc.blocks.iter().position(|b| b.id() == block_id) {
            self.overlay.slash_menu = None;
            self.overlay.fence_menu = None;
            self.overlay.emoji_picker = None;
            self.overlay.bump_block_menu_anim();
            self.overlay.block_menu = Some(BlockMenuState {
                block_idx,
                block_id,
                anchor: point(at.x - px(10.), at.y + px(14.)),
                sub: None,
                table_hover: None,
            });
        }
    }

    /// 搬完以后：光标放到搬过去的块开头
    fn after_block_move(&mut self, start: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_image = None;
        self.table_ui.press_cell = None;
        let addr = self
            .doc
            .ordered_leaves()
            .into_iter()
            .map(|(_, a)| a)
            .find(|a| a.block_index() == start)
            .unwrap_or(LeafAddr::Block(start));
        self.place_caret(addr, Caret::new(0), false);
        self.clamp_cursor_after_doc_change();
        window.focus(&self.focus_handle, cx);
    }

    /// 渲染开始时走一步：拖着块或行列、指针停在编辑区上下边缘就自动滚动，滚到头或离开边缘就不再要新的帧
    pub(in crate::workspace) fn tick_drag_autoscroll(&mut self, window: &mut Window) {
        let scrolling = if let Some(drag) = self.block_drag.filter(|d| d.started) {
            let scrolling = self.edge_scroll_step(f32::from(drag.pointer.y));
            if scrolling {
                self.refresh_block_drop();
            }
            scrolling
        } else {
            self.table_autoscroll_step()
        };
        if scrolling {
            window.request_animation_frame();
        } else {
            self.edge_scroll_at.set(None);
        }
    }

    /// 指针在编辑区上下边缘附近时，按离上一步过了多久滚一小段（越靠边越快）；还能接着滚返回 true
    pub(super) fn edge_scroll_step(&self, y: f32) -> bool {
        let viewport = self.scroll_handle.bounds();
        let speed = edge_speed(y, f32::from(viewport.top()), f32::from(viewport.bottom()));
        let offset = self.scroll_handle.offset();
        let max = f32::from(self.scroll_handle.max_offset().y).abs();
        let at_end = if speed > 0.0 { f32::from(offset.y) <= -max } else { f32::from(offset.y) >= 0.0 };
        if speed == 0.0 || at_end {
            return false;
        }
        let now = Instant::now();
        // 第一步只记下时间，下一帧才有时长可算
        if let Some(last) = self.edge_scroll_at.replace(Some(now)) {
            let dt = now.duration_since(last).min(EDGE_MAX_STEP).as_secs_f32();
            let next = (f32::from(offset.y) - speed * dt).clamp(-max, 0.0);
            self.scroll_handle.set_offset(point(offset.x, px(next)));
        }
        true
    }
}

/// 指针在 `y` 时自动滚动的速度（像素/秒，向下为正）：离上下边缘 `EDGE` 以内越靠边越快，中间是 0
fn edge_speed(y: f32, top: f32, bottom: f32) -> f32 {
    let (top, bottom) = (top + EDGE, bottom - EDGE);
    if y < top {
        -((top - y).min(EDGE) / EDGE) * EDGE_SPEED
    } else if y > bottom {
        ((y - bottom).min(EDGE) / EDGE) * EDGE_SPEED
    } else {
        0.0
    }
}

/// 一二级标题下面有分隔线
fn heading_with_rule(block: &RichBlock) -> bool {
    matches!(block, RichBlock::Heading { level, .. } if *level <= 2)
}

/// 中性的灰（亮色主题是黑、暗色主题是白，按透明度叠）：空位和落下后的底色都用它，不抢正文的颜色
pub(super) fn neutral(dark: bool, alpha: f32) -> Hsla {
    if dark { gpui_kit::white().opacity(alpha) } else { gpui_kit::black().opacity(alpha) }
}

/// 卡片阴影：一圈细描边 + 柔和的投影，随浮起程度 `a` 渐显
pub(super) fn card_shadow(dark: bool, a: f32) -> Vec<BoxShadow> {
    let s = |color: Hsla, y: f32, blur: f32, spread: f32| BoxShadow {
        color: color.opacity(color.a * a),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: false,
    };
    let black = gpui_kit::black();
    if dark {
        vec![
            s(gpui_kit::white().opacity(0.12), 0.0, 0.0, 0.5),
            s(black.opacity(0.55), 12.0, 32.0, -8.0),
            s(black.opacity(0.3), 2.0, 6.0, -1.0),
        ]
    } else {
        vec![
            s(black.opacity(0.08), 0.0, 0.0, 0.5),
            s(black.opacity(0.18), 12.0, 32.0, -8.0),
            s(black.opacity(0.08), 3.0, 8.0, -2.0),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_scrolling_speeds_up_toward_the_edges_and_stops_in_the_middle() {
        assert_eq!(edge_speed(400.0, 0.0, 800.0), 0.0);
        assert_eq!(edge_speed(0.0, 0.0, 800.0), -EDGE_SPEED);
        assert_eq!(edge_speed(900.0, 0.0, 800.0), EDGE_SPEED);
        let slow = edge_speed(800.0 - EDGE * 0.75, 0.0, 800.0);
        let fast = edge_speed(800.0 - EDGE * 0.25, 0.0, 800.0);
        assert!(0.0 < slow && slow < fast && fast < EDGE_SPEED);
    }

    #[test]
    fn repeated_moves_keep_the_speed_and_still_come_to_rest() {
        let mut s = slide_home([0.0, -40.0], None);
        for _ in 0..5 {
            s.step(1.0 / 60.0);
        }
        assert!(s.vel[1] > 0.0);
        // 还没停又换了一次：位置叠上新的一段，速度不清零
        let again = slide_home([s.pos[0], s.pos[1] - 40.0], Some(&s));
        assert_eq!(again.vel, s.vel);
        let mut s = again;
        for _ in 0..120 {
            s.step(1.0 / 60.0);
        }
        assert!(s.resting());
    }
}
