//! 轮播图卡片：一次看一页，各页叠在同一格里，高度按最高的一页留好，翻页时下面的正文不动。
//! 看到第几页只记在界面上，不改文档，也不进撤销。

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::RenderContext;
use gpui_kit::component::{ElementExt, Icon, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, ImageSource, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    SharedString, StatefulInteractiveElement, Styled, Window, div, img, px,
};

use crate::markdown::carousel;
use crate::markdown::html_ast;
use crate::markdown::richtext::{RichBlock, RichDoc, code_lang};
use crate::markdown::style as plugins_md;
use crate::media::image_cache::{self, ImageLookup};
use crate::media::mermaid_engine::{self, MathStatus};
use crate::ui::i18n::Locale;
use crate::ui::motion::{self, ViewDirection};
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editor_view::static_block::{StaticMetrics, raw_code, static_indent};
use crate::workspace::types::flow_margins;

use super::diagram::{card_copy_btn, card_edit_btn, math_figure};
use super::{diagram_card_shell, diagram_icon_btn, hover_zoom_btn};

/// 图片最高占卡片宽度的这么多：常见的横图正好铺满宽度，竖图缩小显示，不把其他页撑出大片空白
const IMAGE_MAX_RATIO: f32 = 0.625;
/// 窄卡片里也给图片留这么高（正文 100% 缩放时）
const IMAGE_MIN_CAP: f32 = 320.;
/// 页数不超过这么多时全部排版，高度一次留够；再多只排前后各一页，高度取见过的最大值
const LAY_OUT_ALL: usize = 12;
/// 导航点最多显示这么多个，页数更多时跟着当前页移动
const MAX_DOTS: usize = 15;
/// 翻页动画播完之后不再包动画层
const TURN_WINDOW: Duration = Duration::from_millis(900);

/// 轮播图的一页，解析好的内容
pub(in crate::workspace) struct Page {
    pub(in crate::workspace) doc: RichDoc,
    numbering: std::collections::HashMap<usize, u32>,
}

impl Page {
    pub(in crate::workspace) fn parse(src: &str) -> Self {
        let doc = RichDoc::from_markdown(src, None);
        let numbering = doc.display_numbers();
        Self { doc, numbering }
    }
}

/// 一个轮播图解析好的各页，以及现在看到第几页
pub(in crate::workspace) struct Carousel {
    code_hash: u64,
    pages: Rc<Vec<Page>>,
    current: usize,
    forward: bool,
    /// 翻过几次页，换页动画按它重播
    turns: u64,
    turned_at: Option<Instant>,
    /// 只排几页时，见过的最高的一页：`(卡片宽度, 高度)`
    tallest: Rc<Cell<(f32, f32)>>,
}

impl Carousel {
    fn parse(code: &str, code_hash: u64) -> Self {
        let pages = carousel::pages(code)
            .into_iter()
            .map(Page::parse)
            .collect();
        Self { code_hash, pages: Rc::new(pages), current: 0, forward: true, turns: 0, turned_at: None, tallest: Rc::default() }
    }

    /// 源码改了就重新解析，停在原来那一页（页数变少时停在最后一页）
    fn sync(&mut self, code: &str) {
        let code_hash = hash_code(code);
        if self.code_hash != code_hash {
            let current = self.current;
            *self = Self { turns: self.turns, ..Self::parse(code, code_hash) };
            self.current = current.min(self.pages.len() - 1);
        }
    }

    fn turn_to(&mut self, page: usize) -> bool {
        let page = page.min(self.pages.len() - 1);
        if page == self.current {
            return false;
        }
        self.forward = page > self.current;
        self.current = page;
        self.turns += 1;
        self.turned_at = Some(Instant::now());
        true
    }
}

fn hash_code(code: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut h);
    h.finish()
}

fn is_empty(doc: &RichDoc) -> bool {
    doc.blocks.iter().all(|b| matches!(b, RichBlock::Paragraph { content, .. } if content.is_empty()))
}

/// 显示哪几个导航点
fn dot_window(total: usize, current: usize) -> Range<usize> {
    let shown = total.min(MAX_DOTS);
    let start = current.saturating_sub(shown / 2).min(total - shown);
    start..start + shown
}

/// 图片在 `max_w`×`max_h` 里等比放下的大小，不放大
fn fit_image(w: f32, h: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    let k = (max_w / w.max(1.)).min(max_h / h.max(1.)).min(1.);
    ((w * k).max(1.), (h * k).max(1.))
}

