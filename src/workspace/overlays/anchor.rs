//! 贴着正文里一小段内容（链接、图片、脚注、正在输入的词）的浮层怎么摆：
//! 先量出这段内容在窗口里的位置，再交给 `Positioner` 放到它下面，下面放不下就翻到上面。

use std::ops::Range;

use gpui_kit::base::text::editor_host::{Caret, LeafGeometry};
use gpui_kit::base::{Align, Placement, Positioner};
use gpui_kit::{Bounds, Pixels, Window, point, px, size};

use crate::markdown::richtext::LeafAddr;
use crate::ui::motion::PopoverDirection;
use crate::workspace::MarkdownWorkspace;

/// 浮层和它指着的内容之间的空隙
const GAP: f32 = 6.;
/// 浮层离编辑区边缘至少这么远
const MARGIN: f32 = 10.;

/// 一段文字在窗口里的外框；跨行时横向占满所在的段落或单元格
fn text_bounds(geom: &LeafGeometry, range: Range<usize>) -> Bounds<Pixels> {
    let start = geom.position_for_caret(Caret::new(range.start));
    let end = geom.position_for_caret(Caret::upstream(range.end.max(range.start)));
    span_bounds(geom.bounds(), start.x..end.x, start.y..end.y, geom.line_height().max(px(18.)))
}

/// `x`、`y` 是首尾两个字的位置，`y` 都是所在行的顶边
fn span_bounds(leaf: Bounds<Pixels>, x: Range<Pixels>, y: Range<Pixels>, line_h: Pixels) -> Bounds<Pixels> {
    let height = (y.end - y.start).max(px(0.)) + line_h;
    if height < line_h + px(2.) {
        Bounds::new(point(x.start, y.start), size((x.end - x.start).max(px(18.)), line_h))
    } else {
        Bounds::new(point(leaf.left(), y.start), size(leaf.size.width, height))
    }
}

/// `target` 在编辑区里看得见的那部分；整个滚出去了就没有
pub(super) fn visible_part(target: Bounds<Pixels>, view: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    // 还没排过版，不知道编辑区多大
    if view.size.height <= px(1.) {
        return Some(target);
    }
    let (top, bottom) = (target.top().max(view.top()), target.bottom().min(view.bottom()));
    (bottom > top).then(|| Bounds::new(point(target.left(), top), size(target.size.width, bottom - top)))
}

/// 正在打字的那一行下面放得下 `max_h` 高的菜单，或者下面本来就比上面宽敞
fn opens_below(spot: Bounds<Pixels>, max_h: Pixels, window_h: Pixels) -> bool {
    let (above, below) = (spot.top(), window_h - spot.bottom());
    below >= max_h + px(GAP + MARGIN) || below >= above
}

/// 补全菜单贴着触发它的那几个字：默认在下面，下面放不下最高时的菜单就开在上面，不盖住正在打的字。
/// 按最高时的高度 `max_h` 选边，候选变少时菜单不会上下跳。返回位置和入场方向。
pub(super) fn typing_menu(spot: Bounds<Pixels>, max_h: Pixels, window: &Window) -> (Positioner, PopoverDirection) {
    let (side, dir) = if opens_below(spot, max_h, window.viewport_size().height) {
        (Placement::Bottom, PopoverDirection::Down(6.0))
    } else {
        (Placement::Top, PopoverDirection::Up(6.0))
    };
    let place = Positioner::side(spot).placement(side).align(Align::Start).offset(px(GAP)).margin(px(MARGIN));
    (place, dir)
}

impl MarkdownWorkspace {
    /// `addr` 里第 `offset` 个字节处那一行的位置，补全菜单贴着它开
    pub(super) fn typing_spot(&self, addr: LeafAddr, offset: usize) -> Option<Bounds<Pixels>> {
        self.leaf_range_bounds(addr, offset..offset)
    }

    /// `addr` 里一段显示文字在窗口里的外框（上一帧画出来的位置）
    pub(super) fn leaf_range_bounds(&self, addr: LeafAddr, range: Range<usize>) -> Option<Bounds<Pixels>> {
        let key = self.doc.leaf_key_for(addr)?;
        Some(text_bounds(self.view_cache.geometries.borrow().get(&key)?, range))
    }

    /// 紧贴 `target` 摆放，左边对齐；放不下时翻到上面，始终留在编辑区里。`target` 滚出编辑区时不画。
    pub(super) fn beside_content(&self, target: Bounds<Pixels>) -> Option<Positioner> {
        let view = self.scroll_handle.bounds();
        let target = visible_part(target, view)?;
        let place = Positioner::side(target).placement(Placement::Bottom).align(Align::Start).offset(px(GAP)).margin(px(MARGIN));
        // `margin` 只管窗口边缘，编辑区两侧的边距自己留
        let inner = Bounds::new(view.origin + point(px(MARGIN), px(0.)), size(view.size.width - px(MARGIN * 2.), view.size.height));
        Some(if view.size.height > px(1.) { place.boundary(inner) } else { place })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn a_link_on_one_line_is_framed_tightly_even_in_a_tall_cell() {
        let cell = area(100., 200., 240., 400.);
        assert_eq!(span_bounds(cell, px(130.)..px(190.), px(300.)..px(300.), px(26.)), area(130., 300., 60., 26.));
        // 空链接也给一点宽度
        assert_eq!(span_bounds(cell, px(130.)..px(130.), px(300.)..px(300.), px(26.)).size.width, px(18.));
    }

    #[test]
    fn a_wrapped_link_is_framed_from_its_first_line_to_its_last() {
        let cell = area(100., 200., 240., 400.);
        // 从第一行中间开始，到第三行靠左的位置结束
        assert_eq!(span_bounds(cell, px(210.)..px(130.), px(226.)..px(278.), px(26.)), area(100., 226., 240., 78.));
    }

    #[test]
    fn a_menu_opens_above_the_line_only_when_it_would_not_fit_below() {
        let line = |y: f32| area(300., y, 18., 26.);
        assert!(opens_below(line(100.), px(250.), px(900.)));
        assert!(!opens_below(line(820.), px(250.), px(900.)));
        // 两边都放不下时选宽敞的一边
        assert!(opens_below(line(100.), px(420.), px(400.)));
        assert!(!opens_below(line(300.), px(420.), px(400.)));
    }

    #[test]
    fn only_the_visible_part_counts_and_nothing_is_shown_once_it_scrolls_out() {
        let view = area(0., 50., 800., 600.);
        assert_eq!(visible_part(area(10., 100., 50., 26.), view), Some(area(10., 100., 50., 26.)));
        assert_eq!(visible_part(area(10., 20., 50., 60.), view), Some(area(10., 50., 50., 30.)));
        assert_eq!(visible_part(area(10., 600., 50., 300.), view), Some(area(10., 600., 50., 50.)));
        assert_eq!(visible_part(area(10., 0., 50., 50.), view), None);
        assert_eq!(visible_part(area(10., 650., 50., 26.), view), None);
        // 第一帧还不知道编辑区多大：照常摆
        assert_eq!(visible_part(area(10., 900., 50., 26.), area(0., 0., 0., 0.)), Some(area(10., 900., 50., 26.)));
    }
}
