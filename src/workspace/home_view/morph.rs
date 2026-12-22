//! 列表和宫格互相切换的过渡：每篇文档从列表的一行直接变成对应的卡片（或变回去），
//! 位置和大小一起走，标题跟着移过去，其余内容一份淡出、一份淡入。中途再点一次从当前位置折返。

use gpui_kit::{
    AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled, Window, div, px,
};
use gpui_kit::component::h_flex;
use gpui_kit::prelude::*;

use super::doc_views::{CardShape, RowStyle, table_edges};
use super::layout::{ItemSlot, RowKind};
use crate::ui::motion::{self, Spring};
use crate::ui::theme;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::home_ops::{CONTENT_PAD_TOP, HomeItems};

/// 列表行里标题的左边和上边，以及卡片标题比它靠左、靠下多少
const TITLE_X: f32 = 43.0;
const TITLE_Y: f32 = 9.5;
const TITLE_H: f32 = 20.0;
const TITLE_DX: f32 = 26.0;
const TITLE_DY: f32 = 5.0;
/// 行首尾、卡片的圆角，和各处实际画的一致
const ROW_RADIUS: f32 = 11.0;
const CARD_RADIUS: f32 = 14.0;
/// 视口上下多画这么高
const MARGIN: f32 = 40.0;

/// 列表（0）和宫格（1）之间走到了哪，以及两种视图各自滚到哪
#[derive(Clone, Copy)]
pub(in crate::workspace) struct ViewMorph {
    spring: Spring,
    /// 列表、宫格的滚动位置。同一篇文档在两边落在屏幕的同一高度
    scroll: [f32; 2],
}

impl ViewMorph {
    pub(in crate::workspace) fn new(grid: bool, scroll: [f32; 2]) -> Self {
        let at = if grid { 1.0 } else { 0.0 };
        Self { spring: Spring::new(at, motion::SPRING_MORPH), scroll }
    }

    /// 现在滚到 `scroll`，要换到另一种视图：上次记下的位置还能不能用。
    /// 还在过渡中就带上这期间滚动的距离；停稳以后滚动过就得重新对位
    pub(in crate::workspace) fn resume(mut self, from_grid: bool, scroll: f32) -> Option<Self> {
        let moved = scroll - self.scroll[usize::from(from_grid)];
        if !self.spring.is_moving() && moved.abs() > 1.0 {
            return None;
        }
        self.scroll = self.scroll.map(|s| s + moved);
        Some(self)
    }

    /// 弹向另一种视图，返回那边该滚到哪
    pub(in crate::workspace) fn go(&mut self, grid: bool, max_scroll: f32, animate: bool) -> f32 {
        let to = &mut self.scroll[usize::from(grid)];
        *to = to.clamp(0.0, max_scroll);
        let target = if grid { 1.0 } else { 0.0 };
        if animate {
            self.spring.animate_to(target);
        } else {
            self.spring.jump(target);
        }
        *to
    }

    /// 每帧开头调用一次，返回还在不在动
    pub(in crate::workspace) fn tick(&mut self) -> bool {
        self.spring.on_frame_render();
        self.spring.is_moving()
    }

    pub(in crate::workspace) fn is_moving(&self) -> bool {
        self.spring.is_moving()
    }

    pub(in crate::workspace) fn progress(&self) -> f32 {
        self.spring.value()
    }
}

