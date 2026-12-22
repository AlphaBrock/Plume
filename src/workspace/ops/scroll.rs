//! 编辑器平滑滚动、光标可见性保持与侧栏大纲自动跟随逻辑。

use std::time::Duration;

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    PinchEvent, Point, ScrollDelta, ScrollEvent, StatefulInteractiveElement, Styled, TouchPhase,
    Window, div, point, px,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::component::input::{BufferPoint, RopeExt as _};
use gpui_kit::prelude::*;

use crate::markdown::richtext::LeafAddr;
#[cfg(windows)]
use crate::platform;
use crate::storage::PageWidth;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::substates::resolve_source_outline_heading;
use crate::workspace::{MarkdownWorkspace, ScrollAnimTarget};
use crate::workspace::types::{EditorViewMode, lucide_icon};

impl MarkdownWorkspace {
    // ---- 精准滚动定位、真实打字机居中与大纲 Scroll-Spy ----

    /// 尝试按目标屏幕纵向比例 `rel_y`（`None` 时沿用顶部 32px 留白）将 `addr` 精确滚入 WYSIWYG 视口。
    pub(in crate::workspace) fn try_scroll_to_leaf_at_rel_y(
        &self,
        addr: LeafAddr,
        rel_y: Option<f32>,
    ) -> bool {
        let Some(leaf_key) = self.doc.leaf_key_for(addr) else {
            return false;
        };
        let viewport = self.scroll_handle.bounds();
        let view_h = f32::from(viewport.size.height);
        if view_h <= 1.0 {
            return false;
        }
        let geoms = self.view_cache.geometries.borrow();
        let Some(geom) = geoms.get(&leaf_key) else {
            // 块不在画的范围里（虚拟化）：先按记下的块位置滚到目标纵向比例附近，下一帧排版好再精确对齐
            if let Some(ry) = rel_y {
                let idx = addr.block_index();
                let tops = self.view_cache.block_tops.borrow();
                if let Some(&top) = tops.get(idx) {
                    let want = (top - view_h * ry.clamp(0.08, 0.78)).max(0.0);
                    let max_y = f32::from(self.scroll_handle.max_offset().y.abs())
                        .max(tops.last().copied().unwrap_or(0.0));
                    let current = self.scroll_handle.offset();
                    self.scroll_handle
                        .set_offset(Point::new(current.x, px(-want.clamp(0.0, max_y))));
                } else {
                    self.scroll_to_block_top(addr, false);
                }
            } else {
                self.scroll_to_block_top(addr, false);
            }
            return false;
        };
        let target_y_in_win = match rel_y {
            Some(ry) => viewport.top() + px(view_h * ry.clamp(0.08, 0.78)),
            None => viewport.top() + px(32.0),
        };
        let current_y_in_win = if rel_y.is_some() && self.cursor_leaf == Some(addr) {
            geom.position_for_caret(self.cursor_head).y
        } else {
            geom.bounds().top()
        };
        let delta = current_y_in_win - target_y_in_win;
        let current = self.scroll_handle.offset();
        let max_y = self.scroll_handle.max_offset().y.abs();
        let next_y = (current.y - delta).clamp(-max_y, px(0.0));
        self.scroll_handle.set_offset(Point::new(current.x, next_y));
        true
    }

    /// 按上一帧记下的块位置把块滚到视口里（块没画、没有排版时用）。`only_if_hidden` 时块已在视口里就不动，
    /// 超出底部时也只按最小距离滚入视口，不强制顶对齐。返回是否真的滚动了。
    pub(in crate::workspace) fn scroll_to_block_top(&self, addr: LeafAddr, only_if_hidden: bool) -> bool {
        let idx = addr.block_index();
        let tops = self.view_cache.block_tops.borrow();
        let (Some(&top), Some(&bottom)) = (tops.get(idx), tops.get(idx + 1)) else {
            return false;
        };
        let viewport = self.scroll_handle.bounds();
        let view_h = f32::from(viewport.size.height);
        let current = self.scroll_handle.offset();
        let scroll_top = -f32::from(current.y);
        let in_table = matches!(addr, LeafAddr::TableCell { .. });
        let Some(want) = block_scroll_target_y(
            top,
            bottom,
            scroll_top,
            view_h,
            only_if_hidden,
            self.prefs.typewriter_mode && !in_table,
            self.prefs.typewriter_keep_center,
        ) else {
            return false;
        };
        let max_y = f32::from(self.scroll_handle.max_offset().y.abs()).max(tops.last().copied().unwrap_or(0.0));
        let next_y = -want.clamp(0.0, max_y);
        if (next_y - f32::from(current.y)).abs() < 0.5 {
            return false;
        }
        self.scroll_handle.set_offset(Point::new(current.x, px(next_y)));
        true
    }

    /// 沿临界阻尼弹簧平滑滚向指定纵向偏移 `target_y`（≤ 0）；`reduce_motion` 开启时直接落位。
    pub(in crate::workspace) fn smooth_scroll_to_offset(
        &mut self,
        target_y: f32,
        params: motion::SpringParams,
        cx: &gpui_kit::App,
    ) -> bool {
        let current = self.scroll_handle.offset();
        let cur_y = f32::from(current.y);
        let raw_max = f32::from(self.scroll_handle.max_offset().y);
        let max_y = if raw_max.is_finite() { raw_max.abs() } else { 0.0 };
        let clamped = target_y.clamp(-max_y, 0.0);
        if !cur_y.is_finite() || !clamped.is_finite() || (clamped - cur_y).abs() < 0.5 {
            return false;
        }
        if cx.reduce_motion() {
            self.cancel_smooth_scroll();
            self.scroll_handle.set_offset(Point::new(current.x, px(clamped)));
            return true;
        }
        if !self.scroll_tween.is_moving() || self.scroll_anim_target.is_none() {
            self.scroll_tween.jump(cur_y);
        }
        self.scroll_tween.animate_to_with(clamped, params);
        self.scroll_anim_target = Some(ScrollAnimTarget::OffsetY);
        self.last_anim_scroll_y = Some(cur_y);
        true
    }

