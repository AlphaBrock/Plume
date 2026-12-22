//! 脚注引用带箭头批注浮层（参考 shadcn/ui Popover / HoverCard 设计，复用 `gpui-kit` `Positioner` 自动翻转与视口夹紧）：
//! - 鼠标悬停在脚注胶囊上时显示手型指针并弹出带指向箭头的批注卡片；移至脚注右侧立即恢复文本输入光标
//! - 箭头始终精确指向脚注胶囊（或展开态 `[^label]`）中心，空间不足时自动翻转至上方并反向指回
//! - 支持鼠标平滑移入卡片点击「跳转定义 / 编辑 / 创建定义」，单击脚注胶囊可固定展示，点外部/Esc/滚动自动收起

use gpui_kit::base::{Align, Placement, Positioner, ResolvedPosition};
use gpui_kit::{CursorStyle, PathBuilder, canvas};
use gpui_kit::prelude::*;

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{
    AnyElement, Bounds, Context, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, StatefulInteractiveElement, Styled, Window, deferred, div, point,
    px, rgb, rgba, size,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt, h_flex, v_flex};

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::EditorViewMode;

/// 指示箭头三角形高度（底边宽 2×depth = 13px，视觉清晰且克制）
const ARROW_DEPTH: f32 = 6.5;
/// 箭头尖端与脚注胶囊之间的留白
const ARROW_GAP: f32 = 4.0;
/// 卡片圆角（shadcn/ui Popover 标准圆角）
const CARD_RADIUS: f32 = 10.0;
/// 离开脚注胶囊或浮层后的宽限关闭延时，方便鼠标跨过箭头间隙移入卡片操作
const HOVER_CLOSE_DELAY: Duration = Duration::from_millis(220);

/// 供渲染阶段使用的已解析脚注目标（来源可能是悬停/固定的胶囊，或光标落入的展开态 `[^label]`）
#[derive(Clone)]
struct ResolvedFootnoteTarget {
    label: String,
    trigger_bounds: Bounds<Pixels>,
    anim_key: u64,
    is_hover_or_pin: bool,
}

impl MarkdownWorkspace {
    /// 鼠标正悬停在折叠态脚注胶囊上时返回手型指针（拇指），离开胶囊（含移至脚注右侧）立即交回输入光标。
    pub(in crate::workspace) fn footnote_hover_cursor(&self) -> Option<CursorStyle> {
        self.footnote.pill_hovered
            .then_some(CursorStyle::PointingHand)
    }

    /// 立即收起悬停/固定态脚注浮层并使挂起的关闭定时器失效。
    pub(in crate::workspace) fn dismiss_footnote_popover(&mut self) {
        self.footnote.dismiss();
    }

    /// 像素级命中测试：判断窗口坐标 `pos` 是否落在某个折叠态脚注胶囊的可点击/悬停区域内。
    /// 排除胶囊外侧左右外边距，确保指针移到脚注右侧边缘外 1px 即恢复文本输入光标。
    pub(in crate::workspace) fn footnote_atom_hit_at(
        &self,
        pos: Point<Pixels>,
    ) -> Option<(u64, LeafAddr, Range<usize>, String)> {
        if self.mode != EditorViewMode::Wysiwyg || self.show_home {
            return None;
        }
        let geoms = self.view_cache.geometries.borrow();
        for (&leaf_key, geom) in geoms.iter() {
            if !geom.bounds().contains(&pos) {
                continue;
            }
            let Some(atom_range) = geom.atom_at(pos) else {
                continue;
            };
            // 胶囊在 style.rs 中带 ml(2px) / mr(1px)，裁剪外边距避免右侧空白误判为脚注
            let left_pt = geom.position_for_caret(Caret::new(atom_range.start));
            let right_pt = geom.position_for_caret(Caret::upstream(atom_range.end));
            if pos.x < left_pt.x + px(1.5) || pos.x > right_pt.x - px(0.5) {
                continue;
            }
            let Some(addr) = self.doc.locate_leaf(leaf_key) else {
                continue;
            };
            if let LeafAddr::Block(bi) = addr
                && matches!(self.doc.blocks.get(bi), Some(RichBlock::FootnoteDef { .. }))
            {
                continue;
            }
            let Some(rt) = self.doc.leaf_rich_text(addr) else {
                continue;
            };
            if let Some((fn_range, label)) = rt.footnote_atom_at(atom_range.start)
                && !label.is_empty()
            {
                return Some((leaf_key, addr, fn_range, label));
            }
        }
        None
    }

