//! 放大查看表格，以及轮播图里不是单张图片的页：只读，和正文里一个样，放得下就居中，放不下上下左右滚动。
//! 外框、开合与全屏动画和看图共用一套，见 `image_lightbox`。

use std::rc::Rc;

use gpui_kit::base::text::editor_host::BlockNode;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::scroll::{ScrollableElement, ScrollbarAxis};
use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, ScrollHandle,
    Size, StatefulInteractiveElement, Styled, Window, div, point, px,
};
use gpui_kit::component::h_flex;

use crate::markdown::carousel;
use crate::markdown::richtext::RichBlock;
use crate::ui::{motion, theme};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editor_view::media_cards::carousel::Page;

use super::image_lightbox::{LbColors, ViewerBody, lb_bar, lb_deck_nav, lb_fullscreen_btn, lb_header, lb_icon_btn, lb_title, request_step};

/// 标题栏的高度，内容从它下面开始
const HEADER_H: f32 = 56.;
const PAD_X: f32 = 48.;
/// 每列至少、最好有多宽（正文 100% 缩放时）
const COL_MIN: f32 = 130.;
const COL_WANT: f32 = 360.;
const TABLE_MIN: f32 = 720.;
/// 轮播图的一页最宽多少
const SLIDE_MAX: f32 = 960.;
/// 方向键滚动一次的距离
const KEY_SCROLL: f32 = 60.;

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

/// 打开那一刻的表格
struct TableSnapshot {
    block: RichBlock,
    node: BlockNode,
    columns: usize,
}

enum PageContent {
    Table(Box<TableSnapshot>),
    /// 轮播图现在这一页，内容在 [`Deck`] 里
    Slide,
}

/// 浮层里的一页只读内容
pub(in crate::workspace) struct PageViewer {
    pub(super) focus: FocusHandle,
    scroll: ScrollHandle,
    content: PageContent,
    /// 翻页进来的：`(第几次翻, 方向)`，按它滑入
    enter: Option<(u64, motion::ViewDirection)>,
}

/// 表格放大后的宽度：地方够就铺开，每列保留最小宽度，列太多时横向滚动
fn table_width(columns: usize, avail: f32, zoom: f32) -> f32 {
    let n = columns.max(1) as f32;
    (n * COL_WANT * zoom).max(TABLE_MIN * zoom).min(avail).max(n * COL_MIN * zoom)
}

impl MarkdownWorkspace {
    /// 放大查看一张表格
    pub(in crate::workspace) fn open_table_viewer(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.block_index_of(block_id).and_then(|i| self.doc.blocks.get(i)).cloned() else { return };
        let RichBlock::Table { headers, .. } = &block else { return };
        let columns = headers.len();
        let base_dir = self.asset_base_dir();
        let Some(node) = block.to_gpui_block_with_images(Some(base_dir.as_deref()), self.zoom.factor()) else { return };
        let page = PageViewer {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            content: PageContent::Table(Box::new(TableSnapshot { block, node, columns })),
            enter: None,
        };
        self.show_viewer(ViewerBody::Page(page), None, window, cx);
    }

    /// 放大查看轮播图，从正文里正看着的那一页开始
    pub(in crate::workspace) fn open_carousel_viewer(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((pages, current)) = self.carousel_pages(block_id) else { return };
        let deck = Deck { block_id, pages, current, turns: 0 };
        let body = self.deck_body(&deck, None, window, cx);
        self.show_viewer(body, Some(deck), window, cx);
    }

    /// 轮播图的一页：单张图片或 Mermaid 图用看图的画布（能缩放、拖动），其他内容按正文的样子排
    pub(super) fn deck_body(
        &self,
        deck: &Deck,
        enter: Option<(u64, motion::ViewDirection)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ViewerBody {
        match carousel::sole_picture(&deck.pages[deck.current].doc) {
            Some(picture) => self.deck_image_body(picture, deck.position(), enter, window, cx),
            None => ViewerBody::Page(PageViewer {
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
                content: PageContent::Slide,
                enter,
            }),
        }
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
        let (title, width, content) = match (&page.content, deck) {
            (PageContent::Table(table), _) => {
                let width = table_width(table.columns, avail, zoom);
                (locale.text("ctx_table"), width, self.render_enlarged_table(&table.block, &table.node, window, cx))
            }
            (PageContent::Slide, Some(deck)) => {
                let width = (SLIDE_MAX * zoom).min(avail);
                let slide = &deck.pages[deck.current];
                (locale.text("carousel"), width, self.render_enlarged_slide(slide, deck.block_id, deck.current, width, window, cx))
            }
            (PageContent::Slide, None) => return div().into_any_element(),
        };
        let nav = deck.map(Deck::position).filter(|(_, total)| *total > 1);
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

        let copy = matches!(page.content, PageContent::Table(_)).then(|| {
            lb_icon_btn("img-lb-copy", "icons/copy.svg", locale.text("table_copy_all"), c).on_click(cx.listener(|this, _, window, cx| {
                if let Some(markdown) = this.enlarged_table_markdown() {
                    Self::copy_with_notice(markdown, window, cx);
                }
            }))
        });
        let header = lb_header(c, radius).child(h_flex().min_w_0().flex_1().pl(px(4.)).child(lb_title(title, c))).child(
            h_flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .children(copy)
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

    fn enlarged_table_markdown(&self) -> Option<String> {
        match &self.image_viewer.as_ref()?.page()?.content {
            PageContent::Table(table) => Some(table.block.to_markdown()),
            PageContent::Slide => None,
        }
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
    fn tables_spread_out_when_there_is_room_and_scroll_when_there_is_not() {
        // 两三列：不铺满整个大屏
        assert_eq!(table_width(2, 1800., 1.), 720.);
        assert_eq!(table_width(3, 1800., 1.), 1080.);
        // 列多：用满能用的宽度
        assert_eq!(table_width(8, 1800., 1.), 1800.);
        // 再多就保住每列的最小宽度，横向滚动
        assert_eq!(table_width(20, 1800., 1.), 2600.);
        // 窄窗口：两列不超出窗口
        assert_eq!(table_width(2, 400., 1.), 400.);
    }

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