/// 画一页要用的环境
struct PageCtx<'a> {
    metrics: &'a StaticMetrics<'a>,
    rcx: &'a RenderContext,
    width: f32,
    pal: Palette,
    dark: bool,
    locale: Locale,
}

impl MarkdownWorkspace {
    /// 翻到第 `page` 页（从 0 数）
    pub(in crate::workspace) fn turn_carousel(&self, block_id: u64, page: usize, cx: &mut Context<Self>) {
        if self.carousels.borrow_mut().get_mut(&block_id).is_some_and(|c| c.turn_to(page)) {
            cx.notify();
        }
    }

    /// 放映时向前（后）翻：`blocks` 里的轮播图还没翻到头就先翻它，返回 `true` 表示这次翻的是轮播图
    pub(in crate::workspace) fn step_carousel(&self, blocks: Range<usize>, forward: bool, cx: &mut Context<Self>) -> bool {
        let mut ids: Vec<u64> = self.doc.blocks[blocks].iter().filter(|b| b.is_carousel()).map(RichBlock::id).collect();
        if !forward {
            ids.reverse();
        }
        let mut carousels = self.carousels.borrow_mut();
        let stepped = ids.iter().any(|id| {
            let Some(c) = carousels.get_mut(id) else { return false };
            let next = if forward { Some(c.current + 1).filter(|n| *n < c.pages.len()) } else { c.current.checked_sub(1) };
            next.is_some_and(|n| c.turn_to(n))
        });
        if stepped {
            cx.notify();
        }
        stepped
    }

    /// 轮播图的各页，以及现在看到第几页；全是空页时没有
    pub(in crate::workspace) fn carousel_pages(&self, block_id: u64) -> Option<(Rc<Vec<Page>>, usize)> {
        let carousels = self.carousels.borrow();
        let c = carousels.get(&block_id)?;
        c.pages.iter().any(|p| !is_empty(&p.doc)).then(|| (c.pages.clone(), c.current))
    }