    /// 在鼠标移动时同步脚注悬停态、手型光标与批注浮层显示/防抖关闭。
    pub(in crate::workspace) fn update_footnote_hover(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blocked = self.mode != EditorViewMode::Wysiwyg
            || self.show_home
            || self.overlay.slash_menu.is_some()
            || self.overlay.fence_menu.is_some()
            || self.overlay.block_menu.is_some()
            || self.overlay.emoji_picker.is_some()
            || self.app_menu.is_some()
            || self.centered_overlay_open()
            || window.has_active_dialog(cx);

        if blocked {
            if self.footnote.pill_hovered {
                self.footnote.pill_hovered = false;
                cx.notify();
            }
            return;
        }

        if let Some((leaf_key, addr, range, label)) = self.footnote_atom_hit_at(pos) {
            // 记为悬停并取消任何挂起的延迟关闭，换了目标就弹出新的悬停浮层
            if self.footnote.hover_pill(leaf_key, addr, range, label) {
                cx.notify();
            }
        } else {
            let was_hovered = self.footnote.pill_hovered;
            if was_hovered {
                self.footnote.pill_hovered = false;
                if self.footnote.unpinned_and_unhovered() {
                    self.schedule_footnote_popover_close(window, cx);
                }
                cx.notify();
            }
        }
    }