    /// 保证光标在视野内；若开启打字机模式且光标不在表格单元格内，则将当前行平滑保持在视口约 42%/50% 高度处。
    /// 返回是否实际触发了滚动。
    pub(in crate::workspace) fn ensure_caret_visible(&mut self, cx: &gpui_kit::App) -> bool {
        let Some(addr) = self.cursor_leaf else {
            return false;
        };
        let Some(leaf_key) = self.doc.leaf_key_for(addr) else {
            return false;
        };
        let viewport = self.scroll_handle.bounds();
        if viewport.size.height <= px(1.0) {
            return false;
        }
        let geoms = self.view_cache.geometries.borrow();
        let Some(geom) = geoms.get(&leaf_key) else {
            drop(geoms);
            self.cancel_smooth_scroll();
            // 光标块还没排版（刚插入或跳到视口外）：先按块位置滚入视口，待本轮渲染排版后再精确对齐
            if self.scroll_to_block_top(addr, true) {
                self.reveal_after_render.set(true);
                return true;
            }
            return false;
        };
        let pos = geom.position_for_caret(self.cursor_head);
        // 行/块增删展开或收拢动画期间扣除临时纵向偏移，确保首帧即可精确滚动到最终落位
        let flow_dy = self
            .flow_shift_anim
            .as_ref()
            .filter(|a| addr.block_index() >= a.from_idx)
            .map_or(0.0, |a| a.spring.value());
        let lh = geom.line_height().max(px(20.0));
        drop(geoms);
        let in_table = matches!(addr, LeafAddr::TableCell { .. });
        let Some(delta_f) = caret_scroll_delta(
            f32::from(pos.y) - flow_dy,
            f32::from(lh),
            f32::from(viewport.top()),
            f32::from(viewport.bottom()),
            self.prefs.typewriter_mode,
            self.prefs.typewriter_keep_center,
            in_table,
        ) else {
            return false;
        };
        let current = self.scroll_handle.offset();
        let max_y = self.scroll_handle.max_offset().y.abs();
        let next_y = (current.y - px(delta_f)).clamp(-max_y, px(0.0));
        if (next_y - current.y).abs() < px(0.5) {
            return false;
        }
        self.smooth_scroll_to_offset(f32::from(next_y), motion::SPRING_TYPEWRITER, cx)
    }

    /// 安排在本轮渲染并完成 `prepaint`（`geometries` 与表格单元格布局刷新）后再检查光标可见性，
    /// 避免在事件期直接注册 `on_next_frame` 于绘制前读取上一帧过期几何信息。
    pub(in crate::workspace) fn schedule_caret_reveal(&self, _window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_after_render.set(true);
        cx.notify();
    }

    pub(in crate::workspace) fn scroll_page(&mut self, down: bool, cx: &mut Context<Self>) {
        let viewport = self.scroll_handle.bounds();
        let step = f32::from((viewport.size.height * 0.85).max(px(240.0)));
        let base_y = if matches!(self.scroll_anim_target, Some(ScrollAnimTarget::OffsetY))
            && self.scroll_tween.is_moving()
        {
            self.scroll_tween.target()
        } else {
            f32::from(self.scroll_handle.offset().y)
        };
        let delta = if down { -step } else { step };
        if self.smooth_scroll_to_offset(base_y + delta, motion::SPRING_SCROLL, cx) {
            cx.notify();
        }
    }

    pub(in crate::workspace) fn scroll_to_leaf(
        &mut self,
        addr: LeafAddr,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_to_leaf_inner(addr, None, window, cx);
    }

    /// 切回 WYSIWYG 模式时将目标块/光标保持在源码模式对应的同一屏幕纵向比例 `rel_y` 处。
    pub(in crate::workspace) fn scroll_to_leaf_at_rel_y(
        &mut self,
        addr: LeafAddr,
        rel_y: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_to_leaf_inner(addr, Some(rel_y), window, cx);
    }

