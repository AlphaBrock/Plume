//! 所见即所得富文本主画布（虚拟化排版主循环、选区装饰、高度测量、滚动容器）与底部状态栏。

mod block_chrome;
mod block_controls;
mod html_card;
mod media_cards;
pub(super) mod whiteboard_card;

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui_kit::{
    AnimationExt as _, AnyElement, Context, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, StatefulInteractiveElement,
    Styled, Window, deferred, div, point, px, rgba, transparent_black,
};
use gpui_kit::base::text::editor_host::{Caret, FlowPosition, RenderContext};
use gpui_kit::component::{ElementExt, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::prelude::*;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, RichText};
use crate::markdown::style as plugins_md;
use crate::media::{image_cache, mermaid_engine};
use crate::Shell;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::ui::wysiwyg::WysiwygSurface;
use crate::workspace::chrome::menu;
use crate::workspace::{MarkdownWorkspace, ops};
use crate::workspace::present::SlideFrame;
use crate::workspace::types::{
    DetailsSpan, MeasureCache, MeasureKey, Measured, PlanKey, PlanMemo, ResizeAnchor,
    RULE_ROW_HEIGHT, ViewportAnchor, block_has_async_content, estimate_block_height, flow_margins, quote_edges,
    virtualization_disabled,
};

/// 画出来的块：(块下标, 块 ID, 量高度用的状态, 上外边距, 下外边距, 拖动让位的偏移)；占位为 None
type MeasureMeta = Option<(usize, u64, MeasureKey, f32, f32, f32)>;

