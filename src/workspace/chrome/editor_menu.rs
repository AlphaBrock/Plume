//! 编辑区右键菜单：先判断点中了什么并把光标移过去，再按对象给对应的短菜单。

use std::ops::Range;
use std::path::PathBuf;

use gpui_kit::{App, Context, MouseDownEvent, Pixels, Point, Window, point, px, rgb};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;

use crate::markdown::TableAlign;
use crate::markdown::richtext::{DocPos, LeafAddr, RichBlock, RichDoc, RichText};
use crate::media::mermaid_engine::DiagramFile;
use crate::media::{image_cache, video_player};
use crate::ui::i18n::Locale;
use crate::ui::theme;
use crate::ui::wysiwyg::hit_test_leaves;
use crate::whiteboard::codec::svg_embed;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::ops::table_ui::{CellSel, SelKind, TableSpot, Zone, cell_addr, grid_row};
use crate::workspace::types::{EditorViewMode, SLASH_SPECS, SlashKind, TableEdit};

/// 右键点中的对象，决定出哪份菜单
#[derive(Clone, PartialEq, Eq, Debug)]
enum ContextTarget {
    /// 点在已有的文字选区里
    Selection,
    /// 点在已有的单元格选区里，或点在行列把手上
    Cells,
    /// 已选中的图片
    Image,
    /// 光标已移到点中的链接、脚注或行内公式
    Inline(InlineObject),
    /// 光标已移到点中的单元格
    Cell,
    /// 光标已移到点中的文字块
    Text,
    /// 光标已移到点中的源码块（代码块、展开的公式和 HTML 等）
    Raw,
    /// 没有文字光标可落的卡片（Mermaid、白板、视频、公式预览、目录、分割线等）
    Card(u64),
    /// HTML 卡片里的一张图片
    HtmlImage(u64, String),
    /// 文档末尾下面的空白
    Blank,
}

/// 文字里有自己菜单的对象
#[derive(Clone, PartialEq, Eq, Debug)]
enum InlineObject {
    Link { url: String },
    Footnote { label: String },
    Math { tex: String },
}

/// 「在源码中定位」的目标：叶子、偏移、在视口里的纵向比例
type SourceSpot = Option<(LeafAddr, usize, f32)>;

/// `offset` 处的链接、脚注或行内公式及其显示范围；紧贴边界也算
fn inline_object_at(rt: &RichText, offset: usize) -> Option<(Range<usize>, InlineObject)> {
    if let Some((range, label)) = rt.footnote_syntax_at(offset).filter(|(_, label)| !label.is_empty()) {
        return Some((range, InlineObject::Footnote { label }));
    }
    if let Some((range, tex)) = rt.math_at(offset) {
        return Some((range, InlineObject::Math { tex }));
    }
    let (range, _, url) = rt.link_at(offset)?;
    Some((range, InlineObject::Link { url }))
}

/// `p` 是否在按文档顺序排好的 `start..=end` 之间
fn within(doc: &RichDoc, start: DocPos, p: DocPos, end: DocPos) -> bool {
    doc.order_positions(start, p).is_some_and(|(first, _)| first == start)
        && doc.order_positions(p, end).is_some_and(|(first, _)| first == p)
}

fn editor_menu_key() -> u64 {
    menu_key("editor", 0)
}

impl MarkdownWorkspace {
    /// 编辑区右键菜单开着：各种浮动条先收起，免得和菜单叠在一起
    pub(in crate::workspace) fn editor_menu_open(&self) -> bool {
        self.app_menu_key() == Some(editor_menu_key())
    }