    fn scroll_to_leaf_inner(
        &mut self,
        addr: LeafAddr,
        rel_y: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode == EditorViewMode::Wysiwyg && self.try_scroll_to_leaf_at_rel_y(addr, rel_y) {
            self.pending_scroll_leaf = None;
            return;
        }
        self.pending_scroll_leaf = Some((addr, rel_y));
        let entity = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = entity.update(cx, |this, cx| {
                let Some((pending, pending_rel)) = this.pending_scroll_leaf else {
                    return;
                };
                if this.try_scroll_to_leaf_at_rel_y(pending, pending_rel) {
                    this.pending_scroll_leaf = None;
                    cx.notify();
                } else {
                    let retry = cx.entity().downgrade();
                    window.on_next_frame(move |_, cx| {
                        let _ = retry.update(cx, |this, cx| {
                            if let Some((p2, rel2)) = this.pending_scroll_leaf.take()
                                && this.try_scroll_to_leaf_at_rel_y(p2, rel2)
                            {
                                cx.notify();
                            }
                        });
                    });
                }
            });
        });
    }

    /// 取消正在进行的大纲平滑滚动动画（用户手动滚动、按键或切换文档时调用，绝不与用户抢滚动条）。
    pub(in crate::workspace) fn cancel_smooth_scroll(&mut self) {
        self.scroll_tween.stop();
        self.scroll_anim_target = None;
        self.last_anim_scroll_y = None;
    }

    /// 计算将指定块滚动到视口顶部留白处（32px）的目标 `scroll_handle.offset().y` 值（≤ 0）。
    pub(in crate::workspace) fn compute_scroll_target_y(&self, addr: LeafAddr) -> Option<f32> {
        let viewport = self.scroll_handle.bounds();
        let view_h = f32::from(viewport.size.height);
        if !view_h.is_finite() || view_h <= 1.0 {
            return None;
        }
        let current_y = f32::from(self.scroll_handle.offset().y);
        let raw_max = f32::from(self.scroll_handle.max_offset().y);
        let max_y = if raw_max.is_finite() { raw_max.abs() } else { 0.0 };

        // 优先使用已排版的精确几何位置
        if let Some(leaf_key) = self.doc.leaf_key_for(addr) {
            let geoms = self.view_cache.geometries.borrow();
            if let Some(geom) = geoms.get(&leaf_key) {
                let target_top = viewport.top() + px(32.0);
                let delta = f32::from(geom.bounds().top() - target_top);
                if delta.is_finite() {
                    return Some((current_y - delta).clamp(-max_y, 0.0));
                }
            }
        }

        // 未渲染（虚拟化）的块：按记下的块位置估算目标，滚入视口排版后再平滑微调对齐
        let idx = addr.block_index();
        let tops = self.view_cache.block_tops.borrow();
        let top = *tops.get(idx)?;
        if !top.is_finite() {
            return None;
        }
        let want = (top - 32.0).max(0.0);
        let eff_max = if max_y > 0.0 {
            max_y
        } else {
            tops.last().copied().unwrap_or(0.0).max(0.0)
        };
        Some(-want.clamp(0.0, eff_max))
    }

    /// 沿弹簧（不冲过头）平滑滚动到目标块。
    /// 注意：此方法可在点击事件回调中调用，严禁直接调用 `window.request_animation_frame()`
    /// （GPUI 仅在 `Render::render` / prepaint / paint 阶段存在 `current_view()`，事件期调用必 panic）；
    /// 这里仅通过 `cx.notify()` 触发重绘，由 `Render::render` 中的 `tick_smooth_scroll` 安全驱动逐帧动画。
    pub(in crate::workspace) fn smooth_scroll_to_leaf(
        &mut self,
        addr: LeafAddr,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_scroll_leaf = None;
        let current_y = f32::from(self.scroll_handle.offset().y);
        let Some(target_y) = self.compute_scroll_target_y(addr) else {
            self.scroll_to_leaf(addr, window, cx);
            return;
        };
        if !current_y.is_finite() || !target_y.is_finite() {
            self.cancel_smooth_scroll();
            return;
        }
        let has_exact_geom = self
            .doc
            .leaf_key_for(addr)
            .is_some_and(|k| self.view_cache.geometries.borrow().contains_key(&k));
        if (target_y - current_y).abs() < 1.0 {
            self.cancel_smooth_scroll();
            if !has_exact_geom {
                self.scroll_to_leaf(addr, window, cx);
            }
            return;
        }
        if cx.reduce_motion() {
            self.cancel_smooth_scroll();
            self.scroll_to_leaf(addr, window, cx);
            return;
        }
        self.scroll_tween.jump(current_y);
        self.scroll_tween.animate_to_with(target_y, motion::SPRING_SCROLL);
        self.scroll_anim_target = Some(ScrollAnimTarget::Leaf(addr));
        self.last_anim_scroll_y = Some(current_y);
        cx.notify();
    }

    /// 在每帧 `render()` 中推进平滑滚动缓动；若目标块刚进入视口完成排版，自动修正目标坐标，
    /// 若检测到用户手动滚轮或拖动滚动条则立即停止动画。
    pub(in crate::workspace) fn tick_smooth_scroll(&mut self, window: &mut Window) {
        let Some(target) = self.scroll_anim_target else {
            return;
        };
        if self.show_home || self.mode != EditorViewMode::Wysiwyg {
            self.cancel_smooth_scroll();
            return;
        }
        let cur_offset = self.scroll_handle.offset();
        let cur_y = f32::from(cur_offset.y);
        let raw_max = f32::from(self.scroll_handle.max_offset().y);
        let max_y = if raw_max.is_finite() { raw_max.abs() } else { 0.0 };
        if !cur_y.is_finite() {
            self.cancel_smooth_scroll();
            return;
        }
        if let Some(prev_y) = self.last_anim_scroll_y {
            // 若仅因虚拟化块高变化导致 GPUI 自动将 offset 夹回 -max_y，不算用户手动拖动
            let clamped_by_layout = prev_y < -max_y && (cur_y + max_y).abs() <= 2.0;
            if !clamped_by_layout && (cur_y - prev_y).abs() > 3.0 {
                self.cancel_smooth_scroll();
                return;
            }
        }
        // 目标块一旦渲染排版出精确位置，无感微调目标值避免虚拟化高度偏差
        let exact_y = match target {
            ScrollAnimTarget::Leaf(target_addr) => self.doc.leaf_key_for(target_addr).and_then(|leaf_key| {
                let geoms = self.view_cache.geometries.borrow();
                geoms.get(&leaf_key).and_then(|geom| {
                    let viewport = self.scroll_handle.bounds();
                    let target_top = viewport.top() + px(32.0);
                    let delta = f32::from(geom.bounds().top() - target_top);
                    delta.is_finite().then(|| (cur_y - delta).clamp(-max_y, 0.0))
                })
            }),
            ScrollAnimTarget::OffsetY => None,
        };
        if let Some(exact) = exact_y
            && (exact - self.scroll_tween.target()).abs() > 3.0
        {
            self.scroll_tween.animate_to(exact);
        }
        self.scroll_tween.on_frame_render();
        let still_moving = self.scroll_tween.is_moving();
        let next_y = if still_moving {
            self.scroll_tween.value()
        } else {
            exact_y.unwrap_or_else(|| self.scroll_tween.target())
        };
        let clamped_y = next_y.clamp(-max_y, 0.0);
        self.scroll_handle
            .set_offset(Point::new(cur_offset.x, px(clamped_y)));
        self.last_anim_scroll_y = Some(clamped_y);
        if still_moving {
            window.request_animation_frame();
        } else {
            self.scroll_anim_target = None;
            self.last_anim_scroll_y = None;
        }
    }

    /// 跨全模式大纲章节跳转：
    /// - WYSIWYG 模式：先快后慢平滑滚动至目标标题（无目标行闪烁高亮）
    /// - 源码模式：直接将源码编辑器光标跳至该章节起始行
    pub(in crate::workspace) fn jump_to_outline_block(
        &mut self,
        target_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target_idx >= self.doc.blocks.len() {
            return;
        }
        self.overlay.slash_menu = None;
        if self.mode != EditorViewMode::Wysiwyg {
            let range = self.doc.block_source_line_range(target_idx);
            let total_lines = self.source_editor.read(cx).text().lines_len().max(1);
            self.outline_prefer_cursor.set(true);
            self.scroll_source_editor_to_target(
                range.start,
                0,
                range,
                total_lines,
                0.20,
                true,
                window,
                cx,
            );
            cx.notify();
            return;
        }
        let addr = LeafAddr::Block(target_idx);
        self.selected_image = None;
        self.editing_mermaid_id = None;
        self.editing_html_id = None;
        self.place_caret(addr, Caret::new(0), false);
        window.focus(&self.focus_handle, cx);
        self.smooth_scroll_to_leaf(addr, window, cx);
        cx.notify();
    }

    /// 算出让第 `pos` 行居中的大纲偏移，交给 `tick_outline_scroll` 逐帧滑过去。
    /// 还没量过行高（第一次显示）或系统要求减少动画时直接跳过去。
    pub(in crate::workspace) fn follow_outline_row(&self, pos: usize, total: usize, window: &mut Window) {
        // last_item_size：item 是去掉内边距后的可视区，contents 是所有行的总高
        let (content_h, viewport_h, cur, real_max_y) = {
            let state = self.outline_scroll.0.borrow();
            let (content_h, viewport_h) = state
                .last_item_size
                .map(|s| (f32::from(s.contents.height), f32::from(s.item.height)))
                .unwrap_or_default();
            (
                content_h,
                viewport_h,
                f32::from(state.base_handle.offset().y),
                f32::from(state.base_handle.max_offset().y.abs()),
            )
        };
        let row_h = if total > 0 { content_h / total as f32 } else { 0. };
        if row_h < 1. || viewport_h < 1. {
            self.outline_scroll.scroll_to_item(pos, gpui_kit::ScrollStrategy::Center);
            return;
        }
        let row_top = pos as f32 * row_h;
        let (vis_top, vis_bottom) = (-cur, -cur + viewport_h);
        if row_top >= vis_top && row_top + row_h <= vis_bottom {
            return;
        }
        // 用真实 max_offset() 钳制目标，不滑向滚不到的地方
        let max_scroll = if real_max_y > 0.5 {
            real_max_y.min((content_h - viewport_h).max(0.))
        } else {
            (content_h - viewport_h).max(0.)
        };
        let target = -(row_top - (viewport_h - row_h) / 2.).clamp(0., max_scroll);
        if (target - cur).abs() < 0.5 {
            self.outline_scroll_anim.set(None);
            return;
        }
        if self.last_reduce_motion {
            self.outline_scroll_anim.set(None);
            let handle = self.outline_scroll.0.borrow().base_handle.clone();
            handle.set_offset(point(handle.offset().x, px(target)));
            return;
        }
        // 还在滑就带着现在的速度转向新目标
        let mut spring = match self.outline_scroll_anim.get() {
            Some((spring, last)) if (cur - last).abs() <= 1.0 => spring,
            _ => motion::Spring::new(cur, motion::SPRING_SCROLL).with_rest(motion::PIXEL_REST),
        };
        spring.animate_to(target);
        self.outline_scroll_anim.set(Some((spring, cur)));
        window.request_animation_frame();
    }

    /// 大纲平滑滚动的一帧：按弹簧现在的位置摆放，用户自己滚了就立刻停下。
    pub(in crate::workspace) fn tick_outline_scroll(&self, window: &mut Window) {
        let Some((mut spring, last)) = self.outline_scroll_anim.get() else {
            return;
        };
        let handle = self.outline_scroll.0.borrow().base_handle.clone();
        let cur = f32::from(handle.offset().y);
        let max_y = f32::from(handle.max_offset().y.abs());
        if (cur - last).abs() > 1.0 {
            self.outline_scroll_anim.set(None);
            return;
        }
        spring.on_frame_render();
        let moving = spring.is_moving() && !self.last_reduce_motion;
        let next = if moving { spring.value() } else { spring.target() };
        handle.set_offset(point(handle.offset().x, px(next.clamp(-max_y, 0.0))));
        if moving {
            self.outline_scroll_anim.set(Some((spring, f32::from(handle.offset().y))));
            window.request_animation_frame();
        } else {
            self.outline_scroll_anim.set(None);
        }
    }

    /// Scroll-Spy：
    /// - WYSIWYG 模式：优先追踪视口顶部 96px 以内的最后一个标题；仅当用户刚点击/编辑且光标仍在视口内时跟随光标。
    /// - 源码模式：复用已缓存的 `source.heading_lines`（O(log H) 零分配），按当前滚动视觉行或可视光标行实时高亮对应章节。
    pub(in crate::workspace) fn active_outline_block(&self, cx: &gpui_kit::App) -> Option<usize> {
        let index = self.doc_block_index();
        let heading_indices = &index.headings;
        if heading_indices.is_empty() {
            return None;
        }
        if self.mode == EditorViewMode::SourceCode && !self.source.heading_lines.is_empty() {
            let ed = self.source_editor.read(cx);
            let scroll_y = ed.scroll_y_f64();
            let lh = ed
                .line_height()
                .map(|h| f64::from(f32::from(h)))
                .filter(|&h| h > 4.0)
                .unwrap_or_else(|| f64::from((self.font_size() * 1.65).max(16.0)));
            let panel_h = f64::from(f32::from(self.editor_panel_bounds.get().size.height)) - 28.0;
            let vh = if panel_h > 80.0 { panel_h } else { 600.0 };
            let top_drow = (-scroll_y).max(0.0) / lh;
            let vis_drows = (vh / lh).max(4.0);
            let cursor_line = ed.cursor_position().line as usize;
            let buf_pt = ed.text().offset_to_point(ed.cursor());
            let cursor_drow = ed
                .display_map()
                .buffer_pos_to_display_pos(BufferPoint::new(buf_pt.row, buf_pt.column))
                .row as f64;
            let cursor_visible =
                cursor_drow >= top_drow - 0.5 && cursor_drow <= top_drow + vis_drows + 0.5;
            let probe_line = if self.outline_prefer_cursor.get() && cursor_visible {
                cursor_line
            } else if scroll_y >= -2.0 {
                0
            } else {
                let probe_drow = (top_drow + (96.0 / lh).min(4.0)).floor() as usize;
                ed.display_map().display_row_to_buffer_line(probe_drow)
            };
            return resolve_source_outline_heading(&self.source.heading_lines, probe_line);
        }
        let cur_block = self.current_block_index();
        if self.mode == EditorViewMode::Wysiwyg {
            let viewport = self.scroll_handle.bounds();
            let view_h = f32::from(viewport.size.height);
            let tops = self.view_cache.block_tops.borrow();
            if view_h > 1.0 && tops.len() > 1 {
                let scroll_top = (-f32::from(self.scroll_handle.offset().y)).max(0.0);
                return resolve_active_outline_heading(
                    heading_indices,
                    &tops,
                    scroll_top,
                    view_h,
                    cur_block,
                    self.outline_prefer_cursor.get(),
                );
            }
        }
        heading_indices
            .iter()
            .copied()
            .rfind(|&idx| idx <= cur_block)
            .or_else(|| heading_indices.first().copied())
    }

    /// 释放离视口较远的块缓存的行内解析结果（每 2 秒由后台计时器调用）。
    ///
    /// 解析结果在块渲染或首测时建起，之后一直挂在文本上：大文档后台测完高度后等于整篇都解析过一遍
    /// （5MB 文档约 150MB）。只保留视口上下几屏、光标与选区锚点附近的，其余用到时再按源码重建
    /// （约 20µs/段）。释放得多时顺带让系统堆归还空闲页。
    pub(in crate::workspace) fn release_offscreen_inline_views(&mut self) {
        const MIN_BLOCKS: usize = 300;
        let total = self.doc.blocks.len();
        if total < MIN_BLOCKS {
            return;
        }
        let window = if self.mode == EditorViewMode::Wysiwyg {
            let tops = self.view_cache.block_tops.borrow();
            if tops.len() != total + 1 {
                return;
            }
            let view_h = f32::from(self.scroll_handle.bounds().size.height).max(600.0);
            let scroll_top = -f32::from(self.scroll_handle.offset().y);
            let (lo, hi) = (scroll_top - view_h * 3.0, scroll_top + view_h * 4.0);
            let start = tops[1..].partition_point(|&bottom| bottom < lo);
            let end = tops[..total].partition_point(|&top| top <= hi);
            start..end
        } else {
            0..0
        };
        let cur = self.current_block_index();
        let anchor = self.anchor_leaf.map(LeafAddr::block_index);
        let released = self.doc.release_inline_views(|i| {
            window.contains(&i)
                || i.abs_diff(cur) <= 2
                || anchor.is_some_and(|a| i.abs_diff(a) <= 2)
        });
        #[cfg(windows)]
        if released >= 2000 {
            platform::compact_process_heap();
        }
        let _ = released;
    }

    /// Ctrl + 滚轮等比缩放编辑器内容（在捕获阶段调用，不触发页面滚动）。
    pub(in crate::workspace) fn handle_editor_ctrl_wheel(
        &mut self,
        event: &ScrollEvent,
        cx: &mut Context<Self>,
    ) {
        let delta = match event.delta {
            ScrollDelta::Lines(pt) => {
                if pt.y.abs() < 1e-4 {
                    0.0
                } else if pt.y.abs() >= 0.6 {
                    // 标准鼠标滚轮一格 ±10%
                    if pt.y > 0.0 {
                        EDITOR_ZOOM_STEP
                    } else {
                        -EDITOR_ZOOM_STEP
                    }
                } else {
                    self.zoom.accumulate(pt.y * 0.12, EDITOR_ZOOM_FINE_STEP)
                }
            }
            ScrollDelta::Pixels(pt) => {
                let py = f32::from(pt.y);
                if py.abs() < 1e-3 {
                    0.0
                } else {
                    self.zoom.accumulate(py / 480.0, EDITOR_ZOOM_FINE_STEP)
                }
            }
        };
        if delta.abs() >= 0.01 {
            let quantum = if delta.abs() >= EDITOR_ZOOM_STEP - 1e-4 {
                EDITOR_ZOOM_STEP
            } else {
                EDITOR_ZOOM_FINE_STEP
            };
            self.apply_editor_zoom_delta(delta, quantum, cx);
        }
    }

    /// 触控板双指捏合等比缩放编辑器内容（原生 `PinchEvent`，按 5% 平滑步进避免微抖动重排）。
    pub(in crate::workspace) fn handle_editor_pinch(
        &mut self,
        event: &PinchEvent,
        cx: &mut Context<Self>,
    ) {
        match event.phase {
            TouchPhase::Started => {
                self.zoom.reset_accum();
            }
            TouchPhase::Moved => {
                if event.delta.is_finite() && event.delta.abs() > 1e-5 {
                    let step = self.zoom.accumulate(event.delta, EDITOR_ZOOM_FINE_STEP);
                    if step.abs() >= 0.01 {
                        self.apply_editor_zoom_delta(step, EDITOR_ZOOM_FINE_STEP, cx);
                    }
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.zoom.reset_accum();
            }
        }
    }

    /// 应用编辑器等比缩放增量：同步按比例缩放虚拟化高度缓存与滚动位置，避免多帧跳动与磁盘阻塞。
    pub(in crate::workspace) fn apply_editor_zoom_delta(
        &mut self,
        delta: f32,
        quantum: f32,
        cx: &mut Context<Self>,
    ) {
        let next = step_zoom(self.zoom.factor(), delta, quantum);
        self.set_editor_zoom(next, Duration::from_millis(2600), cx);
    }

    /// 重置编辑器缩放至默认 `100%`（不影响设置中心的基准正文字号）。
    pub(in crate::workspace) fn reset_editor_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoom.reset_accum();
        self.set_editor_zoom(EDITOR_ZOOM_DEFAULT, Duration::from_millis(1200), cx);
    }

    /// 原子切换编辑器等比缩放倍率：
    /// 1. 立即按 `new_z / old_z` 缩放 `MeasureCache` 中全部块高与 `block_tops`，离屏块与可视块比例完全一致；
    /// 2. 立即按同一倍率绕视口阅读锚点调整滚动偏移；
    /// 3. 清除旧 `pending_resize_anchor` / `viewport_anchor`，彻底杜绝多帧来回拉扯跳动。
    fn set_editor_zoom(
        &mut self,
        next_zoom: f32,
        auto_hide_delay: Duration,
        cx: &mut Context<Self>,
    ) {
        if let Some(ratio) = self.zoom.set_factor(next_zoom) {
            self.view_cache.scale_heights(ratio);
            if self.mode == EditorViewMode::Wysiwyg {
                let cur_off = self.scroll_handle.offset();
                let cur_scroll_top = -f32::from(cur_off.y);
                if cur_scroll_top > 0.5 {
                    let view_h = f32::from(self.scroll_handle.bounds().size.height);
                    let next_top = proportional_scroll_top(cur_scroll_top, view_h, ratio);
                    self.scroll_handle
                        .set_offset(point(cur_off.x, px(-next_top)));
                }
            }
            self.pending_resize_anchor.borrow_mut().take();
            self.viewport_anchor.borrow_mut().take();
            self.cancel_smooth_scroll();
            self.close_anchored_overlays();
        }
        self.show_zoom_hud(auto_hide_delay, cx);
        cx.notify();
    }

    fn show_zoom_hud(&mut self, auto_hide_delay: Duration, cx: &mut Context<Self>) {
        self.zoom.show_hud();
        self.schedule_zoom_hud_hide(auto_hide_delay, cx);
    }

    fn schedule_zoom_hud_hide(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let epoch = self.zoom.next_hide_timer();
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(delay).await;
            let _ = weak.update(cx, |this, cx| {
                if this.zoom.hide_if_timer_current(epoch) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_zoom_hud_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.zoom.hud_hovered = hovered;
        if !hovered && self.zoom.hud_visible {
            self.schedule_zoom_hud_hide(Duration::from_millis(1400), cx);
        }
    }

    /// 右上角浮动缩放比例控制条（`120%   −  +  |  重置`），支持 Presence 果冻进退场与查找栏让位滑移。
    pub(in crate::workspace) fn render_editor_zoom_hud(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence("zoom-hud-presence", self.zoom.hud_visible, window, cx);
        if !presence.visible() {
            return None;
        }
        let locale = Self::locale(cx);
        let zoom = self.zoom.factor();
        let pct = zoom_percent(zoom);
        let at_min = zoom <= EDITOR_ZOOM_MIN + 0.005;
        let at_max = zoom >= EDITOR_ZOOM_MAX - 0.005;
        let at_default = (zoom - EDITOR_ZOOM_DEFAULT).abs() < 0.005;
        let right_offset = px(motion::spring_px(
            "zoom-hud-right",
            if self.find.open { 416.0 } else { 18.0 },
            motion::LENS_SPRING,
            window,
            cx,
        ));

        let bar = presence.apply(
            theme::floating_panel(cx)
                .id("editor-zoom-hud")
                .h(px(36.))
                .px(px(8.))
                .rounded(px(10.))
                .flex()
                .items_center()
                .gap(px(2.))
                .when(presence.open, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            this.on_zoom_hud_hover(*hovered, cx);
                        }))
                })
            .child(
                div()
                    .min_w(px(48.))
                    .px(px(6.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.text)
                    .child(format!("{pct}%")),
            )
            .child(
                Button::new("zoom-hud-out")
                    .ghost()
                    .xsmall()
                    .compact()
                    .disabled(at_min)
                    .icon(lucide_icon("icons/minus.svg"))
                    .tooltip(locale.text("zoom_out"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_editor_zoom_delta(-EDITOR_ZOOM_STEP, EDITOR_ZOOM_STEP, cx);
                    })),
            )
            .child(
                Button::new("zoom-hud-in")
                    .ghost()
                    .xsmall()
                    .compact()
                    .disabled(at_max)
                    .icon(lucide_icon("icons/plus.svg"))
                    .tooltip(locale.text("zoom_in"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.apply_editor_zoom_delta(EDITOR_ZOOM_STEP, EDITOR_ZOOM_STEP, cx);
                    })),
            )
            .child(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .mx(px(4.))
                    .bg(pal.subtle_border),
            )
            .child(
                Button::new("zoom-hud-reset")
                    .ghost()
                    .xsmall()
                    .disabled(at_default)
                    .label(locale.text("zoom_reset"))
                    .text_color(if at_default { pal.text_dimmed } else { pal.accent })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reset_editor_zoom(cx);
                    })),
            ),
            motion::PopoverDirection::Down(10.0),
        );

        Some(
            div()
                .absolute()
                .top(px(12.))
                .right(right_offset)
                .child(bar)
                .into_any_element(),
        )
    }
}

