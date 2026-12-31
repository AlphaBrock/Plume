//! 放大查看轮播图：单张图片、Mermaid 图和表格的页用能缩放的画布（见 `image_lightbox`、`table_viewer`），
//! 其他内容按正文的样子排，放得下就居中，放不下上下滚动。
//! 外框、开合与全屏动画和看图共用一套，见 `image_lightbox`。

use std::rc::Rc;

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::scroll::{ScrollableElement, ScrollbarAxis};
use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, ScrollHandle,
    Size, StatefulInteractiveElement, Styled, Window, div, point, px,
};
use gpui_kit::component::h_flex;
use gpui_kit::AppContext as _;

use crate::markdown::carousel;
use crate::markdown::richtext::RichBlock;
use crate::ui::{motion, theme};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editor_view::media_cards::carousel::Page;

use super::image_lightbox::{LbColors, ViewerBody, lb_bar, lb_deck_nav, lb_fullscreen_btn, lb_header, lb_icon_btn, lb_title, request_step};
use super::table_viewer::TableView;

/// 标题栏的高度，内容从它下面开始
pub(super) const HEADER_H: f32 = 56.;
pub(super) const PAD_X: f32 = 48.;
/// 轮播图的一页最宽多少
const SLIDE_MAX: f32 = 960.;
/// 方向键滚动一次的距离
pub(super) const KEY_SCROLL: f32 = 60.;

/// 放大查看的轮播图：各页（打开时的样子），以及看到第几页
#[derive(Clone)]
pub(in crate::workspace) struct Deck {
    pub(super) block_id: u64,
    pages: Rc<Vec<Page>>,
    pub(super) current: usize,
    /// 翻过几次，换页动画按它重播
    pub(super) turns: u64,
}

impl Deck {
    pub(super) fn step(&mut self, forward: bool) -> bool {
        let next = if forward { Some(self.current + 1).filter(|n| *n < self.pages.len()) } else { self.current.checked_sub(1) };
        let Some(next) = next else { return false };
        self.current = next;
        self.turns += 1;
        true
    }

    fn position(&self) -> (usize, usize) {
        (self.current, self.pages.len())
    }
}

/// 轮播图里图文混排的一页，内容在 [`Deck`] 里
pub(in crate::workspace) struct PageViewer {
    pub(super) focus: FocusHandle,
    scroll: ScrollHandle,
    /// 翻页进来的：`(第几次翻, 方向)`，按它滑入
    enter: Option<(u64, motion::ViewDirection)>,
}

impl MarkdownWorkspace {
    /// 放大查看一张表格
    pub(in crate::workspace) fn open_table_viewer(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.block_index_of(block_id).and_then(|i| self.doc.blocks.get(i)).cloned() else { return };
        if !matches!(block, RichBlock::Table { .. }) {
            return;
        }
        let workspace = cx.entity().downgrade();
        let view = cx.new(|cx| TableView::new(workspace, block, None, None, cx));
        self.show_viewer(ViewerBody::Table(view), None, window, cx);
    }

    /// 放大查看轮播图，从正文里正看着的那一页开始
    pub(in crate::workspace) fn open_carousel_viewer(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((pages, current)) = self.carousel_pages(block_id) else { return };
        let deck = Deck { block_id, pages, current, turns: 0 };
        let body = self.deck_body(&deck, None, window, cx);
        self.show_viewer(body, Some(deck), window, cx);
    }