    pub(in crate::workspace) fn on_wysiwyg_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.settle_before_menu();
        let html_image = self.html_image_clicked.take();
        let target = match (self.take_context_target(event.position, window, cx), html_image) {
            // 源码展开着时，点在预览的图片上也按卡片处理
            (ContextTarget::Card(_) | ContextTarget::Raw, Some(url)) => self
                .context_block_at(event.position)
                .map_or(ContextTarget::Blank, |ix| ContextTarget::HtmlImage(self.doc.blocks[ix].id(), url)),
            (target, _) => target,
        };
        self.show_editor_menu(target, event.position.y, event.position, cx);
    }

    /// 菜单键或 Shift+F10：不动光标和选区，在光标处打开它们对应的菜单
    pub(in crate::workspace) fn open_editor_menu_at_caret(&mut self, cx: &mut Context<Self>) {
        self.settle_before_menu();
        let Some((x, y, line_h)) = self.caret_spot_in_view() else {
            return;
        };
        let target = self.context_target_at_caret();
        self.show_editor_menu(target, y + line_h / 2., point(x, y + line_h + px(4.)), cx);
    }

    /// 开菜单前收掉浮层和没做完的拖动
    fn settle_before_menu(&mut self) {
        self.cancel_smooth_scroll();
        self.dismiss_footnote_popover();
        self.dragging = false;
        self.overlay.emoji_autocomplete = None;
        self.table_resize_block_id = None;
        self.table_resize_hover = None;
        self.editing_code_lang_id = None;
        self.table_ui.press_cell = None;
    }

    /// `source_y` 是「在源码中定位」对应的窗口纵坐标。光标此时已经在目标上，按光标算
    fn show_editor_menu(&mut self, target: ContextTarget, source_y: Pixels, at: Point<Pixels>, cx: &mut Context<Self>) {
        let source = self.wysiwyg_source_target_at_window_y(source_y);
        let source = match &target {
            ContextTarget::Card(id) | ContextTarget::HtmlImage(id, _) => {
                source.and_then(|(_, _, rel_y)| Some((LeafAddr::Block(self.block_index_of(*id)?), 0, rel_y)))
            }
            _ => source,
        };
        let typo = matches!(target, ContextTarget::Text | ContextTarget::Cell | ContextTarget::Inline(_));
        let typo = typo.then(|| self.typo_at_caret()).flatten();
        let entries = self.context_menu_entries(target, source, cx);
        match typo {
            Some(typo) => self.open_spelling_menu(typo, at, entries, cx),
            None => self.open_context_menu(editor_menu_key(), at, entries, cx),
        }
    }

    /// 光标在窗口里的位置和行高 `(x, y, 行高)`；不在视口里就先滚过去
    fn caret_spot_in_view(&mut self) -> Option<(Pixels, Pixels, Pixels)> {
        let addr = self.cursor_leaf?;
        let viewport = self.scroll_handle.bounds();
        let drawn = self.doc.leaf_key_for(addr).and_then(|key| {
            let geoms = self.view_cache.geometries.borrow();
            let geom = geoms.get(&key)?;
            Some((geom.position_for_caret(self.cursor_head), geom.line_height().max(px(20.))))
        });
        let (x, y, line_h) = match drawn {
            Some((pos, line_h)) => (pos.x, pos.y, line_h),
            // 卡片，或在视口外还没排版：用块的顶边，横向和正文左边对齐
            None => {
                let top = self.view_cache.block_top(addr.block_index());
                let geoms = self.view_cache.geometries.borrow();
                let left = geoms.values().map(|g| g.bounds().left()).reduce(Pixels::min);
                let y = viewport.top() + self.scroll_handle.offset().y + px(top);
                (left.unwrap_or(viewport.left() + px(24.)), y, px(28.))
            }
        };
        let old = self.scroll_handle.offset();
        let new_y = if y < viewport.top() || y + line_h > viewport.bottom() {
            let max = self.scroll_handle.max_offset().y.abs();
            (old.y + viewport.top() + viewport.size.height * 0.3 - y).clamp(-max, px(0.))
        } else {
            old.y
        };
        self.scroll_handle.set_offset(point(old.x, new_y));
        let y = (y + new_y - old.y).clamp(viewport.top(), (viewport.bottom() - line_h).max(viewport.top()));
        Some((x, y, line_h))
    }

    /// 光标和选区现在在什么上面
    fn context_target_at_caret(&self) -> ContextTarget {
        if self.valid_table_sel().is_some() {
            return ContextTarget::Cells;
        }
        if self.selected_image_info().is_some() {
            return ContextTarget::Image;
        }
        if self.has_selection() {
            return ContextTarget::Selection;
        }
        let Some(addr) = self.cursor_leaf else {
            return ContextTarget::Blank;
        };
        if let Some(block) = self.doc.blocks.get(addr.block_index())
            && self.shown_as_card(addr, block)
        {
            return ContextTarget::Card(block.id());
        }
        let object = self.doc.leaf_rich_text(addr).and_then(|rt| inline_object_at(rt, self.cursor_head.index));
        self.plain_target(addr, object.map(|(_, object)| object))
    }

    /// 光标落在没有选区的 `addr` 里时的对象
    fn plain_target(&self, addr: LeafAddr, object: Option<InlineObject>) -> ContextTarget {
        if let Some(object) = object {
            return ContextTarget::Inline(object);
        }
        match addr {
            LeafAddr::TableCell { .. } => ContextTarget::Cell,
            LeafAddr::Block(i) if self.doc.blocks.get(i).is_some_and(|b| b.raw_text().is_some()) => ContextTarget::Raw,
            LeafAddr::Block(_) => ContextTarget::Text,
        }
    }

    /// 块现在画成卡片，光标虽然记在它上面，但看不见也打不了字
    fn shown_as_card(&self, addr: LeafAddr, block: &RichBlock) -> bool {
        let drawn = self
            .doc
            .leaf_key_for(addr)
            .is_some_and(|key| self.view_cache.geometries.borrow().contains_key(&key));
        !drawn
            && (block.is_card_block()
                || block.video_src().is_some()
                || self.collapsed_code_blocks.contains(&block.id())
                || self.whiteboard_image_of(block).is_some()
                || matches!(block, RichBlock::HtmlBlock { .. } | RichBlock::Toc { .. } | RichBlock::ThematicBreak { .. }))
    }

    /// 判断点中了什么，并把光标或选区移过去。点在已有选区里时选区不动。
    fn take_context_target(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> ContextTarget {
        // 1. 行列把手：选中这一行/列；已经在选中的几行/列里就保留
        if let Some((idx, block_id, Zone::Bar { cols, idx: line })) = self.table_zone_at(at) {
            let kind = if cols { SelKind::Cols } else { SelKind::Rows };
            let kept = self.table_spot().is_some_and(|s| {
                s.block_id == block_id && s.kind == Some(kind) && if cols { s.cols.contains(&line) } else { s.rows.contains(&line) }
            });
            if !kept {
                self.selected_image = None;
                let addr = if cols { cell_addr(idx, 0, line) } else { cell_addr(idx, line, 0) };
                self.place_caret(addr, Caret::new(0), false);
                self.table_ui.sel = Some(CellSel::line(block_id, cols, line, line));
            }
            return ContextTarget::Cells;
        }

        // 2. 先定块，再只在这一块里找文字：卡片没有可落光标的文字，不能让它落到旁边的段落上
        let Some(block_idx) = self.context_block_at(at) else {
            self.drop_selections();
            return ContextTarget::Blank;
        };
        let hit = {
            let geoms = self.view_cache.geometries.borrow();
            let leaves: Vec<_> = self
                .doc
                .ordered_leaves()
                .into_iter()
                .filter(|(key, addr)| addr.block_index() == block_idx && geoms.contains_key(key))
                .collect();
            let align = |block: usize, col: usize| match self.doc.blocks.get(block) {
                Some(RichBlock::Table { alignments, .. }) => alignments.get(col).copied().unwrap_or(TableAlign::None),
                _ => TableAlign::None,
            };
            hit_test_leaves(&geoms, &leaves, align, at).map(|(key, caret)| {
                let geom = geoms.get(&key);
                let atom = geom.and_then(|g| g.atom_at(at));
                let before = geom.is_some_and(|g| at.x < g.position_for_caret(caret).x);
                (key, caret, atom, before)
            })
        };
        let Some((addr, caret, atom, before)) =
            hit.and_then(|(key, caret, atom, before)| Some((self.doc.locate_leaf(key)?, caret, atom, before)))
        else {
            let inside = self
                .cross_selection()
                .is_some_and(|(s, e)| (s.leaf.block_index()..=e.leaf.block_index()).contains(&block_idx));
            if inside {
                return ContextTarget::Selection;
            }
            self.drop_selections();
            return ContextTarget::Card(self.doc.blocks[block_idx].id());
        };

        // 3. 点在单元格选区里
        if let (Some(spot), LeafAddr::TableCell { block, row, col }) = (self.table_spot().filter(|s| s.kind.is_some()), addr)
            && spot.idx == block
            && spot.rows.contains(&grid_row(row))
            && spot.cols.contains(&col)
        {
            return ContextTarget::Cells;
        }
        self.table_ui.sel = None;

        // 4. 图片；它若只是一段更长选区的一部分，按选区处理
        let image = atom.as_ref().and_then(|range| {
            let (piece, alt, url) = self.doc.leaf_rich_text(addr)?.image_at(range.start)?;
            Some((piece, range.clone(), alt.to_string(), url.to_string()))
        });
        let pos = DocPos { leaf: addr, offset: caret.index };
        if self.selected_image_info().is_none() && self.in_text_selection(pos) {
            return ContextTarget::Selection;
        }
        if let Some((piece, range, alt, url)) = image {
            self.select_image_atom(addr, piece, range, alt, url, window, cx);
            return ContextTarget::Image;
        }

        // 5. 普通位置：光标移过去。链接、脚注、公式要指针真的压在上面才算，行尾空白处不算
        let object = self.doc.leaf_rich_text(addr).and_then(|rt| {
            let under = match (before, caret.index) {
                (true, 0) => return None,
                (true, ix) => rt.prev_boundary(ix),
                (false, ix) => ix,
            };
            inline_object_at(rt, under).filter(|(range, _)| range.contains(&under)).map(|(_, object)| object)
        });
        self.selected_image = None;
        self.place_caret(addr, caret, false);
        self.plain_target(addr, object)
    }

    /// 点中的是第几块；在最后一块下面返回 `None`
    fn context_block_at(&self, at: Point<Pixels>) -> Option<usize> {
        // 正好点在画出来的文字上，以文字为准
        let on_text = {
            let geoms = self.view_cache.geometries.borrow();
            geoms.iter().find(|(_, g)| g.bounds().contains(&at)).map(|(key, _)| *key)
        };
        if let Some(addr) = on_text.and_then(|key| self.doc.locate_leaf(key)) {
            return Some(addr.block_index());
        }
        let viewport = self.scroll_handle.bounds();
        let y = f32::from(at.y) - f32::from(viewport.top()) - f32::from(self.scroll_handle.offset().y);
        let tops = self.view_cache.block_tops.borrow();
        block_at_y(&tops, self.doc.blocks.len(), y)
    }

    fn in_text_selection(&self, pos: DocPos) -> bool {
        if let Some((start, end)) = self.cross_selection() {
            return within(&self.doc, start, pos, end);
        }
        let range = self.selected_byte_range();
        !range.is_empty() && self.cursor_leaf == Some(pos.leaf) && (range.start..=range.end).contains(&pos.offset)
    }

    /// 取消文字、单元格和图片选区，光标留在原处
    fn drop_selections(&mut self) {
        self.table_ui.sel = None;
        self.selected_image = None;
        if let Some(addr) = self.cursor_leaf
            && self.has_selection()
        {
            self.place_caret(addr, self.cursor_head, false);
        }
    }

    pub(in crate::workspace) fn block_index_of(&self, block_id: u64) -> Option<usize> {
        self.doc.blocks.iter().position(|b| b.id() == block_id)
    }

    fn context_menu_entries(
        &self,
        target: ContextTarget,
        source: SourceSpot,
        cx: &App,
    ) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let in_cell = matches!(self.cursor_leaf, Some(LeafAddr::TableCell { .. }));
        let block = self.doc.blocks.get(self.current_block_index());
        let sep = MenuEntry::separator;
        let mut out = Vec::new();
        match target {
            ContextTarget::Selection => {
                // 代码块里的选区是字面文本，没有 Markdown、链接这些
                let rich = self.cross_selection().is_some() || self.cursor_leaf.is_some_and(|a| self.doc.leaf_rich_text(a).is_some());
                out.extend([self.cut_entry(locale), self.copy_entry(locale)]);
                if rich {
                    out.push(copy_md_entry(locale));
                }
                out.push(paste_entry(locale));
                if rich {
                    out.push(paste_plain_entry(locale));
                }
                if rich && self.cross_selection().is_none() {
                    out.extend([
                        sep(),
                        MenuEntry::item(locale.text("ctx_add_link"), |this, window, cx| this.open_link_dialog(window, cx))
                            .icon("icons/link.svg", None)
                            .shortcut("ctrl-k"),
                    ]);
                    if in_cell {
                        out.extend(self.nested_table_menu(locale));
                    }
                }
                out.extend([sep(), locate_entry(locale, source)]);
            }
            ContextTarget::Image => out = self.image_menu(locale, source),
            ContextTarget::Inline(object) => {
                out = self.inline_entries(locale, object);
                out.extend([
                    sep(),
                    self.cut_entry(locale),
                    self.copy_entry(locale),
                    paste_entry(locale),
                    paste_plain_entry(locale),
                ]);
                if in_cell {
                    out.push(sep());
                    out.extend(self.nested_table_menu(locale));
                }
                out.extend([sep(), locate_entry(locale, source)]);
            }
            ContextTarget::Cell => out = self.cell_menu(locale, source),
            ContextTarget::Cells => out = self.cells_menu(locale, source),
            ContextTarget::Text => {
                match block {
                    Some(RichBlock::TaskListItem { id, checked, .. }) => {
                        let id = *id;
                        let (label, icon) = if *checked {
                            (locale.text("ctx_task_undone"), "icons/square.svg")
                        } else {
                            (locale.text("ctx_task_done"), "icons/square-check.svg")
                        };
                        out.extend([
                            MenuEntry::item(label, move |this, _, cx| {
                                if let Some(idx) = this.block_index_of(id) {
                                    this.toggle_task_checked(idx, cx);
                                }
                            })
                            .icon(icon, None),
                            sep(),
                        ]);
                    }
                    Some(RichBlock::FootnoteDef { label, .. }) => {
                        let first = self.doc_footnote_refs().get(&label.to_ascii_lowercase()).and_then(|refs| refs.first().copied());
                        out.extend([
                            MenuEntry::item(locale.text("footnote_jump_ref"), move |this, window, cx| {
                                if let Some(addr) = first {
                                    this.jump_to_leaf(addr, window, cx);
                                }
                            })
                            .icon("icons/undo-2.svg", None)
                            .disabled(first.is_none()),
                            sep(),
                        ]);
                    }
                    _ => {}
                }
                out.extend([
                    self.cut_entry(locale),
                    self.copy_entry(locale),
                    paste_entry(locale),
                    paste_plain_entry(locale),
                    sep(),
                ]);
                match block {
                    // 提示块换类型比转成别的块常用
                    Some(RichBlock::Alert { id, kind, .. }) => out.push(
                        MenuEntry::submenu(locale.text("ctx_alert_kind"), self.alert_kind_menu(*id, *kind, cx))
                            .icon("icons/lightbulb.svg", None),
                    ),
                    None | Some(RichBlock::FootnoteDef { .. }) => {}
                    Some(block) => out.push(convert_menu(locale, block)),
                }
                out.extend([insert_menu(locale, false), sep(), locate_entry(locale, source)]);
            }
            ContextTarget::Raw => {
                out.extend([self.cut_entry(locale), self.copy_entry(locale), paste_entry(locale), sep()]);
                if let Some(block) = block {
                    if let RichBlock::CodeBlock { id, lang, .. } = block
                        && !block.is_card_block()
                    {
                        out.push(find_in_code_entry(locale, *id));
                        if crate::markdown::highlight::can_format_code(
                            crate::markdown::richtext::code_lang(lang),
                        ) {
                            out.push(format_code_entry(locale, *id));
                        }
                    }
                    out.extend(copy_raw_entry(locale, block));
                }
                out.push(locate_entry(locale, source));
                if let Some(block) = block {
                    out.extend([sep(), delete_block_entry(delete_label(locale, block), block.id())]);
                }
            }
            ContextTarget::Card(id) => out = self.card_menu(locale, id, source, cx),
            ContextTarget::HtmlImage(id, url) => out = self.html_image_menu(locale, id, url, source, cx),
            ContextTarget::Blank => out.extend([
                MenuEntry::item(locale.text("ctx_paste"), |this, window, cx| {
                    this.at_trailing_paragraph(|this| this.paste_from_clipboard(window, cx));
                })
                .icon("icons/clipboard-paste.svg", None),
                MenuEntry::item(locale.text("ctx_paste_plain"), |this, window, cx| {
                    this.at_trailing_paragraph(|this| this.paste_plain_text(window, cx));
                })
                .icon("icons/clipboard-paste.svg", None),
                sep(),
                insert_menu(locale, true),
                sep(),
                MenuEntry::item(locale.text("ctx_select_all"), |this, _, _| this.select_whole_document())
                    .icon("icons/scan.svg", None)
                    .shortcut("ctrl-a"),
            ]),
        }
        out
    }

    // ---- 图片、链接、脚注、公式 ----

    /// 图片所在的位置：网络图片是「复制图片地址」，本地图片是「打开图片位置」（文件不在时置灰），内嵌的没有
    fn image_place_entry(&self, locale: Locale, url: &str) -> Option<MenuEntry> {
        if image_cache::is_remote_uri(url) {
            return Some(copy_text_entry(locale.text("ctx_copy_image_url"), url.to_string()).icon("icons/link.svg", None));
        }
        if url.starts_with("data:") {
            return None;
        }
        let path = image_cache::resolve_local_image_path(url, self.asset_base_dir().as_deref());
        Some(reveal_entry(locale.text("ctx_reveal_image"), path))
    }

    /// 动图的播放 / 暂停，静态图没有
    fn image_play_entry(&self, locale: Locale, url: &str) -> Option<MenuEntry> {
        let image = image_cache::get_cached_image(url, self.asset_base_dir().as_deref())?;
        let animation = image.animation.clone()?;
        let (label, icon) = if animation.playing()? {
            ("image_anim_pause", "icons/pause.svg")
        } else {
            ("image_anim_play", "icons/play.svg")
        };
        let entry = MenuEntry::item(locale.text(label), move |_, _, cx| {
            animation.toggle();
            cx.notify();
        });
        Some(entry.icon(icon, None))
    }

    fn image_menu(&self, locale: Locale, source: SourceSpot) -> Vec<MenuEntry> {
        let Some((addr, _, alt, url)) = self.selected_image_info() else {
            return vec![locate_entry(locale, source)];
        };
        let sep = MenuEntry::separator;
        let (zoom_url, zoom_alt, copy_url) = (url.clone(), alt.clone(), url.clone());
        let copy = MenuEntry::item(locale.text("ctx_copy_image"), move |this, window, cx| {
            this.copy_image_to_clipboard(copy_url.clone(), window, cx);
        })
        .icon("icons/copy.svg", None);
        let mut out = vec![
            MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| {
                this.open_image_lightbox(zoom_url.clone(), zoom_alt.clone(), window, cx);
            })
            .icon("icons/maximize-2.svg", None),
            sep(),
            self.cut_entry(locale),
            // 设置成默认复制 Markdown 时，Ctrl+C 复制的不是图片
            if self.prefs.copy_markdown_by_default { copy } else { copy.shortcut("ctrl-c") },
            copy_md_entry(locale),
            paste_entry(locale),
            sep(),
        ];
        out.splice(1..1, self.image_play_entry(locale, &url));
        let mut place = Vec::new();
        if self.is_whiteboard_image(&url)
            && let Some(id) = self.doc.blocks.get(addr.block_index()).map(RichBlock::id)
        {
            place.push(edit_whiteboard_image_entry(locale, id, alt, url.clone()));
        }
        place.extend(self.upload_menu_entries(locale, &url));
        place.extend(self.image_place_entry(locale, &url));
        if !place.is_empty() {
            out.append(&mut place);
            out.push(sep());
        }
        if matches!(addr, LeafAddr::TableCell { .. }) {
            out.extend(self.nested_table_menu(locale));
            out.push(sep());
        }
        out.extend([
            locate_entry(locale, source),
            sep(),
            MenuEntry::item(locale.text("ctx_delete_image"), |this, window, cx| {
                // 选区不在图片上时什么都不删，免得误删旁边的字
                if this.selected_image_info().is_some() && this.has_selection() {
                    this.handle_wysiwyg_delete(window, cx);
                }
            })
            .icon("icons/trash.svg", None)
            .shortcut("delete")
            .danger(),
        ]);
        out
    }

    /// 链接、脚注、行内公式自己的几项。右键后光标已经在它里面
    fn inline_entries(&self, locale: Locale, object: InlineObject) -> Vec<MenuEntry> {
        match object {
            InlineObject::Link { url } => vec![
                MenuEntry::item(locale.text("link_open"), {
                    let url = url.clone();
                    move |this, window, cx| this.open_document_link(&url, None, window, cx)
                })
                .icon("icons/external-link.svg", None)
                .hint(locale.text("hint_ctrl_click")),
                MenuEntry::item(locale.text("link_edit"), |this, window, cx| this.open_link_dialog(window, cx))
                    .icon("icons/pencil.svg", None)
                    .shortcut("ctrl-k"),
                copy_text_entry(locale.text("ctx_copy_link"), url),
                MenuEntry::item(locale.text("link_remove"), |this, window, cx| this.remove_link(window, cx))
                .icon("icons/unlink.svg", None),
            ],
            InlineObject::Footnote { label } => match self.doc.find_footnote_def(&label) {
                Some((_, def_id, exact, _)) => vec![
                    MenuEntry::item(locale.text("footnote_jump_def"), move |this, window, cx| {
                        if let Some(idx) = this.block_index_of(def_id) {
                            this.jump_to_leaf(LeafAddr::Block(idx), window, cx);
                        }
                    })
                    .icon("icons/arrow-down.svg", None),
                    MenuEntry::item(locale.text("footnote_edit"), move |this, window, cx| {
                        this.open_footnote_dialog(Some(def_id), exact.clone(), window, cx);
                    })
                    .icon("icons/pencil.svg", None),
                ],
                None => vec![
                    MenuEntry::item(locale.text("footnote_create_def"), move |this, window, cx| {
                        this.create_footnote_def(&label, window, cx);
                    })
                    .icon("icons/plus.svg", None),
                ],
            },
            InlineObject::Math { tex } => vec![copy_text_entry(locale.text("ctx_copy_math"), tex)],
        }
    }

    /// 图片是不是带着场景数据的白板图片
    pub(in crate::workspace) fn is_whiteboard_image(&self, url: &str) -> bool {
        svg_embed::is_excalidraw_svg_uri(url)
            || image_cache::cached_image_has_embedded_scene(url, self.asset_base_dir().as_deref())
    }

    /// 整段只有一张白板图片时（它显示成白板卡片）返回 `(替代文字, 地址)`
    fn whiteboard_image_of(&self, block: &RichBlock) -> Option<(String, String)> {
        let RichBlock::Paragraph { content, .. } = block else {
            return None;
        };
        let (alt, url) = content.sole_image()?;
        self.is_whiteboard_image(url).then(|| (alt.to_string(), url.to_string()))
    }

    // ---- 卡片 ----

    /// HTML 卡片里的图片：先是图片的几项，再是卡片自己的
    fn html_image_menu(&self, locale: Locale, id: u64, url: String, source: SourceSpot, cx: &App) -> Vec<MenuEntry> {
        let (zoom_url, copy_url) = (url.clone(), url.clone());
        let mut out = vec![
            MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| {
                this.open_image_lightbox(zoom_url.clone(), String::new(), window, cx);
            })
            .icon("icons/maximize-2.svg", None),
            MenuEntry::item(locale.text("ctx_copy_image"), move |this, window, cx| {
                this.copy_image_to_clipboard(copy_url.clone(), window, cx);
            })
            .icon("icons/copy.svg", None),
            MenuEntry::separator(),
        ];
        out.splice(1..1, self.image_play_entry(locale, &url));
        let mut place = self.upload_menu_entries(locale, &url);
        place.extend(self.image_place_entry(locale, &url));
        if !place.is_empty() {
            out.append(&mut place);
            out.push(MenuEntry::separator());
        }
        out.extend(self.card_menu(locale, id, source, cx));
        out
    }

    /// 没有文字光标可落的卡片：先是它自己的几项，再是定位和删除
    fn card_menu(&self, locale: Locale, id: u64, source: SourceSpot, cx: &App) -> Vec<MenuEntry> {
        let Some(block) = self.block_index_of(id).and_then(|i| self.doc.blocks.get(i)) else {
            return Vec::new();
        };
        let sep = MenuEntry::separator;
        let mut out = if let Some(src) = block.video_src() {
            self.video_entries(locale, id, src)
        } else if let Some((alt, url)) = self.whiteboard_image_of(block) {
            self.whiteboard_image_entries(locale, id, alt, url)
        } else {
            match block {
                RichBlock::CodeBlock { code, .. } if block.is_mermaid() => self.mermaid_entries(locale, id, code, cx),
                RichBlock::CodeBlock { code, .. } if block.is_whiteboard() => self.whiteboard_entries(locale, id, code),
                RichBlock::CodeBlock { code, .. } if block.is_carousel() => self.carousel_entries(locale, id, code),
                RichBlock::MathBlock { tex, .. } => {
                    let end = tex.len();
                    vec![
                        MenuEntry::item(locale.text("ctx_edit_math"), move |this, window, cx| {
                            if let Some(idx) = this.block_index_of(id) {
                                this.place_caret(LeafAddr::Block(idx), Caret::new(end), false);
                                window.focus(&this.focus_handle, cx);
                            }
                        })
                        .icon("icons/pencil.svg", None),
                        copy_text_entry(locale.text("ctx_copy_math"), tex.clone()),
                        sep(),
                    ]
                }
                RichBlock::HtmlBlock { .. } => vec![
                    MenuEntry::item(locale.text("edit_mermaid"), move |this, window, cx| {
                        this.edit_html_source(id, window, cx);
                        if let Some(idx) = this.block_index_of(id) {
                            this.trigger_flow_expand(idx + 1, Some(48.0), cx);
                        }
                    })
                    .icon("icons/code.svg", None),
                    copy_text_entry(locale.text("ctx_copy_source"), block.to_markdown()),
                    sep(),
                ],
                RichBlock::Toc { .. } | RichBlock::ThematicBreak { .. } => Vec::new(),
                _ => {
                    let mut items = Vec::new();
                    if let RichBlock::CodeBlock { lang, .. } = block
                        && !block.is_card_block()
                    {
                        items.push(find_in_code_entry(locale, id));
                        if crate::markdown::highlight::can_format_code(
                            crate::markdown::richtext::code_lang(lang),
                        ) {
                            items.push(format_code_entry(locale, id));
                        }
                    }
                    match copy_raw_entry(locale, block) {
                        Some(copy) => items.push(copy),
                        None => items.push(copy_text_entry(locale.text("ctx_copy_md"), block.to_markdown())),
                    }
                    items
                }
            }
        };
        let delete = if self.whiteboard_image_of(block).is_some() {
            locale.text("ctx_delete_whiteboard")
        } else {
            delete_label(locale, block)
        };
        out.extend([locate_entry(locale, source), sep(), delete_block_entry(delete, id)]);
        out
    }

    fn mermaid_entries(&self, locale: Locale, id: u64, code: &str, cx: &App) -> Vec<MenuEntry> {
        // 语法有错还没画出过图时，放大和复制图片都没有内容
        let drawn = self.last_mermaid_preview.borrow().contains_key(&id);
        let dark = theme::is_dark(cx);
        let editing = self.editing_mermaid_id == Some(id);
        let (zoom_code, image_code) = (code.to_string(), code.to_string());
        let save = |label: String, format: DiagramFile| {
            let code = code.to_string();
            MenuEntry::item(label, move |this, window, cx| this.save_mermaid_image(code.clone(), format, window, cx))
                .disabled(!drawn)
        };
        let mut save_entries = vec![save("SVG".into(), DiagramFile::Svg)];
        for (title, transparent) in [(locale.text("diagram_png_white"), false), (locale.text("diagram_png_transparent"), true)] {
            save_entries.push(MenuEntry::label(title));
            save_entries
                .extend([1.0, 2.0, 3.0].map(|scale| save(format!("PNG {scale}×"), DiagramFile::Png { scale, transparent })));
        }
        vec![
            MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| {
                this.open_mermaid_in_viewer(zoom_code.clone(), dark, window, cx);
            })
            .icon("icons/maximize-2.svg", None)
            .disabled(!drawn),
            edit_source_entry(locale, editing, move |this, window, cx| this.toggle_mermaid_edit(id, window, cx)),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("ctx_copy_image"), move |this, window, cx| {
                this.copy_mermaid_image_to_clipboard(image_code.clone(), dark, window, cx);
            })
            .icon("icons/image.svg", None)
            .disabled(!drawn),
            MenuEntry::submenu(locale.text("diagram_save_as"), save_entries).icon("icons/download.svg", None),
            copy_text_entry(locale.text("ctx_copy_source"), code.to_string()),
            MenuEntry::separator(),
        ]
    }

    fn carousel_entries(&self, locale: Locale, id: u64, code: &str) -> Vec<MenuEntry> {
        let editing = self.editing_mermaid_id == Some(id);
        vec![
            MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| this.open_carousel_viewer(id, window, cx))
            .icon("icons/maximize-2.svg", None)
            .disabled(self.carousel_pages(id).is_none()),
            edit_source_entry(locale, editing, move |this, window, cx| this.toggle_mermaid_edit(id, window, cx)),
            MenuEntry::separator(),
            copy_text_entry(locale.text("ctx_copy_source"), code.to_string()),
            MenuEntry::separator(),
        ]
    }

    fn whiteboard_entries(&self, locale: Locale, id: u64, code: &str) -> Vec<MenuEntry> {
        let drawn = self.last_whiteboard_preview.borrow().contains_key(&id);
        let code = code.to_string();
        vec![
            MenuEntry::item(locale.text("wb_edit"), move |this, window, cx| {
                this.open_whiteboard_block_editor(id, window, cx);
            })
            .icon("icons/square-pen.svg", None),
            MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| {
                this.open_board_in_viewer(code.clone(), window, cx);
            })
            .icon("icons/maximize-2.svg", None)
            .disabled(!drawn),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("ctx_copy_image"), move |this, window, cx| {
                this.copy_whiteboard_block_image(id, window, cx);
            })
            .icon("icons/image.svg", None)
            .disabled(!drawn),
            MenuEntry::separator(),
        ]
    }

    /// 单独成段的白板图片显示成白板卡片；取得到场景就用场景画，取不到用图片本身
    fn whiteboard_image_entries(&self, locale: Locale, id: u64, alt: String, url: String) -> Vec<MenuEntry> {
        let (zoom_alt, zoom_url, copy_url) = (alt.clone(), url.clone(), url.clone());
        // 图片没加载出来时没有东西可看可复制
        let drawn = self.whiteboard_image_scene_source(&url).is_some()
            || image_cache::get_cached_image(&url, self.asset_base_dir().as_deref()).is_some();
        vec![
            edit_whiteboard_image_entry(locale, id, alt, url),
            MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| {
                match this.whiteboard_image_scene_source(&zoom_url) {
                    Some(scene) => this.open_board_in_viewer(scene.to_string(), window, cx),
                    None => this.open_image_lightbox(zoom_url.clone(), zoom_alt.clone(), window, cx),
                }
            })
            .icon("icons/maximize-2.svg", None)
            .disabled(!drawn),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("ctx_copy_image"), move |this, window, cx| {
                match this.whiteboard_image_scene_source(&copy_url) {
                    Some(scene) => this.copy_whiteboard_source_image(scene.to_string(), window, cx),
                    None => this.copy_image_to_clipboard(copy_url.clone(), window, cx),
                }
            })
            .icon("icons/image.svg", None)
            .disabled(!drawn),
            MenuEntry::separator(),
        ]
    }

    fn video_entries(&self, locale: Locale, id: u64, src: String) -> Vec<MenuEntry> {
        let playing = self.playing_video_id == Some(id);
        let editing = self.editing_video_id == Some(id);
        let open_target = Self::video_open_target(&src, self.asset_base_dir().as_deref());
        let (label, icon) = if playing {
            (locale.text("video_stop"), "icons/pause.svg")
        } else {
            (locale.text("video_play"), "icons/play.svg")
        };
        let place = (!image_cache::is_remote_uri(&src)).then(|| {
            let path = video_player::resolve_local_video_path(&src, self.asset_base_dir().as_deref());
            reveal_entry(locale.text("ctx_reveal_video"), path)
        });
        let transcribe = Self::can_transcribe(&src).then(|| {
            let (src, busy) = (src.clone(), self.asr.transcribe.is_some());
            MenuEntry::item(locale.text("asr_tr_start"), move |this, window, cx| {
                this.start_transcribe(id, src.clone(), window, cx);
            })
            .icon("icons/scroll-text.svg", None)
            .disabled(busy)
        });
        let mut out = vec![
            MenuEntry::item(label, move |this, _, cx| this.toggle_inline_video(id, src.clone(), cx)).icon(icon, None),
            MenuEntry::item(locale.text("video_open_external"), move |_, _, cx| cx.open_url(&open_target))
                .icon("icons/external-link.svg", None),
        ];
        out.extend(place);
        out.extend(transcribe);
        out.extend([
            MenuEntry::separator(),
            edit_source_entry(locale, editing, move |this, window, cx| this.toggle_video_edit(id, window, cx)),
        ]);
        out
    }

    /// 没有选区时能不能剪切、复制，看设置里有没有开「无选区时复制整行」
    fn can_copy(&self) -> bool {
        self.has_selection() || self.valid_table_sel().is_some() || self.prefs.copy_cut_line_without_selection
    }

    fn cut_entry(&self, locale: Locale) -> MenuEntry {
        MenuEntry::item(locale.text("ctx_cut"), |this, window, cx| this.cut_selection(window, cx))
            .icon("icons/scissors.svg", None)
            .shortcut("ctrl-x")
            .disabled(!self.can_copy())
    }

    fn copy_entry(&self, locale: Locale) -> MenuEntry {
        MenuEntry::item(locale.text("ctx_copy"), |this, window, cx| this.copy_selection(false, window, cx))
            .icon("icons/copy.svg", None)
            .shortcut("ctrl-c")
            .disabled(!self.can_copy())
    }

    // ---- 表格 ----

    /// 光标所在单元格的菜单
    fn cell_menu(&self, locale: Locale, source: SourceSpot) -> Vec<MenuEntry> {
        let Some(spot) = self.table_spot() else {
            return Vec::new();
        };
        let id = spot.block_id;
        let sep = MenuEntry::separator;
        let mut row = self.shift_entries(locale, &spot, false);
        row.extend([sep(), select_line_entry(locale, &spot, false)]);
        let mut col = self.shift_entries(locale, &spot, true);
        col.push(sep());
        col.extend(self.align_entries(locale, &spot));
        col.push(sep());
        col.extend(sort_entries(locale, &spot));
        col.extend([sep(), select_line_entry(locale, &spot, true)]);
        let table = vec![
            zoom_table_entry(locale, id),
            select_table_entry(locale, id),
            MenuEntry::item(locale.text("table_copy_all"), move |this, window, cx| {
                if let Some(block) = this.block_index_of(id).and_then(|i| this.doc.blocks.get(i)) {
                    Self::copy_with_notice(block.to_markdown(), window, cx);
                }
            })
            .icon("icons/copy.svg", None),
            locate_entry(locale, source),
            sep(),
            delete_block_entry(locale.text("table_delete_all"), id),
        ];
        let mut out = vec![
            self.cut_entry(locale),
            self.copy_entry(locale),
            paste_entry(locale),
            paste_plain_entry(locale),
            sep(),
        ];
        out.extend(insert_line_entries(locale, &spot));
        out.extend([
            sep(),
            MenuEntry::submenu(locale.text("ctx_table_row"), row).icon("icons/rows-3.svg", None),
            MenuEntry::submenu(locale.text("ctx_table_col"), col).icon("icons/columns-3.svg", None),
            MenuEntry::submenu(locale.text("ctx_table"), table).icon("icons/table.svg", None),
            sep(),
            remove_line_entry(locale, &spot, false),
            remove_line_entry(locale, &spot, true),
        ]);
        out
    }

    /// 单元格选区的菜单：拖出来的区域给行列两套，把手选的整行/整列只给自己那一套
    fn cells_menu(&self, locale: Locale, source: SourceSpot) -> Vec<MenuEntry> {
        let Some(spot) = self.table_spot() else {
            return Vec::new();
        };
        let sep = MenuEntry::separator;
        let mut out = vec![self.cut_entry(locale), self.copy_entry(locale)];
        if spot.kind == Some(SelKind::Range) {
            out.push(
                MenuEntry::item(locale.text("ctx_paste"), |this, window, cx| {
                    this.collapse_table_selection();
                    this.paste_from_clipboard(window, cx);
                })
                .icon("icons/clipboard-paste.svg", None)
                .shortcut("ctrl-v"),
            );
        }
        let clear = spot.clone();
        let clear = MenuEntry::item(locale.text("table_clear_cells"), move |this, _, cx| this.table_clear_spot(&clear, cx))
            .icon("icons/eraser.svg", None);
        // 选中整行整列时 Delete 是删掉它们，不是清空
        out.push(if spot.kind == Some(SelKind::Range) { clear.shortcut("delete") } else { clear });
        out.push(sep());
        out.extend(insert_line_entries(locale, &spot));
        out.push(sep());
        match spot.kind {
            Some(SelKind::Rows) => {
                out.extend(self.shift_entries(locale, &spot, false));
                out.extend([sep(), remove_line_entry(locale, &spot, false)]);
            }
            Some(SelKind::Cols) => {
                out.extend(self.shift_entries(locale, &spot, true));
                out.extend([sep(), align_menu(locale, self.align_entries(locale, &spot))]);
                out.extend(sort_entries(locale, &spot));
                out.extend([sep(), remove_line_entry(locale, &spot, true)]);
            }
            _ => {
                let id = spot.block_id;
                let table = vec![
                    zoom_table_entry(locale, id),
                    select_table_entry(locale, id),
                    locate_entry(locale, source),
                    sep(),
                    delete_block_entry(locale.text("table_delete_all"), id),
                ];
                out.extend([
                    align_menu(locale, self.align_entries(locale, &spot)),
                    MenuEntry::submenu(locale.text("ctx_table"), table).icon("icons/table.svg", None),
                    sep(),
                    remove_line_entry(locale, &spot, false),
                    remove_line_entry(locale, &spot, true),
                ]);
            }
        }
        out
    }

    /// 表格里的图片、文字选区：自己的菜单里只留一个「表格」子菜单，放行列操作
    fn nested_table_menu(&self, locale: Locale) -> Option<MenuEntry> {
        let spot = self.table_spot()?;
        let sep = MenuEntry::separator;
        let mut items = insert_line_entries(locale, &spot);
        items.extend([
            sep(),
            remove_line_entry(locale, &spot, false),
            remove_line_entry(locale, &spot, true),
            sep(),
            zoom_table_entry(locale, spot.block_id),
            select_table_entry(locale, spot.block_id),
            delete_block_entry(locale.text("table_delete_all"), spot.block_id),
        ]);
        Some(MenuEntry::submenu(locale.text("ctx_table"), items).icon("icons/table.svg", None))
    }

    /// 整行/整列的「上移、下移」（或「左移、右移」）和「创建副本」
    fn shift_entries(&self, locale: Locale, spot: &TableSpot, cols: bool) -> Vec<MenuEntry> {
        let specs = if cols {
            [
                (locale.text("table_move_left"), "icons/arrow-left.svg", false),
                (locale.text("table_move_right"), "icons/arrow-right.svg", true),
            ]
        } else {
            [
                (locale.text("table_move_up"), "icons/arrow-up.svg", false),
                (locale.text("table_move_down"), "icons/arrow-down.svg", true),
            ]
        };
        specs
            .into_iter()
            .map(|(label, icon, forward)| {
                let at = spot.clone();
                MenuEntry::item(label, move |this, _, cx| this.table_shift_lines(&at, cols, forward, cx))
                    .icon(icon, None)
                    .disabled(!spot.can_shift(cols, forward))
            })
            .chain(std::iter::once_with(|| {
                let at = spot.clone();
                MenuEntry::item(locale.text("tree_duplicate"), move |this, _, cx| this.table_duplicate_lines(&at, cols, cx))
                    .icon("icons/copy-plus.svg", None)
                    .disabled(!cols && spot.rows.start == 0)
            }))
            .collect()
    }

    /// 左中右对齐，当前对齐打勾（再点一次恢复默认）
    fn align_entries(&self, locale: Locale, spot: &TableSpot) -> Vec<MenuEntry> {
        let current = |align: TableAlign| match self.doc.blocks.get(spot.idx) {
            Some(RichBlock::Table { alignments, .. }) => {
                spot.cols.clone().all(|c| alignments.get(c).copied().unwrap_or(TableAlign::None) == align)
            }
            _ => false,
        };
        [
            (locale.text("table_align_left"), "icons/text-align-start.svg", TableAlign::Left),
            (locale.text("table_align_center"), "icons/text-align-center.svg", TableAlign::Center),
            (locale.text("table_align_right"), "icons/text-align-end.svg", TableAlign::Right),
        ]
        .into_iter()
        .map(|(label, icon, align)| {
            let (id, cols): (u64, Vec<usize>) = (spot.block_id, spot.cols.clone().collect());
            MenuEntry::item(label, move |this, _, _| {
                if let Some(idx) = this.block_index_of(id) {
                    this.doc.table_set_cols_align(idx, &cols, align);
                }
            })
            .icon(icon, None)
            .checked(current(align))
        })
        .collect()
    }

    /// 表格浮动栏“插入”下拉：和右键菜单同一套，按选中的行列数插入。
    pub(in crate::workspace) fn table_insert_menu(&self, cx: &App) -> Vec<MenuEntry> {
        self.table_spot()
            .map(|spot| insert_line_entries(Self::locale(cx), &spot))
            .unwrap_or_default()
    }

    // ---- 块 ----

    fn delete_block_by_id(&mut self, block_id: u64, cx: &mut Context<Self>) {
        let Some(idx) = self.block_index_of(block_id) else {
            return;
        };
        if self.playing_video_id == Some(block_id) {
            self.stop_inline_video();
        }
        if self.editing_video_id == Some(block_id) {
            self.editing_video_id = None;
        }
        if self.editing_mermaid_id == Some(block_id) {
            self.editing_mermaid_id = None;
        }
        self.table_ui.sel = None;
        self.selected_image = None;
        let height = self.measured_block_height(idx);
        let next = self.doc.delete_block(idx);
        self.trigger_flow_collapse(idx, height, cx);
        self.place_caret(LeafAddr::Block(next), Caret::new(0), false);
        self.clamp_cursor_after_doc_change();
    }

    /// 在文档末尾的空白处操作：光标先落到末尾的空段落（没有就补一个），补段落和操作合成一步撤销
    fn at_trailing_paragraph(&mut self, action: impl FnOnce(&mut Self)) {
        let depth = self.doc.undo_depth();
        let last = self.doc.blocks.len().saturating_sub(1);
        let idx = match self.doc.blocks.last() {
            Some(RichBlock::Paragraph { content, .. }) if content.is_empty() => last,
            _ => self.doc.append_trailing_paragraph(),
        };
        self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
        action(self);
        self.doc.merge_undo_since(depth);
    }
}