pub(in crate::workspace) const EDITOR_ZOOM_MIN: f32 = 0.50;
pub(in crate::workspace) const EDITOR_ZOOM_MAX: f32 = 2.00;
pub(in crate::workspace) const EDITOR_ZOOM_DEFAULT: f32 = 1.00;
pub(in crate::workspace) const EDITOR_ZOOM_STEP: f32 = 0.10;
pub(in crate::workspace) const EDITOR_ZOOM_FINE_STEP: f32 = 0.05;

/// 按 `0.05`（5%）精度量化并夹紧编辑器缩放倍率。
pub(in crate::workspace) fn clamp_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return EDITOR_ZOOM_DEFAULT;
    }
    ((zoom * 20.0).round() / 20.0).clamp(EDITOR_ZOOM_MIN, EDITOR_ZOOM_MAX)
}

/// 按给定步长精度（例如滚轮 10% 或捏合 5%）步进缩放倍率。
pub(in crate::workspace) fn step_zoom(current: f32, delta: f32, quantum: f32) -> f32 {
    let q = quantum.max(0.05);
    let raw = (current + delta).clamp(EDITOR_ZOOM_MIN, EDITOR_ZOOM_MAX);
    let snapped = (raw / q).round() * q;
    clamp_zoom(snapped)
}