    /// 轮播图的一页：单张图片、Mermaid 图或表格用能缩放、拖动的画布，其他内容按正文的样子排
    pub(super) fn deck_body(
        &self,
        deck: &Deck,
        enter: Option<(u64, motion::ViewDirection)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ViewerBody {
        let doc = &deck.pages[deck.current].doc;
        if let Some(picture) = carousel::sole_picture(doc) {
            return self.deck_image_body(picture, deck.position(), enter, window, cx);
        }
        if let Some(table) = carousel::sole_table(doc).cloned() {
            let workspace = cx.entity().downgrade();
            return ViewerBody::Table(cx.new(|cx| TableView::new(workspace, table, Some(deck.position()), enter, cx)));
        }
        ViewerBody::Page(PageViewer { focus: cx.focus_handle(), scroll: ScrollHandle::new(), enter })
    }

    /// `size` 是浮层这一帧的大小，`settled` 是动画停下来以后的大小
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_page_viewer(
        &self,
        page: &PageViewer,
        deck: Option<&Deck>,
        size: Size<Pixels>,
        settled: Size<Pixels>,
        fullscreen: bool,
        radius: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let c = LbColors::for_theme(cx.theme().mode.is_dark(), theme::palette(cx).paper_bg);
        let zoom = self.zoom.factor();
        let (full_w, full_h) = (f32::from(settled.width), (f32::from(settled.height) - HEADER_H).max(1.));
        let avail = (full_w - PAD_X * 2.).max(120.);
        let Some(deck) = deck else { return div().into_any_element() };
        let width = (SLIDE_MAX * zoom).min(avail);
        let content = self.render_enlarged_slide(&deck.pages[deck.current], deck.block_id, deck.current, width, window, cx);
        let nav = Some(deck.position()).filter(|(_, total)| *total > 1);
        let sheet = div()
            .id("page-viewer-sheet")
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .w(px(full_w.max(width + PAD_X * 2.)))
            .min_h(px(full_h))
            .pt(px(8.))
            .pb(px(if nav.is_some() { 84. } else { HEADER_H }))
            // 点内容外面的空白处关闭
            .on_click(cx.listener(|this, _, window, cx| this.close_image_viewer(window, cx)))
            .child(div().flex_none().w(px(width)).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(content));
        let sheet = match page.enter {
            Some((turn, dir)) => motion::animate_view_dir(div().child(sheet), ("page-viewer-turn", turn), dir).into_any_element(),
            None => sheet.into_any_element(),
        };
        let stage = div()
            .absolute()
            .top(px(HEADER_H))
            .left(px((f32::from(size.width) - full_w) * 0.5))
            .w(px(full_w))
            .h(px(full_h))
            .child(div().id("page-viewer-scroll").size_full().overflow_scroll().track_scroll(&page.scroll).child(sheet))
            .scrollbar(&page.scroll, ScrollbarAxis::Both);

        let header = lb_header(c, radius).child(h_flex().min_w_0().flex_1().pl(px(4.)).child(lb_title(locale.text("carousel"), c))).child(
            h_flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .child(
                    lb_fullscreen_btn(fullscreen, locale, c)
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_image_viewer_fullscreen(window, cx))),
                )
                .child(
                    lb_icon_btn("img-lb-close", "icons/x.svg", locale.text("tab_close"), c)
                        .on_click(cx.listener(|this, _, window, cx| this.close_image_viewer(window, cx))),
                ),
        );
        let has_deck = nav.is_some();
        div()
            .id("page-viewer")
            .track_focus(&page.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(radius))
            .bg(c.canvas)
            .text_color(c.fg)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.on_page_viewer_key(event, fullscreen, has_deck, window, cx);
            }))
            .child(stage)
            .child(header)
            .children(nav.map(|nav| lb_bar(c, lb_deck_nav(nav, cx.entity().downgrade(), locale, c))))
            .into_any_element()
    }

    fn on_page_viewer_key(&mut self, event: &KeyDownEvent, fullscreen: bool, has_deck: bool, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt {
            return;
        }
        let Some(page) = self.image_viewer.as_ref().and_then(|v| v.page()) else { return };
        let scroll = page.scroll.clone();
        let screen = (f32::from(scroll.bounds().size.height) - KEY_SCROLL).max(KEY_SCROLL);
        let by = |dx: f32, dy: f32| {
            let (offset, max) = (scroll.offset(), scroll.max_offset());
            let clamp = |v: Pixels, max: Pixels| px(f32::from(v).clamp(-f32::from(max).max(0.), 0.));
            scroll.set_offset(point(clamp(offset.x + px(dx), max.x), clamp(offset.y + px(dy), max.y)));
        };
        match event.keystroke.key.as_str() {
            "escape" if fullscreen => self.toggle_image_viewer_fullscreen(window, cx),
            "escape" => self.close_image_viewer(window, cx),
            "f" | "f11" => self.toggle_image_viewer_fullscreen(window, cx),
            key @ ("left" | "right") if has_deck => request_step(&cx.entity().downgrade(), key == "right", window, cx),
            "left" => by(KEY_SCROLL, 0.),
            "right" => by(-KEY_SCROLL, 0.),
            "up" => by(0., KEY_SCROLL),
            "down" => by(0., -KEY_SCROLL),
            "pageup" => by(0., screen),
            "pagedown" | "space" => by(0., -screen),
            "home" => by(0., f32::MAX),
            "end" => by(0., f32::MIN),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deck_stops_at_both_ends() {
        let pages = (0..3).map(|i| Page::parse(&format!("第 {i} 页"))).collect();
        let mut deck = Deck { block_id: 1, pages: Rc::new(pages), current: 1, turns: 0 };
        assert!(deck.step(true));
        assert!(!deck.step(true));
        assert_eq!((deck.position(), deck.turns), ((2, 3), 1));
        assert!(deck.step(false) && deck.step(false) && !deck.step(false));
        assert_eq!((deck.position(), deck.turns), ((0, 3), 3));
    }
}