/// 内容坐标 `y` 落在第几块（`tops` 是各块顶边，最后一项是末块底边）；在末块下面返回 `None`
fn block_at_y(tops: &[f32], blocks: usize, y: f32) -> Option<usize> {
    let bottoms = tops.get(1..)?;
    let idx = bottoms.partition_point(|&bottom| bottom <= y);
    (idx < bottoms.len().min(blocks)).then_some(idx)
}

fn copy_md_entry(locale: Locale) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_copy_md"), move |this, window, cx| {
        this.copy_selection(true, window, cx);
        window.push_notification(Notification::success(locale.text("copied_notice")), cx);
    })
    .icon("icons/copy.svg", None)
    .shortcut("ctrl-shift-c")
}

fn paste_entry(locale: Locale) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_paste"), |this, window, cx| this.paste_from_clipboard(window, cx))
        .icon("icons/clipboard-paste.svg", None)
        .shortcut("ctrl-v")
}

fn paste_plain_entry(locale: Locale) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_paste_plain"), |this, window, cx| this.paste_plain_text(window, cx))
        .icon("icons/clipboard-paste.svg", None)
        .shortcut("ctrl-shift-v")
}

fn locate_entry(locale: Locale, source: SourceSpot) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_locate_in_source"), move |this, window, cx| {
        if let Some((addr, offset, rel_y)) = source {
            this.locate_in_source(addr, offset, rel_y, window, cx);
        } else {
            this.set_mode(EditorViewMode::SourceCode, window, cx);
        }
    })
    .icon("icons/code-xml.svg", None)
}