    /// 鼠标离开编辑滚动区时恢复光标，并在未移入浮层卡片时安排宽限关闭。
    pub(in crate::workspace) fn on_editor_scroll_hover_leave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if self.footnote.pill_hovered {
            self.footnote.pill_hovered = false;
            changed = true;
        }
        if self.footnote.unpinned_and_unhovered() {
            self.schedule_footnote_popover_close(window, cx);
        }
        if changed {
            cx.notify();
        }
    }

    fn schedule_footnote_popover_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.footnote.bump_close_seq();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOVER_CLOSE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.footnote.close_timer_fired(seq) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 解析当前应展示批注浮层的脚注目标及其在窗口坐标系下的锚点矩形：
    /// 1. 优先展示鼠标悬停或单击固定的折叠态脚注胶囊；
    /// 2. 否则当光标落在展开态 `[^label]` 内（且无选区、未选图片）时，锚定到 `[^label]` 文字区间。
    fn resolve_footnote_target(&self) -> Option<ResolvedFootnoteTarget> {
        if self.mode != EditorViewMode::Wysiwyg
            || self.show_home
            || self.dragging
            || self.overlay.slash_menu.is_some()
            || self.overlay.fence_menu.is_some()
            || self.overlay.block_menu.is_some()
            || self.overlay.emoji_picker.is_some()
            || self.app_menu.is_some()
            || self.centered_overlay_open()
        {
            return None;
        }

        let geoms = self.view_cache.geometries.borrow();

        // 1. 悬停 / 点击固定的折叠态脚注胶囊
        if let Some(pop) = self.footnote.popover.as_ref()
            && let Some(geom) = geoms.get(&pop.leaf_key)
        {
            let left_pt = geom.position_for_caret(Caret::new(pop.range.start));
            let right_pt = geom.position_for_caret(Caret::upstream(pop.range.end));
            // 按 style.rs 胶囊真实高度计算锚框，让箭头尖端紧贴上标胶囊底部/顶部
            let line_h = f32::from(geom.line_height()).max(18.0);
            let approx_font = (line_h / 1.6).max(12.0);
            let pill_h = ((approx_font * 0.68).max(10.5) + 4.0).min(line_h);
            let pill_l = left_pt.x + px(2.0);
            let pill_r = (right_pt.x - px(1.0)).max(pill_l + px(12.0));
            let trigger_bounds = Bounds::new(
                point(pill_l, left_pt.y),
                size(pill_r - pill_l, px(pill_h)),
            );
            return Some(ResolvedFootnoteTarget {
                label: pop.label.clone(),
                trigger_bounds,
                anim_key: self.footnote.epoch,
                is_hover_or_pin: true,
            });
        }

        // 2. 光标位于展开态 `[^label]` 内（例如点击脚注右侧或方向键移入进行行内编辑）
        if !self.selected_byte_range().is_empty() || self.selected_image.is_some() {
            return None;
        }
        let addr = self.cursor_leaf?;
        if let LeafAddr::Block(bi) = addr
            && matches!(self.doc.blocks.get(bi), Some(RichBlock::FootnoteDef { .. }))
        {
            return None;
        }
        let rt = self.doc.leaf_rich_text(addr)?;
        let (fn_range, fn_label) = rt.footnote_syntax_at(self.cursor_head.index)?;
        if fn_label.is_empty() {
            return None;
        }
        let leaf_key = self.doc.leaf_key_for(addr)?;
        let geom = geoms.get(&leaf_key)?;
        let start_pt = geom.position_for_caret(Caret::new(fn_range.start));
        let end_pt = geom.position_for_caret(Caret::upstream(fn_range.end));
        let line_h = geom.line_height().max(px(18.0));
        let trigger_bounds = if (start_pt.y - end_pt.y).abs() < px(2.0) {
            Bounds::new(
                start_pt,
                size((end_pt.x - start_pt.x).max(px(18.0)), line_h),
            )
        } else {
            Bounds::new(start_pt, size(px(36.0), line_h))
        };
        // 用叶子键与起点组合稳定动画键，编辑同一脚注标签时不反复重播淡入动画
        let anim_key = leaf_key.wrapping_mul(131).wrapping_add(fn_range.start as u64);
        Some(ResolvedFootnoteTarget {
            label: fn_label,
            trigger_bounds,
            anim_key,
            is_hover_or_pin: false,
        })
    }

    /// 渲染带指向箭头的 shadcn/ui 风格脚注批注浮层（支持双向进退场、方向位移动效与 `reduce_motion`）。
    pub(in crate::workspace) fn render_footnote_popover(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let viewport = self.scroll_handle.bounds();
        // 对话框打开时收起，不留在它后面
        let dialog_open = window.has_active_dialog(cx);
        let active_target = self.resolve_footnote_target().filter(|t| {
            if dialog_open {
                return false;
            }
            // 锚点滚出编辑区视口时不显示
            viewport.size.height <= px(1.0)
                || (t.trigger_bounds.bottom() >= viewport.top()
                    && t.trigger_bounds.top() <= viewport.bottom())
        });
        let last_slot = window.use_keyed_state(
            "footnote-popover-last",
            cx,
            |_, _| None::<ResolvedFootnoteTarget>,
        );
        if let Some(cur) = active_target.clone() {
            last_slot.update(cx, |s, _| *s = Some(cur));
        }
        let anim_epoch = active_target
            .as_ref()
            .map(|t| t.anim_key)
            .or_else(|| last_slot.read(cx).as_ref().map(|t| t.anim_key))
            .unwrap_or(0);
        let presence = motion::overlay_presence_epoch(
            "footnote-popover-presence",
            active_target.is_some(),
            anim_epoch,
            window,
            cx,
        );
        if !presence.visible() {
            if last_slot.read(cx).is_some() {
                last_slot.update(cx, |s, _| *s = None);
            }
            return None;
        }
        let target = active_target.or_else(|| last_slot.read(cx).clone())?;

        let locale = Self::locale(cx);
        let dark = theme::is_dark(cx);
        let card_bg = cx.theme().popover;
        let card_border: Hsla = rgba(if dark { 0xffffff24 } else { 0x0f172a1c }).into();
        let badge_text = format!("[^{}]", target.label);
        let found = self.doc.find_footnote_def(&target.label);

        let ghost_action = |id: &'static str, icon_path: &'static str, label: &'static str| {
            h_flex()
                .id(id)
                .flex_none()
                .h(px(24.))
                .px(px(7.))
                .gap(px(4.))
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text_muted)
                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(Icon::default().path(icon_path).size(px(12.5)).flex_shrink_0())
                .child(label)
        };

        let (header_badge, header_actions, body_el): (AnyElement, AnyElement, AnyElement) =
            match found {
                Some((def_idx, def_id, exact_label, body_src)) => {
                    let plain_body = match self.doc.blocks.get(def_idx) {
                        Some(RichBlock::FootnoteDef { content, .. }) => content.plain_text(),
                        _ => body_src,
                    };
                    let trimmed_body = plain_body.trim();
                    let preview_text = if trimmed_body.is_empty() {
                        locale.text("footnote_sample").to_string()
                    } else {
                        trimmed_body.to_string()
                    };
                    let is_placeholder = trimmed_body.is_empty();
                    let edit_label = exact_label.clone();

                    let badge = div()
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(1.5))
                        .rounded(px(5.))
                        .bg(pal.accent.opacity(0.13))
                        .border_1()
                        .border_color(pal.accent.opacity(0.28))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(14.))
                        .text_color(pal.accent)
                        .child(badge_text)
                        .into_any_element();

                    let actions = h_flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            ghost_action(
                                "fn-pop-jump",
                                "icons/arrow-down.svg",
                                locale.text("footnote_jump_def"),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.dismiss_footnote_popover();
                                let jump_target = LeafAddr::Block(def_idx);
                                this.place_caret(jump_target, Caret::new(0), false);
                                window.focus(&this.focus_handle, cx);
                                this.smooth_scroll_to_leaf(jump_target, window, cx);
                                cx.notify();
                            })),
                        )
                        .child(
                            ghost_action(
                                "fn-pop-edit",
                                "icons/pencil.svg",
                                locale.text("footnote_edit"),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.dismiss_footnote_popover();
                                this.open_footnote_dialog(
                                    Some(def_id),
                                    edit_label.clone(),
                                    window,
                                    cx,
                                );
                            })),
                        )
                        .into_any_element();

                    let body = div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(if is_placeholder {
                            pal.text_muted
                        } else {
                            pal.text
                        })
                        .child(preview_text)
                        .into_any_element();

                    (badge, actions, body)
                }
                None => {
                    let create_label = target.label.clone();
                    let sample_text = locale.text("footnote_sample").to_string();
                    let warn_fg: Hsla = Hsla::from(rgb(if dark { 0xfbbf24 } else { 0xd97706 }));

                    let badge = div()
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(1.5))
                        .rounded(px(5.))
                        .bg(Hsla::from(rgb(0xf59e0b)).opacity(0.16))
                        .border_1()
                        .border_color(Hsla::from(rgb(0xf59e0b)).opacity(0.32))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(14.))
                        .text_color(warn_fg)
                        .child(badge_text)
                        .into_any_element();

                    let actions = h_flex()
                        .flex_none()
                        .items_center()
                        .child(
                            ghost_action(
                                "fn-pop-create",
                                "icons/plus.svg",
                                locale.text("footnote_create_def"),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.dismiss_footnote_popover();
                                if let Some(new_idx) = this
                                    .doc
                                    .ensure_footnote_def(&create_label, &sample_text)
                                {
                                    let jump_target = LeafAddr::Block(new_idx);
                                    let end = this.doc.leaf_rendered_text(jump_target).len();
                                    this.place_caret(jump_target, Caret::new(end), false);
                                    window.focus(&this.focus_handle, cx);
                                    this.smooth_scroll_to_leaf(jump_target, window, cx);
                                    cx.notify();
                                }
                            })),
                        )
                        .into_any_element();

                    let body = div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(12.5))
                        .line_height(px(19.))
                        .text_color(pal.text_muted)
                        .child(locale.text("footnote_undefined"))
                        .into_any_element();

                    (badge, actions, body)
                }
            };

        let resolved_slot: Rc<Cell<Option<ResolvedPosition>>> = Rc::new(Cell::new(None));
        let resolved_for_pos = resolved_slot.clone();
        let resolved_for_arrow = resolved_slot;
        let pop_alpha = presence.opacity();
        let trigger_bounds = target.trigger_bounds;
        let is_hover_or_pin = target.is_hover_or_pin;

        // 箭头绘制层：与 gpui-component Popover::arrow 相同的无接缝矢量三角 + 1px 描边方案
        let arrow_layer = canvas(
            |_, _, _| {},
            move |surface_bounds, _, window, _| {
                let side = resolved_for_arrow
                    .get()
                    .and_then(|r| r.placement)
                    .unwrap_or(Placement::Bottom);
                let alpha = pop_alpha.clamp(0.0, 1.0);
                let fill_color = card_bg.opacity(card_bg.a * alpha);
                let stroke_color = card_border.opacity(card_border.a * alpha);
                let depth = px(ARROW_DEPTH);
                let points = footnote_arrow_points(
                    surface_bounds,
                    trigger_bounds,
                    side,
                    depth,
                    px(CARD_RADIUS),
                );

                let mut fill = PathBuilder::fill();
                fill.move_to(points[0]);
                fill.line_to(points[1]);
                fill.line_to(points[2]);
                fill.close();
                if let Ok(path) = fill.build() {
                    window.paint_path(path, fill_color);
                }

                // 遮盖三角底边与卡片 1px 边框的交界线，让箭头与卡片浑然一体
                window.paint_quad(gpui_kit::fill(
                    footnote_arrow_join_bounds(points, px(1.0)),
                    fill_color,
                ));

                let mut outline = PathBuilder::stroke(px(1.0));
                outline.move_to(points[0]);
                outline.line_to(points[1]);
                outline.line_to(points[2]);
                if let Ok(path) = outline.build() {
                    window.paint_path(path, stroke_color);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let card = v_flex()
            .id("footnote-popover-card")
            .relative()
            .min_w(px(220.))
            .max_w(px(380.))
            .px(px(12.))
            .py(px(10.))
            .gap(px(7.))
            .bg(card_bg)
            .text_color(pal.text)
            .border_1()
            .border_color(card_border)
            .rounded(px(CARD_RADIUS))
            .cursor_default()
            .shadow(vec![
                gpui_kit::BoxShadow {
                    color: rgba(if dark { 0x00000066 } else { 0x0f172a16 }).into(),
                    offset: point(px(0.), px(8.)),
                    blur_radius: px(22.),
                    spread_radius: px(-4.),
                    inset: false,
                },
                gpui_kit::BoxShadow {
                    color: rgba(if dark { 0x00000038 } else { 0x0f172a0a }).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(6.),
                    spread_radius: px(-1.),
                    inset: false,
                },
            ])
            .when(presence.open, |d| {
                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_hover(cx.listener(move |this, hovering: &bool, window, cx| {
                        this.footnote.popover_hovered = *hovering;
                        if *hovering {
                            this.footnote.bump_close_seq();
                        } else if is_hover_or_pin
                            && !this.footnote.pill_hovered
                            && this.footnote.popover.as_ref().is_some_and(|p| !p.pinned)
                        {
                            this.schedule_footnote_popover_close(window, cx);
                        }
                    }))
            })
            .child(arrow_layer)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(header_badge)
                    .child(header_actions),
            )
            .child(body_el);

        let card_el = presence.apply(card, motion::PopoverDirection::Down(6.0));
        let mut positioner = Positioner::side(trigger_bounds)
            .placement(Placement::Bottom)
            .align(Align::Center)
            .offset(px(ARROW_GAP + ARROW_DEPTH))
            .margin(px(12.))
            .on_position(move |resolved| resolved_for_pos.set(Some(resolved)));
        if presence.open {
            positioner = positioner.occlude();
        }
        let positioner = positioner.child(card_el);

        Some(deferred(positioner).with_priority(2).into_any_element())
    }
}