/// 将倍率换算为百分比整数（如 `1.2 -> 120`）。
pub(in crate::workspace) fn zoom_percent(zoom: f32) -> u32 {
    (zoom * 100.0).round().max(1.0) as u32
}

/// 等比计算缩放后的正文列最大宽度：保持固定左侧手柄与两侧留白（116px）不变，
/// 纯正文有效宽严格按 `zoom` 等比缩放，确保正常视口范围内缩放时不触发断行重排。
/// 全宽不设上限，正文列铺满编辑区（取一个足够大的有限值，避免无穷大进布局）。
pub(in crate::workspace) fn proportional_col_max_width(page_width: PageWidth, zoom: f32) -> f32 {
    let base_col = match page_width {
        PageWidth::Standard => 820.0,
        PageWidth::Wide => 1100.0,
        PageWidth::Full => return 100_000.0,
    };
    let chrome = 116.0; // pl(14) + gutter(46) + pr(56)
    ((base_col - chrome) * zoom + chrome).round()
}

/// 绕视口阅读锚点（35% 处）等比换算缩放后的 `scroll_top`。
pub(in crate::workspace) fn proportional_scroll_top(
    cur_scroll_top: f32,
    view_h: f32,
    ratio: f32,
) -> f32 {
    if cur_scroll_top <= 0.5 || !ratio.is_finite() || ratio <= 0.0 {
        return 0.0;
    }
    let pivot = view_h.max(0.0) * 0.35;
    ((cur_scroll_top + pivot) * ratio - pivot).max(0.0)
}