impl MarkdownWorkspace {
    /// 画所见即所得文档。`slide` 不为空时画的是放映页（见 `workspace::present`）：只画本页的块，
    /// 不画光标、选区、块手柄和各种浮层，按放映画布排版，用放映自己的滚动句柄和测量缓存。
    pub(super) fn render_wysiwyg_document(
        &self,
        pal: Palette,
        slide: Option<&SlideFrame>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let presenting = slide.is_some();
        let locale = Self::locale(cx);
        let dark = cx.global::<Shell>().dark;
        let base_dir = self.asset_base_dir();
        let base_dir_for_video = base_dir.clone();
        let base_dir_for_html = base_dir.clone();
        let base_dir_for_links = base_dir.clone();
        let ws_for_links = cx.entity().downgrade();
        // AI 改过、还没审阅的块：左侧色条加淡底色
        let review_marks = if presenting { std::collections::HashSet::new() } else { self.agent_review_block_set() };
        // 审阅时的前后对比：旧版本和整块删掉的内容画成划掉的灰字，新加的字淡淡高亮
        let diff_view = if presenting { None } else { self.agent_diff_view() };
        self.video_viewport_bounds.borrow_mut().clear();
        // 放映时没有光标块：取一个越界下标，所有「光标在这一块」的判断都不成立
        let cur_block = if presenting { self.doc.blocks.len() } else { self.current_block_index() };
        let zoom = slide.map_or_else(|| self.zoom.factor(), |s| s.zoom);
        let base_font = self.base_font_size();
        let font_size = base_font * zoom;
        let line_height = plugins_md::body_line_height(base_font) * zoom;
        let col_max_w_f32 = match slide {
            Some(s) => s.canvas_w,
            None => ops::scroll::proportional_col_max_width(self.prefs.page_width, zoom),
        };
        // 正文列左右内边距：编辑时左 14、右 56；放映时左右各留页边距（左边还要扣掉 46px 的块手柄区）
        let (col_pl, col_pr) = match slide {
            Some(s) => ((s.margin_x - 46.0).max(0.0), s.margin_x),
            None => (14.0, 56.0),
        };
        // 正文列里不放正文的总宽：左右内边距 + 块手柄区
        let chrome_w = col_pl + 46.0 + col_pr;
        let measured_rc = slide.map_or_else(|| self.view_cache.measured.clone(), |s| s.measured.clone());

        let base_rcx = RenderContext::from_app(cx);
        let mut wysiwyg_style =
            plugins_md::wysiwyg_base_text_view_style(base_rcx.style().clone(), font_size, dark);
        // 代码字号默认取主题的固定等宽字号；放映页放大很多，代码要跟着正文一起放大
        if presenting {
            let mut code_block = wysiwyg_style.code_block().clone();
            code_block.text.font_size = Some(px((font_size * 0.875).round()).into());
            wysiwyg_style = wysiwyg_style.with_code_block(code_block);
        }
        let rcx = base_rcx
            .with_style(wysiwyg_style)
            .with_code_block_highlighter(move |block| {
                block
                    .lang()
                    .map(|lang| {
                        crate::markdown::highlight::highlight_styles(
                            lang.as_ref(),
                            block.code().as_ref(),
                            dark,
                        )
                    })
                    .unwrap_or_default()
            })
            .with_markdown_extensions(plugins_md::markdown_extensions())
            .with_image_source(move |uri| {
                plugins_md::resolve_image_source(
                    uri,
                    base_dir.as_deref(),
                    dark,
                    locale == Locale::Chinese,
                )
            })
            .with_body_font_size(px(font_size))
            // Ctrl+点击打开链接（外部网址、工作区相对路径文件、文内 `#标题` 锚点）；普通点击原地落标编辑
            .on_link_click(move |url, event, window, cx| {
                if event.modifiers().control || event.modifiers().platform {
                    let href = url.to_string();
                    let base = base_dir_for_links.clone();
                    let _ = ws_for_links.update(cx, |this, cx| {
                        this.open_document_link(&href, base.as_deref(), window, cx);
                    });
                }
            });

        // 检测当前光标是否位于超链接内（渲染无侵入浮动链接操作条）
        let active_link_info = self.cursor_leaf.filter(|_| !presenting).and_then(|addr| {
            let rt = self.doc.leaf_rich_text(addr)?;
            let (range, _text, url) = rt.link_at(self.cursor_head.index)?;
            Some((addr.block_index(), addr, range, url))
        });

        // ---- 虚拟化：只画视口上下各一屏以内的块，其余换成量好高度的占位 ----
        // 文本块首次或状态变化时会实测一次；含图片/Mermaid/公式的异步块仅在进入虚拟窗口后才渲染与加载，
        // 避免单张图就绪触发全局 epoch 递增时把整篇文档离屏图片全部唤醒重排。
        image_cache::begin_render_frame();
        // 光栅图按正文列最大宽 × 屏幕缩放解码，放大时图片依然锐利清晰
        image_cache::set_display_column(col_max_w_f32, window.scale_factor());
        image_cache::set_dark_mode(dark);
        mermaid_engine::drain_svg_raster_queue(cx);
        let total = self.doc.blocks.len();
        // 识别跨块 `<details><summary>...</summary> ... </details>` 折叠组（不改底层 RichDoc，100% 无损往返）
        let block_index = self.doc_block_index();
        let mut details_roles = details_roles_from_spans(
            &self.doc,
            &block_index.details_spans,
            &self.html_details_open,
            cur_block,
            self.editing_html_id,
        );
        // 放映时本页以外的块和本页里不上屏的块都按隐藏处理
        if let Some(s) = slide {
            for (role, &hide) in details_roles.iter_mut().zip(&s.mask) {
                if hide {
                    *role = DetailsBlockRole::Hidden;
                }
            }
        }
        let hidden_blocks: Vec<bool> = details_roles
            .iter()
            .map(|r| matches!(r, DetailsBlockRole::Hidden))
            .collect();
        let viewport = self.scroll_handle.bounds();
        let (view_w, view_h) = match slide {
            Some(s) => (s.canvas_w, s.canvas_h),
            None => (f32::from(viewport.size.width), f32::from(viewport.size.height)),
        };
        // 正文块实际可用宽度：图片按它解码，视口比最大列宽窄时不会多解用不到的像素
        image_cache::set_content_width(
            (if view_w > 1.0 { view_w.min(col_max_w_f32) } else { col_max_w_f32 }) - chrome_w,
        );
        let effective_view_h = if view_h > 1.0 {
            view_h
        } else {
            f32::from(window.viewport_size().height).max(600.0)
        };
        let scroll_top = if presenting { 0.0 } else { -f32::from(self.scroll_handle.offset().y) };
        // 放映页的块不多，全部画出来（也就全部实测），不做虚拟化
        let virtual_on = !presenting && effective_view_h > 1.0 && !virtualization_disabled();
        let epoch = image_cache::refresh_epoch();
        let active_link_block = active_link_info.as_ref().map(|(bi, ..)| *bi);
        let anchor_block = self.anchor_leaf.filter(|_| !presenting).map(LeafAddr::block_index);
        let selected_image_block = self
            .selected_image
            .filter(|_| !presenting)
            .map(|(addr, _)| addr.block_index());
        let block_state = |idx: usize, id: u64| -> [bool; 8] {
            let is_html = matches!(self.doc.blocks.get(idx), Some(RichBlock::HtmlBlock { .. }));
            [
                if is_html {
                    cur_block == idx && self.editing_html_id == Some(id)
                } else {
                    cur_block == idx
                },
                self.editing_mermaid_id == Some(id),
                self.editing_code_lang_id == Some(id),
                self.playing_video_id == Some(id) || self.editing_video_id == Some(id),
                selected_image_block == Some(idx),
                self.collapsed_code_blocks.contains(&id),
                active_link_block == Some(idx),
                self.prefs.show_block_markdown_source && cur_block == idx,
            ]
        };
        let effective_col_w = if view_w > 1.0 {
            view_w.min(col_max_w_f32).round() as u32
        } else {
            0
        };
        let scale_bits = window.scale_factor().to_bits();
        let env = (
            effective_col_w,
            font_size.to_bits(),
            self.prefs.page_width as u8,
            scale_bits,
        );
        let layout_key = (
            effective_col_w,
            view_h.round() as u32,
            font_size.to_bits(),
            self.prefs.page_width as u8,
            scale_bits,
        );
        let chrome_animating = self.sidebar_tween.is_moving()
            || self.shortcuts_tween.is_moving()
            || self.format_bar_tween.is_moving();
        let editor_animating = chrome_animating
            || self.scroll_anim_target.is_some()
            || self.flow_shift_anim.is_some()
            || self.page_width_anim.is_some()
            || self.focus_dim_spring.is_moving()
            || self.focus_spot.is_some()
            || self.block_motion_animating();

        // 检测窗口放大/最大化/还原/拖拽缩窄/界面缩放/宽版切换：锁住变更前的编辑或阅读锚点，
        // 避免缩放后排版换行变化或缓存失效把正在编辑的位置推到底部或视野之外。
        // 仅在有效正文列宽/高度/字号/缩放真正变化且非面板缓动期间触发，避免侧栏开合引起无效重绘闪烁。
        if !presenting
            && !chrome_animating
            && view_w > 10.0
            && view_h > 10.0
            && self.scroll_anim_target.is_none()
            && self.pending_scroll_leaf.is_none()
        {
            let mut saved_anchor = self.viewport_anchor.borrow_mut();
            if let Some(prev) = saved_anchor.as_mut()
                && prev.layout_key != layout_key && prev.doc_rev == self.doc.revision
            {
                let mut pending = self.pending_resize_anchor.borrow_mut();
                match pending.as_mut() {
                    Some(existing) => {
                        // 连续拖拽改窗宽期间沿用最初起点锚点，避免逐帧累积漂移
                        existing.remaining_frames = 4;
                    }
                    None => {
                        *pending = Some(ResizeAnchor {
                            anchor: *prev,
                            remaining_frames: 4,
                        });
                    }
                }
                prev.layout_key = layout_key;
            }
        }
        let resize_anchor_block = self
            .pending_resize_anchor
            .borrow()
            .filter(|_| !presenting)
            .map(|ra| ra.anchor.block_idx.min(total.saturating_sub(1)));
        let pinned_blocks = [
            Some(cur_block),
            cur_block.checked_sub(1),
            Some(cur_block + 1),
            anchor_block,
            selected_image_block,
            resize_anchor_block,
            resize_anchor_block.and_then(|i| i.checked_sub(1)),
            resize_anchor_block.map(|i| i + 1),
        ];
        let (mut render_flags, tops, unmeasured_left) = {
            let mut cache = measured_rc.borrow_mut();
            let mut virtual_scroll_top = scroll_top;
            if !presenting
                && let Some(ra) = *self.pending_resize_anchor.borrow()
            {
                let target_idx = ra.anchor.block_idx.min(total.saturating_sub(1));
                let prev_tops = self.view_cache.block_tops.borrow();
                if let Some(&est_top) = prev_tops.get(target_idx) {
                    let desired = desired_resize_offset(
                        ra.anchor.offset_from_top,
                        ra.anchor.rel_y,
                        effective_view_h,
                    );
                    let target_scroll = (est_top - desired).max(0.0);
                    if (target_scroll - scroll_top).abs() > effective_view_h * 0.45 {
                        virtual_scroll_top = target_scroll;
                    }
                }
            }
            let first_measure_budget = if editor_animating {
                0
            } else if self.memory.is_scrolling_recently(std::time::Instant::now()) {
                4
            } else {
                FIRST_MEASURE_PER_FRAME
            };
            plan_virtual_blocks(
                &self.doc,
                &mut cache,
                env,
                virtual_scroll_top,
                effective_view_h,
                virtual_on,
                line_height,
                &pinned_blocks,
                &hidden_blocks,
                first_measure_budget,
            )
        };
        // 还有从没测过的文本块：下一帧接着分批量，直到全篇都换成实测高度
        if unmeasured_left {
            window.request_animation_frame();
        }
        let current_env_gen = measured_rc.borrow().env_gen;
        // 各块位置给跳转和大纲跟随用，放映页的不算
        if !presenting {
            self.view_cache.block_tops.borrow_mut().clone_from(&tops);
        }
        // 拖着的块会滑到落点那里当空位，哪怕原位置已经滚出视口也要画（被 `<details>` 折叠隐藏的块除外）
        let drag_span = if presenting { None } else { self.block_drag_span() };
        for i in drag_span.clone().into_iter().flatten() {
            if !hidden_blocks.get(i).copied().unwrap_or(false)
                && let Some(flag) = render_flags.get_mut(i)
            {
                *flag = true;
            }
        }
        if !presenting {
            self.tick_block_motion(window);
        }
        if !presenting && self.reveal_after_render.take() {
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    if this.ensure_caret_visible(cx) {
                        cx.notify();
                    }
                });
            });
        }

        // 一次性注入可见块的行内 HTML 前景色（`<font color="...">` / `<span style="color:...">` / 长 `<sub>` 说明）与光标处露出的语法符号灰显
        let mut rcx = rcx;
        for (key, ranges) in self
            .doc
            .visible_foreground_ranges(&render_flags, pal.text_dimmed, pal.text_muted)
        {
            rcx = rcx.with_foreground_ranges(key, ranges);
        }

        let host_blocks = self.doc.build_editor_host_blocks_for_render(
            &render_flags,
            base_dir_for_html.as_deref(),
            zoom,
        );
        let numbering = self.doc_display_numbers();
        // 列表标记列的基础宽度，也是每层缩进的宽度（随等比缩放倍率同步放大/缩小）
        let marker_col = (base_font * 1.6).round() * zoom;
        let is_blank_doc = self.doc.blocks.len() == 1
            && matches!(&self.doc.blocks[0], RichBlock::Paragraph { content, .. } if content.is_empty());
        let mut rendered_items: Vec<AnyElement> = Vec::with_capacity(host_blocks.len() * 2 + 2);
        // 和 rendered_items 一一对应：画出来的块记下（块下标、块 ID、量高度用的状态、上外边距、下外边距、拖动让位的偏移），占位记 None
        let mut measure_metas: Vec<MeasureMeta> =
            Vec::with_capacity(host_blocks.len() * 2 + 2);
        // 和 rendered_items 一一对应：本帧按 tops 预计的外框顶部（相对内容列），排版后用来做滚动锚定
        let mut planned_tops: Vec<f32> = Vec::with_capacity(host_blocks.len() * 2 + 2);
        let mut next_unplaced = 0usize;
        // 上一块什么都没画（没有节点）时：去掉它的记录，按 0 高度记下
        let settle_empty = |items: &Vec<AnyElement>,
                            metas: &mut Vec<MeasureMeta>,
                            planned: &mut Vec<f32>| {
            if metas.len() > items.len() {
                planned.pop();
                if let Some(Some((idx, id, key, ..))) = metas.pop() {
                    measured_rc.borrow_mut().blocks.insert_at(
                        idx,
                        id,
                        Measured {
                            key,
                            env_gen: current_env_gen,
                            height: 0.0,
                        },
                    );
                }
            }
        };

        for (idx, maybe_node) in host_blocks {
            settle_empty(&rendered_items, &mut measure_metas, &mut planned_tops);
            if idx > next_unplaced {
                rendered_items.push(
                    div()
                        .w_full()
                        .flex_none()
                        .h(px(tops[idx] - tops[next_unplaced]))
                        .into_any_element(),
                );
                measure_metas.push(None);
                planned_tops.push(tops[next_unplaced]);
            }
            next_unplaced = idx + 1;
            let details_role = details_roles
                .get(idx)
                .copied()
                .unwrap_or(DetailsBlockRole::None);
            if matches!(details_role, DetailsBlockRole::Hidden) {
                continue;
            }
            let block = &self.doc.blocks[idx];
            let block_id = block.id();
            let (raw_mt, raw_mb) = flow_margins(&self.doc, idx);
            let (mut mt_px, mut mb_px) = ((raw_mt * zoom).round(), (raw_mb * zoom).round());
            match details_role {
                DetailsBlockRole::Open { is_open: true, .. } => {
                    mb_px = 0.0;
                }
                DetailsBlockRole::Close { .. } => {
                    mt_px = 0.0;
                }
                _ => {}
            }
            let drag_source = drag_span.as_ref().is_some_and(|r| r.contains(&idx));
            let (shift_dx, mut shift_dy) = self.block_draw_offset(block_id, drag_source);
            if !presenting
                && let Some(anim) = &self.flow_shift_anim
                && idx >= anim.from_idx
            {
                shift_dy += anim.spring.value();
            }
            // 浮成卡片的块画在最上层（排版位置不变）
            let lift = self.block_card_lift(block_id);
            let on_top = |el: AnyElement| if lift > 0.0 { deferred(el).with_priority(1).into_any_element() } else { el };
            planned_tops.push(tops[idx]);
            measure_metas.push(Some((
                idx,
                block_id,
                MeasureKey {
                    block_fp: block.content_fingerprint(),
                    nest: self.doc.nest_of(idx).to_vec(),
                    edges: quote_edges(&self.doc, idx),
                    state: block_state(idx, block_id),
                    is_collapsible_raw: (matches!(block, RichBlock::HtmlBlock { .. })
                        && block.video_src().is_none())
                        || matches!(block, RichBlock::MathBlock { .. }),
                    epoch: if matches!(block, RichBlock::Toc { .. }) {
                        self.doc.revision
                    } else if block_has_async_content(block) {
                        epoch
                    } else {
                        0
                    },
                    defs_rev: block_defs_rev(block, self.doc.defs_revision),
                },
                mt_px,
                mb_px,
                0.0f32,
            )));
            let base_dim = self.focus_dim_spring.value().clamp(0.30, 1.0);
            let block_alpha = if presenting
                || self.playing_video_id == Some(block_id)
                || self.editing_video_id == Some(block_id)
            {
                1.0
            } else if cur_block == idx {
                if let Some((_, spot_cur, sp)) = &self.focus_spot
                    && *spot_cur == block_id
                {
                    let p = sp.value().clamp(0.0, 1.0);
                    base_dim + (1.0 - base_dim) * p
                } else {
                    1.0
                }
            } else if let Some((spot_prev, _, sp)) = &self.focus_spot
                && *spot_prev == block_id
            {
                let p = sp.value().clamp(0.0, 1.0);
                1.0 - (1.0 - base_dim) * p
            } else {
                base_dim
            };
            let dimmed = !presenting && block_alpha < 0.995;
            let is_cursor_in_this = cur_block == idx;
            let is_empty_para =
                matches!(block, RichBlock::Paragraph { content, .. } if content.is_empty());

            let mut rendered = if let Some(video_src) = block.video_src() {
                let est_w = (if view_w > 1.0 { view_w.min(col_max_w_f32) } else { col_max_w_f32 })
                    - chrome_w - 22.0;
                self.render_video_card(block, block_id, video_src, &base_dir_for_video, est_w, pal, dark, locale, window, cx)
            } else if let RichBlock::CodeBlock { code, .. } = block
                && block.is_mermaid()
            {
                // 量到实际宽度之前先按正文列估一个：列宽减左右手柄区、卡片边框和内边距
                let est_w = (if view_w > 1.0 { view_w.min(col_max_w_f32) } else { col_max_w_f32 })
                    - chrome_w - 30.0;
                // 放映时图表跟着正文一起放大
                let grow = if presenting { zoom.max(1.0) } else { 1.0 };
                self.render_mermaid_card(block_id, code, pal, dark, locale, window.scale_factor(), est_w, grow, cx)
            } else if let RichBlock::CodeBlock { code, .. } = block
                && block.is_whiteboard()
            {
                let est_w = (if view_w > 1.0 { view_w.min(col_max_w_f32) } else { col_max_w_f32 })
                    - chrome_w - 30.0;
                self.render_whiteboard_card(block_id, code, pal, dark, locale, window.scale_factor(), est_w, cx)
            } else if let RichBlock::Paragraph { content, .. } = block
                && let Some((alt, url)) = content.sole_image()
                && whiteboard_card::is_whiteboard_image(url, base_dir_for_video.as_deref())
            {
                // 上传到图床 / 本地留存的白板图片：和内联白板同一张卡片与画布
                let est_w = (if view_w > 1.0 { view_w.min(col_max_w_f32) } else { col_max_w_f32 })
                    - chrome_w - 30.0;
                self.render_whiteboard_image_card(
                    block_id, alt, url, base_dir_for_video.as_deref(), pal, dark, locale,
                    window.scale_factor(), est_w, cx,
                )
            } else if let RichBlock::Toc { .. } = block {
                // 目录卡片只画视口上下缓冲带内的条目（相对卡片顶部的区间）；不虚拟化时整张画出
                let toc_overscan = virtual_overscan_px(effective_view_h);
                let toc_window = virtual_on.then(|| {
                    (
                        scroll_top - toc_overscan - tops[idx],
                        scroll_top + effective_view_h + toc_overscan - tops[idx],
                    )
                });
                self.render_toc_card(block_id, toc_window, line_height, pal, locale, cx)
            } else {
                let Some(node) = maybe_node else {
                    continue;
                };
                let is_folded_code = matches!(block, RichBlock::CodeBlock { .. })
                    && !block.is_card_block()
                    && self.collapsed_code_blocks.contains(&block_id);
                if is_folded_code {
                    div().into_any_element()
                } else {
                    // 逐块渲染时每块都算“第一块”，分割线上方不留白、下方却留 1.6 倍字号，上窄下宽；
                    // 分割线按最后一块画（不加下方留白），上下间距统一交给 block_margins
                    let is_rule = matches!(block, RichBlock::ThematicBreak { .. });
                    let flow = FlowPosition::at(&[&node], 0, is_rule || idx + 1 == total);
                    let el = node.render_with_id(("rich-blk", block_id), flow, &rcx, window, cx);
                    if is_rule {
                        // 分割线本身只有一两像素高：行撑到和左侧手柄一样高、线居中，
                        // 否则手柄大半悬在行外，鼠标移上去就离开了悬停区，手柄消失点不到（还会压住下一块）
                        div()
                            .w_full()
                            .min_w_0()
                            .h(px(RULE_ROW_HEIGHT))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(el)
                            .into_any_element()
                    } else if matches!(block, RichBlock::Paragraph { content, .. } if is_sub_caption_paragraph(content.src()))
                    {
                        let caption_size = (font_size * 0.86).max(12.0).round();
                        let caption_lh = (line_height * 0.88).max(18.0).round();
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(caption_size))
                            .line_height(px(caption_lh))
                            .child(el)
                            .into_any_element()
                    } else {
                        el
                    }
                }
            };

            // 每个聚焦的空段落行（及空白文档首行）显示内联占位提示：「输入 / 快速插入内容」
            if !presenting
                && is_empty_para
                && (is_cursor_in_this || is_blank_doc)
                && self.overlay.slash_menu.is_none()
                && self.overlay.fence_menu.is_none()
                && self.ime_marked_range.is_none()
            {
                let hint_el = div()
                    .absolute()
                    .top_0()
                    .left(px(2.))
                    .text_size(px(font_size))
                    .line_height(px(line_height))
                    .text_color(pal.text_dimmed.opacity(0.68))
                    .child(locale.text("empty_line_hint"));
                let hint_el: AnyElement = if is_cursor_in_this
                    && !self.last_reduce_motion
                    && self.focus_block_changed_at.elapsed() < std::time::Duration::from_millis(180)
                {
                    hint_el
                        .with_animation(
                            ("empty-hint-fade", self.focus_block_anim_epoch as usize),
                            gpui_kit::Animation::new(std::time::Duration::from_millis(110)),
                            |el, d| el.opacity(d.clamp(0.0, 1.0)),
                        )
                        .into_any_element()
                } else {
                    hint_el.into_any_element()
                };
                rendered = div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .child(rendered)
                    .child(hint_el)
                    .into_any_element();
            } else if let RichBlock::Heading { level, content, .. } = block
                && !presenting
                && content.is_empty() && self.ime_marked_range.is_none()
            {
                rendered = div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .child(rendered)
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left(px(2.))
                            .text_size(plugins_md::heading_font_size_scaled(*level, font_size))
                            .font_weight(FontWeight::BOLD)
                            .text_color(pal.text_dimmed.opacity(0.5))
                            .child(format!("H{level}")),
                    )
                    .into_any_element();
            }

            // 即时渲染：在当前聚焦块前显示对应的 Markdown 块级语法标记（标题、引用、列表、任务、提示块）
            if !presenting && self.prefs.show_block_markdown_source && is_cursor_in_this {
                let block_md_prefix: Option<(String, Option<Pixels>, bool)> = match block {
                    RichBlock::Heading { level, .. } => Some((
                        "#".repeat((*level).clamp(1, 6) as usize),
                        Some(plugins_md::heading_font_size_scaled(*level, font_size)),
                        true,
                    )),
                    RichBlock::Blockquote { .. } => Some((">".to_string(), None, false)),
                    RichBlock::BulletListItem { .. } => Some(("-".to_string(), None, false)),
                    RichBlock::OrderedListItem { .. } => {
                        let num = numbering.get(&idx).copied().unwrap_or(1);
                        Some((format!("{num}."), None, false))
                    }
                    RichBlock::TaskListItem { checked, .. } => Some((
                        if *checked { "- [x]" } else { "- [ ]" }.to_string(),
                        None,
                        false,
                    )),
                    RichBlock::Alert { kind, .. } => {
                        Some((format!("> [!{}]", kind.label()), None, false))
                    }
                    _ => None,
                };
                if let Some((marker, custom_size, is_heading)) = block_md_prefix {
                    let marker_size = custom_size
                        .map(|s| px((f32::from(s) * 0.78).max(12.0)))
                        .unwrap_or(px((font_size * 0.82).clamp(11.0, 15.0)));
                    let marker_el = div()
                        .flex_none()
                        .font(theme::mono_font())
                        .text_size(marker_size)
                        .when(is_heading, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .text_color(pal.text_dimmed.opacity(0.75))
                        .child(marker);
                    rendered = h_flex()
                        .w_full()
                        .min_w_0()
                        .items_baseline()
                        .gap(px(6.))
                        .child(marker_el)
                        .child(div().flex_1().min_w_0().child(rendered))
                        .into_any_element();
                }
            }

            // 记下表格外框的位置，行列把手按它对齐（首列居中/右对齐时光看文字推不出左边界）
            if matches!(block, RichBlock::Table { .. }) {
                let frames = self.table_frames.clone();
                rendered = div()
                    .w_full()
                    .min_w_0()
                    .child(rendered)
                    .on_prepaint(move |bounds, _, _| {
                        frames.borrow_mut().insert(block_id, bounds);
                    })
                    .into_any_element();
            }

            rendered = self.wrap_alert_card(block, block_id, rendered, is_cursor_in_this, dark, locale, cx);

            let nest = self.doc.nest_of(idx).to_vec();
            let item_indent = nest
                .iter()
                .filter_map(|c| match c {
                    Ctn::Item(level) => Some((f32::from(*level) + 1.0) * marker_col),
                    Ctn::Quote => None,
                })
                .fold(0.0, f32::max);
            let indent_px = match block {
                RichBlock::BulletListItem { indent, .. }
                | RichBlock::OrderedListItem { indent, .. }
                | RichBlock::TaskListItem { indent, .. } => (*indent as f32) * marker_col,
                _ => 0.0,
            } + item_indent;

            let (mt, mb) = (px(mt_px), px(mb_px));

            let heading_divider = matches!(block, RichBlock::Heading { level, .. } if *level <= 2);
            let card_backdrop = if presenting { None } else { self.block_card_backdrop(idx, block_id, pal, dark) };

            let block_content_w = ((if view_w > 1.0 {
                view_w.min(col_max_w_f32)
            } else {
                col_max_w_f32
            }) - chrome_w
                - indent_px)
                .max(240.0);

            rendered = self.wrap_code_and_raw_card(block, block_id, rendered, is_cursor_in_this, pal, locale, cx);
            rendered = self.render_math_block_card(idx, block, block_id, rendered, is_cursor_in_this, font_size, pal, window, cx);
            rendered = match details_role {
                DetailsBlockRole::Open {
                    close_idx, is_open, ..
                } => self.render_multiblock_details_open(
                    idx,
                    close_idx,
                    is_open,
                    block,
                    block_id,
                    rendered,
                    is_cursor_in_this,
                    font_size,
                    line_height,
                    block_content_w,
                    base_dir_for_html.as_deref(),
                    pal,
                    dark,
                    locale,
                    cx,
                ),
                DetailsBlockRole::Close { open_id, open_idx } => self
                    .render_multiblock_details_close(
                        idx,
                        open_idx,
                        open_id,
                        block,
                        block_id,
                        rendered,
                        is_cursor_in_this,
                        pal,
                        locale,
                        cx,
                    ),
                _ => self.render_html_block_card(
                    idx,
                    block,
                    block_id,
                    rendered,
                    is_cursor_in_this,
                    font_size,
                    line_height,
                    block_content_w,
                    base_dir_for_html.as_deref(),
                    pal,
                    dark,
                    locale,
                    cx,
                ),
            };
            if let DetailsBlockRole::Inner { depth } = details_role {
                let inset = (depth.min(3) as f32) * 12.0;
                rendered = div()
                    .w_full()
                    .min_w_0()
                    .pl(px(inset))
                    .pr(px(10.))
                    .py(px(4.))
                    .border_l(px(2.))
                    .border_r(px(1.))
                    .border_color(pal.subtle_border)
                    .bg(pal.muted_surface.opacity(0.18))
                    .child(rendered)
                    .into_any_element();
            }
            rendered = self.wrap_block_list_and_quote(idx, block, block_id, rendered, &nest, &numbering, font_size, line_height, marker_col, pal, locale, cx);
            let handle_active = if block.video_src().is_some() {
                self.playing_video_id == Some(block_id) || self.editing_video_id == Some(block_id)
            } else if matches!(block, RichBlock::HtmlBlock { .. }) {
                is_cursor_in_this && self.editing_html_id == Some(block_id)
            } else {
                is_cursor_in_this
            };
            let (row_group, gutter_handle) = if presenting {
                (gpui_kit::SharedString::default(), None)
            } else {
                self.render_block_gutter_handle(
                    idx, block, block_id, is_empty_para, handle_active, &numbering, font_size, marker_col, indent_px, pal, cx,
                )
            };

            // 跳转定位的高亮和 AI 刚改过的块的闪烁共用一种样式
            let jump_beacon_overlay = if presenting {
                None
            } else {
                let now = std::time::Instant::now();
                let beacon = self
                    .wysiwyg_jump_beacon
                    .as_ref()
                    .filter(|b| b.block_id == block_id)
                    .map_or(0.0, |b| b.intensity_at(now));
                let agent = self.agent_flash_intensity(block_id, now);
                // AI 改过的块闪系统绿（和对比标记一致），跳转定位仍用强调色
                let flash_color = if agent > beacon { pal.diff_added } else { pal.accent };
                Some(beacon.max(agent))
                    .and_then(|intensity| {
                        (intensity > 0.002).then(|| {
                            let bg_alpha = (if dark { 0.16 } else { 0.11 }) * intensity;
                            let bar_alpha = (if dark { 0.85 } else { 0.72 }) * intensity;
                            div()
                                .absolute()
                                .left(px(40.))
                                .right(px(-6.))
                                .top(px(-3.))
                                .bottom(px(-3.))
                                .rounded(px(8.))
                                .bg(flash_color.opacity(bg_alpha))
                                .border_l(px(3.))
                                .border_color(flash_color.opacity(bar_alpha))
                        })
                    })
            };

            // 新加或改过的块：正文左侧一道系统绿竖条（不加底色，逐字的红绿标记说明改了什么；旧版本那行是红条）
            let review_mark = review_marks.contains(&block_id);

            let mut item_box = div()
                .id(("blk-row", block_id))
                .group(row_group)
                .relative()
                .w_full()
                .min_w_0()
                .pl(px(46. + indent_px))
                .mt(mt)
                .mb(mb)
                .when(dimmed, |d| d.opacity(block_alpha))
                .when_some(card_backdrop, |d, c| d.child(c))
                .when_some(jump_beacon_overlay, |d, b| d.child(b))
                .when_some(gutter_handle, |d, h| d.child(h))
                .child({
                    let body = if heading_divider {
                        div()
                            .pb(px(6.))
                            .border_b_1()
                            // 浮成卡片时不画分隔线，标题字在卡片正中
                            .border_color(if lift > 0.0 { gpui_kit::transparent_black() } else { pal.subtle_border })
                            .child(rendered)
                            .into_any_element()
                    } else {
                        rendered
                    };
                    let body = if review_mark {
                        div()
                            .relative()
                            .w_full()
                            .child(
                                div()
                                    .absolute()
                                    .left(px(-6.))
                                    .top(px(-2.))
                                    .bottom(px(-2.))
                                    .w(px(3.))
                                    .rounded_full()
                                    .bg(pal.diff_added),
                            )
                            .child(body)
                            .into_any_element()
                    } else {
                        body
                    };
                    match diff_view.as_ref().filter(|v| v.ghosts(block_id, true).is_some() || v.ghosts(block_id, false).is_some()) {
                        Some(v) => {
                            let ghosts = |above: bool| {
                                v.ghosts(block_id, above)
                                    .into_iter()
                                    .flatten()
                                    .map(|g| crate::workspace::chrome::agent_review_bar::render_ghost(g, pal, dark, font_size, line_height))
                                    .collect::<Vec<_>>()
                            };
                            v_flex().w_full().children(ghosts(true)).child(body).children(ghosts(false)).into_any_element()
                        }
                        None => body,
                    }
                });

            if !presenting {
                item_box = self.attach_block_inline_bars(item_box, idx, block_id, &active_link_info, pal, locale, cx);
                if let Some(glow) = self.block_glow_overlay(block, dark) {
                    item_box = item_box.child(glow);
                }
            }

            // 通过 GPU 亚像素偏移施加拖拽让位、流式行增删与缩进滑移（零 Taffy 重排、120Hz 无像素阶梯）
            rendered_items.push(on_top(motion::offset(shift_dx, shift_dy, item_box)));
        }

        // 构造选区、IME 组合态与查找高亮 decorations
        let mut decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>> = HashMap::new();
        if let Some(v) = &diff_view {
            let insert_color = pal.diff_added.opacity(if dark { 0.25 } else { 0.18 });
            for (key, ranges) in &v.inserts {
                decorations.entry(*key).or_default().extend(ranges.iter().map(|r| (r.clone(), insert_color)));
            }
        }
        let find_hits: &[_] = if presenting { &[] } else { &self.find.hits };
        for (hit_idx, hit) in find_hits.iter().enumerate() {
            let color = if hit_idx == self.find.current {
                pal.active_match_bg
            } else {
                pal.match_bg
            };
            decorations
                .entry(hit.leaf_key)
                .or_default()
                .push((hit.byte_range.clone(), color));
        }

        let sel_color: Hsla = if dark {
            rgba(0x3b82f655).into()
        } else {
            rgba(0x3b82f638).into()
        };
        // 跨块选区：每个经过的叶子都高亮选中的部分
        if let Some((start, end)) = self.cross_selection().filter(|_| !presenting) {
            for (key, _, range) in self.doc.selection_spans(start, end) {
                if !range.is_empty() {
                    decorations.entry(key).or_default().push((range, sel_color));
                }
            }
        }
        let mut caret_for_paint: Option<(u64, Caret)> = None;
        if !presenting
            && let Some(addr) = self.cursor_leaf
            && let Some(key) = self.doc.leaf_key_for(addr)
        {
            let sel = self.selected_byte_range();
            if !sel.is_empty() && self.cross_selection().is_none() {
                decorations.entry(key).or_default().push((sel, sel_color));
            }
            if let Some(marked) = &self.ime_marked_range
                && !marked.is_empty()
            {
                let ime_color: Hsla = if dark {
                    rgba(0xfacc1538).into()
                } else {
                    rgba(0xfacc1566).into()
                };
                decorations
                    .entry(key)
                    .or_default()
                    .push((marked.clone(), ime_color));
            }
            caret_for_paint = Some((key, self.cursor_head));
        }

        settle_empty(&rendered_items, &mut measure_metas, &mut planned_tops);
        if next_unplaced < total {
            rendered_items.push(
                div()
                    .w_full()
                    .flex_none()
                    .h(px(tops[total] - tops[next_unplaced]))
                    .into_any_element(),
            );
            measure_metas.push(None);
            planned_tops.push(tops[next_unplaced]);
        }
        // 本帧可见块全部完成 `touch_entry()` 后立即回收仍处于离屏态的待释放 GPU 纹理，
        // 避免滚停后把 `begin_render_frame()` 标出的纹理拖到下一帧甚至永不释放。
        image_cache::drain_dropped_images(window);
        // 滚动锚定：离屏块（尤其是图片、公式）只有进入虚拟窗口才实测，视口上方的块从估算高度换成实测高度时，
        // 下面的内容会整体挪动。排版后对比视口里第一个块的实际位置和预计位置，按差值修正滚动位置，正在看的内容不跳。
        // 平滑滚动和跳转自己会对齐目标，期间不插手；在顶部时上方没有块，也不需要。
        // 只在锚点上方有块这一帧高度变了时才修正：占位按设备像素取整，和预计位置会差不到一个设备像素，
        // 这个差和滚动位置无关，滚多少都消不掉，每帧都修就会跟着光标闪烁一点点往上滚
        let has_resize_anchor = self.pending_resize_anchor.borrow().is_some();
        let anchor_scroll = (!presenting
            && virtual_on
            && !chrome_animating
            && !has_resize_anchor
            && scroll_top > 0.5
            && self.scroll_anim_target.is_none()
            && self.pending_scroll_leaf.is_none())
        .then(|| self.scroll_handle.clone());
        let resize_scroll = self.scroll_handle.clone();
        let viewport_anchor_sink = self.viewport_anchor.clone();
        let resize_anchor_sink = self.pending_resize_anchor.clone();
        let geoms_for_anchor = self.view_cache.geometries.clone();
        let active_cursor_info = self.cursor_leaf.and_then(|addr| {
            let key = self.doc.leaf_key_for(addr)?;
            Some((addr, key, self.cursor_head.index))
        });
        let resize_cursor_key = self
            .pending_resize_anchor
            .borrow()
            .and_then(|ra| ra.anchor.leaf_addr)
            .and_then(|addr| self.doc.leaf_key_for(addr));
        let saved_cursor_key = self
            .viewport_anchor
            .borrow()
            .and_then(|a| a.leaf_addr)
            .and_then(|addr| self.doc.leaf_key_for(addr));
        let resize_anchor_allowed = !presenting
            && !chrome_animating
            && self.scroll_anim_target.is_none()
            && self.pending_scroll_leaf.is_none();
        let doc_rev_for_anchor = self.doc.revision;
        let font_bits_for_anchor = font_size.to_bits();
        let wide_for_anchor = self.prefs.page_width as u8;
        let col_max_w_for_anchor = col_max_w_f32;
        let scale_bits_for_anchor = scale_bits;
        let measured_sink = measured_rc.clone();
        let collapsed_heights_sink = self.collapsed_block_heights.clone();

        let (pad_top, pad_bottom, min_col_h) = match slide {
            Some(s) => (px(s.margin_y), px(s.margin_bottom), px(0.)),
            None if self.prefs.typewriter_mode => (px(32.), px(340.), px(620.)),
            // 审阅条浮在编辑区底部时多留出它的高度，最后一块能滚到它上面
            None if self.agent.bar_shown => (px(32.), px(crate::workspace::chrome::agent_review_bar::BAR_CLEARANCE), px(620.)),
            None => (px(32.), px(96.), px(620.)),
        };
        let col_max_w = px(col_max_w_f32);

        // 满幅阅读平面：居中排版列，左侧 14px + 每块 46px 手柄区 = 60px 视觉边距
        let content_left = self.content_left.clone();
        let content_right = self.content_right.clone();
        // 注意不能给这一列用 on_prepaint：它会插一个子元素在最前面，
        // 下面按下标对应块的高度测量就全错位了（虚拟化算错，滚动时出现大片空白）
        let content_column = v_flex()
            .w_full()
            .max_w(col_max_w)
            .min_w_0()
            .min_h(min_col_h)
            .pl(px(col_pl))
            .pr(px(col_pr))
            .pt(pad_top)
            .pb(pad_bottom)
            .text_size(px(font_size))
            .line_height(px(line_height))
            .text_color(pal.text)
            .children(rendered_items)
            // 排版后量每个画出来的块的外高（含上下外边距，flex 里外边距不合并）。
            // 用相邻两个子元素外框顶部的差：布局按设备像素取整，各块的差值首尾相接，加起来不会漂；
            // 只有最后一个子元素用“盒子高 + 外边距”。
            .on_children_prepainted(move |bounds, window, _cx| {
                // 每块的外框从左内边距开始，再往右 46px 是块手柄区，之后才是正文
                if !presenting
                    && let Some(first) = bounds.first()
                {
                    content_left.set(f32::from(first.left()) + 46.);
                    content_right.set(f32::from(first.right()));
                }
                let outer_top = |i: usize| -> Option<f32> {
                    let b = bounds.get(i)?;
                    // 让位偏移只挪了画的位置，量的时候扣掉
                    let (mt, dy) = match measure_metas.get(i)? {
                        Some((_, _, _, mt, _, dy)) => (*mt, *dy),
                        None => (0.0, 0.0),
                    };
                    Some(f32::from(b.top()) - mt - dy)
                };
                let mut cache = measured_sink.borrow_mut();
                // 记下这一帧哪些块的实测高度变了（新进虚拟窗口、估算换成实测、内容变高变矮）
                let mut resized = vec![false; measure_metas.len()];
                for (i, meta) in measure_metas.iter().enumerate() {
                    let (Some((idx, id, key, mt, mb, dy)), Some(b)) = (meta, bounds.get(i)) else {
                        continue;
                    };
                    let this_top = f32::from(b.top()) - mt - dy;
                    let height = match outer_top(i + 1) {
                        Some(next_top) => next_top - this_top,
                        None => f32::from(b.size.height) + mt + mb,
                    }
                    .max(0.0);
                    let old = cache.blocks.insert_at(
                        *idx,
                        *id,
                        Measured {
                            key: key.clone(),
                            env_gen: current_env_gen,
                            height,
                        },
                    );
                    if !presenting && key.is_collapsible_raw && !key.state[0] {
                        collapsed_heights_sink.borrow_mut().insert(*id, height);
                    }
                    resized[i] = old.is_none_or(|h| (h - height).abs() > 0.01);
                }
                drop(cache);
                // 放映页只要实测高度，下面的滚动锚定都是编辑区的
                if presenting {
                    return;
                }

                // 1. 在 prepaint 阶段立即用本帧真实绘制出的视口尺寸检测窗口放大/最大化/还原/缩放：
                //    GPUI 的 `scroll_handle.bounds()` 在 `render()` 时仍是上一帧旧值，到 `prepaint` 才更新为新值；
                //    这里抢在覆盖 `viewport_anchor` 之前第一时间捕获尺寸变化并立刻对齐，彻底杜绝首帧漂移！
                let sb = resize_scroll.bounds();
                let new_view_top = f32::from(sb.top());
                let new_view_w = f32::from(sb.size.width);
                let new_view_h = f32::from(sb.size.height);
                let painted_col_w = if new_view_w > 1.0 {
                    new_view_w.min(col_max_w_for_anchor).round() as u32
                } else {
                    0
                };
                let painted_layout_key = (
                    painted_col_w,
                    new_view_h.round() as u32,
                    font_bits_for_anchor,
                    wide_for_anchor,
                    scale_bits_for_anchor,
                );
                if resize_anchor_allowed && new_view_w > 10.0 && new_view_h > 10.0 {
                    let mut saved = viewport_anchor_sink.borrow_mut();
                    if let Some(prev) = saved.as_mut()
                        && prev.layout_key != painted_layout_key
                        && prev.doc_rev == doc_rev_for_anchor
                    {
                        let mut pending = resize_anchor_sink.borrow_mut();
                        match pending.as_mut() {
                            Some(existing) => existing.remaining_frames = 4,
                            None => {
                                *pending = Some(ResizeAnchor {
                                    anchor: *prev,
                                    remaining_frames: 4,
                                });
                            }
                        }
                        prev.layout_key = painted_layout_key;
                    }
                }

                let mut handled_resize = false;
                let pending_ra = *resize_anchor_sink.borrow();
                if let Some(mut ra) = pending_ra {
                    handled_resize = true;
                    if new_view_h > 10.0 {
                        let slot = measure_metas
                            .iter()
                            .position(|m| m.as_ref().is_some_and(|(bi, ..)| *bi == ra.anchor.block_idx));
                        let target_key = resize_cursor_key.or(saved_cursor_key);
                        let actual_y = target_key
                            .zip(ra.anchor.caret_offset)
                            .and_then(|(k, off)| {
                                geoms_for_anchor
                                    .borrow()
                                    .get(&k)
                                    .map(|g| f32::from(g.position_for_caret(Caret::new(off)).y))
                            })
                            .or_else(|| slot.and_then(|s| bounds.get(s).map(|b| f32::from(b.top()))));

                        if let Some(actual_y) = actual_y {
                            let desired = desired_resize_offset(
                                ra.anchor.offset_from_top,
                                ra.anchor.rel_y,
                                new_view_h,
                            );
                            let delta = actual_y - (new_view_top + desired);
                            let cur_off = resize_scroll.offset();
                            let max_y = resize_scroll.max_offset().y.abs();
                            let next_y = (cur_off.y - px(delta)).clamp(-max_y, px(0.0));
                            let moved = (next_y - cur_off.y).abs() > px(0.5);
                            if moved {
                                resize_scroll.set_offset(point(cur_off.x, next_y));
                            }
                            let above_resized =
                                slot.is_some_and(|s| resized.iter().take(s).any(|r| *r));
                            ra.remaining_frames = ra.remaining_frames.saturating_sub(1);
                            if ra.remaining_frames == 0 || (!moved && !above_resized) {
                                *resize_anchor_sink.borrow_mut() = None;
                            } else {
                                *resize_anchor_sink.borrow_mut() = Some(ra);
                                window.refresh();
                            }
                        } else {
                            ra.remaining_frames = ra.remaining_frames.saturating_sub(1);
                            if ra.remaining_frames == 0 {
                                *resize_anchor_sink.borrow_mut() = None;
                            } else {
                                *resize_anchor_sink.borrow_mut() = Some(ra);
                                window.refresh();
                            }
                        }
                    }
                }

                // 2. 常规滚动期间：离屏块进入视口造成上方高度微调时保持阅读不跳动
                if !handled_resize {
                    if let Some(scroll) = anchor_scroll.as_ref() {
                        let view_top = scroll.bounds().top();
                        // 第一个子元素就在内容列顶部，实际位置和预计位置一定一致，用它换算出内容列原点
                        let origin =
                            outer_top(0).zip(planned_tops.first()).map(|(top, plan)| top - plan);
                        let anchor = bounds.iter().position(|b| b.bottom() > view_top);
                        if let (Some(origin), Some(k)) = (origin, anchor)
                            && let (Some(actual), Some(plan)) = (outer_top(k), planned_tops.get(k))
                        {
                            let delta = actual - (origin + plan);
                            let above_resized = resized.iter().take(k).any(|r| *r);
                            if let Some(dy) =
                                anchor_correction(delta, above_resized, window.scale_factor())
                            {
                                let offset = scroll.offset();
                                scroll.set_offset(point(offset.x, offset.y - px(dy)));
                                window.refresh();
                            }
                        }
                    }

                    // 3. 稳态帧刷新视口锚点：优先锁当前视口内可见的光标行，否则锁视口顶部第一个可见块
                    let cur_view_top = new_view_top;
                    let cur_view_h = new_view_h;
                    let cur_view_bottom = cur_view_top + cur_view_h;
                    if cur_view_h > 10.0 && painted_layout_key.0 > 10 && painted_layout_key.1 > 10 {
                        let caret_anchor = active_cursor_info.and_then(|(addr, key, off)| {
                            let geoms = geoms_for_anchor.borrow();
                            let geom = geoms.get(&key)?;
                            let y = f32::from(geom.position_for_caret(Caret::new(off)).y);
                            let lh = f32::from(geom.line_height()).max(18.0);
                            (y + lh >= cur_view_top - 4.0 && y <= cur_view_bottom + 4.0).then(
                                || {
                                    let offset_from_top = (y - cur_view_top).clamp(0.0, cur_view_h);
                                    ViewportAnchor {
                                        layout_key: painted_layout_key,
                                        doc_rev: doc_rev_for_anchor,
                                        block_idx: addr.block_index(),
                                        leaf_addr: Some(addr),
                                        caret_offset: Some(off),
                                        offset_from_top,
                                        rel_y: (offset_from_top / cur_view_h).clamp(0.0, 0.95),
                                    }
                                },
                            )
                        });
                        let next_anchor = caret_anchor.or_else(|| {
                            measure_metas
                                .iter()
                                .enumerate()
                                .find_map(|(i, meta)| {
                                    let (bi, ..) = meta.as_ref()?;
                                    let b = bounds.get(i)?;
                                    (f32::from(b.bottom()) > cur_view_top + 4.0).then(|| {
                                        let offset_from_top =
                                            (f32::from(b.top()) - cur_view_top).clamp(-cur_view_h, cur_view_h);
                                        ViewportAnchor {
                                            layout_key: painted_layout_key,
                                            doc_rev: doc_rev_for_anchor,
                                            block_idx: *bi,
                                            leaf_addr: None,
                                            caret_offset: None,
                                            offset_from_top,
                                            rel_y: (offset_from_top.max(0.0) / cur_view_h).clamp(0.0, 0.95),
                                        }
                                    })
                                })
                        });
                        if let Some(a) = next_anchor {
                            *viewport_anchor_sink.borrow_mut() = Some(a);
                        }
                    }
                }
            });

        let paper_shell = v_flex()
            .w_full()
            .flex_none()
            .items_center()
            .child(content_column)
            .into_any_element();
        // 放映页：记下排出来的内容高度和当时的缩放比，放不下时 `present` 据此缩小字号重排
        let paper_shell = match slide {
            Some(s) => {
                let cell = s.content_h.clone();
                let fit_bits = s.fit_bits;
                div()
                    .w_full()
                    .flex_none()
                    .child(paper_shell)
                    .on_prepaint(move |bounds, window, _| {
                        let h = f32::from(bounds.size.height);
                        let (bits, prev) = cell.get();
                        if bits != fit_bits || (prev - h).abs() > 0.5 {
                            cell.set((fit_bits, h));
                            // 正在绘制，`refresh` 不起作用，要排到下一帧
                            window.request_animation_frame();
                        }
                    })
                    .into_any_element()
            }
            None => paper_shell,
        };

        let focused = !presenting && self.focus_handle.is_focused(window);
        let mut surface = WysiwygSurface::new(
            paper_shell,
            cx.entity(),
            self.focus_handle.clone(),
            decorations,
            self.view_cache.geometries.clone(),
            caret_for_paint,
            pal.accent,
            focused
                && !self.has_selection()
                && self.table_ui.sel.is_none()
                && self.block_drag_span().is_none()
                && !self.block_motion_busy(),
        );
        if !presenting {
            surface = surface.smooth_caret(
                self.caret_motion.clone(),
                self.scroll_handle.clone(),
                self.caret_blink_on,
                self.active_tab_id(),
            );
        }
        let surface = surface
        .overlay({
            // 拖动时落点处的浅灰空位，和表格把手画在同一层（放映时都不画）
            let table = if presenting { None } else { self.table_chrome_overlay(pal, dark) };
            let slot = if presenting { None } else { self.block_slot_paint(dark) };
            // 代码块行号也画在这层：按本帧排好的版对齐每行开头
            let gutter = self.code_line_numbers_overlay(pal);
            (table.is_some() || slot.is_some() || gutter.is_some()).then(|| -> crate::ui::wysiwyg::SurfaceOverlay {
                Box::new(move |geo, window, cx| {
                    if let Some(gutter) = gutter {
                        gutter(geo, window, cx);
                    }
                    if let Some((bounds, color)) = slot {
                        window.paint_quad(gpui_kit::fill(bounds, color).corner_radii(px(8.)));
                    }
                    if let Some(table) = table {
                        table(geo, window, cx);
                    }
                })
            })
        });

        // 放映页：只要排好的页面，不要浮条、菜单和滚动条，不接编辑区的鼠标处理（放映层上面另有输入层）
        if let Some(s) = slide {
            return div()
                .id("present-scroll")
                .track_scroll(&s.scroll)
                .flex_1()
                .w_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .map(|d| if s.fits { d.justify_center().overflow_hidden() } else { d.overflow_y_scroll() })
                .child(surface)
                .into_any_element();
        }

        let selection_bar = self.render_selection_floating_bar(window, cx);
        let table_bar = self.render_table_floating_bar(cx);
        let table_image_bar = self.render_table_image_floating_bar(cx);
        let footnote_popover = self.render_footnote_popover(pal, window, cx);
        let slash_overlay = self.render_slash_overlay(pal, window, cx);
        let fence_overlay = self.render_fence_overlay(pal, window, cx);
        let block_menu_overlay = self.render_block_menu_overlay(pal, window, cx);
        let emoji_overlay = self.render_emoji_picker_overlay(pal, window, cx);
        let emoji_ac_overlay = self.render_emoji_autocomplete_overlay(pal, window, cx);

        // 正文页宽切换时的纯 GPU 亚像素过渡（与全站 `animate_view_dir` 同源：零重排、零灰条、零跳行抖动）
        let surface_node: AnyElement = match &self.page_width_anim {
            Some(anim) => {
                let p = anim.progress.value().clamp(0.0, 1.0);
                let dx = (1.0 - p) * anim.start_dx;
                let alpha = (0.28 + 0.72 * p).clamp(0.28, 1.0);
                motion::offset(
                    dx,
                    0.0,
                    div()
                        .w_full()
                        .flex_none()
                        .when(alpha < 0.995, |d| d.opacity(alpha))
                        .child(surface),
                )
            }
            None => div().w_full().flex_none().child(surface).into_any_element(),
        };

        // 统一右键上下文菜单（原生 ContextMenuExt）+ 记录视口边界供嵌入式视频播放器裁剪跟随
        let scroll_bounds_slot = self.editor_scroll_bounds.clone();
        let scroll_area = div()
            .id("wysiwyg-scroll")
            .track_scroll(&self.scroll_handle)
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .map(|d| match self
                .block_drag_cursor()
                .or_else(|| self.table_ui_cursor())
                .or_else(|| self.footnote_hover_cursor())
            {
                Some(style) => d.cursor(style),
                None => d.cursor_text(),
            })
            .on_hover(cx.listener(|this, hovering: &bool, window, cx| {
                if !*hovering {
                    this.on_editor_scroll_hover_leave(window, cx);
                }
            }))
            .flex()
            .flex_col()
            .on_scroll(cx.listener(|this, _, _, cx| {
                this.cancel_smooth_scroll();
                let was_cursor_pref = this.outline_prefer_cursor.replace(false);
                this.pending_resize_anchor.borrow_mut().take();
                // 所有锚定在文档块上的浮层在滚动后位置都会失配，一并收起；
                // 若大纲高亮状态从光标模式切回 Scroll-Spy，或行内视频正在播放需跟随滚动重算窗口坐标，立即通知重绘。
                let closed = this.close_anchored_overlays();
                if closed
                    || was_cursor_pref
                    || this.playing_video_id.is_some()
                    || this.outline_followed.get() != this.active_outline_block(cx)
                {
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_wysiwyg_mouse_down))
            .on_mouse_move(cx.listener(Self::on_wysiwyg_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_wysiwyg_mouse_up))
            .child(surface_node)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    let target = this.wysiwyg_source_target_at_window_y(ev.position.y);
                    let entries = this.editor_context_menu_entries(target, cx);
                    this.open_context_menu(menu::menu_key("editor", 0), ev.position, entries, cx);
                }),
            );

        // 必须在非滚动外层容器上测量视口边界：挂在 `scroll_area` 上会被 GPUI 累加 `scroll_handle.offset()`，
        // 导致滚动后 `editor_scroll_bounds.bottom()` 上移甚至变负，误把视口内的嵌入式视频播放器裁掉隐藏。
        v_flex()
            .relative()
            .flex_1()
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .on_prepaint(move |bounds, _, _| {
                *scroll_bounds_slot.borrow_mut() = Some(bounds);
            })
            .child(scroll_area)
            .when_some(selection_bar, |d, bar| d.child(bar))
            .when_some(table_bar, |d, bar| d.child(bar))
            .when_some(table_image_bar, |d, bar| d.child(bar))
            .when_some(footnote_popover, |d, pop| d.child(pop))
            .when_some(slash_overlay, |d, ov| d.child(ov))
            .when_some(fence_overlay, |d, ov| d.child(ov))
            .when_some(block_menu_overlay, |d, ov| d.child(ov))
            .when_some(emoji_overlay, |d, ov| d.child(ov))
            .when_some(emoji_ac_overlay, |d, ov| d.child(ov))
            .vertical_scrollbar(&self.scroll_handle)
            .into_any_element()
    }

    /// 状态栏：左边是刚才操作的提示，右边是字数统计。专注、打字机开关在 `Aa` 里，这里不重复。
    pub(super) fn render_status_bar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Self::locale(cx);
        let stats = self.doc_stats();
        let read_min = stats.words.div_ceil(300);
        let mut counts = format!(
            "{}  ·  {}",
            locale.format("stats_words", "count", &stats.words),
            locale.format("stats_chars", "count", &stats.chars),
        );
        // 空文档不显示“约 1 分钟阅读”
        if stats.words > 0 {
            counts.push_str("  ·  ");
            counts.push_str(&locale.format("stats_read_min", "min", &read_min.max(1)));
        }

        StatusBar::new()
            .px(px(14.))
            .bg(transparent_black())
            .border_t_0()
            .text_color(pal.text_dimmed)
            .left(div().child(self.status_notice.clone().unwrap_or_default()))
            .right(div().child(counts))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailsBlockRole {
    None,
    Open {
        close_idx: usize,
        is_open: bool,
    },
    Inner {
        depth: usize,
    },
    Close {
        open_id: u64,
        open_idx: usize,
    },
    Hidden,
}