/// 换视图后滚到哪，屏幕上第一篇完整露出的文档才停在原来的高度
pub(in crate::workspace) fn anchored_scroll(from: &[ItemSlot], to: &[ItemSlot], scroll: f32) -> f32 {
    from.iter()
        .zip(to)
        .find(|(a, _)| a.y + CONTENT_PAD_TOP >= scroll)
        .map_or(scroll, |(a, b)| scroll + b.y - a.y)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl MarkdownWorkspace {
    /// 过渡中的内容区
    pub(super) fn render_home_morph(
        &self,
        style: RowStyle,
        items: &HomeItems,
        morph: ViewMorph,
        flip: &motion::FlipScope,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let pal = style.pal;
        let p = morph.progress();
        let to_grid = self.prefs.home_grid;
        let (view_w, view_h) = self.home_viewport(window);
        let width = Self::home_content_width(view_w);
        let list = self.home_layout(items, false, window);
        let grid = self.home_layout(items, true, window);
        let target = if to_grid { &grid } else { &list };
        // 滚动条已经在目标视图的位置上，另一边要补上两者的差
        let settled = morph.scroll[usize::from(to_grid)];
        let (list_dy, grid_dy) = (settled - morph.scroll[0], settled - morph.scroll[1]);
        let at_y = |a: f32, b: f32| lerp(a + list_dy, b + grid_dy, p);
        let top = -f32::from(self.home.scroll.offset().y) - CONTENT_PAD_TOP;
        let on_screen = |y: f32, h: f32| y + h > top - MARGIN && y < top + view_h + MARGIN;
        let list_only = (1.0 - p * 1.8).clamp(0.0, 1.0);

        let mut canvas = div().relative().w_full().h(px(target.height));
        for (ix, (y, h)) in list.tables.iter().enumerate() {
            // 有文件夹时，这张表缩成只放文件夹的那张；否则淡出
            let (y, h, alpha) = match grid.tables.get(ix) {
                Some((gy, gh)) => (at_y(*y, *gy), lerp(*h, *gh, p), 1.0),
                None => (y + list_dy, *h, list_only),
            };
            canvas = canvas.child(self.home_table_panel(pal, y, h, cx).opacity(alpha));
        }
        for row in list.rows.iter().filter(|r| r.items.is_empty()) {
            let (y, alpha) = match grid.rows.iter().find(|r| r.kind == row.kind) {
                Some(other) => (at_y(row.y, other.y), 1.0),
                None => (row.y + list_dy, list_only),
            };
            if alpha > 0.0 && on_screen(y, row.h) {
                let el = self.render_home_row(style, items, row, table_edges(&list, row.y, row.h), flip, cx);
                canvas = canvas.child(
                    div().absolute().top(px(y)).left_0().right_0().h(px(row.h)).opacity(alpha).child(el),
                );
            }
        }
        let folders = items.folders.len();
        for (ix, (a, b)) in list.slots(width).into_iter().zip(grid.slots(width)).enumerate() {
            let (y, h) = (at_y(a.y, b.y), lerp(a.h, b.h, p));
            if !on_screen(y, h) {
                continue;
            }
            let end = if to_grid { b } else { a };
            let edges = table_edges(target, end.y, end.h);
            let el = match (a.kind, b.kind) {
                (RowKind::Folder, _) => self.render_home_folder_row(style, items.folders[ix], edges, cx),
                // “继续写”在两种视图里都是卡片
                (RowKind::Cards { .. }, _) => div()
                    .flex()
                    .size_full()
                    .child(self.render_home_card(style, items.docs[ix - folders], CardShape::CONTINUE, cx))
                    .into_any_element(),
                _ => self.render_home_morph_item(style, items, ix, (&list, a), p, h, cx),
            };
            canvas = canvas.child(
                div()
                    .absolute()
                    .left(px(lerp(a.x, b.x, p)))
                    .top(px(y))
                    .w(px(lerp(a.w, b.w, p)))
                    .h(px(h))
                    .child(el),
            );
        }
        canvas
    }

    /// 正在变形的一篇：底是一块白板，上面叠着淡出和淡入的两份内容
    #[allow(clippy::too_many_arguments)]
    fn render_home_morph_item(
        &self,
        mut style: RowStyle,
        items: &HomeItems,
        ix: usize,
        (list, slot): (&super::layout::HomeLayout, ItemSlot),
        p: f32,
        h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = items.docs[ix - items.folders.len()];
        style.hide_title = true;
        let edges = table_edges(list, slot.y, slot.h);
        let corner = |edge: bool| px(lerp(if edge { ROW_RADIUS } else { 0.0 }, CARD_RADIUS, p).max(0.0));
        let row_alpha = (1.0 - p / 0.55).clamp(0.0, 1.0);
        let card_alpha = ((p - 0.2) / 0.6).clamp(0.0, 1.0);
        let row = (row_alpha > 0.0).then(|| {
            div()
                .absolute()
                .top(px(TITLE_DY * p))
                .left(px(-TITLE_DX * p))
                .right_0()
                .h(px(slot.h))
                .opacity(row_alpha)
                .child(self.render_home_doc_row(style, item, edges, cx))
        });
        let card = (card_alpha > 0.0).then(|| {
            let shape = CardShape {
                height: h,
                title_shift: (TITLE_DX * (1.0 - p), -TITLE_DY * (1.0 - p)),
                ..CardShape::GRID
            };
            div()
                .absolute()
                .inset_0()
                .flex()
                .opacity(card_alpha)
                .child(self.render_home_card(style, item, shape, cx))
        });
        // 标题始终只有这一份：两边字号差 1px，各画一份再淡入淡出会重影
        let near_card = p > 0.5;
        let title = h_flex()
            .absolute()
            .left(px(TITLE_X - TITLE_DX * p))
            .right(px(lerp(16.0, 39.0, p)))
            .top(px(TITLE_Y + TITLE_DY * p))
            .h(px(TITLE_H))
            .items_center()
            .text_size(px(if near_card { 14. } else { 13. }))
            .font_weight(if near_card { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(style.pal.text)
            .child(div().min_w_0().truncate().child(item.title.clone()));
        let (leaving, arriving) = if self.prefs.home_grid { (row, card) } else { (card, row) };
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    // 表格底板的描边占 1px，不盖住它
                    .mx(px((1.0 - p).clamp(0.0, 1.0)))
                    .when(edges.bottom, |d| d.mb(px((1.0 - p).clamp(0.0, 1.0))))
                    .rounded_t(corner(edges.top))
                    .rounded_b(corner(edges.bottom))
                    .bg(style.pal.card_surface),
            )
            .children(leaving)
            // 正在淡出的那份不再响应点击
            .child(div().absolute().inset_0().block_mouse_except_scroll())
            .children(arriving)
            .child(title)
            .into_any_element()
    }

    /// 列表的圆角底板
    pub(super) fn home_table_panel(&self, pal: theme::Palette, y: f32, h: f32, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .top(px(y))
            .left_0()
            .right_0()
            .h(px(h))
            .rounded(px(12.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.border)
            .shadow(theme::card_shadow(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(step: f32, columns: usize) -> Vec<ItemSlot> {
        (0..60)
            .map(|ix| ItemSlot { kind: RowKind::Doc, x: 0.0, y: (ix / columns) as f32 * step, w: 100.0, h: 30.0 })
            .collect()
    }

    #[test]
    fn the_first_visible_document_keeps_its_place_on_screen() {
        let (list, grid) = (slots(40.0, 1), slots(180.0, 3));
        assert_eq!(anchored_scroll(&list, &grid, 0.0), 0.0);
        // 第 11 篇（下标 10）露在最上面，离视口上边 6px
        let next = anchored_scroll(&list, &grid, 400.0);
        assert_eq!(list[10].y - 400.0, grid[10].y - next);
    }

    #[test]
    fn switching_back_returns_to_the_same_scroll_position() {
        let mut m = ViewMorph::new(false, [400.0, 540.0]);
        assert_eq!(m.go(true, 9000.0, true), 540.0);
        assert!(m.spring.is_moving());
        // 过渡中滚了 30px：折返时两边都算上
        let mut back = m.resume(true, 570.0).unwrap();
        assert_eq!(back.go(false, 9000.0, true), 430.0);

        // 停稳以后没滚过，原路返回；滚过就重新对位
        m.spring.jump(1.0);
        assert_eq!(m.resume(true, 540.0).unwrap().go(false, 9000.0, false), 400.0);
        assert!(m.resume(true, 700.0).is_none());
    }

    #[test]
    fn a_short_target_view_never_scrolls_past_its_end() {
        let mut m = ViewMorph::new(true, [900.0, 300.0]);
        assert_eq!(m.go(false, 120.0, false), 120.0);
        assert!(!m.tick());
        assert_eq!(m.progress(), 0.0);
    }
}