/// 将连续的细粒度缩放增量（触控板捏合 / 像素滚动）累积并提取出 `quantum` 的整数倍步进与剩余尾数。
pub(in crate::workspace) fn extract_zoom_steps(
    accum: f32,
    raw_delta: f32,
    quantum: f32,
) -> (f32, f32) {
    let total = accum + raw_delta;
    if total.abs() < quantum {
        return (0.0, total);
    }
    let steps = (total / quantum).trunc() * quantum;
    (steps, total - steps)
}

/// 根据块纵向范围与当前视口计算目标 `scroll_top`（正值，像素）。
/// - `only_if_hidden = true`：块已在视口内时返回 `None` 不滚动；超出底部时仅最小量滚入，绝不把底部块拉回顶部。
/// - `only_if_hidden = false`：用于大纲/查找显式跳转，将块顶部对齐到视口上方 32px 处（打字机模式对齐 42% 处）。
fn block_scroll_target_y(
    top: f32,
    bottom: f32,
    scroll_top: f32,
    view_h: f32,
    only_if_hidden: bool,
    typewriter_mode: bool,
    typewriter_keep_center: bool,
) -> Option<f32> {
    if view_h <= 1.0 {
        return None;
    }
    if only_if_hidden && top >= scroll_top && bottom <= scroll_top + view_h {
        return None;
    }
    let want = if typewriter_mode {
        let ratio = if typewriter_keep_center { 0.50 } else { 0.42 };
        top - view_h * ratio
    } else if only_if_hidden {
        if top < scroll_top + 32.0 {
            top - 32.0
        } else {
            (bottom - view_h + 48.0).min(top - 32.0)
        }
    } else {
        top - 32.0
    };
    Some(want)
}

