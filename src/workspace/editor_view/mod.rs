//! 所见即所得富文本主画布（虚拟化排版主循环、选区装饰、高度测量、滚动容器）与底部状态栏。

mod block_chrome;
mod block_controls;
mod media_cards;

use super::*;

impl MarkdownWorkspace {
    pub(super) fn render_wysiwyg_document(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let dark = cx.global::<Shell>().dark;
        let base_dir = self.asset_base_dir();
        let base_dir_for_video = base_dir.clone();
        self.video_viewport_bounds.borrow_mut().clear();
        let cur_block = self.current_block_index();
        let font_size = self.font_size();
        let line_height = plugins_md::body_line_height(font_size);

        let base_rcx = RenderContext::from_app(cx);
        let wysiwyg_style =
            plugins_md::wysiwyg_base_text_view_style(base_rcx.style().clone(), font_size, dark);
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
            .with_image_source(move |uri| plugins_md::resolve_image_source(uri, base_dir.as_deref()))
            .with_body_font_size(px(font_size))
            // Ctrl+点击在浏览器打开链接；普通点击直接原地落标编辑（并自动弹出链接操作卡片）
            .on_link_click(|url, event, _window, cx| {
                if event.modifiers().control || event.modifiers().platform {
                    cx.open_url(url);
                }
            });

        // 光标处露出的语法符号画成灰色
        let rcx = match self.doc.revealed_markers() {
            Some((key, ranges)) => rcx.with_foreground_ranges(
                key,
                ranges.into_iter().map(|r| (r, pal.text_dimmed)).collect(),
            ),
            None => rcx,
        };

        // 检测当前光标是否位于超链接内（渲染无侵入浮动链接操作条）
        let active_link_info = self.cursor_leaf.and_then(|addr| {
            let rt = self.doc.leaf_rich_text(addr)?;
            let (range, _text, url) = rt.link_at(self.cursor_head.index)?;
            Some((addr.block_index(), addr, range, url))
        });

        // ---- 虚拟化：只画视口上下各一屏以内的块，其余换成量好高度的占位 ----
        // 文本块首次或状态变化时会实测一次；含图片/Mermaid/公式的异步块仅在进入虚拟窗口后才渲染与加载，
        // 避免单张图就绪触发全局 epoch 递增时把整篇文档离屏图片全部唤醒重排。
        image_cache::begin_render_frame();
        let total = self.doc.blocks.len();
        let viewport = self.scroll_handle.bounds();
        let view_h = f32::from(viewport.size.height);
        let effective_view_h = if view_h > 1.0 {
            view_h
        } else {
            f32::from(window.viewport_size().height).max(600.0)
        };
        let scroll_top = -f32::from(self.scroll_handle.offset().y);
        let virtual_on = effective_view_h > 1.0 && !virtualization_disabled();
        let epoch = image_cache::refresh_epoch();
        let active_link_block = active_link_info.as_ref().map(|(bi, ..)| *bi);
        let anchor_block = self.anchor_leaf.map(LeafAddr::block_index);
        let selected_image_block = self.selected_image.map(|(addr, _)| addr.block_index());
        let block_state = |idx: usize, id: u64| -> [bool; 7] {
            [
                cur_block == idx,
                self.editing_mermaid_id == Some(id),
                self.editing_code_lang_id == Some(id),
                self.playing_video_id == Some(id) || self.editing_video_id == Some(id),
                selected_image_block == Some(idx),
                self.collapsed_code_blocks.contains(&id),
                active_link_block == Some(idx),
            ]
        };
        let env = (
            f32::from(viewport.size.width).round() as u32,
            font_size.to_bits(),
            self.prefs.wide_paper,
        );
        let pinned_blocks = [
            Some(cur_block),
            cur_block.checked_sub(1),
            Some(cur_block + 1),
            anchor_block,
            selected_image_block,
        ];
        let (mut render_flags, tops) = {
            let mut cache = self.measured.borrow_mut();
            plan_virtual_blocks(
                &self.doc,
                &mut cache,
                env,
                scroll_top,
                effective_view_h,
                virtual_on,
                epoch,
                line_height,
                &pinned_blocks,
                &block_state,
            )
        };
        *self.block_tops.borrow_mut() = tops.clone();
        // 拖着的块会滑到落点那里当空位，哪怕原位置已经滚出视口也要画
        let drag_span = self.block_drag_span();
        for i in drag_span.clone().into_iter().flatten() {
            if let Some(flag) = render_flags.get_mut(i) {
                *flag = true;
            }
        }
        self.tick_block_motion(window);
        if self.reveal_after_render.take() {
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    if this.ensure_caret_visible() {
                        cx.notify();
                    }
                });
            });
        }

        let host_blocks = self.doc.build_editor_host_blocks(&render_flags);
        let numbering = self.doc_display_numbers();
        // 列表标记列的基础宽度，也是每层缩进的宽度
        let marker_col = (font_size * 1.6).round();
        let is_blank_doc = self.doc.blocks.len() == 1
            && matches!(&self.doc.blocks[0], RichBlock::Paragraph { content, .. } if content.is_empty());
        let mut rendered_items: Vec<AnyElement> = Vec::with_capacity(host_blocks.len() * 2 + 2);
        // 和 rendered_items 一一对应：画出来的块记下（块 ID、量高度用的状态、上外边距、下外边距、拖动让位的偏移），占位记 None
        let mut measure_metas: Vec<Option<(u64, MeasureKey, f32, f32, f32)>> = Vec::with_capacity(host_blocks.len() * 2 + 2);
        // 和 rendered_items 一一对应：本帧按 tops 预计的外框顶部（相对内容列），排版后用来做滚动锚定
        let mut planned_tops: Vec<f32> = Vec::with_capacity(host_blocks.len() * 2 + 2);
        let mut next_unplaced = 0usize;
        // 上一块什么都没画（没有节点）时：去掉它的记录，按 0 高度记下
        let settle_empty = |items: &Vec<AnyElement>,
                            metas: &mut Vec<Option<(u64, MeasureKey, f32, f32, f32)>>,
                            planned: &mut Vec<f32>| {
            if metas.len() > items.len() {
                planned.pop();
                if let Some(Some((id, key, ..))) = metas.pop() {
                    self.measured.borrow_mut().blocks.insert(id, Measured { key, height: 0.0 });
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
            let block = &self.doc.blocks[idx];
            let block_id = block.id();
            let (mt_px, mb_px) = flow_margins(&self.doc, idx);
            let drag_source = drag_span.as_ref().is_some_and(|r| r.contains(&idx));
            let (shift_dx, shift_dy) = self.block_draw_offset(block_id, drag_source);
            // 浮成卡片的块画在最上层（排版位置不变）
            let lift = self.block_card_lift(block_id);
            let on_top = |el: AnyElement| if lift > 0.0 { deferred(el).with_priority(1).into_any_element() } else { el };
            // 卡片类（流程图/视频/目录）自己带外边距，外面包一层挪位置：量高度时外边距算在这一层里
            let card_shift = |el: AnyElement| {
                on_top(div().relative().w_full().left(px(shift_dx)).top(px(shift_dy)).child(el).into_any_element())
            };
            planned_tops.push(tops[idx]);
            measure_metas.push(Some((
                block_id,
                MeasureKey {
                    block: block.clone(),
                    nest: self.doc.nest_of(idx).to_vec(),
                    edges: quote_edges(&self.doc, idx),
                    state: block_state(idx, block_id),
                    epoch: if matches!(block, RichBlock::Toc { .. }) {
                        self.doc.revision
                    } else if block_has_async_content(block) {
                        epoch
                    } else {
                        0
                    },
                },
                mt_px,
                mb_px,
                shift_dy,
            )));
            let dimmed = self.prefs.focus_mode && cur_block != idx;
            let is_cursor_in_this = cur_block == idx;
            let is_empty_para =
                matches!(block, RichBlock::Paragraph { content, .. } if content.is_empty());

            if let RichBlock::CodeBlock { code, .. } = block {
                if block.is_mermaid() {
                    zero_card_margins(&mut measure_metas);
                    rendered_items.push(card_shift(self.render_mermaid_card(block_id, code, dimmed, mt_px, mb_px, pal, dark, locale, cx)));
                    continue;
                }
            }

            if let Some(video_src) = block.video_src() {
                zero_card_margins(&mut measure_metas);
                rendered_items.push(card_shift(self.render_video_card(block, block_id, video_src, &base_dir_for_video, dimmed, mt_px, mb_px, pal, locale, cx)));
                continue;
            }

            let mut rendered = if let RichBlock::Toc { .. } = block {
                self.render_toc_card(block_id, pal, locale, cx)
            } else {
                let Some(node) = maybe_node else {
                    continue;
                };
                let is_folded_code = matches!(block, RichBlock::CodeBlock { .. })
                    && !block.is_mermaid()
                    && self.collapsed_code_blocks.contains(&block_id);
                if is_folded_code {
                    div().into_any_element()
                } else {
                    // 逐块渲染时每块都算“第一块”，分割线上方不留白、下方却留 1.6 倍字号，上窄下宽；
                    // 分割线按最后一块画（不加下方留白），上下间距统一交给 block_margins
                    let is_rule = matches!(block, RichBlock::ThematicBreak { .. });
                    let flow = FlowPosition::at(&[&node], 0, is_rule || idx + 1 == total);
                    node.render_with_id(("rich-blk", block_id), flow, &rcx, window, cx)
                }
            };

            // 每个聚焦的空段落行（及空白文档首行）显示内联占位提示：「输入 / 快速插入内容」
            if is_empty_para
                && (is_cursor_in_this || is_blank_doc)
                && self.slash_menu.is_none()
                && self.fence_menu.is_none()
                && self.ime_marked_range.is_none()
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
                            .text_size(px(font_size))
                            .line_height(px(line_height))
                            .text_color(pal.text_dimmed.opacity(0.68))
                            .child(locale.text("empty_line_hint")),
                    )
                    .into_any_element();
            } else if let RichBlock::Heading { level, content, .. } = block {
                if content.is_empty() && self.ime_marked_range.is_none() {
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
            let card_backdrop = self.block_card_backdrop(idx, block_id, pal, dark);

            rendered = self.wrap_code_and_raw_card(block, block_id, rendered, is_cursor_in_this, pal, locale, cx);
            rendered = self.render_math_block_card(idx, block, block_id, rendered, is_cursor_in_this, font_size, pal, window, cx);
            rendered = self.wrap_block_list_and_quote(idx, block, rendered, &nest, &numbering, font_size, line_height, marker_col, pal);
            let (row_group, gutter_handle) = self.render_block_gutter_handle(
                idx, block, block_id, is_empty_para, is_cursor_in_this, &numbering, font_size, marker_col, indent_px, pal, cx,
            );

            let mut item_box = div()
                .id(("blk-row", block_id))
                .group(row_group)
                .relative()
                .w_full()
                .min_w_0()
                .pl(px(46. + indent_px))
                .mt(mt)
                .mb(mb)
                .when(dimmed, |d| d.opacity(0.30))
                // 拖动让位、卡片跟着指针：只挪画的位置，不改排版
                .when(shift_dx != 0.0 || shift_dy != 0.0, |d| d.left(px(shift_dx)).top(px(shift_dy)))
                .when_some(card_backdrop, |d, c| d.child(c))
                .when_some(gutter_handle, |d, h| d.child(h))
                .child(if heading_divider {
                    div()
                        .pb(px(6.))
                        .border_b_1()
                        // 浮成卡片时不画分隔线，标题字在卡片正中
                        .border_color(if lift > 0.0 { gpui_kit::transparent_black() } else { pal.subtle_border })
                        .child(rendered)
                        .into_any_element()
                } else {
                    rendered
                });

            item_box = self.attach_block_inline_bars(item_box, idx, block_id, &active_link_info, pal, locale, cx);
            if let Some(glow) = self.block_glow_overlay(block, dark) {
                item_box = item_box.child(glow);
            }

            rendered_items.push(on_top(item_box.into_any_element()));
        }

        // 构造选区、IME 组合态与查找高亮 decorations
        let mut decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>> = HashMap::new();
        for (hit_idx, hit) in self.search_hits.iter().enumerate() {
            let color = if hit_idx == self.current_hit {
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
        if let Some((start, end)) = self.cross_selection() {
            for (key, _, range) in self.doc.selection_spans(start, end) {
                if !range.is_empty() {
                    decorations.entry(key).or_default().push((range, sel_color));
                }
            }
        }
        let mut caret_for_paint: Option<(u64, Caret)> = None;
        if let Some(addr) = self.cursor_leaf {
            if let Some(key) = self.doc.leaf_key_for(addr) {
                let sel = self.selected_byte_range();
                if !sel.is_empty() && self.cross_selection().is_none() {
                    decorations.entry(key).or_default().push((sel, sel_color));
                }
                if let Some(marked) = &self.ime_marked_range {
                    if !marked.is_empty() {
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
                }
                caret_for_paint = Some((key, self.cursor_head));
            }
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
        // 滚动锚定：离屏块（尤其是图片、公式）只有进入虚拟窗口才实测，视口上方的块从估算高度换成实测高度时，
        // 下面的内容会整体挪动。排版后对比视口里第一个块的实际位置和预计位置，按差值修正滚动位置，正在看的内容不跳。
        // 平滑滚动和跳转自己会对齐目标，期间不插手；在顶部时上方没有块，也不需要。
        // 只在锚点上方有块这一帧高度变了时才修正：占位按设备像素取整，和预计位置会差不到一个设备像素，
        // 这个差和滚动位置无关，滚多少都消不掉，每帧都修就会跟着光标闪烁一点点往上滚
        let anchor_scroll = (virtual_on
            && scroll_top > 0.5
            && self.scroll_anim_target.is_none()
            && self.pending_scroll_leaf.is_none())
        .then(|| self.scroll_handle.clone());
        let measured_sink = self.measured.clone();

        let pad_bottom = if self.prefs.typewriter_mode {
            px(340.)
        } else {
            px(96.)
        };
        let col_max_w = if self.prefs.wide_paper {
            px(1100.)
        } else {
            px(820.)
        };

        // 满幅阅读平面：居中排版列，左侧 14px + 每块 46px 手柄区 = 60px 视觉边距
        let content_left = self.content_left.clone();
        let content_right = self.content_right.clone();
        // 注意不能给这一列用 on_prepaint：它会插一个子元素在最前面，
        // 下面按下标对应块的高度测量就全错位了（虚拟化算错，滚动时出现大片空白）
        let content_column = v_flex()
            .w_full()
            .max_w(col_max_w)
            .min_w_0()
            .min_h(px(620.))
            .pl(px(14.))
            .pr(px(56.))
            .pt(px(32.))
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
                if let Some(first) = bounds.first() {
                    content_left.set(f32::from(first.left()) + 46.);
                    content_right.set(f32::from(first.right()));
                }
                let outer_top = |i: usize| -> Option<f32> {
                    let b = bounds.get(i)?;
                    // 让位偏移只挪了画的位置，量的时候扣掉
                    let (mt, dy) = match measure_metas.get(i)? {
                        Some((_, _, mt, _, dy)) => (*mt, *dy),
                        None => (0.0, 0.0),
                    };
                    Some(f32::from(b.top()) - mt - dy)
                };
                let mut cache = measured_sink.borrow_mut();
                // 记下这一帧哪些块的实测高度变了（新进虚拟窗口、估算换成实测、内容变高变矮）
                let mut resized = vec![false; measure_metas.len()];
                for (i, meta) in measure_metas.iter().enumerate() {
                    let (Some((id, key, mt, mb, dy)), Some(b)) = (meta, bounds.get(i)) else {
                        continue;
                    };
                    let this_top = f32::from(b.top()) - mt - dy;
                    let height = match outer_top(i + 1) {
                        Some(next_top) => next_top - this_top,
                        None => f32::from(b.size.height) + mt + mb,
                    }
                    .max(0.0);
                    let old = cache.blocks.insert(*id, Measured { key: key.clone(), height });
                    resized[i] = old.is_none_or(|m| (m.height - height).abs() > 0.01);
                }
                drop(cache);
                if let Some(scroll) = anchor_scroll.as_ref() {
                    let view_top = scroll.bounds().top();
                    // 第一个子元素就在内容列顶部，实际位置和预计位置一定一致，用它换算出内容列原点
                    let origin = outer_top(0).zip(planned_tops.first()).map(|(top, plan)| top - plan);
                    let anchor = bounds.iter().position(|b| b.bottom() > view_top);
                    if let (Some(origin), Some(k)) = (origin, anchor) {
                        if let (Some(actual), Some(plan)) = (outer_top(k), planned_tops.get(k)) {
                            let delta = actual - (origin + plan);
                            let above_resized = resized.iter().take(k).any(|r| *r);
                            if let Some(dy) = anchor_correction(delta, above_resized, window.scale_factor()) {
                                let offset = scroll.offset();
                                scroll.set_offset(point(offset.x, offset.y - px(dy)));
                                window.refresh();
                            }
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

        let focused = self.focus_handle.is_focused(window);
        let surface = WysiwygSurface::new(
            paper_shell,
            cx.entity(),
            self.focus_handle.clone(),
            decorations,
            self.geometries.clone(),
            caret_for_paint,
            pal.accent,
            focused
                && self.caret_blink_on
                && !self.has_selection()
                && self.table_ui.sel.is_none()
                && self.block_drag_span().is_none()
                && !self.block_motion_busy(),
        )
        .overlay({
            // 拖动时落点处的浅灰空位，和表格把手画在同一层
            let table = self.table_chrome_overlay(pal, dark);
            let slot = self.block_slot_paint(dark);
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

        let selection_bar = self.render_selection_floating_bar(cx);
        let table_bar = self.render_table_floating_bar(cx);
        let slash_overlay = self.render_slash_overlay(pal, cx);
        let fence_overlay = self.render_fence_overlay(pal, cx);
        let block_menu_overlay = self.render_block_menu_overlay(pal, cx);
        let emoji_overlay = self.render_emoji_picker_overlay(pal, cx);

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
            .map(|d| match self.block_drag_cursor().or_else(|| self.table_ui_cursor()) {
                Some(style) => d.cursor(style),
                None => d.cursor_text(),
            })
            .flex()
            .flex_col()
            .on_prepaint(move |bounds, _, _| {
                *scroll_bounds_slot.borrow_mut() = Some(bounds);
            })
            .on_scroll(cx.listener(|this, _, _, cx| {
                this.cancel_smooth_scroll();
                // 所有锚定在文档块上的浮层在滚动后位置都会失配，一并收起
                if this.close_anchored_overlays() {
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_wysiwyg_mouse_down))
            .on_mouse_move(cx.listener(Self::on_wysiwyg_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_wysiwyg_mouse_up))
            .child(surface)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    let entries = this.editor_context_menu_entries(cx);
                    this.open_context_menu(menu::menu_key("editor", 0), ev.position, entries, cx);
                }),
            );

        v_flex()
            .relative()
            .flex_1()
            .w_full()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(scroll_area)
            .when_some(selection_bar, |d, bar| d.child(bar))
            .when_some(table_bar, |d, bar| d.child(bar))
            .when_some(slash_overlay, |d, ov| d.child(ov))
            .when_some(fence_overlay, |d, ov| d.child(ov))
            .when_some(block_menu_overlay, |d, ov| d.child(ov))
            .when_some(emoji_overlay, |d, ov| d.child(ov))
            .vertical_scrollbar(&self.scroll_handle)
            .into_any_element()
    }

    /// 状态栏：左边是刚才操作的提示，右边是字数统计。专注、打字机开关在 `Aa` 里，这里不重复。
    pub(super) fn render_status_bar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Self::locale(cx);
        let stats = self.doc_stats();
        let read_min = (stats.words + 299) / 300;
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

/// 计算本帧虚拟化渲染掩码与各块纵向累计位置 `tops`：
/// - 普通文本块：未测量或状态变更时强制测量一次，后续完全复用缓存高度；
/// - 含图片/Mermaid/公式/视频的异步块：开启虚拟化后仅在进入视口上下 1 屏窗口（或被光标/选区钉住）时渲染，
///   彻底避免单张图片加载触发全局 `REFRESH_EPOCH` 递增后把全篇离屏大图全部拉起下载与重排。
#[allow(clippy::too_many_arguments)]
fn plan_virtual_blocks(
    doc: &RichDoc,
    cache: &mut MeasureCache,
    env: (u32, u32, bool),
    scroll_top: f32,
    view_h: f32,
    virtual_on: bool,
    epoch: u64,
    line_height: f32,
    pinned_blocks: &[Option<usize>],
    block_state: &impl Fn(usize, u64) -> [bool; 7],
) -> (Vec<bool>, Vec<f32>) {
    let total = doc.blocks.len();
    let mut render_flags = vec![!virtual_on; total];
    let mut tops = Vec::with_capacity(total + 1);

    if cache.env != env {
        cache.blocks.clear();
        cache.env = env;
    }

    // 内容列顶部留白 32px，块的位置从这里算起
    let mut acc = 32.0f32;
    for (i, b) in doc.blocks.iter().enumerate() {
        let id = b.id();
        let state = block_state(i, id);
        let is_async = block_has_async_content(b);
        let want_epoch = if matches!(b, RichBlock::Toc { .. }) {
            doc.revision
        } else if is_async {
            epoch
        } else {
            0
        };
        let nest = doc.nest_of(i);
        let cached_entry = cache.blocks.get(&id);
        let height = cached_entry.and_then(|m| {
            (m.key.state == state
                && m.key.epoch == want_epoch
                && m.key.nest.as_slice() == nest
                && m.key.edges == quote_edges(doc, i)
                && m.key.block == *b)
                .then_some(m.height)
        });
        // 离屏异步块不得因未测量或全局 epoch 递增被强制拉起渲染，仅由下方虚拟窗口决定是否绘制。
        if height.is_none() && (!virtual_on || !is_async) {
            render_flags[i] = true;
        }
        tops.push(acc);
        // 异步块重测期间或离屏期间始终沿用上一次实测高度而不是退回估算值，避免文档总高骤变跳动。
        acc += height
            .or_else(|| cached_entry.map(|m| m.height))
            .unwrap_or_else(|| estimate_block_height(b, line_height));
    }
    tops.push(acc);

    if cache.blocks.len() > total * 2 + 64 {
        let live: HashSet<u64> = doc.blocks.iter().map(RichBlock::id).collect();
        cache.blocks.retain(|id, _| live.contains(id));
    }

    if virtual_on {
        let (lo, hi) = (scroll_top - view_h, scroll_top + view_h * 2.0);
        for i in 0..total {
            if tops[i + 1] >= lo && tops[i] <= hi {
                render_flags[i] = true;
            }
        }
        // 光标块和它前后一块（上下键要用到它们的排版）、选区锚点块总是画
        for i in pinned_blocks.iter().copied().flatten() {
            if let Some(flag) = render_flags.get_mut(i) {
                *flag = true;
            }
        }
    }

    (render_flags, tops)
}

/// 滚动锚定这一帧要挪多少：锚点上方有块高度变了、且偏差超过一个设备像素才挪。
/// 取整留下的零头不随滚动变化，挪了下一帧还在，不能拿它修正，否则会一直往一个方向漂。
fn anchor_correction(delta: f32, above_resized: bool, scale_factor: f32) -> Option<f32> {
    let device_px = 1.0 / scale_factor.max(0.5);
    (above_resized && delta.is_finite() && delta.abs() > device_px.max(0.5) + 0.01).then_some(delta)
}

/// 卡片类块外面包了一层挪位置的 div，外边距在这层里面：量高度时按 0 外边距算
fn zero_card_margins(metas: &mut [Option<(u64, MeasureKey, f32, f32, f32)>]) {
    if let Some(Some((_, _, mt, mb, _))) = metas.last_mut() {
        *mt = 0.0;
        *mb = 0.0;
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
    fn offscreen_async_image_blocks_do_not_rerender_on_refresh_epoch() {
        let mut md = String::from("# Multi-Image Document\n\n");
        for i in 0..20 {
            md.push_str(&format!(
                "## Section {i}\n\nParagraph {i} text.\n\n![shot-{i}](https://example.com/{i}.png)\n\n"
            ));
        }
        let doc = RichDoc::from_markdown(&md, None);
        let mut cache = MeasureCache::default();
        let env = (1000, 15.5f32.to_bits(), false);
        let state_fn = |idx: usize, _id: u64| [idx == 0, false, false, false, false, false, false];
        let pinned = [Some(0), None, Some(1), None, None];

        // Frame 0 (scroll_top = 0, view_h = 800): 离屏图片块不得被强制渲染
        let (flags0, tops0) = plan_virtual_blocks(
            &doc, &mut cache, env, 0.0, 800.0, true, 1, 25.0, &pinned, &state_fn,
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
                    block: last_block.clone(),
                    nest: doc.nest_of(last_idx).to_vec(),
                    edges: quote_edges(&doc, last_idx),
                    state: state_fn(last_idx, last_block.id()),
                    epoch: 1,
                },
                height: 450.0,
            },
        );

        // 顶部某张图解码完成 -> 全局 REFRESH_EPOCH 从 1 增至 2
        let (flags1, tops1) = plan_virtual_blocks(
            &doc, &mut cache, env, 0.0, 800.0, true, 2, 25.0, &pinned, &state_fn,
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
}
