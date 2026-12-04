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

use super::super::*;
use crate::markdown::html_ast::{
    self, HtmlAlign, HtmlBlock, HtmlDim, HtmlImg, HtmlInline, HtmlTableCell, HtmlTextStyle,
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
                .child(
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
                )
                .into_any_element();
        }

        rendered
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
                let fs = if all_small {
                    (hctx.font_size * 0.86).max(12.0)
                } else {
                    hctx.font_size
                };
                let lh = if all_small {
                    (fs * 1.55).round()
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
            HtmlBlock::Container { children, .. } => {
                if children.is_empty() {
                    return None;
                }
                Some(self.render_html_blocks(children, hctx, cx))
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
                                        this.measured.borrow_mut().blocks.remove(&block_id);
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
                        .when_some(body_el, |d, body| d.child(body))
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
            HtmlBlock::Table { rows } => {
                if rows.is_empty() {
                    return None;
                }
                Some(self.render_html_table(rows, hctx, cx))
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
        rows: &[Vec<HtmlTableCell>],
        hctx: &mut HtmlRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = hctx.pal;
        let col_count = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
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

        for (r_idx, row) in rows.iter().enumerate() {
            let is_header_row = row.iter().all(|c| c.header);
            let mut row_el = h_flex()
                .w_full()
                .min_w_0()
                .items_stretch()
                .when(r_idx > 0, |d| d.border_t_1().border_color(pal.subtle_border))
                .when(is_header_row, |d| d.bg(pal.code_header_bg));

            for c_idx in 0..col_count {
                let cell = row.get(c_idx);
                let cell_content = match cell {
                    Some(c) if !c.inlines.is_empty() => self.render_html_inlines(
                        &c.inlines,
                        c.align,
                        hctx.font_size,
                        hctx.line_height,
                        hctx,
                        cx,
                    ),
                    _ => div().into_any_element(),
                };
                row_el = row_el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(6.))
                        .when(c_idx > 0, |d| d.border_l_1().border_color(pal.subtle_border))
                        .when(cell.is_some_and(|c| c.header), |d| d.font_weight(FontWeight::SEMIBOLD))
                        .child(cell_content),
                );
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
                let mut el = img(ImageSource::Render(cached.render_image.clone()))
                    .flex_none()
                    .w(px(dw))
                    .h(px(dh));
                // 大幅截图赋予温和圆角，小尺寸徽章/SVG 按钮保留原矢量轮廓
                if dw >= 220.0 && dh >= 120.0 {
                    el = el.rounded(px(6.)).overflow_hidden();
                }
                el.into_any_element()
            }
            ImageLookup::Loading => {
                let (pw, ph) = placeholder_size_for_img(img_spec, max_w);
                h_flex()
                    .flex_none()
                    .w(px(pw))
                    .h(px(ph))
                    .items_center()
                    .justify_center()
                    .px(px(8.))
                    .rounded(px(6.))
                    .bg(pal.muted_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .text_size(px(11.5))
                    .text_color(pal.text_dimmed)
                    .overflow_hidden()
                    .child(if img_spec.alt.is_empty() {
                        hctx.locale.text("html_image_loading").to_string()
                    } else {
                        img_spec.alt.clone()
                    })
                    .into_any_element()
            }
            ImageLookup::Failed => {
                let label = if !img_spec.alt.is_empty() {
                    img_spec.alt.clone()
                } else {
                    url.rsplit('/').next().unwrap_or(&url).to_string()
                };
                h_flex()
                    .flex_none()
                    .max_w(px(max_w))
                    .h(px(28.))
                    .px(px(10.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(6.))
                    .bg(pal.muted_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(
                        Icon::default()
                            .path("icons/image.svg")
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(pal.text_dimmed),
                    )
                    .child(div().truncate().child(label))
                    .into_any_element()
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

    /// 响应 HTML 块内 `Ctrl+点击` 链接：支持文内 `#标题` 锚点、外部 URL 以及工作区相对路径文件。
    pub(super) fn open_html_href(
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
        // 1. 文内标题锚点 `#功能`
        if let Some(anchor) = trimmed.strip_prefix('#') {
            if let Some(target_idx) = self.find_heading_index_by_anchor(anchor) {
                let target = LeafAddr::Block(target_idx);
                self.place_caret(target, Caret::new(0), false);
                window.focus(&self.focus_handle, cx);
                self.smooth_scroll_to_leaf(target, window, cx);
                cx.notify();
            }
            return;
        }

        // 2. 外部网页或协议链接
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            cx.open_url(trimmed);
            return;
        }

        // 3. 相对本地文档路径（例如 `README.md`、`docs/readme/README.zh-TW.md`、`LICENSE`）
        let path_part = trimmed.split_once('#').map_or(trimmed, |(p, _)| p);
        let path_part = path_part.split_once('?').map_or(path_part, |(p, _)| p);
        let candidate = if let Some(dir) = base_dir {
            dir.join(path_part)
        } else {
            PathBuf::from(path_part)
        };
        if candidate.is_file() {
            let ext = candidate
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            let is_doc = matches!(
                ext.as_deref(),
                Some("md" | "markdown" | "mdown" | "mkd" | "txt") | None
            );
            if is_doc {
                self.open_file_from_path(candidate, window, cx);
            } else {
                platform::reveal_in_explorer(&candidate);
            }
        }
    }

    fn find_heading_index_by_anchor(&self, raw_anchor: &str) -> Option<usize> {
        let target = slugify_heading_anchor(raw_anchor);
        if target.is_empty() {
            return None;
        }
        for (idx, block) in self.doc.blocks.iter().enumerate() {
            let RichBlock::Heading { content, .. } = block else {
                continue;
            };
            let plain = content.plain_text();
            if plain.trim().eq_ignore_ascii_case(raw_anchor.trim())
                || slugify_heading_anchor(&plain) == target
            {
                return Some(idx);
            }
        }
        None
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
        hl.color = Some(pal.accent);
        hl.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(pal.accent.opacity(0.65)),
            wavy: false,
        });
    } else if style.underline {
        hl.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(pal.text.opacity(0.75)),
            wavy: false,
        });
    }
    if style.strike {
        hl.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(pal.text_muted),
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
}