/// 扫描文档块配对跨块 `<details> ... </details>`（只由文档内容决定，按文档版本缓存），按开块下标排序。
pub(super) fn multiblock_details_spans(doc: &RichDoc) -> Vec<DetailsSpan> {
    let mut stack: Vec<(usize, u64, bool)> = Vec::new();
    let mut spans: Vec<DetailsSpan> = Vec::new();
    for (idx, block) in doc.blocks.iter().enumerate() {
        let RichBlock::HtmlBlock { html, .. } = block else {
            continue;
        };
        if block.video_src().is_some() {
            continue;
        }
        if crate::markdown::html_ast::is_multiblock_details_open(html) {
            let default_open = crate::markdown::html_ast::parse_multiblock_details_open(html)
                .map(|(o, ..)| o)
                .unwrap_or(false);
            stack.push((idx, block.id(), default_open));
        } else if crate::markdown::html_ast::is_multiblock_details_close(html)
            && let Some((open_idx, open_id, default_open)) = stack.pop()
        {
            spans.push(DetailsSpan {
                open_idx,
                close_idx: idx,
                open_id,
                default_open,
                pure_close: crate::markdown::html_ast::is_pure_details_close(html),
            });
        }
    }
    // 外层优先处理，避免内层覆盖外层的隐藏状态
    spans.sort_by_key(|span| span.open_idx);
    spans
}