fn find_in_code_entry(locale: Locale, block_id: u64) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_code_find"), move |this, window, cx| {
        this.open_code_find(block_id, false, window, cx);
    })
    .icon("icons/search.svg", None)
    .shortcut("alt-f")
}

fn format_code_entry(locale: Locale, block_id: u64) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_format_code"), move |this, window, cx| {
        this.format_code_block_by_id(block_id, window, cx);
    })
    .icon("icons/wand-sparkles.svg", None)
    .shortcut("alt-shift-f")
}

fn delete_block_entry(label: &'static str, block_id: u64) -> MenuEntry {
    MenuEntry::item(label, move |this, _, cx| this.delete_block_by_id(block_id, cx))
        .icon("icons/trash.svg", None)
        .danger()
}

/// 删除项写明删的是什么
fn delete_label(locale: Locale, block: &RichBlock) -> &'static str {
    match block {
        _ if block.is_mermaid() => locale.text("ctx_delete_mermaid"),
        _ if block.is_whiteboard() => locale.text("ctx_delete_whiteboard"),
        _ if block.is_carousel() => locale.text("ctx_delete_carousel"),
        RichBlock::CodeBlock { .. } => locale.text("ctx_delete_code"),
        RichBlock::MathBlock { .. } => locale.text("ctx_delete_math"),
        _ if block.video_src().is_some_and(|src| !video_player::is_audio_only(&src, None)) => {
            locale.text("ctx_delete_video")
        }
        _ => locale.text("ctx_delete_block"),
    }
}