    /// 放大查看时的一页（不是单张图片的那种）
    pub(in crate::workspace) fn render_enlarged_slide(
        &self,
        page: &Page,
        block_id: u64,
        index: usize,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (body_weight, base_dir) = (self.doc_font_weight(), self.asset_base_dir());
        let metrics = self.static_metrics(&body_weight, base_dir.as_deref());
        let rcx = self.document_render_context(metrics.font_size, true, cx);
        mermaid_engine::drain_svg_raster_queue(cx);
        let env = PageCtx { metrics: &metrics, rcx: &rcx, width, pal: theme::palette(cx), dark: theme::is_dark(cx), locale: Self::locale(cx) };
        self.render_carousel_page(page, block_id, index, &env, window, cx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace::editor_view) fn render_carousel_card(
        &self,
        block_id: u64,
        code: &str,
        metrics: &StaticMetrics<'_>,
        rcx: &RenderContext,
        width: f32,
        pal: Palette,
        dark: bool,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (pages, current, forward, turns, turning, tallest) = {
            let mut carousels = self.carousels.borrow_mut();
            let c = carousels.entry(block_id).or_insert_with(|| Carousel::parse(code, hash_code(code)));
            c.sync(code);
            let turning = c.turned_at.is_some_and(|t| t.elapsed() < TURN_WINDOW);
            (c.pages.clone(), c.current, c.forward, c.turns, turning, c.tallest.clone())
        };
        let total = pages.len();
        let is_editing = self.editing_mermaid_id == Some(block_id);
        let env = PageCtx { metrics, rcx, width, pal, dark, locale };

        let lay_out_all = total <= LAY_OUT_ALL;
        let laid_out = if lay_out_all { 0..total } else { current.saturating_sub(1)..(current + 2).min(total) };
        let mut stage = div().relative().w_full().min_w_0().grid().grid_cols(1);
        for i in laid_out {
            let page = v_flex()
                .w_full()
                .min_w_0()
                .child(self.render_carousel_page(&pages[i], block_id, i, &env, window, cx));
            let cell = v_flex().col_start(1).row_start(1).w_full().min_w_0().justify_center();
            stage = stage.child(if i != current {
                cell.invisible().child(page)
            } else if turning {
                let dir = if forward { ViewDirection::Left } else { ViewDirection::Right };
                cell.child(motion::animate_view_dir(page, ("carousel-page", turns), dir))
            } else {
                cell.child(page)
            });
        }
        if !lay_out_all {
            let (w, h) = tallest.get();
            if (w - width).abs() < 0.5 {
                stage = stage.min_h(px(h));
            }
            stage = stage.on_prepaint(move |bounds, _, _| {
                let (w, h) = tallest.get();
                let now = f32::from(bounds.size.height);
                tallest.set((width, if (w - width).abs() < 0.5 { h.max(now) } else { now }));
            });
        }

        let presenting = self.presenting();
        let nav = (total > 1).then(|| self.carousel_nav(block_id, current, total, width, !presenting, pal, locale, window, cx));
        let body = v_flex()
            .id(("carousel-body", block_id))
            .w_full()
            .px(px(14.))
            .pb(px(14.))
            .pt(px(if nav.is_some() { 6. } else { 14. }))
            .gap(px(8.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 && this.editing_mermaid_id != Some(block_id) {
                        this.toggle_mermaid_edit(block_id, window, cx);
                    }
                }),
            )
            .children(nav)
            .child(stage)
            .into_any_element();

        let actions = if presenting {
            div().into_any_element()
        } else {
            h_flex()
                .items_center()
                .gap(px(2.))
                .when(pages.iter().any(|p| !is_empty(&p.doc)), |d| {
                    d.child(
                        diagram_icon_btn(("carousel-enlarge", block_id), "icons/maximize-2.svg", true, locale.text("image_zoom"), pal)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_carousel_viewer(block_id, window, cx))),
                    )
                })
                .child(card_copy_btn(block_id, code.to_string(), pal, locale, cx))
                .child(div().w(px(1.)).h(px(13.)).mx(px(4.)).bg(pal.subtle_border))
                .child(card_edit_btn(block_id, is_editing, pal, locale, cx))
                .into_any_element()
        };
        diagram_card_shell(
            ("carousel-card", block_id),
            pal,
            is_editing,
            Icon::default().path("icons/gallery-horizontal.svg").size(px(14.)).text_color(pal.accent).into_any_element(),
            locale.text("carousel"),
            (total > 1).then(|| format!("{} / {total}", current + 1).into()),
            actions,
            is_editing.then(|| self.card_source_editor(block_id, pal, cx)),
            body,
        )
    }

    /// 「上一张 · 导航点 · 下一张」一行。放映时只留导航点，翻页用放映的按键
    #[allow(clippy::too_many_arguments)]
    fn carousel_nav(
        &self,
        block_id: u64,
        current: usize,
        total: usize,
        width: f32,
        clickable: bool,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 卡片很窄时只留箭头，把地方让给导航点
        let labels = width >= 380.;
        let step = |id: &'static str, icon: &'static str, label: &'static str, to: Option<usize>, before: bool| {
            let arrow = Icon::default().path(icon).size(px(14.));
            let text = labels.then_some(label);
            h_flex()
                .id((id, block_id))
                .h(px(26.))
                .px(px(8.))
                .gap(px(4.))
                .items_center()
                .rounded(px(6.))
                .text_size(px(12.5))
                .text_color(pal.text_muted)
                .when(to.is_none(), |d| d.opacity(0.35))
                .when_some(to, |d, to| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                        .on_click(cx.listener(move |this, _, _, cx| this.turn_carousel(block_id, to, cx)))
                })
                .map(|d| if before { d.child(arrow).children(text) } else { d.children(text).child(arrow) })
                .into_any_element()
        };
        let (prev, next) = if clickable {
            (
                Some(step("carousel-prev", "icons/chevron-left.svg", locale.text("carousel_prev"), current.checked_sub(1), true)),
                Some(step(
                    "carousel-next",
                    "icons/chevron-right.svg",
                    locale.text("carousel_next"),
                    Some(current + 1).filter(|n| *n < total),
                    false,
                )),
            )
        } else {
            (None, None)
        };
        // 当前页的点拉长成小胶囊，换页时一个收一个放，总宽不变
        let mut dots = h_flex().id(("carousel-dots", block_id)).flex_none().items_center();
        for i in dot_window(total, current) {
            let on = i == current;
            let w = motion::spring_px(SharedString::from(format!("carousel-dot-{block_id}-{i}")), if on { 18. } else { 6. }, motion::LENS_SPRING, window, cx);
            let dot = div().w(px(w.max(4.))).h(px(6.)).rounded_full().bg(if on { pal.accent } else { pal.text_dimmed.opacity(0.45) });
            dots = dots.child(
                div()
                    .id(("carousel-dot", i))
                    .px(px(3.))
                    .py(px(8.))
                    .when(clickable && !on, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.opacity(0.7))
                            .on_click(cx.listener(move |this, _, _, cx| this.turn_carousel(block_id, i, cx)))
                    })
                    .child(dot),
            );
        }
        h_flex()
            .w_full()
            .items_center()
            .child(h_flex().flex_1().min_w_0().children(prev))
            .child(dots)
            .child(h_flex().flex_1().min_w_0().justify_end().children(next))
            .into_any_element()
    }

    fn render_carousel_page(
        &self,
        page: &Page,
        block_id: u64,
        index: usize,
        env: &PageCtx<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let doc = &page.doc;
        if let Some((alt, url)) = carousel::sole_image(doc) {
            return self.carousel_image_page(alt, url, (block_id, index), env, cx);
        }
        if is_empty(doc) {
            return div()
                .w_full()
                .py(px(28.))
                .text_center()
                .text_size(px(12.5))
                .text_color(env.pal.text_dimmed)
                .child(env.locale.text("carousel_empty"))
                .into_any_element();
        }
        let zoom = env.metrics.zoom;
        let last = doc.blocks.len() - 1;
        let mut column = v_flex().w_full().min_w_0();
        for (i, block) in doc.blocks.iter().enumerate() {
            let (mt, mb) = flow_margins(doc, i);
            let indent = static_indent(block, doc.nest_of(i), env.metrics.marker_col);
            column = column.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(indent))
                    .when(i > 0, |d| d.mt(px((mt * zoom).round())))
                    .when(i < last, |d| d.mb(px((mb * zoom).round())))
                    .child(self.render_carousel_block(page, i, env, indent, window, cx)),
            );
        }
        column.into_any_element()
    }

    fn render_carousel_block(
        &self,
        page: &Page,
        i: usize,
        env: &PageCtx<'_>,
        indent: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let block = &page.doc.blocks[i];
        let PageCtx { metrics, rcx, pal, dark, locale, .. } = *env;
        let width = (env.width - indent).max(120.);
        let raw = |lang: &str, text: String| raw_code(lang, text, Vec::new(), metrics.font_size, pal, dark);
        match block {
            RichBlock::CodeBlock { id, code, .. } if block.is_mermaid() => {
                let grow = if self.presenting() { metrics.zoom } else { 1. };
                self.mermaid_figure(*id, code, pal, dark, locale, window.scale_factor(), width, grow, cx).el
            }
            RichBlock::CodeBlock { lang, code, .. } => raw(code_lang(lang), code.clone()),
            RichBlock::MathBlock { tex, .. } => {
                match mermaid_engine::render_math(tex, true, metrics.font_size, pal.text, window.scale_factor(), cx) {
                    MathStatus::Ready(math) => math_figure(&math).into_any_element(),
                    _ => raw("latex", tex.clone()),
                }
            }
            RichBlock::HtmlBlock { id, html } if block.video_src().is_none() => {
                let parsed = html_ast::parse_html_block(html);
                if html_ast::has_visible_content(&parsed) {
                    self.html_preview(
                        &parsed, *id, metrics.font_size, metrics.line_height, width, metrics.base_dir, pal, dark, locale, cx,
                    )
                    .into_any_element()
                } else {
                    raw("html", html.clone())
                }
            }
            _ => match block.to_gpui_block_with_images(Some(metrics.base_dir), metrics.zoom) {
                Some(node) if !matches!(block, RichBlock::HtmlBlock { .. } | RichBlock::Definition { .. }) => self.render_static_node(
                    "carousel-blk",
                    block,
                    &node,
                    page.doc.nest_of(i),
                    page.numbering.get(&i).copied(),
                    metrics,
                    rcx,
                    pal,
                    locale,
                    window,
                    cx,
                ),
                _ => raw("markdown", block.to_markdown()),
            },
        }
    }

    /// 整页只有一张图：居中放大到放得下的最大尺寸，图注在下面
    fn carousel_image_page(
        &self,
        alt: &str,
        url: &str,
        (block_id, index): (u64, usize),
        env: &PageCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let PageCtx { metrics, width, pal, locale, .. } = *env;
        let max_h = (width * IMAGE_MAX_RATIO).max(IMAGE_MIN_CAP * metrics.zoom).round();
        // 每页一个不重复的编号，占位骨架和悬停都按它区分
        let seed = block_id.wrapping_mul(1_000_003).wrapping_add(index as u64);
        let placeholder = |loading: bool, cx: &gpui_kit::App| {
            let spec = plugins_md::ImagePlaceholderSpec {
                width: width.min(420.),
                height: 180.,
                compact: false,
                id_seed: seed,
                // 图注已经写在下面，这里写文件名，图丢了知道该找哪个
                alt: url.rsplit(['/', '\\']).next().unwrap_or(url).to_string(),
            };
            plugins_md::render_image_placeholder(loading, &spec, cx)
        };
        let picture: AnyElement = match image_cache::lookup_image_or_load(url, metrics.base_dir) {
            ImageLookup::Ready(image) => {
                let (natural_w, natural_h) = (image.logical_width * metrics.zoom, image.logical_height * metrics.zoom);
                let (w, h) = fit_image(natural_w, natural_h, width, max_h);
                image_cache::fit_display_width(url, metrics.base_dir, w);
                let (w, h) = image_cache::pixel_exact_size(&image, w).unwrap_or((w, h));
                let radius = image_cache::corner_radius(w, h);
                let group: SharedString = format!("carousel-img-{seed}").into();
                div()
                    .relative()
                    .flex_none()
                    .group(group.clone())
                    .child(
                        img(ImageSource::Render(image.render_image.clone()))
                            .w(px(w))
                            .h(px(h))
                            .when(radius > 0., |d| d.rounded(px(radius)).overflow_hidden()),
                    )
                    .when(!self.presenting(), |d| {
                        d.child(
                            hover_zoom_btn(("carousel-zoom", seed), group, locale.text("image_zoom"), pal, cx)
                                .top(px(6.))
                                .right(px(6.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_carousel_viewer(block_id, window, cx);
                                })),
                        )
                    })
                    .into_any_element()
            }
            ImageLookup::Loading => placeholder(true, cx),
            ImageLookup::Failed => placeholder(false, cx),
        };
        let caption_size: Pixels = px((metrics.font_size * 0.86).max(12.).round());
        v_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .child(picture)
            .when(!alt.trim().is_empty(), |d| {
                d.child(
                    div()
                        .max_w_full()
                        .text_center()
                        .text_size(caption_size)
                        .font_weight(FontWeight::NORMAL)
                        .text_color(pal.text_muted)
                        .child(alt.trim().to_string()),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carousel(code: &str) -> Carousel {
        Carousel::parse(code, hash_code(code))
    }

    #[test]
    fn turning_stops_at_both_ends_and_remembers_the_direction() {
        let mut c = carousel("a\n<!-- slide -->\nb\n<!-- slide -->\nc");
        assert_eq!((c.pages.len(), c.current), (3, 0));
        assert!(!c.turn_to(0));
        assert!(c.turn_to(1) && c.forward);
        assert!(c.turn_to(99));
        assert_eq!(c.current, 2);
        assert!(c.turn_to(0) && !c.forward);
    }

    #[test]
    fn editing_the_source_keeps_the_page_when_it_still_exists() {
        let mut c = carousel("a\n<!-- slide -->\nb\n<!-- slide -->\nc");
        c.turn_to(2);
        c.sync("a\n<!-- slide -->\nb\n<!-- slide -->\nc2\n<!-- slide -->\nd");
        assert_eq!((c.pages.len(), c.current), (4, 2));
        c.sync("只剩一页");
        assert_eq!((c.pages.len(), c.current), (1, 0));
        c.sync("");
        assert_eq!((c.pages.len(), c.current), (1, 0));
    }

    #[test]
    fn dots_follow_the_page_when_there_are_too_many() {
        assert_eq!(dot_window(5, 4), 0..5);
        assert_eq!(dot_window(40, 0), 0..15);
        assert_eq!(dot_window(40, 20), 13..28);
        assert_eq!(dot_window(40, 39), 25..40);
    }

    #[test]
    fn images_shrink_to_fit_but_never_grow() {
        assert_eq!(fit_image(2000., 1000., 800., 640.), (800., 400.));
        assert_eq!(fit_image(1000., 4000., 800., 520.), (130., 520.));
        assert_eq!(fit_image(100., 50., 800., 640.), (100., 50.));
    }
}
