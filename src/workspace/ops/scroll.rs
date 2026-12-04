//! 编辑器平滑滚动、光标可见性保持与侧栏大纲自动跟随逻辑。

use super::super::*;

impl MarkdownWorkspace {
    // ---- 精准滚动定位、真实打字机居中与大纲 Scroll-Spy ----

    pub(in crate::workspace) fn try_scroll_to_leaf(&self, addr: LeafAddr) -> bool {
        let Some(leaf_key) = self.doc.leaf_key_for(addr) else {
            return false;
        };
        let viewport = self.scroll_handle.bounds();
        if viewport.size.height <= px(1.0) {
            return false;
        }
        let geoms = self.geometries.borrow();
        let Some(geom) = geoms.get(&leaf_key) else {
            // 块不在画的范围里（虚拟化）：先按记下的块位置滚过去，下一帧排版好再精确对齐
            self.scroll_to_block_top(addr, false);
            return false;
        };
        let target_top = viewport.top() + px(32.0);
        let delta = geom.bounds().top() - target_top;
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
        let tops = self.block_tops.borrow();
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

    /// 保证光标在视野内；若开启打字机模式且光标不在表格单元格内，则将当前行保持在视口约 42% 高度处。
    /// 返回是否实际改动了滚动位置。
    pub(in crate::workspace) fn ensure_caret_visible(&self) -> bool {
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
        let geoms = self.geometries.borrow();
        let Some(geom) = geoms.get(&leaf_key) else {
            // 光标块还没排版（刚插入或跳到视口外）：先按块位置滚入视口，待本轮渲染排版后再精确对齐
            if self.scroll_to_block_top(addr, true) {
                self.reveal_after_render.set(true);
                return true;
            }
            return false;
        };
        let pos = geom.position_for_caret(self.cursor_head);
        let lh = geom.line_height().max(px(20.0));
        let in_table = matches!(addr, LeafAddr::TableCell { .. });
        let Some(delta_f) = caret_scroll_delta(
            f32::from(pos.y),
            f32::from(lh),
            f32::from(viewport.top()),
            f32::from(viewport.bottom()),
            self.prefs.typewriter_mode,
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
        self.scroll_handle.set_offset(Point::new(current.x, next_y));
        true
    }

    /// 安排在本轮渲染并完成 `prepaint`（`geometries` 与表格单元格布局刷新）后再检查光标可见性，
    /// 避免在事件期直接注册 `on_next_frame` 于绘制前读取上一帧过期几何信息。
    pub(in crate::workspace) fn schedule_caret_reveal(&self, _window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_after_render.set(true);
        cx.notify();
    }

    pub(in crate::workspace) fn scroll_page(&mut self, down: bool, cx: &mut Context<Self>) {
        let viewport = self.scroll_handle.bounds();
        let step = (viewport.size.height * 0.85).max(px(240.0));
        let current = self.scroll_handle.offset();
        let max_y = self.scroll_handle.max_offset().y.abs();
        let delta = if down { -step } else { step };
        let next_y = (current.y + delta).clamp(-max_y, px(0.0));
        self.scroll_handle.set_offset(Point::new(current.x, next_y));
        cx.notify();
    }

    pub(in crate::workspace) fn scroll_to_leaf(&mut self, addr: LeafAddr, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditorViewMode::Wysiwyg && self.try_scroll_to_leaf(addr) {
            self.pending_scroll_leaf = None;
            return;
        }
        self.pending_scroll_leaf = Some(addr);
        let entity = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = entity.update(cx, |this, cx| {
                let Some(pending) = this.pending_scroll_leaf else {
                    return;
                };
                if this.try_scroll_to_leaf(pending) {
                    this.pending_scroll_leaf = None;
                    cx.notify();
                } else {
                    let retry = cx.entity().downgrade();
                    window.on_next_frame(move |_, cx| {
                        let _ = retry.update(cx, |this, cx| {
                            if let Some(p2) = this.pending_scroll_leaf.take() {
                                if this.try_scroll_to_leaf(p2) {
                                    cx.notify();
                                }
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
            let geoms = self.geometries.borrow();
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
        let tops = self.block_tops.borrow();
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

    /// 先快后慢（cubic-bezier ease-out）平滑滚动到目标块。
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
            .is_some_and(|k| self.geometries.borrow().contains_key(&k));
        if (target_y - current_y).abs() < 1.0 {
            self.cancel_smooth_scroll();
            if !has_exact_geom {
                self.scroll_to_leaf(addr, window, cx);
            }
            return;
        }
        self.scroll_tween.jump(current_y);
        self.scroll_tween.animate_to(target_y);
        self.scroll_anim_target = Some(addr);
        self.last_anim_scroll_y = Some(current_y);
        cx.notify();
    }

    /// 在每帧 `render()` 中推进平滑滚动缓动；若目标块刚进入视口完成排版，自动修正目标坐标，
    /// 若检测到用户手动滚轮或拖动滚动条则立即停止动画。
    pub(in crate::workspace) fn tick_smooth_scroll(&mut self, window: &mut Window) {
        let Some(target_addr) = self.scroll_anim_target else {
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
        let exact_y = self.doc.leaf_key_for(target_addr).and_then(|leaf_key| {
            let geoms = self.geometries.borrow();
            geoms.get(&leaf_key).and_then(|geom| {
                let viewport = self.scroll_handle.bounds();
                let target_top = viewport.top() + px(32.0);
                let delta = f32::from(geom.bounds().top() - target_top);
                delta.is_finite().then(|| (cur_y - delta).clamp(-max_y, 0.0))
            })
        });
        if let Some(exact) = exact_y {
            if (exact - self.scroll_tween.target()).abs() > 3.0 {
                self.scroll_tween.retarget_keep_progress(exact);
            }
        }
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
        self.slash_menu = None;
        if self.mode != EditorViewMode::Wysiwyg {
            let line = self.doc.block_start_line(target_idx) as u32;
            self.source_editor.update(cx, |ed, cx| {
                ed.set_cursor_position(Position::new(line, 0), window, cx);
            });
            cx.notify();
            return;
        }
        let addr = LeafAddr::Block(target_idx);
        self.selected_image = None;
        self.editing_mermaid_id = None;
        self.place_caret(addr, Caret::new(0), false);
        window.focus(&self.focus_handle, cx);
        self.smooth_scroll_to_leaf(addr, window, cx);
        cx.notify();
    }

    /// 算出让第 `pos` 行居中的大纲偏移，交给 `tick_outline_scroll` 逐帧缓动过去。
    /// 还没量过行高（第一次显示）时退回到直接跳过去。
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
        // 用真实 max_offset() 钳制目标，防止目标超出实际可滚范围导致 tick_outline_scroll 永久空转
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
        self.outline_scroll_anim.set(Some((target, cur)));
        window.request_animation_frame();
    }

    /// 大纲平滑滚动的一帧：每帧走剩余距离的一部分（先快后慢），用户自己滚了或已被边界钳住就立刻停下。
    pub(in crate::workspace) fn tick_outline_scroll(&self, window: &mut Window) {
        let Some((target, last)) = self.outline_scroll_anim.get() else {
            return;
        };
        let handle = self.outline_scroll.0.borrow().base_handle.clone();
        let cur = f32::from(handle.offset().y);
        let max_y = f32::from(handle.max_offset().y.abs());
        let clamped_target = target.clamp(-max_y, 0.0);
        if (cur - last).abs() > 1.0 {
            self.outline_scroll_anim.set(None);
            return;
        }
        let next = if (clamped_target - cur).abs() < 0.5 {
            clamped_target
        } else {
            cur + (clamped_target - cur) * 0.22
        };
        handle.set_offset(point(handle.offset().x, px(next)));
        let applied = f32::from(handle.offset().y);
        if (applied - clamped_target).abs() < 0.5 || (applied - cur).abs() < 0.05 {
            self.outline_scroll_anim.set(None);
        } else {
            self.outline_scroll_anim.set(Some((clamped_target, applied)));
            window.request_animation_frame();
        }
    }

    /// Scroll-Spy：优先追踪视口顶部 96px 以内的最后一个标题；若未滚动则跟随光标所在章节。
    /// 直接遍历标题块索引，不触发 `doc.outline()` 的标题解析与堆分配。
    pub(in crate::workspace) fn active_outline_block(&self) -> Option<usize> {
        let mut heading_indices = self
            .doc
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| matches!(b, RichBlock::Heading { .. }).then_some(idx));
        let first_heading = heading_indices.next()?;
        if self.mode == EditorViewMode::Wysiwyg {
            let viewport = self.scroll_handle.bounds();
            let scroll_y = self.scroll_handle.offset().y;
            if viewport.size.height > px(1.0) && scroll_y < px(-4.0) {
                // 视口顶部往下 96px 以内的最后一个标题（按记下的块位置，视口外的标题也算得到）
                let threshold = -f32::from(scroll_y) + 96.0;
                let tops = self.block_tops.borrow();
                let spied = std::iter::once(first_heading)
                    .chain(heading_indices.clone())
                    .filter(|&idx| tops.get(idx).is_some_and(|t| *t <= threshold))
                    .last();
                if spied.is_some() {
                    return spied;
                }
            }
        }
        let cur_block = self.current_block_index();
        std::iter::once(first_heading)
            .chain(heading_indices)
            .filter(|&idx| idx <= cur_block)
            .last()
            .or(Some(first_heading))
    }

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
) -> Option<f32> {
    if view_h <= 1.0 {
        return None;
    }
    if only_if_hidden && top >= scroll_top && bottom <= scroll_top + view_h {
        return None;
    }
    let want = if typewriter_mode {
        top - view_h * 0.42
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
    in_table: bool,
) -> Option<f32> {
    let view_h = view_bottom - view_top;
    if view_h <= 1.0 {
        return None;
    }
    if typewriter_mode && !in_table {
        let desired = view_top + view_h * 0.42;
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

#[cfg(test)]
mod scroll_tests {
    use super::{block_scroll_target_y, caret_scroll_delta};

    #[test]
    fn visible_block_does_not_scroll_when_only_if_hidden() {
        assert_eq!(
            block_scroll_target_y(700.0, 780.0, 400.0, 700.0, true, false),
            None
        );
    }

    #[test]
    fn block_below_bottom_scrolls_minimally_instead_of_jumping_to_top() {
        // 视口 [400, 1100]，新块在 [1080, 1140]：只向下滚 88px 到 488，而不是拉到顶部 1048
        assert_eq!(
            block_scroll_target_y(1080.0, 1140.0, 400.0, 700.0, true, false),
            Some(488.0)
        );
    }

    #[test]
    fn tall_block_aligns_top_so_caret_at_start_stays_visible() {
        assert_eq!(
            block_scroll_target_y(1080.0, 2000.0, 400.0, 700.0, true, false),
            Some(1048.0)
        );
    }

    #[test]
    fn explicit_jump_still_aligns_block_near_top() {
        assert_eq!(
            block_scroll_target_y(700.0, 780.0, 400.0, 700.0, false, false),
            Some(668.0)
        );
    }

    #[test]
    fn visible_table_cell_does_not_scroll_even_in_typewriter_mode() {
        // 视口 [0, 800]，表头在 y=360，回车进入第一行 y=402：仍在可见区内，不应因打字机模式而下滚
        assert_eq!(caret_scroll_delta(402.0, 24.0, 0.0, 800.0, true, true), None);
        assert_eq!(caret_scroll_delta(402.0, 24.0, 0.0, 800.0, false, true), None);
    }

    #[test]
    fn clipped_table_cell_scrolls_minimally() {
        // 视口 [0, 800]，单元格在 y=760..784，超出底部安全区 752：仅最小量向下滚 32px
        assert_eq!(
            caret_scroll_delta(760.0, 24.0, 0.0, 800.0, true, true),
            Some(32.0)
        );
    }

    #[test]
    fn non_table_typewriter_mode_still_recenters() {
        // 视口 [0, 800]，目标居中位置 336，普通段落在 y=402：应下滚 66px
        assert_eq!(
            caret_scroll_delta(402.0, 24.0, 0.0, 800.0, true, false),
            Some(66.0)
        );
    }
}