/// 代码块、公式块复制全部源码；别的块没有这一项
fn copy_raw_entry(locale: Locale, block: &RichBlock) -> Option<MenuEntry> {
    match block {
        RichBlock::CodeBlock { code, .. } => Some(copy_text_entry(locale.text("ctx_copy_all_code"), code.clone())),
        RichBlock::MathBlock { tex, .. } => Some(copy_text_entry(locale.text("ctx_copy_math"), tex.clone())),
        _ => None,
    }
}

fn copy_text_entry(label: &'static str, text: String) -> MenuEntry {
    MenuEntry::item(label, move |_, window, cx| MarkdownWorkspace::copy_with_notice(text.clone(), window, cx))
        .icon("icons/copy.svg", None)
}

/// 卡片的「编辑源码」；正在编辑时是「完成」
/// 在资源管理器里选中文件；找不到文件时置灰
fn reveal_entry(label: &'static str, path: Option<PathBuf>) -> MenuEntry {
    let missing = path.is_none();
    MenuEntry::item(label, move |_, _, _| {
        #[cfg(windows)]
        if let Some(path) = &path {
            crate::platform::reveal_in_explorer(path);
        }
    })
    .icon("icons/folder-open.svg", None)
    .disabled(missing)
}

fn edit_source_entry(
    locale: Locale,
    editing: bool,
    toggle: impl Fn(&mut MarkdownWorkspace, &mut Window, &mut Context<MarkdownWorkspace>) + 'static,
) -> MenuEntry {
    let (label, icon) = if editing {
        (locale.text("done_edit"), "icons/check.svg")
    } else {
        (locale.text("edit_mermaid"), "icons/code.svg")
    };
    MenuEntry::item(label, toggle).icon(icon, None)
}