/// 计算指向触发锚点中心的箭头三角形三个顶点（卡片在下方时指向上，翻转至上方时指向下，且水平夹紧在圆角内）。
fn footnote_arrow_points(
    surface: Bounds<Pixels>,
    trigger: Bounds<Pixels>,
    side: Placement,
    depth: Pixels,
    radius: Pixels,
) -> [Point<Pixels>; 3] {
    let half = depth.min(surface.size.width * 0.5);
    let inset = (radius + half).min(surface.size.width * 0.5);
    let cx = trigger
        .center()
        .x
        .clamp(surface.left() + inset, surface.right() - inset);
    match side {
        Placement::Top => [
            point(cx - half, surface.bottom()),
            point(cx, surface.bottom() + depth),
            point(cx + half, surface.bottom()),
        ],
        _ => [
            point(cx - half, surface.top()),
            point(cx, surface.top() - depth),
            point(cx + half, surface.top()),
        ],
    }
}

/// 箭头底边与卡片边框重合处的 1px 补丁矩形，消除斜边内侧的边框横线。
fn footnote_arrow_join_bounds(points: [Point<Pixels>; 3], stroke: Pixels) -> Bounds<Pixels> {
    let inset = stroke.min((points[2].x - points[0].x) * 0.5);
    Bounds::from_corners(
        point(points[0].x + inset, points[0].y - stroke),
        point(points[2].x - inset, points[2].y + stroke),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_points_center_on_trigger_and_clamp_inside_rounded_corners() {
        let surface = Bounds::new(point(px(100.), px(200.)), size(px(260.), px(80.)));
        let trigger = Bounds::new(point(px(220.), px(170.)), size(px(20.), px(16.)));
        let pts = footnote_arrow_points(surface, trigger, Placement::Bottom, px(6.5), px(10.));
        assert_eq!(pts[1], point(px(230.), px(193.5)));
        assert_eq!(pts[0].y, px(200.));
        assert_eq!(pts[2].y, px(200.));

        // 触发器靠最左侧时，箭头底边夹紧在圆角 + 半宽之内
        let left_trigger = Bounds::new(point(px(90.), px(170.)), size(px(12.), px(16.)));
        let clamped =
            footnote_arrow_points(surface, left_trigger, Placement::Bottom, px(6.5), px(10.));
        assert_eq!(clamped[1].x, px(116.5));

        // 翻转到上方时，箭头从卡片底边向下指
        let top_pts = footnote_arrow_points(surface, trigger, Placement::Top, px(6.5), px(10.));
        assert_eq!(top_pts[1], point(px(230.), px(286.5)));
    }
}