/// 根据光标纵坐标与当前视口范围计算需要滚动的增量（正值表示向下滚动，像素）。
/// 在表格单元格内不启用打字机居中，避免单元格之间回车切换行时整个页面跟着往下滚。
fn caret_scroll_delta(
    pos_y: f32,
    line_height: f32,
    view_top: f32,
    view_bottom: f32,
    typewriter_mode: bool,
    typewriter_keep_center: bool,
    in_table: bool,
) -> Option<f32> {
    let view_h = view_bottom - view_top;
    if view_h <= 1.0 {
        return None;
    }
    if typewriter_mode && !in_table {
        let ratio = if typewriter_keep_center { 0.50 } else { 0.42 };
        let desired = view_top + view_h * ratio;
        let d = pos_y - desired;
        return (d.abs() >= 8.0).then_some(d);
    }
    let top_pad = 32.0;
    let bot_pad = 48.0;
    if pos_y < view_top + top_pad {
        Some(pos_y - (view_top + top_pad))
    } else if pos_y + line_height > view_bottom - bot_pad {
        Some((pos_y + line_height) - (view_bottom - bot_pad))
    } else {
        None
    }
}

/// 纯函数计算大纲应高亮的标题块索引：
/// - 若 `prefer_cursor` 为真且光标块位于当前视口内（例如用户刚点选文末标题或在一屏文档内点击编辑），高亮光标所属章节；
/// - 否则一律按当前视口顶部 `scroll_top + 96px` 执行 Scroll-Spy（包含 `scroll_top == 0` 滚回顶部的场景），
///   彻底避免滚回页面顶部时错误回退到停留在文末的离屏光标。
fn resolve_active_outline_heading(
    heading_indices: &[usize],
    tops: &[f32],
    scroll_top: f32,
    view_h: f32,
    cur_block: usize,
    prefer_cursor: bool,
) -> Option<usize> {
    let first_heading = *heading_indices.first()?;
    if prefer_cursor {
        let cur_visible = tops
            .get(cur_block)
            .zip(tops.get(cur_block + 1))
            .is_some_and(|(&top, &bottom)| bottom >= scroll_top && top <= scroll_top + view_h);
        if cur_visible {
            return heading_indices
                .iter()
                .copied()
                .rfind(|&idx| idx <= cur_block)
                .or(Some(first_heading));
        }
    }
    let threshold = scroll_top.max(0.0) + 96.0;
    heading_indices
        .iter()
        .copied()
        .rfind(|&idx| tops.get(idx).is_some_and(|&t| t <= threshold))
        .or(Some(first_heading))
}