fn edit_whiteboard_image_entry(locale: Locale, block_id: u64, alt: String, url: String) -> MenuEntry {
    MenuEntry::item(locale.text("wb_edit"), move |this, window, cx| {
        this.open_excalidraw_svg_image_editor(block_id, alt.clone(), url.clone(), window, cx);
    })
    .icon("icons/square-pen.svg", None)
}

fn align_menu(locale: Locale, entries: Vec<MenuEntry>) -> MenuEntry {
    MenuEntry::submenu(locale.text("ctx_table_align"), entries).icon("icons/text-align-start.svg", None)
}

/// 按这一列升序、降序排；数据不到两行或选了好几列时置灰
fn sort_entries(locale: Locale, spot: &TableSpot) -> [MenuEntry; 2] {
    [
        (locale.text("table_sort_asc"), "icons/arrow-down-narrow-wide.svg", false),
        (locale.text("table_sort_desc"), "icons/arrow-down-wide-narrow.svg", true),
    ]
    .map(|(label, icon, descending)| {
        let at = spot.clone();
        MenuEntry::item(label, move |this, _, cx| this.table_sort_by_col(&at, descending, cx))
            .icon(icon, None)
            .disabled(!spot.can_sort())
    })
}

fn zoom_table_entry(locale: Locale, block_id: u64) -> MenuEntry {
    MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| this.open_table_viewer(block_id, window, cx))
        .icon("icons/maximize-2.svg", None)
}