/// 返回每块在本帧的跨块 `<details>` 折叠显示角色（不改动底层 `RichDoc`）。
#[cfg(test)]
fn compute_multiblock_details_roles(
    doc: &RichDoc,
    open_states: &HashMap<(u64, usize), bool>,
    cur_block: usize,
    editing_html_id: Option<u64>,
) -> Vec<DetailsBlockRole> {
    details_roles_from_spans(doc, &multiblock_details_spans(doc), open_states, cur_block, editing_html_id)
}

/// 由（缓存的）`<details>` 分组和当前展开状态、光标位置算出每块的折叠显示角色。
fn details_roles_from_spans(
    doc: &RichDoc,
    spans: &[DetailsSpan],
    open_states: &HashMap<(u64, usize), bool>,
    cur_block: usize,
    editing_html_id: Option<u64>,
) -> Vec<DetailsBlockRole> {
    let mut roles = vec![DetailsBlockRole::None; doc.blocks.len()];
    for &DetailsSpan { open_idx, close_idx, open_id, default_open, pure_close } in spans {
        if matches!(roles[open_idx], DetailsBlockRole::Hidden) {
            continue;
        }
        let close_id = doc.blocks[close_idx].id();
        let mut is_open = open_states
            .get(&(open_id, 0))
            .copied()
            .unwrap_or(default_open);
        // 搜索命中或光标直接落入折叠块内部/闭合块（或正在编辑闭合 HTML 标签）时自动视为展开，防止光标落入不可见区域
        if (cur_block > open_idx && cur_block <= close_idx)
            || editing_html_id == Some(close_id)
        {
            is_open = true;
        }
        roles[open_idx] = DetailsBlockRole::Open { close_idx, is_open };
        if !is_open {
            for role in &mut roles[open_idx + 1..=close_idx] {
                *role = DetailsBlockRole::Hidden;
            }
        } else {
            for role in &mut roles[open_idx + 1..close_idx] {
                match role {
                    DetailsBlockRole::None => *role = DetailsBlockRole::Inner { depth: 1 },
                    DetailsBlockRole::Inner { depth } => *depth += 1,
                    _ => {}
                }
            }
            if pure_close {
                roles[close_idx] = DetailsBlockRole::Close { open_id, open_idx };
            }
        }
    }
    roles
}