#[cfg(test)]
mod scroll_tests {
    use super::{
        block_scroll_target_y, caret_scroll_delta, clamp_zoom, extract_zoom_steps,
        proportional_col_max_width, proportional_scroll_top, resolve_active_outline_heading,
        step_zoom, zoom_percent,
    };
    use crate::storage::PageWidth;

    #[test]
    fn visible_block_does_not_scroll_when_only_if_hidden() {
        assert_eq!(
            block_scroll_target_y(700.0, 780.0, 400.0, 700.0, true, false, true),
            None
        );
    }

    #[test]
    fn block_below_bottom_scrolls_minimally_instead_of_jumping_to_top() {
        // 视口 [400, 1100]，新块在 [1080, 1140]：只向下滚 88px 到 488，而不是拉到顶部 1048
        assert_eq!(
            block_scroll_target_y(1080.0, 1140.0, 400.0, 700.0, true, false, true),
            Some(488.0)
        );
    }

    #[test]
    fn tall_block_aligns_top_so_caret_at_start_stays_visible() {
        assert_eq!(
            block_scroll_target_y(1080.0, 2000.0, 400.0, 700.0, true, false, true),
            Some(1048.0)
        );
    }

    #[test]
    fn explicit_jump_still_aligns_block_near_top() {
        assert_eq!(
            block_scroll_target_y(700.0, 780.0, 400.0, 700.0, false, false, true),
            Some(668.0)
        );
    }

    #[test]
    fn visible_table_cell_does_not_scroll_even_in_typewriter_mode() {
        // 视口 [0, 800]，表头在 y=360，回车进入第一行 y=402：仍在可见区内，不应因打字机模式而下滚
        assert_eq!(caret_scroll_delta(402.0, 24.0, 0.0, 800.0, true, false, true), None);
        assert_eq!(caret_scroll_delta(402.0, 24.0, 0.0, 800.0, false, false, true), None);
    }

    #[test]
    fn clipped_table_cell_scrolls_minimally() {
        // 视口 [0, 800]，单元格在 y=760..784，超出底部安全区 752：仅最小量向下滚 32px
        assert_eq!(
            caret_scroll_delta(760.0, 24.0, 0.0, 800.0, true, false, true),
            Some(32.0)
        );
    }

    #[test]
    fn non_table_typewriter_mode_still_recenters() {
        // 视口 [0, 800]，非正中模式目标 42% (336)：y=402 应下滚 66px；正中模式目标 50% (400)：y=460 应下滚 60px
        assert_eq!(
            caret_scroll_delta(402.0, 24.0, 0.0, 800.0, true, false, false),
            Some(66.0)
        );
        assert_eq!(
            caret_scroll_delta(460.0, 24.0, 0.0, 800.0, true, true, false),
            Some(60.0)
        );
    }

    #[test]
    fn scrolling_back_to_top_highlights_first_heading_even_if_cursor_is_at_bottom() {
        // 标题块位于 0, 2, 4, 6；光标曾停在底部块 7（y=2600..2700），用户滚轮滚回顶部 scroll_top = 0.0
        let headings = [0, 2, 4, 6];
        let tops = [32.0, 120.0, 480.0, 900.0, 1400.0, 1900.0, 2400.0, 2600.0, 2750.0];
        // 滚回顶部后 prefer_cursor=false：必须高亮顶部标题 0，而非底部标题 6
        assert_eq!(
            resolve_active_outline_heading(&headings, &tops, 0.0, 700.0, 7, false),
            Some(0)
        );
        // 即使 prefer_cursor=true，离屏的底部光标也绝不能覆盖滚回顶部的视口定位
        assert_eq!(
            resolve_active_outline_heading(&headings, &tops, 0.0, 700.0, 7, true),
            Some(0)
        );
        // 若用户真的滚到底部并点击了最后一个标题（块 6 在视口内），高亮块 6
        assert_eq!(
            resolve_active_outline_heading(&headings, &tops, 2050.0, 700.0, 6, true),
            Some(6)
        );
        // 用户从底部向上滚动（prefer_cursor=false）到 y=420：高亮块 2（top=480 <= 420+96=516）
        assert_eq!(
            resolve_active_outline_heading(&headings, &tops, 420.0, 700.0, 6, false),
            Some(2)
        );
    }

    #[test]
    fn editor_zoom_clamps_quantizes_and_accumulates() {
        assert!((step_zoom(1.0, 0.10, 0.10) - 1.10).abs() < 1e-4);
        assert!((step_zoom(1.0, -0.10, 0.10) - 0.90).abs() < 1e-4);
        assert!((clamp_zoom(0.20) - 0.50).abs() < 1e-4);
        assert!((clamp_zoom(3.00) - 2.00).abs() < 1e-4);
        assert_eq!(zoom_percent(1.0), 100);
        assert_eq!(zoom_percent(1.45), 145);

        // 正文纯文本宽度严格按 zoom 等比缩放，保持每行字数一致不乱折行
        assert_eq!(proportional_col_max_width(PageWidth::Standard, 1.0), 820.0);
        assert_eq!(
            proportional_col_max_width(PageWidth::Standard, 1.5),
            (704.0f32 * 1.5 + 116.0).round()
        );
        assert_eq!(proportional_col_max_width(PageWidth::Wide, 1.0), 1100.0);
        assert!(proportional_col_max_width(PageWidth::Full, 1.0) > 10_000.0);

        // 绕视口 35% 锚点等比缩放滚动位置
        assert_eq!(proportional_scroll_top(0.0, 800.0, 1.2), 0.0);
        assert!((proportional_scroll_top(1000.0, 800.0, 1.2) - 1256.0).abs() < 0.5);

        let (s1, r1) = extract_zoom_steps(0.0, 0.03, 0.05);
        assert_eq!(s1, 0.0);
        let (s2, r2) = extract_zoom_steps(r1, 0.035, 0.05);
        assert!((s2 - 0.05).abs() < 1e-4);
        assert!((r2 - 0.015).abs() < 1e-4);

        let (sn, rn) = extract_zoom_steps(0.0, -0.12, 0.05);
        assert!((sn + 0.10).abs() < 1e-4);
        assert!((rn + 0.02).abs() < 1e-4);
    }
}