fn select_table_entry(locale: Locale, block_id: u64) -> MenuEntry {
    MenuEntry::item(locale.text("table_select_all"), move |this, _, _| {
        if let Some(idx) = this.block_index_of(block_id) {
            this.selected_image = None;
            this.select_whole_table(idx);
        }
    })
    .icon("icons/scan.svg", None)
}

fn select_line_entry(locale: Locale, spot: &TableSpot, cols: bool) -> MenuEntry {
    let (label, icon) = if cols {
        (locale.text("table_select_col"), "icons/columns-3.svg")
    } else {
        (locale.text("table_select_row"), "icons/rows-3.svg")
    };
    let at = spot.clone();
    MenuEntry::item(label, move |this, _, cx| this.table_select_lines(&at, cols, cx)).icon(icon, None)
}

/// 选中多行多列时文案带数量，只有一行一列时不带
fn counted(count: usize, one: &'static str, many: String) -> String {
    if count > 1 { many } else { one.to_string() }
}

/// 插入行、插入列。整行选区只给行，整列选区只给列；选区含表头时上方不能插
fn insert_line_entries(locale: Locale, spot: &TableSpot) -> Vec<MenuEntry> {
    let (r, c) = (spot.rows.len(), spot.cols.len());
    let rows = [
        (
            TableEdit::RowAbove,
            counted(r, locale.text("table_row_above"), locale.format("table_rows_above_n", "count", &r)),
            "icons/arrow-up-to-line.svg",
            spot.rows.start == 0,
        ),
        (
            TableEdit::RowBelow,
            counted(r, locale.text("table_row_below"), locale.format("table_rows_below_n", "count", &r)),
            "icons/arrow-down-to-line.svg",
            false,
        ),
    ];
    let cols = [
        (
            TableEdit::ColLeft,
            counted(c, locale.text("table_col_left"), locale.format("table_cols_left_n", "count", &c)),
            "icons/arrow-left-to-line.svg",
            false,
        ),
        (
            TableEdit::ColRight,
            counted(c, locale.text("table_col_right"), locale.format("table_cols_right_n", "count", &c)),
            "icons/arrow-right-to-line.svg",
            false,
        ),
    ];
    let entry = |(edit, label, icon, disabled)| {
        let at = spot.clone();
        MenuEntry::item(label, move |this, _, cx| this.table_insert_beside(&at, edit, cx))
            .icon(icon, None)
            .disabled(disabled)
    };
    let mut out = Vec::new();
    if spot.kind != Some(SelKind::Cols) {
        out.extend(rows.map(entry));
    }
    if spot.kind != Some(SelKind::Rows) {
        out.extend(cols.map(entry));
    }
    out
}