/// 每帧最多顺带首测多少个从没测过的离屏文本块。
///
/// 打开文档时所有块都没测过；以前首帧把它们一次全画出来量高度，等于整篇不做虚拟化：
/// 1MB 文档首帧要排版上万个块、卡住数秒，那一帧冲出的 GB 级缓冲高水位之后也不回落。
/// 现在每帧只多量一小批（离视口近的优先），其余先用估算高度，滚动锚点补偿负责修正位置。
/// 虚拟化每帧离屏首测上限：空闲后台首测取 48 块/帧（与基准一致，大幅减少大文档总渲染帧数）；
/// 动画进行期间由调用方传 0 完全让路，手动滚轮期间降至 4 块/帧保障 120–180Hz 零掉帧。
const FIRST_MEASURE_PER_FRAME: usize = 48;

/// 虚拟化上下预渲染缓冲带（0.45 屏、夹在 260..=520px）：
/// 兼顾快速滚轮不露白与高刷屏（144/180Hz）低每帧排版/绘制开销。
fn virtual_overscan_px(view_h: f32) -> f32 {
    (view_h * 0.45).clamp(260.0, 520.0)
}

/// 计算本帧虚拟化渲染掩码与各块纵向累计位置 `tops`，返回 `(各块是否要画, tops, 是否还有没首测完的块)`：
/// - 普通文本块：从没测过的分批首测（每帧最多 `first_measure_budget` 个），之后状态变更时按需重测、否则复用缓存高度；
/// - 含图片/Mermaid/公式/视频的异步块：开启虚拟化后仅在进入视口上下 1 屏窗口（或被光标/选区钉住）时渲染，
///   彻底避免单张图片加载触发全局 `REFRESH_EPOCH` 递增后把全篇离屏大图全部拉起下载与重排。
///
/// 规划只取决于各块的实测记录（有就用实测高度，没有就用估算并排队首测）、文档内容、估算行高和折叠隐藏；
/// 在屏块每帧排版后都会重量，记录过期的离屏块继续沿用旧高度，进视口后自然重量。
/// 遍历全文（大文档十几万块）的结果记在 `cache.plan` 里：上述输入没变时只重算上一帧以来实测记录有变的那几块，
/// 可见窗口用二分查找定位，纯滚动帧因此与文档大小基本无关。
#[allow(clippy::too_many_arguments)]
fn plan_virtual_blocks(
    doc: &RichDoc,
    cache: &mut MeasureCache,
    env: (u32, u32, u8, u32),
    scroll_top: f32,
    view_h: f32,
    virtual_on: bool,
    line_height: f32,
    pinned_blocks: &[Option<usize>],
    hidden_blocks: &[bool],
    first_measure_budget: usize,
) -> (Vec<bool>, Vec<f32>, bool) {
    let total = doc.blocks.len();
    let is_hidden = |i: usize| hidden_blocks.get(i).copied().unwrap_or(false);

    if cache.env != env {
        // 不清空已有实测高度，仅递增 env_gen：离屏块继续沿用旧实测高度作稳定回退，
        // 避免最大化/缩放瞬间全篇退回粗估高度导致滚动条剧烈跳动，也避免离屏 500 块同时全量重排。
        cache.env = env;
        cache.env_gen = cache.env_gen.wrapping_add(1);
    }

    if cache.blocks.len() > total * 2 + 64 {
        let live: HashSet<u64> = doc.blocks.iter().map(RichBlock::id).collect();
        cache.blocks.prune(|id| live.contains(id));
    }

    let key = PlanKey {
        doc: (
            doc.revision,
            doc.defs_revision,
            total,
            doc.blocks.first().map_or(0, RichBlock::id),
            doc.blocks.last().map_or(0, RichBlock::id),
        ),
        line_height: line_height.to_bits(),
        virtual_on,
        hidden_sig: hidden_signature(hidden_blocks),
    };
    let dirty = cache.blocks.take_dirty();
    let reusable = match (&cache.plan, &dirty) {
        (Some(memo), Some(_)) => memo.key == key,
        _ => false,
    };

    if reusable {
        // 只有个别块的实测记录变了：重算这几块，再重做前缀和
        let mut memo = cache.plan.take().expect("checked above");
        let mut changed = false;
        let mut stale = false;
        for &(id, idx) in dirty.iter().flatten() {
            let Some(b) = doc.blocks.get(idx).filter(|b| b.id() == id) else {
                stale = true;
                break;
            };
            if is_hidden(idx) {
                continue;
            }
            let (height, first) = resolve_block_height(cache, b, line_height, virtual_on);
            if memo.heights[idx].to_bits() != height.to_bits() || memo.first_measure[idx] != first {
                memo.heights[idx] = height;
                memo.first_measure[idx] = first;
                changed = true;
            }
        }
        if !stale {
            if changed {
                fill_tops(&memo.heights, &mut memo.tops);
                let first_measure = &memo.first_measure;
                memo.unmeasured.retain(|&i| first_measure[i]);
            }
            cache.plan = Some(memo);
        }
    } else {
        cache.plan = None;
    }

    if cache.plan.is_none() {
        let mut heights = Vec::with_capacity(total);
        let mut first_measure = Vec::with_capacity(total);
        let mut unmeasured = Vec::new();
        for (i, b) in doc.blocks.iter().enumerate() {
            let (height, first) = if is_hidden(i) {
                (0.0, false)
            } else {
                resolve_block_height(cache, b, line_height, virtual_on)
            };
            if first {
                unmeasured.push(i);
            }
            heights.push(height);
            first_measure.push(first);
        }
        let mut tops = Vec::with_capacity(total + 1);
        fill_tops(&heights, &mut tops);
        cache.plan = Some(PlanMemo { key, heights, tops, first_measure, unmeasured });
    }
    let memo = cache.plan.as_ref().expect("plan filled above");
    let tops = memo.tops.clone();
    let mut render_flags = vec![!virtual_on; total];
    if !virtual_on {
        for (flag, &hidden) in render_flags.iter_mut().zip(hidden_blocks) {
            *flag = !hidden;
        }
    }

    if virtual_on {
        let overscan = virtual_overscan_px(view_h);
        let (lo, hi) = (scroll_top - overscan, scroll_top + view_h + overscan);
        // tops 单调不减：满足 `tops[i + 1] >= lo && tops[i] <= hi` 的块是连续一段
        let start = tops[1..].partition_point(|&bottom| bottom < lo);
        let end = tops[..total].partition_point(|&top| top <= hi);
        for (i, flag) in render_flags.iter_mut().enumerate().take(end).skip(start) {
            *flag = !is_hidden(i);
        }
        // 光标块和它前后一块（上下键要用到它们的排版）、选区锚点块总是画
        for i in pinned_blocks.iter().copied().flatten() {
            if !is_hidden(i)
                && let Some(flag) = render_flags.get_mut(i)
            {
                *flag = true;
            }
        }
        if first_measure_budget == 0 {
            let left = memo.unmeasured.iter().any(|&i| !render_flags[i]);
            return (render_flags, tops, left);
        }
        // 视口附近本来就要画的不占名额；剩下的按离虚拟窗口的距离挑一批顺带首测
        let mut unmeasured: Vec<usize> =
            memo.unmeasured.iter().copied().filter(|&i| !render_flags[i]).collect();
        let distance = |i: usize| {
            let (top, bottom) = (tops[i], tops[i + 1]);
            if bottom < lo { lo - bottom } else if top > hi { top - hi } else { 0.0 }
        };
        if unmeasured.len() > first_measure_budget {
            unmeasured.select_nth_unstable_by(first_measure_budget, |&a, &b| {
                distance(a).total_cmp(&distance(b))
            });
        }
        let left = unmeasured.len() > first_measure_budget;
        for &i in unmeasured.iter().take(first_measure_budget) {
            render_flags[i] = true;
        }
        return (render_flags, tops, left);
    }

    (render_flags, tops, false)
}

