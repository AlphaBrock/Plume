//! HTML 块级所见即所得卡片渲染：
//! - 光标不在 HTML 块内时，将 `<h1..h6>`、`<p align="...">`、徽章/按钮图行、`<picture>` 暗色图、
//!   `<details>` 折叠块、HTML 列表/引用/表格等直接渲染为干净的原生 GPUI 排版视图；
//! - 单击进入 HTML 源码编辑模式，编辑时保留上方带语法高亮的 HTML 源码卡片、下方同步实时预览；
//! - 按住 `Ctrl` 点击 `<a href="...">`（文字或图片链接）支持打开外部网址、工作区相对 `.md` 文件与文内 `#标题` 锚点；
//! - 纯注释或不可见标签自动回退原始 HTML 源码卡片，且全程不改动底层 Markdown/HTML 源码，保证 100% 无损往返。

use std::ops::Range;
use std::path::Path;

use gpui_kit::{
    FontStyle, HighlightStyle, InteractiveText, MouseDownEvent, SharedString, StrikethroughStyle,
    StyledText, UnderlineStyle,
};

use std::path::PathBuf;

use gpui_kit::{
    AnyElement, Context, FontWeight, Hsla, ImageSource, InteractiveElement, IntoElement,
    MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div, img, px, rgb, rgba,
    transparent_black,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{Icon, WindowExt, h_flex, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::markdown::style as plugins_md;
use crate::platform;
use crate::storage::sidebar;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::markdown::html_ast::{
    self, HtmlAlign, HtmlBlock, HtmlDim, HtmlImg, HtmlInline, HtmlMediaKind, HtmlTableCell,
    HtmlTextStyle,
};
use crate::media::image_cache::{self, ImageLookup};

struct HtmlRenderCtx<'a> {
    block_id: u64,
    font_size: f32,
    line_height: f32,
    max_w: f32,
    base_dir: Option<&'a Path>,
    pal: Palette,
    dark: bool,
    locale: Locale,
    node_seq: usize,
    details_seq: usize,
}

impl<'a> HtmlRenderCtx<'a> {
    fn next_id(&mut self) -> u64 {
        self.node_seq = self.node_seq.saturating_add(1);
        self.block_id
            .wrapping_mul(1_000_003)
            .wrapping_add(self.node_seq as u64)
    }

    fn next_details_idx(&mut self) -> usize {
        let idx = self.details_seq;
        self.details_seq = self.details_seq.saturating_add(1);
        idx
    }
}

impl MarkdownWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_html_block_card(
        &self,
        idx: usize,
        block: &RichBlock,
        block_id: u64,
        mut rendered: AnyElement,
        is_cursor_in_this: bool,
        font_size: f32,
        line_height: f32,
        col_content_w: f32,
        base_dir: Option<&Path>,
        pal: Palette,
        dark: bool,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RichBlock::HtmlBlock { html, .. } = block else {
            return rendered;
        };
        if block.video_src().is_some() {
            return rendered;
        }

        let parsed = html_ast::parse_html_block(html);
        if !html_ast::has_visible_content(&parsed) {
            return rendered;
        }

        // 仅在用户显式点击进入该 HTML 块（或搜索命中/插入）且光标仍在其内时展开源码；
        // 默认打开文档光标落在首块时不自动弹出 HTML 源码编辑卡。
        let is_editing_html = is_cursor_in_this && self.editing_html_id == Some(block_id);

        // 编辑态预览放进带 12px 左右内边距的框里，同步扣减内边距宽度以免宽图撑出边框
        let preview_w = if is_editing_html {
            (col_content_w - 26.0).max(200.0)
        } else {
            col_content_w.max(200.0)
        };
        let mut hctx = HtmlRenderCtx {
            block_id,
            font_size,
            line_height,
            max_w: preview_w,
            base_dir,
            pal,
            dark,
            locale,
            node_seq: 0,
            details_seq: 0,
        };
        let preview = self.render_html_blocks(&parsed, &mut hctx, cx);
        let html_len = html.len();

        if !is_editing_html {
            rendered = div()
                .id(("html-preview", block_id))
                .w_full()
                .min_w_0()
                .rounded(px(8.))
                .border_1()
                .border_color(transparent_black())
                .py(px(2.))
                .cursor_pointer()
                .hover(move |s| {
                    s.border_color(pal.code_border.opacity(0.75))
                        .bg(pal.code_bg.opacity(0.35))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        // 始终阻止冒泡到外层文档画布；Ctrl+点击让位于子级 `<a href>` 链接跳转，不切入源码编辑
                        cx.stop_propagation();
                        if ev.modifiers.control || ev.modifiers.platform {
                            return;
                        }
                        // 若上方有别的已展开 HTML/公式块，先锁定当前视口再收起旧块并展开本块
                        this.collapse_expanded_block_keeping_viewport(Some(idx));
                        this.editing_html_id = Some(block_id);
                        this.trigger_flow_expand(idx + 1, Some(48.0), cx);
                        this.place_caret(LeafAddr::Block(idx), Caret::new(html_len), false);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }),
                )
                .child(preview)
                .into_any_element();
        } else {
            rendered = v_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .child(rendered)
                .child(motion::animate_popover_dir(
                    div()
                        .w_full()
                        .min_w_0()
                        .rounded(px(8.))
                        .bg(pal.muted_surface.opacity(0.55))
                        .border_1()
                        .border_color(pal.subtle_border)
                        .px(px(12.))
                        .py(px(10.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(preview),
                    ("html-edit-preview", block_id),
                    motion::PopoverDirection::Down(6.0),
                ))
                .into_any_element();
        }

        // 若外层已按跨块 `<details>` 开始/结束标签接管渲染，直接走对应的交互式折叠卡片
        rendered
    }

    /// 跨块 `<details>` 开始块（例如 `<details>\n<summary>标题</summary>`，后续跟真实 Markdown 表格/代码块与 `</details>`）：
    /// 默认渲染为可点击展开/收起的交互式标题栏，悬停提供 `</>` 源码编辑入口。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_multiblock_details_open(
        &self,
        idx: usize,
        close_idx: usize,
        is_open: bool,
        block: &RichBlock,
        block_id: u64,
        rendered: AnyElement,
        is_cursor_in_this: bool,
        font_size: f32,
        line_height: f32,
        col_content_w: f32,
        base_dir: Option<&Path>,
        pal: Palette,
        dark: bool,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RichBlock::HtmlBlock { html, .. } = block else {
            return rendered;
        };
        if is_cursor_in_this && self.editing_html_id == Some(block_id) {
            return self.render_html_block_card(
                idx,
                block,
                block_id,
                rendered,
                is_cursor_in_this,
                font_size,
                line_height,
                col_content_w,
                base_dir,
                pal,
                dark,
                locale,
                cx,
            );
        }

        let (_, summary, trailing) =
            html_ast::parse_multiblock_details_open(html).unwrap_or_default();
        let mut hctx = HtmlRenderCtx {
            block_id,
            font_size,
            line_height,
            max_w: (col_content_w - 48.0).max(200.0),
            base_dir,
            pal,
            dark,
            locale,
            node_seq: 0,
            details_seq: 0,
        };
        let summary_el = if summary.is_empty() {
            div()
                .text_size(px(font_size))
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text)
                .child("Details")
                .into_any_element()
        } else {
            self.render_html_inlines(
                &summary,
                HtmlAlign::Left,
                font_size,
                line_height,
                &mut hctx,
                cx,
            )
        };
        let trailing_el = if is_open && !trailing.is_empty() {
            Some(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(14.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(pal.subtle_border)
                    .child(self.render_html_blocks(&trailing, &mut hctx, cx)),
            )
        } else {
            None
        };
        let html_len = html.len();
        let edit_tip: SharedString = locale.text("details_edit_html").into();

        let header = h_flex()
            .id(("mb-details-open", block_id))
            .group("mb-details-hdr")
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(pal.hover_bg.opacity(0.75)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.modifiers.control || ev.modifiers.platform {
                        return;
                    }
                    let next = !is_open;
                    let collapsed_span_h: f32 = if !next {
                        let cache = this.view_cache.measured.borrow();
                        ((idx + 1)..=close_idx)
                            .filter_map(|k| {
                                let id = this.doc.blocks.get(k)?.id();
                                cache.blocks.get(&id).map(|m| m.height)
                            })
                            .sum()
                    } else {
                        0.0
                    };
                    this.html_details_open.insert((block_id, 0), next);
                    if !next {
                        let cur = this.current_block_index();
                        if cur > idx && cur <= close_idx {
                            this.editing_html_id = None;
                            this.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                            window.focus(&this.focus_handle, cx);
                        }
                    }
                    let mut cache = this.view_cache.measured.borrow_mut();
                    for k in idx..=close_idx {
                        if let Some(b) = this.doc.blocks.get(k) {
                            cache.blocks.remove(&b.id());
                        }
                    }
                    drop(cache);
                    if next {
                        this.trigger_flow_expand(idx + 1, Some(44.0), cx);
                    } else {
                        let h = if collapsed_span_h > 4.0 {
                            Some(collapsed_span_h)
                        } else {
                            Some(44.0)
                        };
                        this.trigger_flow_collapse(close_idx + 1, h, cx);
                    }
                    cx.notify();
                }),
            )
            .child(
                Icon::default()
                    .path(if is_open {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    })
                    .size(px(14.))
                    .flex_shrink_0()
                    .text_color(pal.text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::MEDIUM)
                    .child(summary_el),
            )
            .child(
                div()
                    .id(("mb-details-edit", block_id))
                    .flex_none()
                    .opacity(0.0)
                    .group_hover("mb-details-hdr", |s| s.opacity(1.0))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(edit_tip.clone())
                            .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.collapse_expanded_block_keeping_viewport(Some(idx));
                            this.editing_html_id = Some(block_id);
                            this.place_caret(LeafAddr::Block(idx), Caret::new(html_len), false);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        Icon::default()
                            .path("icons/code-xml.svg")
                            .size(px(13.))
                            .text_color(pal.text_muted),
                    ),
            );

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .border_1()
            .border_color(pal.subtle_border)
            .bg(pal.muted_surface.opacity(if is_open { 0.58 } else { 0.45 }))
            .overflow_hidden();
        card = if is_open {
            card.rounded_t(px(8.))
        } else {
            card.rounded(px(8.))
        };
        card.child(header)
            .when_some(trailing_el, |d, body| d.child(body))
            .into_any_element()
    }

    /// 跨块 `<details>` 展开态下的纯 `</details>` 闭合栏：替代原先丑陋的原始 `</> HTML </details>` 源码框。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_multiblock_details_close(
        &self,
        idx: usize,
        open_idx: usize,
        open_id: u64,
        block: &RichBlock,
        block_id: u64,
        rendered: AnyElement,
        is_cursor_in_this: bool,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RichBlock::HtmlBlock { html, .. } = block else {
            return rendered;
        };
        if is_cursor_in_this && self.editing_html_id == Some(block_id) {
            return rendered;
        }
        let html_len = html.len();
        let edit_tip: SharedString = locale.text("details_edit_html").into();
        let collapse_label = locale.text("details_collapse");

        h_flex()
            .id(("mb-details-close", block_id))
            .group("mb-details-ftr")
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .px(px(12.))
            .py(px(5.))
            .rounded_b(px(8.))
            .border_1()
            .border_color(pal.subtle_border)
            .bg(pal.muted_surface.opacity(0.32))
            .cursor_pointer()
            .hover(move |s| s.bg(pal.hover_bg.opacity(0.65)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.html_details_open.insert((open_id, 0), false);
                    let cur = this.current_block_index();
                    if cur > open_idx && cur <= idx {
                        this.editing_html_id = None;
                        this.place_caret(LeafAddr::Block(open_idx), Caret::new(0), false);
                        window.focus(&this.focus_handle, cx);
                    }
                    let mut cache = this.view_cache.measured.borrow_mut();
                    for k in open_idx..=idx {
                        if let Some(b) = this.doc.blocks.get(k) {
                            cache.blocks.remove(&b.id());
                        }
                    }
                    drop(cache);
                    cx.notify();
                }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(
                        Icon::default()
                            .path("icons/chevron-up.svg")
                            .size(px(13.))
                            .text_color(pal.text_muted),
                    )
                    .child(collapse_label),
            )
            .child(
                div()
                    .id(("mb-details-close-edit", block_id))
                    .flex_none()
                    .opacity(0.0)
                    .group_hover("mb-details-ftr", |s| s.opacity(1.0))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(edit_tip.clone())
                            .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.collapse_expanded_block_keeping_viewport(Some(idx));
                            this.editing_html_id = Some(block_id);
                            this.place_caret(LeafAddr::Block(idx), Caret::new(html_len), false);
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        Icon::default()
                            .path("icons/code-xml.svg")
                            .size(px(12.5))
                            .text_color(pal.text_muted),
                    ),
            )
            .into_any_element()
    }

    fn render_html_blocks(
        &self,
        blocks: &[HtmlBlock],
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut col = v_flex().w_full().min_w_0().gap(px(8.));
        for block in blocks {
            if let Some(el) = self.render_html_block(block, hctx, cx) {
                col = col.child(el);
            }
        }
        col.into_any_element()
    }

    fn render_html_block(
        &self,
        block: &HtmlBlock,
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pal = hctx.pal;
        match block {
            HtmlBlock::Heading {
                level,
                align,
                inlines,
            } => {
                let heading_px: f32 =
                    plugins_md::heading_font_size_scaled(*level, hctx.font_size).into();
                let heading_lh = (heading_px * 1.32).round();
                let mut bold_inlines = inlines.clone();
                for item in &mut bold_inlines {
                    if let HtmlInline::Text { style, .. } = item {
                        style.bold = true;
                    }
                }
                let content = self.render_html_inlines(
                    &bold_inlines,
                    *align,
                    heading_px,
                    heading_lh,
                    hctx,
                    cx,
                );
                let mut box_el = div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(heading_px))
                    .line_height(px(heading_lh))
                    .font_weight(FontWeight::BOLD)
                    .text_color(pal.text)
                    .child(content);
                if *level <= 2 {
                    box_el = box_el
                        .pb(px(6.))
                        .border_b_1()
                        .border_color(pal.subtle_border);
                }
                Some(box_el.into_any_element())
            }
            HtmlBlock::Paragraph { align, inlines } => {
                let all_small = !inlines.is_empty()
                    && inlines.iter().all(|it| match it {
                        HtmlInline::Text { style, .. } => style.small || style.sub || style.sup,
                        HtmlInline::Break => true,
                        HtmlInline::Image { .. } => false,
                    });
                let explicit_fs = inlines.iter().find_map(|it| match it {
                    HtmlInline::Text { style, .. } => style.font_size_x10.map(|v| v as f32 / 10.0),
                    _ => None,
                });
                let all_big = !inlines.is_empty()
                    && inlines.iter().all(|it| match it {
                        HtmlInline::Text { style, .. } => style.big,
                        HtmlInline::Break => true,
                        HtmlInline::Image { .. } => false,
                    });
                let fs = if let Some(sz) = explicit_fs {
                    sz.clamp(10.0, 56.0)
                } else if all_small {
                    (hctx.font_size * 0.86).max(12.0)
                } else if all_big {
                    (hctx.font_size * 1.18).min(28.0)
                } else {
                    hctx.font_size
                };
                let lh = if explicit_fs.is_some() || all_small || all_big {
                    (fs * 1.5).round()
                } else {
                    hctx.line_height
                };
                let el = self.render_html_inlines(inlines, *align, fs, lh, hctx, cx);
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(fs))
                        .line_height(px(lh))
                        .text_color(if all_small { pal.text_muted } else { pal.text })
                        .child(el)
                        .into_any_element(),
                )
            }
            HtmlBlock::Container {
                bg_color,
                border_color,
                children,
                ..
            } => {
                if children.is_empty() {
                    return None;
                }
                let has_box = bg_color.is_some() || border_color.is_some();
                let prev_max = hctx.max_w;
                if has_box {
                    hctx.max_w = (prev_max - 28.0).max(160.0);
                }
                let inner = self.render_html_blocks(children, hctx, cx);
                hctx.max_w = prev_max;
                if has_box {
                    let mut box_el = div()
                        .w_full()
                        .min_w_0()
                        .rounded(px(8.))
                        .px(px(14.))
                        .py(px(10.))
                        .child(inner);
                    if let Some(bg) = bg_color.and_then(rgba_to_hsla) {
                        box_el = box_el.bg(bg);
                    }
                    if let Some(bc) = border_color.and_then(rgba_to_hsla) {
                        box_el = box_el.border_1().border_color(bc);
                    }
                    Some(box_el.into_any_element())
                } else {
                    Some(inner)
                }
            }
            HtmlBlock::Blockquote { children } => {
                if children.is_empty() {
                    return None;
                }
                let inner_max = (hctx.max_w - 18.0).max(160.0);
                let prev_max = hctx.max_w;
                hctx.max_w = inner_max;
                let inner = self.render_html_blocks(children, hctx, cx);
                hctx.max_w = prev_max;
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .pl(px(14.))
                        .border_l(px(3.))
                        .border_color(pal.quote_bar)
                        .text_color(pal.text_muted)
                        .child(inner)
                        .into_any_element(),
                )
            }
            HtmlBlock::Details {
                open,
                summary,
                children,
            } => {
                let block_id = hctx.block_id;
                let details_idx = hctx.next_details_idx();
                let is_open = self
                    .html_details_open
                    .get(&(block_id, details_idx))
                    .copied()
                    .unwrap_or(*open);
                let summary_el = if summary.is_empty() {
                    div()
                        .text_size(px(hctx.font_size))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text)
                        .child("Details")
                        .into_any_element()
                } else {
                    self.render_html_inlines(
                        summary,
                        HtmlAlign::Left,
                        hctx.font_size,
                        hctx.line_height,
                        hctx,
                        cx,
                    )
                };
                let body_el = if is_open && !children.is_empty() {
                    let prev_max = hctx.max_w;
                    hctx.max_w = (prev_max - 28.0).max(160.0);
                    let body = self.render_html_blocks(children, hctx, cx);
                    hctx.max_w = prev_max;
                    Some(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(px(14.))
                            .pt(px(2.))
                            .pb(px(12.))
                            .child(body),
                    )
                } else {
                    None
                };

                let toggle_id = hctx.next_id();
                Some(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(pal.subtle_border)
                        .bg(pal.muted_surface.opacity(0.45))
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .id(("html-details-toggle", toggle_id))
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap(px(8.))
                                .px(px(12.))
                                .py(px(8.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(pal.hover_bg.opacity(0.75)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let next = !is_open;
                                        this.html_details_open.insert((block_id, details_idx), next);
                                        this.view_cache.measured.borrow_mut().blocks.remove(&block_id);
                                        if let Some(b_idx) =
                                            this.doc.blocks.iter().position(|b| b.id() == block_id)
                                        {
                                            if next {
                                                this.trigger_flow_expand(b_idx + 1, Some(36.0), cx);
                                            } else {
                                                this.trigger_flow_collapse(b_idx + 1, Some(36.0), cx);
                                            }
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    Icon::default()
                                        .path(if is_open {
                                            "icons/chevron-down.svg"
                                        } else {
                                            "icons/chevron-right.svg"
                                        })
                                        .size(px(14.))
                                        .flex_shrink_0()
                                        .text_color(pal.text_muted),
                                )
                                .child(div().flex_1().min_w_0().font_weight(FontWeight::MEDIUM).child(summary_el)),
                        )
                        .when_some(body_el, |d, body| {
                            if self.html_details_open.contains_key(&(block_id, details_idx)) {
                                d.child(motion::animate_popover_dir(
                                    body,
                                    (
                                        "html-details-body",
                                        block_id.wrapping_mul(31).wrapping_add(details_idx as u64),
                                    ),
                                    motion::PopoverDirection::Down(6.0),
                                ))
                            } else {
                                d.child(body)
                            }
                        })
                        .into_any_element(),
                )
            }
            HtmlBlock::List { ordered, items } => {
                if items.is_empty() {
                    return None;
                }
                let prev_max = hctx.max_w;
                hctx.max_w = (prev_max - 26.0).max(160.0);
                let mut list = v_flex().w_full().min_w_0().gap(px(4.));
                for (ix, item_blocks) in items.iter().enumerate() {
                    let marker = if *ordered {
                        format!("{}.", ix + 1)
                    } else {
                        "•".to_string()
                    };
                    let body = self.render_html_blocks(item_blocks, hctx, cx);
                    list = list.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w(px(20.))
                                    .flex_none()
                                    .text_right()
                                    .text_size(px(hctx.font_size))
                                    .line_height(px(hctx.line_height))
                                    .text_color(pal.text_muted)
                                    .child(marker),
                            )
                            .child(div().flex_1().min_w_0().child(body)),
                    );
                }
                hctx.max_w = prev_max;
                Some(list.into_any_element())
            }
            HtmlBlock::DefinitionList { items } => {
                if items.is_empty() {
                    return None;
                }
                let prev_max = hctx.max_w;
                let mut dl = v_flex().w_full().min_w_0().gap(px(6.));
                for (term, desc) in items {
                    if !term.is_empty() {
                        dl = dl.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.text)
                                .child(self.render_html_inlines(
                                    term,
                                    HtmlAlign::Left,
                                    hctx.font_size,
                                    hctx.line_height,
                                    hctx,
                                    cx,
                                )),
                        );
                    }
                    if !desc.is_empty() {
                        hctx.max_w = (prev_max - 22.0).max(160.0);
                        let body = self.render_html_blocks(desc, hctx, cx);
                        hctx.max_w = prev_max;
                        dl = dl.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .pl(px(16.))
                                .border_l(px(2.))
                                .border_color(pal.subtle_border)
                                .text_color(pal.text_muted)
                                .child(body),
                        );
                    }
                }
                Some(dl.into_any_element())
            }
            HtmlBlock::Table { caption, rows } => {
                if rows.is_empty() && caption.is_none() {
                    return None;
                }
                Some(self.render_html_table(caption.as_deref(), rows, hctx, cx))
            }
            HtmlBlock::Pre { code } => Some(
                div()
                    .w_full()
                    .min_w_0()
                    .rounded(px(8.))
                    .bg(pal.code_bg)
                    .border_1()
                    .border_color(pal.code_border)
                    .px(px(14.))
                    .py(px(10.))
                    .font(crate::ui::theme::mono_font())
                    .text_size(px((hctx.font_size * 0.875).max(12.0)))
                    .line_height(px((hctx.font_size * 0.875 * 1.5).round()))
                    .text_color(pal.text)
                    .child(code.clone())
                    .into_any_element(),
            ),
            HtmlBlock::Progress { value, max, label } => {
                let ratio = (value / max.max(0.001)).clamp(0.0, 1.0);
                let pct = (ratio * 100.0).round() as u32;
                let text = if label.is_empty() {
                    format!("{pct}%")
                } else {
                    format!("{label} ({pct}%)")
                };
                Some(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .max_w(px(280.))
                                .h(px(8.))
                                .rounded_full()
                                .bg(pal.muted_surface)
                                .border_1()
                                .border_color(pal.subtle_border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(ratio))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(pal.text_muted)
                                .child(text),
                        )
                        .into_any_element(),
                )
            }
            HtmlBlock::MediaLink { kind, src, title } => {
                let icon_path = match kind {
                    HtmlMediaKind::Audio => "icons/volume-2.svg",
                    HtmlMediaKind::Iframe | HtmlMediaKind::Embed => "icons/globe.svg",
                };
                let label = if title.is_empty() { src.clone() } else { title.clone() };
                let href_owned = src.clone();
                let base_dir_owned = hctx.base_dir.map(Path::to_path_buf);
                let card_id = hctx.next_id();
                Some(
                    h_flex()
                        .id(("html-media-link", card_id))
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(pal.subtle_border)
                        .bg(pal.muted_surface.opacity(0.45))
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.hover_bg.opacity(0.75)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                if ev.modifiers.control || ev.modifiers.platform {
                                    cx.stop_propagation();
                                    this.open_document_link(
                                        &href_owned,
                                        base_dir_owned.as_deref(),
                                        window,
                                        cx,
                                    );
                                }
                            }),
                        )
                        .child(
                            Icon::default()
                                .path(icon_path)
                                .size(px(15.))
                                .flex_shrink_0()
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(pal.text)
                                .child(label),
                        )
                        .into_any_element(),
                )
            }
            HtmlBlock::HorizontalRule => Some(
                div()
                    .w_full()
                    .h(px(1.))
                    .my(px(8.))
                    .bg(pal.subtle_border)
                    .into_any_element(),
            ),
        }
    }

    fn render_html_table(
        &self,
        caption: Option<&[HtmlInline]>,
        rows: &[Vec<HtmlTableCell>],
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = hctx.pal;
        let col_count = rows
            .iter()
            .map(|r| r.iter().map(|c| c.colspan.max(1)).sum::<usize>())
            .max()
            .unwrap_or(1)
            .max(1);
        let cell_max_w = (hctx.max_w / col_count as f32 - 20.0).max(80.0);
        let prev_max = hctx.max_w;
        hctx.max_w = cell_max_w;

        let mut table = v_flex()
            .w_full()
            .min_w_0()
            .rounded(px(8.))
            .border_1()
            .border_color(pal.subtle_border)
            .overflow_hidden();

        if let Some(cap) = caption {
            table = table.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(6.))
                    .bg(pal.muted_surface.opacity(0.5))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.render_html_inlines(
                        cap,
                        HtmlAlign::Center,
                        (hctx.font_size * 0.92).max(12.5),
                        hctx.line_height,
                        hctx,
                        cx,
                    )),
            );
        }

        for (r_idx, row) in rows.iter().enumerate() {
            let is_header_row = !row.is_empty() && row.iter().all(|c| c.header);
            let mut row_el = h_flex()
                .w_full()
                .min_w_0()
                .items_stretch()
                .when(r_idx > 0, |d| d.border_t_1().border_color(pal.subtle_border))
                .when(is_header_row, |d| d.bg(pal.code_header_bg));

            for (c_idx, cell) in row.iter().enumerate() {
                let cell_content = if !cell.inlines.is_empty() {
                    self.render_html_inlines(
                        &cell.inlines,
                        cell.align,
                        hctx.font_size,
                        hctx.line_height,
                        hctx,
                        cx,
                    )
                } else {
                    div().into_any_element()
                };
                let mut cell_box = div()
                    .flex_grow(cell.colspan.max(1) as f32)
                    .flex_basis(gpui_kit::relative(cell.colspan.max(1) as f32 / col_count as f32))
                    .min_w_0()
                    .px(px(10.))
                    .py(px(6.))
                    .when(c_idx > 0, |d| d.border_l_1().border_color(pal.subtle_border))
                    .when(cell.header, |d| d.font_weight(FontWeight::SEMIBOLD));
                if let Some(bg) = cell.bg_color.and_then(rgba_to_hsla) {
                    cell_box = cell_box.bg(bg);
                }
                row_el = row_el.child(cell_box.child(cell_content));
            }
            table = table.child(row_el);
        }

        hctx.max_w = prev_max;
        table.into_any_element()
    }

    fn render_html_inlines(
        &self,
        inlines: &[HtmlInline],
        align: HtmlAlign,
        font_size: f32,
        line_height: f32,
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 按 `<br>` 分行为逻辑行
        let mut lines: Vec<&[HtmlInline]> = Vec::new();
        let mut start = 0usize;
        for (i, item) in inlines.iter().enumerate() {
            if matches!(item, HtmlInline::Break) {
                lines.push(&inlines[start..i]);
                start = i + 1;
            }
        }
        if start <= inlines.len() {
            lines.push(&inlines[start..]);
        }

        if lines.len() == 1 {
            return self.render_html_inline_line(lines[0], align, font_size, line_height, hctx, cx);
        }

        let mut col = v_flex().w_full().min_w_0().gap(px(2.));
        for line in lines {
            if line.is_empty() {
                col = col.child(div().h(px((line_height * 0.5).max(8.0))));
            } else {
                col = col.child(
                    self.render_html_inline_line(line, align, font_size, line_height, hctx, cx),
                );
            }
        }
        col.into_any_element()
    }

    fn render_html_inline_line(
        &self,
        line: &[HtmlInline],
        align: HtmlAlign,
        font_size: f32,
        line_height: f32,
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_image = line.iter().any(|it| matches!(it, HtmlInline::Image { .. }));
        if !has_image {
            return self.render_html_text_line(line, align, font_size, line_height, hctx, cx);
        }

        // 含图片的行（徽章行、下载按钮行、整宽截图等）：使用自动换行弹性行并保持对齐与间距
        let mut row = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        row = match align {
            HtmlAlign::Left => row.justify_start(),
            HtmlAlign::Center => row.justify_center(),
            HtmlAlign::Right => row.justify_end(),
        };

        for item in line {
            match item {
                HtmlInline::Image { img, link } => {
                    row = row.child(self.render_html_image(img, link.as_deref(), hctx, cx));
                }
                HtmlInline::Text { text, style } => {
                    // 纯 ASCII 空格跳过（由 flex gap 处理）；`&nbsp;` 转为柔和水平间距（如按钮间分隔）
                    if text.chars().all(|c| c == ' ') {
                        continue;
                    }
                    if text.chars().all(|c| c == ' ' || c == '\u{00A0}') {
                        let nbsp_count = text.chars().filter(|&c| c == '\u{00A0}').count().min(4);
                        row = row.child(div().flex_none().w(px(nbsp_count as f32 * 5.0)));
                        continue;
                    }
                    let single = [HtmlInline::Text {
                        text: text.clone(),
                        style: style.clone(),
                    }];
                    row = row.child(
                        div().flex_none().child(self.render_html_text_line(
                            &single,
                            HtmlAlign::Left,
                            font_size,
                            line_height,
                            hctx,
                            cx,
                        )),
                    );
                }
                HtmlInline::Break => {}
            }
        }
        row.into_any_element()
    }

    fn render_html_text_line(
        &self,
        line: &[HtmlInline],
        align: HtmlAlign,
        font_size: f32,
        line_height: f32,
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = hctx.pal;
        let dark = hctx.dark;
        let mut full_text = String::new();
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut link_ranges: Vec<Range<usize>> = Vec::new();
        let mut link_hrefs: Vec<String> = Vec::new();

        for item in line {
            let HtmlInline::Text { text, style } = item else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            let start = full_text.len();
            full_text.push_str(text);
            let end = full_text.len();

            if let Some(hl) = highlight_for_html_style(style, pal, dark) {
                highlights.push((start..end, hl));
            }
            if let Some(href) = &style.link {
                link_ranges.push(start..end);
                link_hrefs.push(href.clone());
            }
        }

        let styled = if highlights.is_empty() {
            StyledText::new(SharedString::from(full_text))
        } else {
            StyledText::new(SharedString::from(full_text)).with_highlights(highlights)
        };

        let text_el: AnyElement = if link_ranges.is_empty() {
            styled.into_any_element()
        } else {
            let id_seed = hctx.next_id();
            let weak = cx.entity().downgrade();
            let base_dir_owned = hctx.base_dir.map(Path::to_path_buf);
            let click_hrefs = link_hrefs.clone();
            let tip_ranges = link_ranges.clone();
            let tip_hrefs = link_hrefs;
            InteractiveText::new(("html-inline-txt", id_seed), styled)
                .on_click(link_ranges, move |range_ix, window, cx| {
                    if !(window.modifiers().control || window.modifiers().platform) {
                        return;
                    }
                    if let Some(href) = click_hrefs.get(range_ix) {
                        let href = href.clone();
                        let base = base_dir_owned.clone();
                        let _ = weak.update(cx, |this, cx| {
                            this.open_html_href(&href, base.as_deref(), window, cx);
                        });
                    }
                })
                .tooltip(move |char_ix, window, cx| {
                    for (ix, r) in tip_ranges.iter().enumerate() {
                        if r.contains(&char_ix) {
                            let href = tip_hrefs.get(ix)?.clone();
                            return Some(
                                gpui_kit::component::tooltip::Tooltip::new(href).build(window, cx),
                            );
                        }
                    }
                    None
                })
                .into_any_element()
        };

        let mut wrap = div()
            .w_full()
            .min_w_0()
            .text_size(px(font_size))
            .line_height(px(line_height))
            .child(text_el);
        wrap = match align {
            HtmlAlign::Left => wrap.text_left(),
            HtmlAlign::Center => wrap.text_center(),
            HtmlAlign::Right => wrap.text_right(),
        };
        wrap.into_any_element()
    }

    fn render_html_image(
        &self,
        img_spec: &HtmlImg,
        link: Option<&str>,
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = hctx.pal;
        let url = img_spec.effective_src(hctx.dark).to_string();
        let lookup = image_cache::lookup_image_or_load(&url, hctx.base_dir);
        let max_w = hctx.max_w;

        let inner: AnyElement = match lookup {
            ImageLookup::Ready(cached) => {
                let (dw, dh) = compute_html_image_size(
                    img_spec,
                    cached.logical_width,
                    cached.logical_height,
                    max_w,
                );
                // 按实际显示宽度解码，GPU 一比一地画（`width="100%"` 的大图以前按最大列宽解码再缩小，细字发虚）
                image_cache::fit_display_width(&url, hctx.base_dir, dw);
                let (dw, dh) = image_cache::pixel_exact_size(&cached, dw).unwrap_or((dw, dh));
                let mut el = img(ImageSource::Render(cached.render_image.clone()))
                    .flex_none()
                    .w(px(dw))
                    .h(px(dh));
                // 大幅截图赋予温和圆角，小尺寸徽章/SVG 按钮保留原矢量轮廓
                if dw >= 220.0 && dh >= 120.0 {
                    el = el.rounded(px(6.)).overflow_hidden();
                }
                // 非微缩徽章的 HTML 图片（如 HTML 表格嵌入截图）悬停右上角提供放大查看按钮
                if dw >= 64.0 && dh >= 48.0 {
                    let zoom_id = hctx.next_id();
                    let grp: SharedString = format!("html-img-wrap-{zoom_id}").into();
                    let zoom_url = url.clone();
                    let zoom_alt = img_spec.alt.clone();
                    let zoom_tip = hctx.locale.text("image_zoom");
                    div()
                        .relative()
                        .flex_none()
                        .group(grp.clone())
                        .child(el)
                        .child(
                            div()
                                .id(("html-img-zoom", zoom_id))
                                .absolute()
                                .top(px(6.))
                                .right(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(26.))
                                .rounded(px(6.))
                                .bg(pal.card_surface.opacity(0.92))
                                .border_1()
                                .border_color(pal.border)
                                .text_color(pal.text_muted)
                                .shadow(theme::card_shadow(cx))
                                .cursor_pointer()
                                .opacity(0.0)
                                .group_hover(grp, |s| s.opacity(1.0))
                                .hover(move |s| s.bg(pal.card_surface).text_color(pal.text))
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(zoom_tip)
                                        .build(window, cx)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_image_lightbox(
                                            zoom_url.clone(),
                                            zoom_alt.clone(),
                                            window,
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    Icon::default()
                                        .path("icons/maximize-2.svg")
                                        .size(px(13.)),
                                ),
                        )
                        .into_any_element()
                } else {
                    el.into_any_element()
                }
            }
            ImageLookup::Loading => {
                let (pw, ph) = placeholder_size_for_img(img_spec, max_w);
                let id_seed = hctx.next_id();
                let spec = plugins_md::ImagePlaceholderSpec {
                    width: pw,
                    height: ph,
                    compact: ph < 56.0 || pw < 104.0,
                    id_seed,
                    alt: img_spec.alt.clone(),
                };
                plugins_md::render_image_placeholder(true, &spec, cx)
            }
            ImageLookup::Failed => {
                let (pw, ph) = placeholder_size_for_img(img_spec, max_w);
                let id_seed = hctx.next_id();
                let alt = if !img_spec.alt.is_empty() {
                    img_spec.alt.clone()
                } else {
                    url.rsplit('/').next().unwrap_or(&url).to_string()
                };
                let spec = plugins_md::ImagePlaceholderSpec {
                    width: pw.max(128.0).min(max_w),
                    height: ph.max(26.0),
                    compact: ph < 56.0 || pw < 104.0,
                    id_seed,
                    alt,
                };
                plugins_md::render_image_placeholder(false, &spec, cx)
            }
        };

        let Some(href) = link else {
            return inner;
        };
        let href_owned = href.to_string();
        let href_tip = href_owned.clone();
        let base_dir_owned = hctx.base_dir.map(Path::to_path_buf);
        let id_seed = hctx.next_id();

        div()
            .id(("html-img-link", id_seed))
            .flex_none()
            .cursor_pointer()
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(href_tip.clone()).build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    if ev.modifiers.control || ev.modifiers.platform {
                        cx.stop_propagation();
                        this.open_html_href(&href_owned, base_dir_owned.as_deref(), window, cx);
                    }
                }),
            )
            .child(inner)
            .into_any_element()
    }

    /// 统一响应文档内链接点击（Markdown `Ctrl+点击`、浮动链接条「打开」按钮、HTML 块 `<a href>`）：
    /// - `#标题` 锚点：在当前文档 Markdown 标题与 HTML `<h1..h6>` 间平滑跳转；
    /// - `http://` / `https://` / `mailto:`：使用系统浏览器/邮件客户端打开；
    /// - 相对路径 / `file://` 本地文件：优先相对当前文档目录解析（回退工作区根目录），
    ///   Markdown 文档直接在 Plume 新标签页打开，目录在资源管理器打开，其余本地文件交由 Windows 默认关联程序打开。
    pub(in crate::workspace) fn open_document_link(
        &mut self,
        href: &str,
        base_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = href.trim();
        if trimmed.is_empty() {
            return;
        }
        // 1. 文内标题锚点 `#功能` / `#performance`
        if let Some(anchor) = trimmed.strip_prefix('#') {
            let decoded = percent_decode_utf8(anchor);
            if let Some(target_idx) = self
                .find_heading_index_by_anchor(&decoded)
                .or_else(|| self.find_heading_index_by_anchor(anchor))
            {
                let target = LeafAddr::Block(target_idx);
                self.place_caret(target, Caret::new(0), false);
                window.focus(&self.focus_handle, cx);
                self.smooth_scroll_to_leaf(target, window, cx);
                cx.notify();
            }
            return;
        }

        // 2. 外部网页或邮件协议链接
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            cx.open_url(trimmed);
            return;
        }

        // 3. 本地相对路径或 `file://` 路径
        let doc_dir = self
            .doc
            .file_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let effective_base = base_dir.or(doc_dir.as_deref());
        let resolved = resolve_local_link_path(
            trimmed,
            effective_base,
            self.folder_root.as_deref(),
        );
        let Some((candidate, fragment)) = resolved else {
            let path_label = trimmed.split_once('#').map_or(trimmed, |(p, _)| p);
            let msg = Self::locale(cx).format("link_target_not_found", "path", &path_label);
            window.push_notification(Notification::warning(msg), cx);
            return;
        };

        if candidate.is_dir() {
            platform::open_folder_in_explorer(&candidate);
            return;
        }

        let ext = candidate
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let is_markdown = matches!(
            ext.as_deref(),
            Some("md" | "markdown" | "mdown" | "mkd")
        );
        if is_markdown {
            // 若指向的就是当前文件且带 `#anchor`，直接文内跳转
            if let Some(frag) = fragment.as_deref()
                && self
                    .doc
                    .file_path
                    .as_deref()
                    .is_some_and(|cur| sidebar::same_path(cur, &candidate))
            {
                self.open_document_link(&format!("#{frag}"), effective_base, window, cx);
                return;
            }
            self.open_file_from_path(candidate, window, cx);
        } else {
            #[cfg(windows)]
            if platform::is_dangerous_local_target(&candidate) {
                // 可执行/脚本/快捷方式或 UNC 网络共享绝不直接 ShellExecute 运行；本地文件仅在资源管理器定位，UNC 直接提示拦截
                let is_unc = candidate.to_string_lossy().starts_with(r"\\");
                if !is_unc {
                    platform::reveal_in_explorer(&candidate);
                }
                let name = candidate
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| candidate.to_string_lossy().into_owned());
                window.push_notification(
                    Notification::warning(Self::locale(cx).format("error_notice", "error", &name)),
                    cx,
                );
                return;
            }
            if !platform::open_local_path(&candidate) {
                platform::reveal_in_explorer(&candidate);
            }
        }
    }

    pub(super) fn open_html_href(
        &mut self,
        href: &str,
        base_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_document_link(href, base_dir, window, cx);
    }

    fn find_heading_index_by_anchor(&self, raw_anchor: &str) -> Option<usize> {
        let target = slugify_heading_anchor(raw_anchor);
        if target.is_empty() {
            return None;
        }
        for (idx, block) in self.doc.blocks.iter().enumerate() {
            match block {
                RichBlock::Heading { content, .. } => {
                    let plain = content.plain_text();
                    if plain.trim().eq_ignore_ascii_case(raw_anchor.trim())
                        || slugify_heading_anchor(&plain) == target
                    {
                        return Some(idx);
                    }
                }
                RichBlock::HtmlBlock { html, .. } => {
                    let parsed = html_ast::parse_html_block(html);
                    if html_blocks_contain_heading_anchor(&parsed, raw_anchor, &target) {
                        return Some(idx);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

fn html_blocks_contain_heading_anchor(
    blocks: &[HtmlBlock],
    raw_anchor: &str,
    target_slug: &str,
) -> bool {
    for b in blocks {
        match b {
            HtmlBlock::Heading { inlines, .. } => {
                let mut plain = String::new();
                for it in inlines {
                    if let HtmlInline::Text { text, .. } = it {
                        plain.push_str(text);
                    }
                }
                if plain.trim().eq_ignore_ascii_case(raw_anchor.trim())
                    || slugify_heading_anchor(&plain) == target_slug
                {
                    return true;
                }
            }
            HtmlBlock::Container { children, .. }
            | HtmlBlock::Blockquote { children }
            | HtmlBlock::Details { children, .. }
                if html_blocks_contain_heading_anchor(children, raw_anchor, target_slug) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// 将相对路径或 `file://` URL 解析为磁盘上实际存在的规范路径与可选 `#fragment`。
fn resolve_local_link_path(
    raw_href: &str,
    base_dir: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<(PathBuf, Option<String>)> {
    let (before_hash, fragment) = match raw_href.split_once('#') {
        Some((p, f)) => (p, (!f.is_empty()).then(|| percent_decode_utf8(f))),
        None => (raw_href, None),
    };
    let before_query = before_hash.split_once('?').map_or(before_hash, |(p, _)| p);
    let stripped = if let Some(rest) = before_query
        .strip_prefix("file:///")
        .or_else(|| before_query.strip_prefix("FILE:///"))
    {
        rest
    } else if let Some(rest) = before_query
        .strip_prefix("file://")
        .or_else(|| before_query.strip_prefix("FILE://"))
    {
        rest
    } else {
        before_query
    };
    if stripped.is_empty() {
        return None;
    }

    let decoded = percent_decode_utf8(stripped);
    let mut raw_variants: Vec<&str> = vec![decoded.as_str()];
    if stripped != decoded.as_str() {
        raw_variants.push(stripped);
    }

    for variant in raw_variants {
        let normalized = variant.replace('/', "\\");
        let p = Path::new(&normalized);
        if p.is_absolute() && p.exists() {
            return Some((clean_resolved_path(p), fragment));
        }
        if let Some(dir) = base_dir {
            let cand = dir.join(p);
            if cand.exists() {
                return Some((clean_resolved_path(&cand), fragment));
            }
        }
        if let Some(root) = workspace_root {
            let cand = root.join(p);
            if cand.exists() {
                return Some((clean_resolved_path(&cand), fragment));
            }
        }
    }
    None
}

fn clean_resolved_path(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canon) => {
            let s = canon.to_string_lossy();
            if let Some(rest) = s
                .strip_prefix(r"\\?\UNC\")
                .or_else(|| s.strip_prefix(r"\\?\unc\"))
            {
                PathBuf::from(format!(r"\\{rest}"))
            } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
                PathBuf::from(stripped)
            } else {
                canon
            }
        }
        Err(_) => path.to_path_buf(),
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn slugify_heading_anchor(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.trim().chars() {
        if ch.is_whitespace() || ch == '-' {
            out.push('-');
        } else if ch.is_alphanumeric() || ch == '_' || !ch.is_ascii() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn rgba_to_hsla(c: [u8; 4]) -> Option<Hsla> {
    if c[3] == 0 {
        return None;
    }
    let hex = ((c[0] as u32) << 24) | ((c[1] as u32) << 16) | ((c[2] as u32) << 8) | (c[3] as u32);
    Some(rgba(hex).into())
}

fn highlight_for_html_style(
    style: &HtmlTextStyle,
    pal: Palette,
    dark: bool,
) -> Option<HighlightStyle> {
    let has_any = style.bold
        || style.italic
        || style.underline
        || style.strike
        || style.code
        || style.kbd
        || style.mark
        || style.color.is_some()
        || style.bg_color.is_some()
        || style.abbr_title.is_some()
        || style.link.is_some();
    if !has_any {
        return None;
    }

    let mut hl = HighlightStyle::default();
    if style.bold {
        hl.font_weight = Some(FontWeight::BOLD);
    }
    if style.italic {
        hl.font_style = Some(FontStyle::Italic);
    }
    if style.link.is_some() {
        hl.color = style.color.and_then(rgba_to_hsla).or(Some(pal.accent));
        hl.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(hl.color.unwrap_or(pal.accent).opacity(0.65)),
            wavy: false,
        });
    } else {
        if let Some(fg) = style.color.and_then(rgba_to_hsla) {
            hl.color = Some(fg);
        }
        if style.underline || style.abbr_title.is_some() {
            hl.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(hl.color.unwrap_or(pal.text).opacity(0.75)),
                wavy: style.abbr_title.is_some(),
            });
        }
    }
    if style.strike {
        hl.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(hl.color.unwrap_or(pal.text_muted)),
        });
    }
    if style.code || style.kbd {
        hl.background_color = Some(if dark {
            rgba(0xffffff1a).into()
        } else {
            rgb(0xeff1f3).into()
        });
    }
    if style.mark {
        hl.background_color = Some(if dark {
            rgba(0xfacc1538).into()
        } else {
            rgba(0xfef08acc).into()
        });
    }
    if let Some(bg) = style.bg_color.and_then(rgba_to_hsla) {
        hl.background_color = Some(bg);
    }
    Some(hl)
}

fn resolve_width_dim(dim: HtmlDim, max_w: f32) -> f32 {
    match dim {
        HtmlDim::Px(v) => v,
        HtmlDim::Percent(p) => max_w * (p / 100.0),
    }
    .max(1.0)
}

fn resolve_height_dim(dim: HtmlDim, natural_h: f32) -> f32 {
    match dim {
        HtmlDim::Px(v) => v,
        HtmlDim::Percent(p) => natural_h * (p / 100.0),
    }
    .max(1.0)
}

/// 根据 HTML `width`/`height` 属性、图片逻辑宽高和内容列最大宽度计算最终等比显示尺寸。
fn compute_html_image_size(
    spec: &HtmlImg,
    natural_w: f32,
    natural_h: f32,
    max_w: f32,
) -> (f32, f32) {
    let nw = natural_w.max(1.0);
    let nh = natural_h.max(1.0);
    let aspect = nw / nh;

    let (mut w, mut h) = match (spec.width, spec.height) {
        (Some(wd), Some(hd)) => (resolve_width_dim(wd, max_w), resolve_height_dim(hd, nh)),
        (Some(wd), None) => {
            let w = resolve_width_dim(wd, max_w);
            (w, (w / aspect).max(1.0))
        }
        (None, Some(hd)) => {
            let h = resolve_height_dim(hd, nh);
            ((h * aspect).max(1.0), h)
        }
        (None, None) => (nw, nh),
    };

    if w > max_w {
        let scale = max_w / w;
        w = max_w;
        h = (h * scale).max(1.0);
    }
    (w.round().max(1.0), h.round().max(1.0))
}

fn placeholder_size_for_img(spec: &HtmlImg, max_w: f32) -> (f32, f32) {
    match (spec.width, spec.height) {
        (Some(wd), Some(hd)) => {
            let w = resolve_width_dim(wd, max_w).min(max_w);
            let h = resolve_height_dim(hd, 160.0).min(360.0);
            (w.max(48.0), h.max(22.0))
        }
        (Some(HtmlDim::Percent(p)), None) if p >= 50.0 => {
            let w = (max_w * (p / 100.0)).min(max_w);
            (w, (w * 0.42).clamp(100.0, 260.0))
        }
        (Some(wd), None) => {
            let w = resolve_width_dim(wd, max_w).min(max_w);
            (w.max(64.0), (w * 0.55).clamp(24.0, 200.0))
        }
        (None, Some(hd)) => {
            let h = resolve_height_dim(hd, 40.0).clamp(22.0, 200.0);
            ((h * 2.8).min(max_w), h)
        }
        (None, None) => (116.0f32.min(max_w), 24.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_html_image_size_respects_svg_badges_buttons_and_percent_widths() {
        let badge = HtmlImg {
            src: "https://img.shields.io/badge/a-b-blue".into(),
            alt: String::new(),
            width: None,
            height: None,
            dark_src: None,
            light_src: None,
        };
        // shields.io 2× 光栅化后逻辑尺寸仍为 92×20，不放大也不裁切
        assert_eq!(compute_html_image_size(&badge, 92.0, 20.0, 704.0), (92.0, 20.0));

        let dl_btn = HtmlImg {
            src: "docs/images/download-macos.svg".into(),
            alt: "macOS".into(),
            width: None,
            height: Some(HtmlDim::Px(56.0)),
            dark_src: None,
            light_src: None,
        };
        assert_eq!(compute_html_image_size(&dl_btn, 360.0, 112.0, 704.0), (180.0, 56.0));

        let hero = HtmlImg {
            src: "docs/images/readme-home.webp".into(),
            alt: String::new(),
            width: Some(HtmlDim::Percent(100.0)),
            height: None,
            dark_src: None,
            light_src: None,
        };
        assert_eq!(compute_html_image_size(&hero, 1600.0, 800.0, 704.0), (704.0, 352.0));
    }

    #[test]
    fn resolve_local_link_path_handles_relative_workspace_encoded_and_fragments() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let docs_dir = root.join("docs");

        // 1. 同目录相对链接 + 锚点
        let (p1, f1) = resolve_local_link_path("README.zh-CN.md#性能", Some(root), Some(root))
            .expect("resolve README.zh-CN.md");
        assert!(p1.ends_with("README.zh-CN.md"));
        assert_eq!(f1.as_deref(), Some("性能"));

        // 2. 子目录相对链接（带 `./` 前缀）与上级目录回退到工作区根目录
        let (p2, f2) = resolve_local_link_path("./docs/HOT_UPDATE_DESIGN.md", Some(root), None)
            .expect("resolve ./docs/HOT_UPDATE_DESIGN.md");
        assert!(p2.ends_with("HOT_UPDATE_DESIGN.md"));
        assert!(f2.is_none());

        let (p3, _) = resolve_local_link_path("THIRD_PARTY_NOTICES.txt", Some(&docs_dir), Some(root))
            .expect("fallback to workspace root");
        assert!(p3.ends_with("THIRD_PARTY_NOTICES.txt"));

        // 3. UTF-8 百分号解码（含空格与中文）
        assert_eq!(percent_decode_utf8("docs/my%20note.md"), "docs/my note.md");
        assert_eq!(percent_decode_utf8("%E6%80%A7%E8%83%BD"), "性能");

        // 4. 不存在的路径返回 None
        assert!(resolve_local_link_path("does-not-exist-xyz.md", Some(root), Some(root)).is_none());
    }
}