fn remove_line_entry(locale: Locale, spot: &TableSpot, cols: bool) -> MenuEntry {
    let (label, enabled) = if cols {
        let n = spot.cols.len();
        let label = counted(n, locale.text("table_del_col"), locale.format("table_del_cols_n", "count", &n));
        (label, spot.can_remove_cols())
    } else {
        let n = spot.rows.len();
        let label = counted(n, locale.text("table_del_row"), locale.format("table_del_rows_n", "count", &n));
        (label, spot.can_remove_rows())
    };
    let at = spot.clone();
    MenuEntry::item(label, move |this, _, cx| this.table_remove_lines(&at, cols, cx))
        .icon("icons/minus.svg", None)
        .disabled(!enabled)
}

/// 「转换为」：当前类型打勾
fn convert_menu(locale: Locale, block: &RichBlock) -> MenuEntry {
    let id = block.id();
    let current = match block {
        RichBlock::Paragraph { .. } => Some(SlashKind::Paragraph),
        RichBlock::Heading { level, .. } => Some(SlashKind::Heading(*level)),
        RichBlock::BulletListItem { .. } => Some(SlashKind::Bullet),
        RichBlock::OrderedListItem { .. } => Some(SlashKind::Ordered),
        RichBlock::TaskListItem { .. } => Some(SlashKind::Task),
        RichBlock::Blockquote { .. } => Some(SlashKind::Quote),
        _ => None,
    };
    let entry = |(kind, key, icon, shortcut): (SlashKind, &'static str, &'static str, &'static str)| {
        MenuEntry::item(locale.text(key), move |this, _, _| {
            // 已经是这种类型就不动（列表、引用的切换函数再调一次会变回正文）
            if current == Some(kind) {
                return;
            }
            let Some(idx) = this.block_index_of(id) else {
                return;
            };
            match kind {
                SlashKind::Heading(level) => this.doc.set_heading_level(idx, level),
                SlashKind::Bullet => this.doc.toggle_bullet_list(idx),
                SlashKind::Ordered => this.doc.toggle_ordered_list(idx),
                SlashKind::Task => this.doc.toggle_task_list(idx),
                SlashKind::Quote => this.doc.convert_to_blockquote(idx),
                _ => this.doc.set_heading_level(idx, 0),
            }
            this.clamp_cursor_after_doc_change();
        })
        .icon(icon, None)
        .checked(current == Some(kind))
        .shortcut(shortcut)
    };
    let mut items: Vec<MenuEntry> = [
        (SlashKind::Paragraph, "blk_paragraph", "icons/pilcrow.svg", "ctrl-0"),
        (SlashKind::Heading(1), "blk_h1", "icons/heading-1.svg", "ctrl-1"),
        (SlashKind::Heading(2), "blk_h2", "icons/heading-2.svg", "ctrl-2"),
        (SlashKind::Heading(3), "blk_h3", "icons/heading-3.svg", "ctrl-3"),
        (SlashKind::Heading(4), "blk_h4", "icons/heading-4.svg", "ctrl-4"),
        (SlashKind::Heading(5), "blk_h5", "icons/heading-5.svg", "ctrl-5"),
        (SlashKind::Heading(6), "blk_h6", "icons/heading-6.svg", "ctrl-6"),
    ]
    .map(entry)
    .into();
    items.push(MenuEntry::separator());
    items.extend(
        [
            (SlashKind::Bullet, "blk_bullet", "icons/list.svg", "ctrl-shift-8"),
            (SlashKind::Ordered, "blk_ordered", "icons/list-ordered.svg", "ctrl-shift-7"),
            (SlashKind::Task, "blk_task", "icons/square-check.svg", "ctrl-shift-9"),
            (SlashKind::Quote, "blk_quote", "icons/quote.svg", "ctrl-shift-q"),
        ]
        .map(entry),
    );
    MenuEntry::submenu(locale.text("ctx_convert_to"), items).icon("icons/replace.svg", None)
}

/// 「插入」：名称、图标、执行都和 `/` 菜单同一套；`at_end` 时先在文档末尾备好空段落
fn insert_menu(locale: Locale, at_end: bool) -> MenuEntry {
    let items = [
        (SlashKind::Link, Some("ctrl-k")),
        (SlashKind::ImageLocal, Some("ctrl-shift-i")),
        (SlashKind::Table, Some("ctrl-t")),
        (SlashKind::CodeBlock, Some("ctrl-shift-k")),
        (SlashKind::MathBlock, Some("ctrl-shift-m")),
        (SlashKind::Mermaid, Some("ctrl-shift-g")),
        (SlashKind::Whiteboard, Some("ctrl-shift-d")),
        (SlashKind::CalloutMenu, None),
        (SlashKind::Footnote, None),
        (SlashKind::Divider, None),
    ]
    .into_iter()
    .map(|(kind, shortcut)| {
        let spec = SLASH_SPECS.iter().find(|spec| spec.kind == kind);
        let entry = MenuEntry::item(MarkdownWorkspace::slash_label(locale, kind), move |this, window, cx| {
            if at_end {
                this.at_trailing_paragraph(|this| this.execute_slash_kind(kind, window, cx));
            } else {
                this.execute_slash_kind(kind, window, cx);
            }
        })
        .icon(spec.map_or("icons/plus.svg", |s| s.icon), spec.map(|s| rgb(s.color).into()));
        // 快捷键插在光标处，和插到文档末尾不是一回事
        match shortcut.filter(|_| !at_end) {
            Some(spec) => entry.shortcut(spec),
            None => entry,
        }
    })
    .collect();
    MenuEntry::submenu(locale.text("ctx_insert"), items).icon("icons/plus.svg", None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_objects_are_found_with_their_range() {
        let doc = RichDoc::from_markdown("a [b](https://x.y) $z^2$ c[^1]\n\n[^1]: note", None);
        let rt = doc.leaf_rich_text(LeafAddr::Block(0)).unwrap();
        let text = rt.plain_text();
        // 正文开头和普通字上没有对象
        assert_eq!(inline_object_at(rt, 0), None, "{text}");
        let link = inline_object_at(rt, 2).unwrap();
        assert_eq!(link, (2..3, InlineObject::Link { url: "https://x.y".into() }));
        let math = inline_object_at(rt, 4).unwrap();
        assert_eq!(math, (4..7, InlineObject::Math { tex: "z^2".into() }));
        let note = inline_object_at(rt, 9).unwrap();
        assert_eq!(note, (9..12, InlineObject::Footnote { label: "1".into() }));
    }

    #[test]
    fn delete_entry_names_the_block() {
        let label = |md: &str| delete_label(Locale::Chinese, &RichDoc::from_markdown(md, None).blocks[0]);
        assert_eq!(label("```rust\nx\n```"), "删除代码块");
        assert_eq!(label("```mermaid\ngraph TD\n```"), "删除图表");
        assert_eq!(label("```excalidraw\n{}\n```"), "删除白板");
        assert_eq!(label("$$\nx\n$$"), "删除公式");
        assert_eq!(label("<video src=\"a.mp4\"></video>"), "删除视频");
        assert_eq!(label("---"), "删除当前块");
    }

    #[test]
    fn click_below_the_last_block_is_blank() {
        // 三块，底边 30 / 80 / 100
        let tops = [0.0, 30.0, 80.0, 100.0];
        assert_eq!(block_at_y(&tops, 3, 10.0), Some(0));
        assert_eq!(block_at_y(&tops, 3, 30.0), Some(1));
        assert_eq!(block_at_y(&tops, 3, 99.0), Some(2));
        assert_eq!(block_at_y(&tops, 3, 100.0), None);
        // 还没排过版
        assert_eq!(block_at_y(&[], 3, 10.0), None);
        // 刚删了一块、位置还是上一帧的
        assert_eq!(block_at_y(&tops, 2, 99.0), None);
    }

    #[test]
    fn click_inside_a_cross_block_selection_counts_as_inside() {
        let doc = RichDoc::from_markdown("abc\n\ndef\n\nghi", None);
        let at = |block, offset| DocPos { leaf: LeafAddr::Block(block), offset };
        let (start, end) = (at(0, 1), at(1, 2));
        assert!(within(&doc, start, at(0, 2), end));
        assert!(within(&doc, start, at(1, 0), end));
        assert!(within(&doc, start, end, end));
        assert!(!within(&doc, start, at(0, 0), end));
        assert!(!within(&doc, start, at(1, 3), end));
        assert!(!within(&doc, start, at(2, 0), end));
    }
}
