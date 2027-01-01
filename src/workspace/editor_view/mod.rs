//! 所见即所得富文本主画布（虚拟化排版主循环、选区装饰、高度测量、滚动容器）与底部状态栏。

mod block_chrome;
mod block_controls;
mod html_card;
pub(in crate::workspace) mod media_cards;
mod review_rows;
mod static_block;
mod virtual_layout;
pub(super) mod whiteboard_card;

use std::collections::HashMap;
use std::ops::Range;

use gpui_kit::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, StatefulInteractiveElement,
    Styled, TextStyleRefinement, Window, deferred, div, point, px, rgba, transparent_black,
};
use gpui_kit::base::text::editor_host::{Caret, FlowPosition, RenderContext};
use gpui_kit::component::{ElementExt, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::prelude::*;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{LeafAddr, RichBlock, encode_block_leaf_key};
use crate::markdown::style as plugins_md;
use crate::media::{image_cache, mermaid_engine};
use crate::Shell;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::ui::wysiwyg::WysiwygSurface;
use crate::workspace::{MarkdownWorkspace, ops};
use crate::workspace::present::SlideFrame;
use crate::workspace::types::{
    MeasureKey, Measured, ResizeAnchor, RULE_ROW_HEIGHT, TextKey, ViewportAnchor, block_has_async_content,
    flow_margins, quote_edges, virtualization_disabled,
};

use review_rows::{ReviewRows, has_own_surface};
use static_block::{StaticMetrics, static_indent};
use virtual_layout::{
    DetailsBlockRole, FIRST_MEASURE_PER_FRAME, anchor_correction, block_defs_rev,
    desired_resize_offset, details_roles_from_spans, is_sub_caption_paragraph, plan_virtual_blocks,
    virtual_overscan_px,
};
pub(in crate::workspace) use block_controls::LINK_BAR_W;
pub(in crate::workspace) use virtual_layout::compensated_scroll_top_on_collapse;
pub(super) use virtual_layout::multiblock_details_spans;

/// 画出来的块：(块下标, 块 ID, 量高度用的状态, 上外边距, 下外边距, 拖动让位的偏移)；占位为 None
type MeasureMeta = Option<(usize, u64, MeasureKey, f32, f32, f32)>;

/// 按正文字重画一段内容。表格在渲染时就按当前文字样式量列宽，等不到外层 `div` 的字重生效，所以两处都要给；
/// 常规字重和不设一样，不多包一层。
fn with_body_weight(
    weight: &plugins_md::BodyWeight,
    window: &mut Window,
    render: impl FnOnce(&mut Window) -> Option<AnyElement>,
) -> Option<AnyElement> {
    if weight.is_default() {
        return render(window);
    }
    let style = TextStyleRefinement {
        font_weight: Some(weight.weight),
        font_features: Some(weight.features.clone()),
        ..Default::default()
    };
    let el = window.with_text_style(Some(style), render)?;
    Some(weight.apply(div().w_full().min_w_0()).child(el).into_any_element())
}

/// 表格右边放「放大查看」的一条有多宽：按钮加上和表格的间隔
const TABLE_ZOOM_STRIP: f32 = 34.;

fn table_zoom_group(block_id: u64) -> gpui_kit::SharedString {
    format!("table-{block_id}").into()
}

fn is_web_link(href: &str) -> bool {
    let href = href.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"].iter().any(|scheme| href.starts_with(scheme))
}

impl MarkdownWorkspace {
    /// 画所见即所得文档。`slide` 不为空时画的是放映页（见 `workspace::present`）：只画本页的块，
    /// 不画光标、选区、块手柄和各种浮层，按放映画布排版，用放映自己的滚动句柄和测量缓存。
    /// 排正文用的样式、代码高亮、图片来源和链接点击。
    /// `reading` 是只读的放大查看：点一下就打开链接；编辑时点一下是放光标，Ctrl+点击才打开
    fn document_render_context(&self, font_size: f32, reading: bool, cx: &mut Context<Self>) -> RenderContext {
        let locale = Self::locale(cx);
        let dark = cx.global::<Shell>().dark;
        let base_dir = self.asset_base_dir();
        let base_dir_for_links = base_dir.clone();
        let ws_for_links = cx.entity().downgrade();
        let base_rcx = RenderContext::from_app(cx);
        let mut wysiwyg_style =
            plugins_md::wysiwyg_base_text_view_style(base_rcx.style().clone(), font_size, dark);
        // 代码字号默认取主题的固定等宽字号；放映页放大很多，代码要跟着正文一起放大
        if self.presenting() {
            let mut code_block = wysiwyg_style.code_block().clone();
            code_block.text.font_size = Some(px((font_size * 0.875).round()).into());
            wysiwyg_style = wysiwyg_style.with_code_block(code_block);
        }
        base_rcx
            .with_style(wysiwyg_style)
            .with_code_block_highlighter(move |block| {
                block
                    .lang()
                    .or_else(|| block.meta())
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
            // 打开链接：外部网址、工作区相对路径文件、文内 `#标题` 锚点
            .on_link_click(move |url, event, window, cx| {
                let ctrl = event.modifiers().control || event.modifiers().platform;
                if !reading && !ctrl {
                    return;
                }
                let href = url.to_string();
                let base = base_dir_for_links.clone();
                let _ = ws_for_links.update(cx, |this, cx| {
                    if reading && this.image_viewer.as_ref().is_some_and(|v| v.dragged(cx)) {
                        return;
                    }
                    // 要去文档里的别处或另一篇文档：先收起浮层，不然看不到
                    if reading && !is_web_link(&href) {
                        this.close_image_viewer(window, cx);
                    }
                    this.open_document_link(&href, base.as_deref(), window, cx);
                });
            })
    }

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
        // AI 新加或改过、还没审阅的块：整行淡绿底
        let review_marks = if presenting { std::collections::HashSet::new() } else { self.agent_review_block_set() };
        // 审阅时的前后对比：旧版本和整块删掉的内容淡红底显示在旁边，真正变了的字再深一档
        let diff_view = if presenting { None } else { self.agent_diff_view() };
        self.video_viewport_bounds.borrow_mut().clear();
        // 放映时没有光标块：取一个越界下标，所有「光标在这一块」的判断都不成立
        let cur_block = if presenting { self.doc.blocks.len() } else { self.current_block_index() };
        let zoom = slide.map_or_else(|| self.zoom.factor(), |s| s.zoom);
        let base_font = self.base_font_size();
        let font_size = base_font * zoom;
        // 放映页有自己的排版，不跟行高和字重设置走（字号本来也不跟）
        let line_ratio = if presenting { plugins_md::BODY_LINE_HEIGHT } else { self.body_line_height() };
        let line_height = plugins_md::body_line_height(base_font, line_ratio) * zoom;
        let body_weight = self.doc_font_weight();
        // 左侧手柄按默认行高摆在第一行中间，行高变了跟着挪
        let default_line_height = plugins_md::body_line_height(base_font, plugins_md::BODY_LINE_HEIGHT) * zoom;
        let handle_shift = ((line_height - default_line_height) * 0.5).round();
        let col_max_w_f32 = match slide {
            Some(s) => s.canvas_w,
            None => ops::zoom::proportional_col_max_width(self.prefs.page_width, zoom),
        };
        // 正文列左右内边距：编辑时左 14、右 56；放映时左右各留页边距（左边还要扣掉 46px 的块手柄区）
        let (col_pl, col_pr) = match slide {
            Some(s) => ((s.margin_x - 46.0).max(0.0), s.margin_x),
            None => (14.0, 56.0),
        };
        // 正文列里不放正文的总宽：左右内边距 + 块手柄区
        let chrome_w = col_pl + 46.0 + col_pr;
        let measured_rc = slide.map_or_else(|| self.view_cache.measured.clone(), |s| s.measured.clone());

        let rcx = self.document_render_context(font_size, false, cx);

        // 检测当前光标是否位于超链接内（渲染无侵入浮动链接操作条）
        // 正在补全双链的文件名时，浮层占着这个位置，先不显示
        let completing = self.links.autocomplete.is_some();
        let active_link_info = self.cursor_leaf.filter(|_| !presenting && !completing).and_then(|addr| {
            let rt = self.doc.leaf_rich_text(addr)?;
            let (_, _, url) = rt.link_at(self.cursor_head.index)?;
            Some((addr.block_index(), url))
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
        let block_state = |idx: usize, id: u64| -> [bool; 10] {
            let is_html = matches!(self.doc.blocks.get(idx), Some(RichBlock::HtmlBlock { .. }));
            let code_find_here = !presenting && self.code_find.block_id == Some(id);
            [
                if is_html {
                    cur_block == idx && self.editing_html_id == Some(id)
                } else {
                    cur_block == idx
                },
                self.editing_mermaid_id == Some(id),
                self.editing_code_lang_id == Some(id),
                self.playing_video_id == Some(id) || self.editing_video_id == Some(id) || self.transcribing(id).is_some(),
                selected_image_block == Some(idx),
                !presenting && self.collapsed_code_blocks.contains(&id),
                active_link_block == Some(idx),
                self.prefs.show_block_markdown_source && cur_block == idx,
                code_find_here,
                code_find_here && self.code_find.replace_open,
            ]
        };
        let effective_col_w = if view_w > 1.0 {
            view_w.min(col_max_w_f32).round() as u32
        } else {
            0
        };
        let scale_bits = window.scale_factor().to_bits();
        let text_key: TextKey = (font_size.to_bits(), line_height.to_bits(), body_weight.weight.0.to_bits());
        let env = (
            effective_col_w,
            text_key,
            self.prefs.page_width as u8,
            scale_bits,
        );
        let layout_key = (
            effective_col_w,
            view_h.round() as u32,
            text_key,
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
                            painted_block_top: None,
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
            self.tick_table_motion(window);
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
        // 本帧画出来的块
        let mut shown_blocks: Option<Range<usize>> = None;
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

        // 某块自己有没有对比底色；某块最上（最下）一行是不是对比行
        let review_tinted = |id: u64| {
            review_marks.contains(&id)
                || diff_view.as_ref().is_some_and(|v| !v.ghosts(id, true).is_empty() || !v.ghosts(id, false).is_empty())
        };
        let review_edge = |i: usize, top: bool| {
            diff_view.as_ref().is_some_and(|v| {
                self.doc.blocks.get(i).map(RichBlock::id).is_some_and(|id| {
                    review_marks.contains(&id) || !v.ghosts(id, top).is_empty()
                })
            })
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
            } else if let RichBlock::CodeBlock { code, .. } = block
                && block.is_carousel()
            {
                // 列宽减左右手柄区、块自己的缩进、卡片边框和内边距
                let indent = static_indent(block, self.doc.nest_of(idx), marker_col);
                let width = ((if view_w > 1.0 { view_w.min(col_max_w_f32) } else { col_max_w_f32 })
                    - chrome_w - indent - 30.0)
                    .max(160.0);
                let metrics = StaticMetrics { font_size, line_height, body_weight: &body_weight, marker_col, zoom, base_dir: base_dir_for_html.as_deref() };
                self.render_carousel_card(block_id, code, &metrics, &rcx, width, pal, dark, locale, window, cx)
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
                let card = self.render_toc_card(block_id, toc_window, line_height, pal, locale, cx);
                body_weight.apply(div().w_full().min_w_0()).child(card).into_any_element()
            } else {
                let Some(node) = maybe_node else {
                    continue;
                };
                let is_folded_code = !presenting
                    && matches!(block, RichBlock::CodeBlock { .. })
                    && !block.is_card_block()
                    && self.collapsed_code_blocks.contains(&block_id);
                let table_motion = (!presenting && matches!(block, RichBlock::Table { .. }))
                    .then(|| {
                        with_body_weight(&body_weight, window, |window| {
                            self.render_table_motion(block_id, &node, &rcx, font_size, pal, dark, window, cx)
                        })
                    })
                    .flatten();
                if is_folded_code {
                    div().into_any_element()
                } else if let Some(preview) = table_motion {
                    preview
                } else {
                    // 逐块渲染时每块都算“第一块”，分割线上方不留白、下方却留 1.6 倍字号，上窄下宽；
                    // 分割线按最后一块画（不加下方留白），上下间距统一交给 block_margins
                    let is_rule = matches!(block, RichBlock::ThematicBreak { .. });
                    let flow = FlowPosition::at(&[&node], 0, is_rule || idx + 1 == total);
                    let el = with_body_weight(&body_weight, window, |window| {
                        Some(node.render_with_id(("rich-blk", block_id), flow, &rcx, window, cx))
                    })
                    .unwrap_or_else(|| div().into_any_element());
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
                let hint_el = body_weight
                    .apply(div())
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
                    motion::fade_in(hint_el, ("empty-hint-fade", self.focus_block_anim_epoch))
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

            // 记下表格外框的位置，行列把手按它对齐（首列居中/右对齐时光看文字推不出左边界）。
            // 右边正文外的空档里放「放大查看」，不挡表头和行列把手；表头滚出去以后停在看得见的最上面
            if matches!(block, RichBlock::Table { .. }) {
                let frames = self.table_frames.clone();
                rendered = div()
                    .w_full()
                    .min_w_0()
                    .relative()
                    .group(table_zoom_group(block_id))
                    .child(rendered)
                    .on_prepaint(move |bounds, _, _| {
                        frames.borrow_mut().insert(block_id, bounds);
                    })
                    .when(!presenting && self.table_ui.drag.is_none(), |d| {
                        let height = self.table_frames.borrow().get(&block_id).map_or(0., |b| f32::from(b.size.height));
                        let hidden_above = scroll_top - tops.get(idx).copied().unwrap_or(0.) - mt_px;
                        let top = (hidden_above + 6.).min(height - 32.).max(2.);
                        d.child(self.table_zoom_strip(block_id, top, pal, locale, cx))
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

            rendered = self.wrap_code_and_raw_card(block, block_id, rendered, is_cursor_in_this, pal, locale, window, cx);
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
                // 只有第一行就是正文的块才挪，标题和各种卡片的第一行不随行高变
                let text_line = match block {
                    RichBlock::Paragraph { content, .. } => content.sole_image().is_none(),
                    RichBlock::BulletListItem { .. }
                    | RichBlock::OrderedListItem { .. }
                    | RichBlock::TaskListItem { .. }
                    | RichBlock::Blockquote { .. } => true,
                    _ => false,
                };
                let handle_top = if text_line { 1.0 + handle_shift } else { 1.0 };
                self.render_block_gutter_handle(
                    idx, block, block_id, is_empty_para, handle_active, &numbering, font_size, marker_col, indent_px, handle_top, pal, cx,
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
                // 带对比底色的块加深自己的底色来示意，不另外盖一层
                let agent = if diff_view.is_some() && review_tinted(block_id) { 0.0 } else { agent };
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

            // 新加或改过的块整行淡绿底，改前的内容在上面、淡红底；和上下块的改动挨着时底色连成一片。
            // 关掉前后对比时只留左侧细条
            let review_mark = review_marks.contains(&block_id);
            let (ghosts_above, ghosts_below) =
                diff_view.as_ref().map_or((&[][..], &[][..]), |v| (v.ghosts(block_id, true), v.ghosts(block_id, false)));
            let has_diff = review_mark || !ghosts_above.is_empty() || !ghosts_below.is_empty();
            let mut gutter_handle = gutter_handle;
            let body_handle = if has_diff { gutter_handle.take() } else { None };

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
                    if has_diff {
                        let boost = self.agent_flash_intensity(block_id, std::time::Instant::now());
                        let rows = ReviewRows {
                            above: ghosts_above,
                            below: ghosts_below,
                            marked: review_mark,
                            card: has_own_surface(block),
                            tint: diff_view.is_some(),
                            // 上一块的最后一行、下一块的第一行也是改动时，中间的外边距一起铺上底色
                            joined_above: idx.checked_sub(1).is_some_and(|i| review_edge(i, false)).then_some(mt_px),
                            joined_below: review_edge(idx + 1, true).then_some(mb_px),
                            indent: indent_px,
                            boost,
                        };
                        let metrics = StaticMetrics { font_size, line_height, body_weight: &body_weight, marker_col, zoom, base_dir: base_dir_for_html.as_deref() };
                        self.render_review_rows(rows, body, body_handle, &metrics, &rcx, pal, locale, window, cx)
                    } else {
                        body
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
            shown_blocks = Some(shown_blocks.map_or(idx, |r| r.start)..idx + 1);
        }

        // 构造选区、IME 组合态与查找高亮 decorations
        let mut decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>> = HashMap::new();
        if let Some(v) = &diff_view {
            for (key, ranges) in &v.inserts {
                decorations.entry(*key).or_default().extend(ranges.iter().map(|r| (r.clone(), pal.diff_added_word)));
            }
            for (key, ranges) in &v.deletes {
                decorations.entry(*key).or_default().extend(ranges.iter().map(|r| (r.clone(), pal.diff_removed_word)));
            }
            for g in v.above.values().chain(v.below.values()).flatten() {
                let key = encode_block_leaf_key(g.old.block.id());
                decorations.entry(key).or_default().extend(g.marked.iter().map(|r| (r.clone(), pal.diff_removed_word)));
            }
        }
        // 只管画出来的块：大文档里宽泛的查询可能有几十万处命中
        if let Some(shown) = shown_blocks.clone().filter(|_| !presenting) {
            let hits = &self.find.hits;
            let first = hits.partition_point(|h| h.block_index < shown.start);
            let last = hits.partition_point(|h| h.block_index < shown.end);
            let mut hit_idx = first;
            for leaf in hits[first..last].chunk_by(|a, b| a.addr == b.addr) {
                let ranges = leaf.iter().map(|h| h.byte_range.clone()).collect();
                let marks = decorations.entry(leaf[0].leaf_key).or_default();
                for range in self.doc.shown_hit_ranges(leaf[0].addr, ranges) {
                    let color = if hit_idx == self.find.current { pal.active_match_bg } else { pal.match_bg };
                    marks.push((range, color));
                    hit_idx += 1;
                }
            }
        }
        if !presenting
            && let Some(block_id) = self.code_find.block_id
            && let Some(idx) = self.block_index_of(block_id)
            && let Some(leaf_key) = self.doc.leaf_key_for(LeafAddr::Block(idx))
        {
            for (hit_idx, range) in self.code_find.hits.iter().enumerate() {
                let color = if hit_idx == self.code_find.current {
                    pal.active_match_bg
                } else {
                    pal.match_bg
                };
                decorations
                    .entry(leaf_key)
                    .or_default()
                    .push((range.clone(), color));
            }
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
            } else if self.asr.is_dictating()
                && let Some(anchor) = &self.asr.anchor
                && anchor.matches(self.active_tab_id(), Some(addr), self.doc.revision)
                && let Some(marked) = &anchor.marked_range
                && !marked.is_empty()
            {
                // 行内语音听写未定稿区间：轻柔强调色底纹（定稿自动消退），不与中文 IME 黄色冲突
                let asr_color: Hsla = pal.accent.opacity(if dark { 0.22 } else { 0.11 });
                decorations
                    .entry(key)
                    .or_default()
                    .push((marked.clone(), asr_color));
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
                    text_key,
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
                                    painted_block_top: None,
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
                        // 光标坐标是上一帧的，和这一帧差着上次修正的滚动量：只取它在块里的位置，加到这一帧的块顶上，
                        // 否则每帧都会把同一段偏差再修一遍
                        let block_top = slot.and_then(|s| bounds.get(s)).map(|b| f32::from(b.top()));
                        let caret_in_block = ra
                            .painted_block_top
                            .zip(target_key)
                            .zip(ra.anchor.caret_offset)
                            .and_then(|((painted_top, key), off)| {
                                let geoms = geoms_for_anchor.borrow();
                                Some(f32::from(geoms.get(&key)?.position_for_caret(Caret::new(off)).y) - painted_top)
                            })
                            .unwrap_or(ra.anchor.caret_in_block);
                        let actual_y = block_top.map(|top| top + caret_in_block);
                        // 第一帧还不知道光标在新排版里的位置，至少再排一帧
                        let settled = ra.painted_block_top.is_some();
                        ra.painted_block_top = block_top;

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
                            if ra.remaining_frames == 0 || (settled && !moved && !above_resized) {
                                *resize_anchor_sink.borrow_mut() = None;
                            } else {
                                *resize_anchor_sink.borrow_mut() = Some(ra);
                                // 正在绘制，`refresh` 不起作用，要排到下一帧
                                window.request_animation_frame();
                            }
                        } else {
                            ra.remaining_frames = ra.remaining_frames.saturating_sub(1);
                            if ra.remaining_frames == 0 {
                                *resize_anchor_sink.borrow_mut() = None;
                            } else {
                                *resize_anchor_sink.borrow_mut() = Some(ra);
                                // 正在绘制，`refresh` 不起作用，要排到下一帧
                                window.request_animation_frame();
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
                                    let block_top = measure_metas
                                        .iter()
                                        .position(|m| m.as_ref().is_some_and(|(bi, ..)| *bi == addr.block_index()))
                                        .and_then(|i| bounds.get(i))
                                        .map_or(y, |b| f32::from(b.top()));
                                    ViewportAnchor {
                                        layout_key: painted_layout_key,
                                        doc_rev: doc_rev_for_anchor,
                                        block_idx: addr.block_index(),
                                        leaf_addr: Some(addr),
                                        caret_offset: Some(off),
                                        caret_in_block: y - block_top,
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
                                            caret_in_block: 0.0,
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
            let spelling = if presenting { None } else { self.spelling_overlay(shown_blocks.unwrap_or_default(), pal.diff_removed, cx) };
            (table.is_some() || slot.is_some() || gutter.is_some() || spelling.is_some()).then(|| -> crate::ui::wysiwyg::SurfaceOverlay {
                Box::new(move |geo, window, cx| {
                    if let Some(gutter) = gutter {
                        gutter(geo, window, cx);
                    }
                    if let Some(spelling) = spelling {
                        spelling(geo, window, cx);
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
        let table_bar = self.render_table_floating_bar(window, cx);
        let table_image_bar = self.render_table_image_floating_bar(window, cx);
        let table_link_bar = self.render_table_link_floating_bar(window, cx);
        let footnote_popover = self.render_footnote_popover(pal, window, cx);
        let slash_overlay = self.render_slash_overlay(pal, window, cx);
        let fence_overlay = self.render_fence_overlay(pal, window, cx);
        let block_menu_overlay = self.render_block_menu_overlay(pal, window, cx);
        let emoji_overlay = self.render_emoji_picker_overlay(pal, window, cx);
        let emoji_ac_overlay = self.render_emoji_autocomplete_overlay(pal, window, cx);
        let wiki_ac_overlay = self.render_wiki_autocomplete_overlay(pal, window, cx);

        // 正文页宽切换时的纯 GPU 亚像素过渡（与全站 `animate_view_dir` 同源：零重排、零灰条、零跳行抖动）
        let surface_node: AnyElement = match &self.page_width_anim {
            Some(anim) => {
                let alpha = anim.opacity();
                motion::offset(
                    anim.dx(),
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

        // 右键菜单（见 editor_menu.rs）+ 记录视口边界供嵌入式视频播放器裁剪跟随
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
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, event, _, cx| this.table_ui_mouse_up_out(event, cx)))
            .child(surface_node)
            // 排在正文后面：用的是正文本帧刚量好的位置
            .children(self.render_upload_layer(pal, cx))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(Self::on_wysiwyg_right_mouse_down),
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
            .when_some(table_link_bar, |d, bar| d.child(bar))
            .when_some(footnote_popover, |d, pop| d.child(pop))
            .when_some(slash_overlay, |d, ov| d.child(ov))
            .when_some(fence_overlay, |d, ov| d.child(ov))
            .when_some(block_menu_overlay, |d, ov| d.child(ov))
            .when_some(emoji_overlay, |d, ov| d.child(ov))
            .when_some(emoji_ac_overlay, |d, ov| d.child(ov))
            .when_some(wiki_ac_overlay, |d, ov| d.child(ov))
            .vertical_scrollbar(&self.scroll_handle)
            .into_any_element()
    }

    /// 表格右边那一条空档：鼠标在表格上或在这一条里时露出「放大查看」
    fn table_zoom_strip(&self, block_id: u64, top: f32, pal: Palette, locale: Locale, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .id(("table-zoom-strip", block_id))
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(-TABLE_ZOOM_STRIP))
            .w(px(TABLE_ZOOM_STRIP))
            .opacity(0.)
            .group_hover(table_zoom_group(block_id), |s| s.opacity(1.))
            .hover(|s| s.opacity(1.))
            .child(
                media_cards::zoom_btn(("table-zoom", block_id), locale.text("image_zoom"), pal, cx)
                    .top(px(top))
                    .right_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| this.open_table_viewer(block_id, window, cx))),
            )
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
            .left(div().child(self.upload_status_text(locale).or_else(|| self.status_notice.clone()).unwrap_or_default()))
            .right(div().child(counts))
    }
}