/// 单个（未被折叠隐藏的）块本帧采用的高度，以及它是否从没测过、需要首测：
/// 有实测记录就用（哪怕因状态、缩放或出图进度过期——离屏块沿用旧高度最稳，进视口后会重量），否则用估算。
/// 只有从没测过的文本块需要首测（分批进行，见 `FIRST_MEASURE_PER_FRAME`）；异步块只随虚拟窗口按需测。
fn resolve_block_height(
    cache: &MeasureCache,
    b: &RichBlock,
    line_height: f32,
    virtual_on: bool,
) -> (f32, bool) {
    match cache.blocks.get(&b.id()) {
        Some(m) => (m.height, false),
        None => (
            estimate_block_height(b, line_height),
            virtual_on && !block_has_async_content(b),
        ),
    }
}

/// 由各块高度算累计位置：内容列顶部留白 32px，块的位置从这里算起；末尾多一项是总高
fn fill_tops(heights: &[f32], tops: &mut Vec<f32>) {
    tops.clear();
    let mut acc = 32.0f32;
    for &h in heights {
        tops.push(acc);
        acc += h;
    }
    tops.push(acc);
}

/// 折叠隐藏情况的指纹（隐藏块的下标）
fn hidden_signature(hidden_blocks: &[bool]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (i, _) in hidden_blocks.iter().enumerate().filter(|(_, hidden)| **hidden) {
        h = (h ^ i as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^ hidden_blocks.len() as u64
}

/// 含脚注/引用式链接或本身是定义块时绑定 `doc.defs_revision`，确保定义增删改后布局缓存即时失效。
fn block_defs_rev(block: &RichBlock, defs_rev: u64) -> u64 {
    let has_ref = |rt: &RichText| rt.facts().has_ref;
    let depends = match block {
        RichBlock::FootnoteDef { .. } | RichBlock::Definition { .. } => true,
        RichBlock::Table { headers, rows, .. } => {
            headers.iter().chain(rows.iter().flatten()).any(has_ref)
        }
        other => other.rich_text().is_some_and(has_ref),
    };
    if depends { defs_rev } else { 0 }
}

/// 滚动锚定这一帧要挪多少：锚点上方有块高度变了、且偏差超过一个设备像素才挪。
/// 取整留下的零头不随滚动变化，挪了下一帧还在，不能拿它修正，否则会一直往一个方向漂。
fn anchor_correction(delta: f32, above_resized: bool, scale_factor: f32) -> Option<f32> {
    let device_px = 1.0 / scale_factor.max(0.5);
    (above_resized && delta.is_finite() && delta.abs() > device_px.max(0.5) + 0.01).then_some(delta)
}

/// 当上方展开态的 HTML/公式块收起时，提前计算补偿后的目标 `scroll_top`，
/// 保证当前视口内的锚点位置像素级不动、仅刷新滚动条。
pub(in crate::workspace) fn compensated_scroll_top_on_collapse(
    scroll_top: f32,
    expanded_height: f32,
    collapsed_height: f32,
    is_above_anchor: bool,
) -> Option<f32> {
    if !is_above_anchor || scroll_top <= 0.5 {
        return None;
    }
    let delta = collapsed_height - expanded_height;
    if !delta.is_finite() || delta.abs() <= 0.5 {
        return None;
    }
    let next = (scroll_top + delta).max(0.0);
    ((next - scroll_top).abs() > 0.5).then_some(next)
}

/// 整段由 `<sub>...</sub>` 包裹的说明/脚注段落（如 GitHub README 常见的基准环境小字说明），
/// 渲染时应用紧凑小号字号与行高，并随正文列宽自动折行，避免单行原子溢出右边界。
fn is_sub_caption_paragraph(src: &str) -> bool {
    let t = src.trim();
    let bytes = t.as_bytes();
    if bytes.len() < 11 {
        return false;
    }
    if !bytes[..4].eq_ignore_ascii_case(b"<sub") {
        return false;
    }
    let Some(after_tag) = bytes.get(4).copied() else {
        return false;
    };
    if !matches!(after_tag, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
        return false;
    }
    let close_start = bytes.len() - 6;
    if !bytes[close_start..].eq_ignore_ascii_case(b"</sub>") {
        return false;
    }
    let Some(open_end) = t.find('>') else {
        return false;
    };
    if open_end >= close_start {
        return false;
    }
    !t[open_end + 1..close_start]
        .to_ascii_lowercase()
        .contains("</sub>")
}

/// 计算窗口最大化/还原/缩放后锚点在新视口中应保持的纵向距离（距视口顶部，px）：
/// - 原来就在顶部附近（≤ 80px，包括跨顶边的大块）：保持原顶部距离，放大/最大化后依然稳居原位不跳动；
/// - 原来在视口中部且仍能放进新视口安全区：保持原绝对像素距离，零跳动；
/// - 窗口被拉矮导致原绝对位置落到新视口底边之外：按原相对比例 `rel_y * new_view_h` 温和映射进可视安全区，绝不丢失光标。
fn desired_resize_offset(prev_offset_from_top: f32, prev_rel_y: f32, new_view_h: f32) -> f32 {
    if new_view_h <= 40.0 {
        return 0.0;
    }
    let safe_bottom = (new_view_h - 64.0).max(24.0);
    if prev_offset_from_top <= 80.0 {
        prev_offset_from_top.min((new_view_h * 0.45).max(12.0))
    } else if prev_offset_from_top <= safe_bottom {
        prev_offset_from_top
    } else {
        (prev_rel_y.clamp(0.0, 1.0) * new_view_h).clamp(24.0, safe_bottom)
    }
}

#[cfg(test)]
mod virtual_tests {
    use super::*;

    #[test]
    fn scroll_anchor_ignores_rounding_leftovers_that_would_make_an_idle_page_creep() {
        // 125% 缩放下占位取整后和预计位置差一个设备像素（0.8px）：静止时每次光标闪烁都会走到这里
        assert_eq!(anchor_correction(-0.8, false, 1.25), None, "nothing above resized: leave the scroll alone");
        assert_eq!(anchor_correction(-0.8, true, 1.25), None, "one device pixel is rounding, not a layout change");
        assert_eq!(anchor_correction(-1.0, true, 1.0), None);
        assert_eq!(anchor_correction(0.5, true, 2.0), None);
        // 上方的块从估算换成实测、真的变高变矮了：照常修正
        assert_eq!(anchor_correction(-18.4, true, 1.25), Some(-18.4));
        assert_eq!(anchor_correction(2.0, true, 1.0), Some(2.0));
        assert_eq!(anchor_correction(f32::NAN, true, 1.0), None);
        // 同样的偏差如果上方没变化，说明不是排版变化引起的，挪了下一帧还会在
        assert_eq!(anchor_correction(-18.4, false, 1.25), None);
    }

    #[test]
    fn collapsing_html_block_above_viewport_compensates_scroll_without_jumping_anchor() {
        // 上方 HTML 块从 220px 回缩到 55px（-165px），当前滚在 2000px 处单击下方段落：
        // 滚动位置提前调整到 1835px，使视口锚点纹丝不动，仅滚动条长度变化
        assert_eq!(
            compensated_scroll_top_on_collapse(2000.0, 220.0, 55.0, true),
            Some(1835.0)
        );
        // 若滚动条距顶部不足 165px，钳制到 0 不出现负滚动
        assert_eq!(
            compensated_scroll_top_on_collapse(80.0, 220.0, 55.0, true),
            Some(0.0)
        );
        // 回缩块在目标下方时无需改动滚动位置
        assert_eq!(
            compensated_scroll_top_on_collapse(2000.0, 220.0, 55.0, false),
            None
        );
        // 已在顶部时不补偿
        assert_eq!(
            compensated_scroll_top_on_collapse(0.0, 220.0, 55.0, true),
            None
        );
    }

    #[test]
    fn offscreen_async_image_blocks_do_not_rerender_on_refresh_epoch() {
        let mut md = String::from("# Multi-Image Document\n\n");
        for i in 0..20 {
            md.push_str(&format!(
                "## Section {i}\n\nParagraph {i} text.\n\n![shot-{i}](https://example.com/{i}.png)\n\n"
            ));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let env = (1000, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1), None, None];

        // Frame 0 (scroll_top = 0, view_h = 800): 离屏图片块不得被强制渲染
        let (flags0, tops0, _) = plan_virtual_blocks(
            &doc, &mut cache, env, 0.0, 800.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME,
        );
        let image_indices: Vec<usize> = doc
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| block_has_async_content(b).then_some(i))
            .collect();
        assert_eq!(image_indices.len(), 20);
        assert!(flags0[image_indices[0]], "top visible image must render");
        assert!(
            !flags0[*image_indices.last().unwrap()],
            "far off-screen image must NOT render on cold open"
        );

        // 假设最后一个图片块之前被测过（真实高度 450px），且现在用户在顶部（scroll_top = 0）
        let last_idx = *image_indices.last().unwrap();
        let last_block = &doc.blocks[last_idx];
        cache.blocks.insert(
            last_block.id(),
            Measured {
                key: MeasureKey {
                    block_fp: last_block.content_fingerprint(),
                    nest: doc.nest_of(last_idx).to_vec(),
                    edges: quote_edges(&doc, last_idx),
                    state: state_fn(last_idx, last_block.id()),
                    is_collapsible_raw: false,
                    epoch: 1,
                    defs_rev: 0,
                },
                env_gen: cache.env_gen,
                height: 450.0,
            },
        );

        // 顶部某张图解码完成 -> 全局 REFRESH_EPOCH 从 1 增至 2
        let (flags1, tops1, _) = plan_virtual_blocks(
            &doc, &mut cache, env, 0.0, 800.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME,
        );
        assert!(
            !flags1[last_idx],
            "off-screen image block must NOT re-render when global refresh_epoch increments"
        );
        // 离屏块即使 epoch 过期也必须沿用上次实测高度 450px，绝不退回估算值导致文档总高跳动
        assert!(
            ((tops1[last_idx + 1] - tops1[last_idx]) - 450.0).abs() < 0.01,
            "off-screen image block must preserve measured height across epoch bumps (got {}, prev {})",
            tops1[last_idx + 1] - tops1[last_idx],
            tops0[last_idx + 1] - tops0[last_idx]
        );
    }

    #[test]
    fn resize_preserves_top_line_and_offscreen_measured_heights() {
        // 1) 光标原在视口第一行（距顶 24px），最大化后视口增高到 1020px：仍牢牢锚定在距顶 24px
        assert_eq!(desired_resize_offset(24.0, 24.0 / 650.0, 1020.0), 24.0);
        // 2) 窗口高度缩小到 420px，原来在距顶 560px（rel_y = 0.7）的编辑行不会掉出底边，而是温和映射至安全区
        let shrunk = desired_resize_offset(560.0, 0.7, 420.0);
        assert!((24.0..=356.0).contains(&shrunk), "shrunk offset {shrunk} must remain visible");
        // 3) 排版列宽变化时仅递增 env_gen，离屏块保留旧实测高度且不会全篇同时强制重渲染
        let mut md = String::new();
        for i in 0..40 {
            md.push_str(&format!("## Heading {i}\n\nParagraph content line {i} for resize test.\n\n"));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1), None, None];
        let env_narrow = (760, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let env_wide = (820, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let _ = plan_virtual_blocks(&doc, &mut cache, env_narrow, 0.0, 700.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME);
        let far_idx = doc.blocks.len() - 1;
        let far_block = &doc.blocks[far_idx];
        cache.blocks.insert(
            far_block.id(),
            Measured {
                key: MeasureKey {
                    block_fp: far_block.content_fingerprint(),
                    nest: doc.nest_of(far_idx).to_vec(),
                    edges: quote_edges(&doc, far_idx),
                    state: state_fn(far_idx, far_block.id()),
                    is_collapsible_raw: false,
                    epoch: 0,
                    defs_rev: 0,
                },
                env_gen: cache.env_gen,
                height: 220.0,
            },
        );
        let prev_gen = cache.env_gen;
        let (flags_wide, tops_wide, _) =
            plan_virtual_blocks(&doc, &mut cache, env_wide, 0.0, 700.0, true, 25.0, &pinned, &[], FIRST_MEASURE_PER_FRAME);
        assert_eq!(cache.env_gen, prev_gen + 1);
        assert!(
            !flags_wide[far_idx],
            "far off-screen previously-measured block must not force-rerender during resize"
        );
        assert!(
            ((tops_wide[far_idx + 1] - tops_wide[far_idx]) - 220.0).abs() < 0.01,
            "off-screen block must keep prior measured height as stable fallback across resize"
        );
    }

    #[test]
    fn cold_open_measures_offscreen_text_blocks_in_bounded_batches_nearest_first() {
        let mut md = String::new();
        for i in 0..400 {
            md.push_str(&format!("Paragraph {i} with some words to wrap.\n\n"));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let total = doc.blocks.len();
        let mut cache = MeasureCache::default();
        let env = (800, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1)];
        let budget = 48;
        let mut frames = 0;
        loop {
            let (flags, _, left) = plan_virtual_blocks(
                &doc, &mut cache, env, 0.0, 800.0, true, 25.0, &pinned, &[], budget,
            );
            frames += 1;
            let rendered: Vec<usize> = (0..total).filter(|&i| flags[i]).collect();
            // 首帧：视口附近之外最多再画 budget 个，且挑的是紧接着虚拟窗口的那一批
            if frames == 1 {
                assert!(left, "a 400-block document cannot be fully measured in one frame");
                assert!(
                    rendered.windows(2).all(|p| p[1] == p[0] + 1),
                    "first batch must be contiguous with the viewport: {rendered:?}"
                );
                assert!(rendered.len() < 200, "cold open must not render the whole document ({})", rendered.len());
            }
            for i in rendered {
                let b = &doc.blocks[i];
                cache.blocks.insert(
                    b.id(),
                    Measured {
                        key: MeasureKey {
                            block_fp: b.content_fingerprint(),
                            nest: doc.nest_of(i).to_vec(),
                            edges: quote_edges(&doc, i),
                            state: state_fn(i, b.id()),
                            is_collapsible_raw: false,
                            epoch: 0,
                            defs_rev: block_defs_rev(b, doc.defs_revision),
                        },
                        env_gen: cache.env_gen,
                        height: 30.0,
                    },
                );
            }
            if !left {
                break;
            }
            assert!(frames <= total / budget + 2, "progressive measuring must converge");
        }
        assert!(doc.blocks.iter().all(|b| cache.blocks.contains_key(&b.id())));
    }

    #[test]
    fn memoized_plan_matches_full_recompute_across_scrolls_measurements_and_hiding() {
        let mut md = String::new();
        for i in 0..300 {
            md.push_str(&format!("Paragraph {i} with some words to wrap.

"));
            if i % 50 == 7 {
                md.push_str(&format!("![img-{i}](https://example.com/{i}.png)

"));
            }
        }
        let doc = RichDoc::from_markdown(&md, None);
        let total = doc.blocks.len();
        let env = (800, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let key_for = |i: usize| MeasureKey {
            block_fp: doc.blocks[i].content_fingerprint(),
            nest: doc.nest_of(i).to_vec(),
            edges: quote_edges(&doc, i),
            state: [false; 8],
            is_collapsible_raw: false,
            epoch: 0,
            defs_rev: 0,
        };
        let mut cache = MeasureCache::default();
        let mut hidden = vec![false; total];
        // 一串帧：滚动、量出新高度、改已有高度、删记录、折叠隐藏切换
        for frame in 0..60usize {
            let scroll_top = (frame * 997 % 9000) as f32;
            if frame == 30 {
                hidden[10] = true;
                hidden[11] = true;
            }
            if frame == 45 {
                hidden[10] = false;
            }
            let pinned = [Some(frame % total), None];
            let got = plan_virtual_blocks(
                &doc, &mut cache, env, scroll_top, 700.0, true, 25.0, &pinned, &hidden, 16,
            );
            // 对照：同一份实测记录，丢掉规划缓存从头算
            let memo = cache.plan.take();
            let want = plan_virtual_blocks(
                &doc, &mut cache, env, scroll_top, 700.0, true, 25.0, &pinned, &hidden, 16,
            );
            if frame % 3 != 0 {
                cache.plan = memo;
            }
            assert_eq!(got.1, want.1, "tops differ at frame {frame}");
            assert_eq!(got.0, want.0, "render flags differ at frame {frame}");
            assert_eq!(got.2, want.2, "unmeasured-left differs at frame {frame}");
            // 模拟排版回写：画出来的块记下实测高度（随帧变化一点，部分块不变）
            for i in (0..total).filter(|&i| got.0[i]) {
                let height = 20.0 + ((i * 7 + frame / 10) % 13) as f32;
                cache.blocks.insert_at(
                    i,
                    doc.blocks[i].id(),
                    Measured { key: key_for(i), env_gen: cache.env_gen, height },
                );
            }
            if frame == 20 {
                cache.blocks.remove(&doc.blocks[3].id());
            }
        }
        // 纯滚动且所有块都测过：不再有改动，规划被复用
        let tops_before = cache.plan.as_ref().map(|m| m.tops.clone());
        let _ = plan_virtual_blocks(&doc, &mut cache, env, 4321.0, 700.0, true, 25.0, &[], &hidden, 16);
        assert_eq!(cache.plan.as_ref().map(|m| m.tops.clone()), tops_before);
    }

    /// 复杂度回归：首次规划（打开文档）随块数线性增长，滚动帧不能退化成每帧重扫全文再叠加别的开销。
    /// 默认忽略，`cargo test --release -- --ignored scaling_ --test-threads=1` 单独跑。
    #[test]
    #[ignore]
    fn scaling_plan_virtual_blocks_cold_open_and_scroll() {
        use crate::tests::scaling_tests::{assert_scales_linearly, best_of};
        let make = |sections: usize| {
            let mut md = String::new();
            for i in 0..sections {
                md.push_str(&format!("## H{i}\n\nParagraph {i} **b** [l](u).\n\n- item {i}\n\n"));
            }
            RichDoc::from_markdown(&md, None)
        };
        let env = (1000, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let plan = |doc: &RichDoc, cache: &mut MeasureCache, top: f32| {
            let _ = plan_virtual_blocks(doc, cache, env, top, 800.0, true, 25.0, &[], &[], FIRST_MEASURE_PER_FRAME);
        };
        let cold = |doc: &RichDoc| {
            best_of(3, || {
                let mut cache = MeasureCache::default();
                plan(doc, &mut cache, 0.0);
            })
        };
        // 滚动帧：每块都已有实测高度（打开一会儿之后的常态），规划缓存命中，只剩二分定位可见窗口
        let scroll = |doc: &RichDoc| {
            let mut cache = MeasureCache::default();
            plan(doc, &mut cache, 0.0);
            for i in 0..doc.blocks.len() {
                let key = MeasureKey {
                    block_fp: doc.blocks[i].content_fingerprint(),
                    nest: doc.nest_of(i).to_vec(),
                    edges: quote_edges(doc, i),
                    state: [false; 8],
                    is_collapsible_raw: false,
                    epoch: 0,
                    defs_rev: 0,
                };
                let env_gen = cache.env_gen;
                cache.blocks.insert_at(i, doc.blocks[i].id(), Measured { key, env_gen, height: 24.0 });
            }
            plan(doc, &mut cache, 0.0);
            best_of(3, || {
                for f in 0..200usize {
                    plan(doc, &mut cache, (f * 7919 % 50_000) as f32);
                }
            })
        };
        let small = make(5_000);
        let large = make(20_000);
        let cold_large = cold(&large);
        assert_scales_linearly("plan_virtual_blocks cold open", cold(&small), cold_large);
        // 纯滚动帧走规划缓存：只剩二分定位和拷一份结果，应比整篇重新规划便宜得多。
        // 跟同一台机器上的冷规划比，不卡绝对时间；每帧退回整篇重算时两者会差不多。
        let per_frame = scroll(&large) / 200;
        eprintln!("plan_virtual_blocks at 20k sections: cold={cold_large:?} scroll frame={per_frame:?}");
        assert!(
            per_frame * 20 < cold_large,
            "scroll frame {per_frame:?} is not much cheaper than a cold plan {cold_large:?}: the plan memo is not being reused"
        );
    }

    #[test]
    fn multiblock_details_hides_inner_table_and_closer_when_collapsed_and_reveals_when_open() {
        let md = "# Demo\n\n<details>\n<summary>完整基准测试数据</summary>\n\n| A | B |\n| :--- | ---: |\n| x | 1 |\n\n</details>\n\nAfter.\n";
        let doc = RichDoc::from_markdown(md, None);
        // blocks: 0=Heading, 1=Html(<details>), 2=Table, 3=Html(</details>), 4=Paragraph(After.)
        assert_eq!(doc.blocks.len(), 5);
        let open_id = doc.blocks[1].id();
        let mut states = HashMap::new();

        // 默认折叠态：块 2（表格）与块 3（</details>）均隐藏且占 0 高度
        let collapsed_roles = compute_multiblock_details_roles(&doc, &states, 0, None);
        assert_eq!(
            collapsed_roles[1],
            DetailsBlockRole::Open {
                close_idx: 3,
                is_open: false
            }
        );
        assert_eq!(collapsed_roles[2], DetailsBlockRole::Hidden);
        assert_eq!(collapsed_roles[3], DetailsBlockRole::Hidden);
        let hidden: Vec<bool> = collapsed_roles
            .iter()
            .map(|r| matches!(r, DetailsBlockRole::Hidden))
            .collect();
        let mut cache = MeasureCache::default();
        let env = (820, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let (flags, tops, _) =
            plan_virtual_blocks(&doc, &mut cache, env, 0.0, 800.0, true, 25.0, &[Some(0)], &hidden, FIRST_MEASURE_PER_FRAME);
        assert!(flags[1], "details header must render");
        assert!(!flags[2], "collapsed inner table must not render");
        assert!(!flags[3], "collapsed </details> closer must not render");
        assert_eq!(tops[3] - tops[2], 0.0, "collapsed table must occupy 0 height");
        assert_eq!(tops[4] - tops[3], 0.0, "collapsed closer must occupy 0 height");

        // 点击展开态：块 2 为 Inner，块 3 为 Close，两者都渲染并拥有正高度
        states.insert((open_id, 0), true);
        let open_roles = compute_multiblock_details_roles(&doc, &states, 0, None);
        assert_eq!(
            open_roles[1],
            DetailsBlockRole::Open {
                close_idx: 3,
                is_open: true
            }
        );
        assert_eq!(open_roles[2], DetailsBlockRole::Inner { depth: 1 });
        assert_eq!(
            open_roles[3],
            DetailsBlockRole::Close {
                open_id,
                open_idx: 1
            }
        );
    }

    #[test]
    fn sub_caption_detection_and_top_overlap_resize_offset() {
        assert!(is_sub_caption_paragraph(
            "<sub>Intel Core i5-12600KF / 31.8 GB RAM，复现命令：`cargo test`</sub>"
        ));
        assert!(is_sub_caption_paragraph("  <SUB>Caption text</SUB>  "));
        assert!(!is_sub_caption_paragraph("H<sub>2</sub>O is water"));
        assert!(!is_sub_caption_paragraph("<sub>a</sub> middle <sub>b</sub>"));
        // 多字节中文与 4 字节 Emoji 落在第 4 字节或末尾 6 字节边界上时绝不可 panic
        assert!(!is_sub_caption_paragraph("**📁 工作区目录与相对路径**"));
        assert!(!is_sub_caption_paragraph("你好世界，这是一个普通中文段落。"));
        assert!(!is_sub_caption_paragraph("<sub🎉多字节末尾测试📁"));
        assert!(!is_sub_caption_paragraph("<sub>未闭合的中文测试说明段落"));
        // 跨视口顶边的大块（负偏移）与贴顶 0px 锚点不再被错误抬升到 +12px 引起跳动
        assert_eq!(desired_resize_offset(0.0, 0.0, 720.0), 0.0);
        assert_eq!(desired_resize_offset(-36.0, 0.0, 720.0), -36.0);
    }

    #[test]
    fn zero_measure_budget_pauses_offscreen_premeasure_during_animations() {
        let mut md = String::new();
        for i in 0..300 {
            md.push_str(&format!("Paragraph {i} with sample text for animation frame budget.\n\n"));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let env = (820, 15.5f32.to_bits(), 0, 1.0f32.to_bits());
        let pinned = [Some(0), None, Some(1)];
        let (flags_paused, _, left_paused) =
            plan_virtual_blocks(&doc, &mut cache, env, 0.0, 900.0, true, 25.0, &pinned, &[], 0);
        let (flags_idle, _, _) = plan_virtual_blocks(
            &doc,
            &mut cache,
            env,
            0.0,
            900.0,
            true,
            25.0,
            &pinned,
            &[],
            FIRST_MEASURE_PER_FRAME,
        );
        let paused_count = flags_paused.iter().filter(|&&f| f).count();
        let idle_count = flags_idle.iter().filter(|&&f| f).count();
        assert!(left_paused, "unmeasured blocks must stay queued for resume after animation");
        assert_eq!(
            idle_count - paused_count,
            FIRST_MEASURE_PER_FRAME,
            "zero budget must skip all offscreen pre-measure blocks during active animation"
        );
    }
}
