//! 编辑区右键菜单：先判断点中了什么并把光标移过去，再按对象给对应的短菜单。

use gpui_kit::{App, Context, MouseDownEvent, Pixels, Point, Window, rgb};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;

use crate::markdown::TableAlign;
use crate::markdown::richtext::{DocPos, LeafAddr, RichBlock, RichDoc};
use crate::ui::i18n::Locale;
use crate::ui::wysiwyg::hit_test_leaves;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::ops::table_ui::{CellSel, SelKind, TableSpot, Zone, cell_addr, grid_row};
use crate::workspace::types::{EditorViewMode, SLASH_SPECS, SlashKind, TableEdit};

/// 右键点中的对象，决定出哪份菜单
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ContextTarget {
    /// 点在已有的文字选区里
    Selection,
    /// 点在已有的单元格选区里，或点在行列把手上
    Cells,
    /// 已选中的图片
    Image,
    /// 光标已移到点中的单元格
    Cell,
    /// 光标已移到点中的文字块
    Text,
    /// 光标已移到点中的源码块（代码块、展开的公式和 HTML 等）
    Raw,
    /// 没有文字光标可落的卡片（Mermaid、白板、视频、公式预览、目录、分割线等）
    Card(u64),
    /// 文档末尾下面的空白
    Blank,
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
        self.cancel_smooth_scroll();
        self.dismiss_footnote_popover();
        self.dragging = false;
        self.overlay.emoji_autocomplete = None;
        self.table_resize_block_id = None;
        self.table_resize_hover = None;
        self.editing_code_lang_id = None;
        self.table_ui.press_cell = None;

        let target = self.take_context_target(event.position, window, cx);
        // 光标已经移到点中处，「在源码中定位」就按新光标算
        let source = match target {
            ContextTarget::Card(id) => self
                .wysiwyg_source_target_at_window_y(event.position.y)
                .and_then(|(_, _, rel_y)| Some((LeafAddr::Block(self.block_index_of(id)?), 0, rel_y))),
            _ => self.wysiwyg_source_target_at_window_y(event.position.y),
        };
        let entries = self.context_menu_entries(target, source, cx);
        self.open_context_menu(editor_menu_key(), event.position, entries, cx);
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
                let atom = geoms.get(&key).and_then(|g| g.atom_at(at));
                (key, caret, atom)
            })
        };
        let Some((addr, caret, atom)) =
            hit.and_then(|(key, caret, atom)| Some((self.doc.locate_leaf(key)?, caret, atom)))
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

        // 5. 普通位置：光标移过去
        self.selected_image = None;
        self.place_caret(addr, caret, false);
        match addr {
            LeafAddr::TableCell { .. } => ContextTarget::Cell,
            LeafAddr::Block(i) if self.doc.blocks.get(i).is_some_and(|b| b.raw_text().is_some()) => ContextTarget::Raw,
            LeafAddr::Block(_) => ContextTarget::Text,
        }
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

    fn block_index_of(&self, block_id: u64) -> Option<usize> {
        self.doc.blocks.iter().position(|b| b.id() == block_id)
    }

    fn context_menu_entries(
        &self,
        target: ContextTarget,
        source: Option<(LeafAddr, usize, f32)>,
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
                            .icon("icons/link.svg", None),
                    ]);
                    if in_cell {
                        out.extend(self.nested_table_menu(locale));
                    }
                }
                out.extend([sep(), locate_entry(locale, source)]);
            }
            ContextTarget::Image => {
                if let Some((_, _, alt, url)) = self.selected_image_info() {
                    let zoom_url = url.clone();
                    out.extend([
                        MenuEntry::item(locale.text("image_zoom"), move |this, window, cx| {
                            this.open_image_lightbox(zoom_url.clone(), alt.clone(), window, cx);
                        })
                        .icon("icons/maximize-2.svg", None),
                        sep(),
                        self.cut_entry(locale),
                        MenuEntry::item(locale.text("ctx_copy_image"), move |this, window, cx| {
                            this.copy_image_to_clipboard(url.clone(), window, cx);
                        })
                        .icon("icons/copy.svg", None),
                        copy_md_entry(locale),
                        paste_entry(locale),
                    ]);
                }
                if in_cell {
                    out.push(sep());
                    out.extend(self.nested_table_menu(locale));
                }
                out.extend([sep(), locate_entry(locale, source)]);
            }
            ContextTarget::Cell => out = self.cell_menu(locale, source),
            ContextTarget::Cells => out = self.cells_menu(locale, source),
            ContextTarget::Text => {
                out.extend([
                    self.cut_entry(locale),
                    self.copy_entry(locale),
                    paste_entry(locale),
                    paste_plain_entry(locale),
                    sep(),
                ]);
                if let Some(block) = block.filter(|b| !matches!(b, RichBlock::FootnoteDef { .. })) {
                    out.push(convert_menu(locale, block));
                }
                out.extend([insert_menu(locale, false), sep(), locate_entry(locale, source)]);
            }
            ContextTarget::Raw => {
                out.extend([
                    self.cut_entry(locale),
                    self.copy_entry(locale),
                    paste_entry(locale),
                    sep(),
                    locate_entry(locale, source),
                ]);
                if let Some(block) = block {
                    out.extend([sep(), delete_block_entry(locale.text("ctx_delete_block"), block.id())]);
                }
            }
            ContextTarget::Card(id) => out.extend([
                MenuEntry::item(locale.text("ctx_copy_md"), move |this, window, cx| {
                    if let Some(block) = this.block_index_of(id).and_then(|i| this.doc.blocks.get(i)) {
                        Self::copy_with_notice(block.to_markdown(), window, cx);
                    }
                })
                .icon("icons/copy.svg", None),
                locate_entry(locale, source),
                sep(),
                delete_block_entry(locale.text("ctx_delete_block"), id),
            ]),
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
                    .icon("icons/scan.svg", None),
            ]),
        }
        out
    }

    /// 没有选区时能不能剪切、复制，看设置里有没有开「无选区时复制整行」
    fn can_copy(&self) -> bool {
        self.has_selection() || self.valid_table_sel().is_some() || self.prefs.copy_cut_line_without_selection
    }

    fn cut_entry(&self, locale: Locale) -> MenuEntry {
        MenuEntry::item(locale.text("ctx_cut"), |this, window, cx| this.cut_selection(window, cx))
            .icon("icons/scissors.svg", None)
            .disabled(!self.can_copy())
    }

    fn copy_entry(&self, locale: Locale) -> MenuEntry {
        MenuEntry::item(locale.text("ctx_copy"), |this, window, cx| this.copy_selection(false, window, cx))
            .icon("icons/copy.svg", None)
            .disabled(!self.can_copy())
    }

    // ---- 表格 ----

    /// 光标所在单元格的菜单
    fn cell_menu(&self, locale: Locale, source: Option<(LeafAddr, usize, f32)>) -> Vec<MenuEntry> {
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
        col.extend([sep(), select_line_entry(locale, &spot, true)]);
        let table = vec![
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
    fn cells_menu(&self, locale: Locale, source: Option<(LeafAddr, usize, f32)>) -> Vec<MenuEntry> {
        let Some(spot) = self.table_spot() else {
            return Vec::new();
        };
        let sep = MenuEntry::separator;
        let mut out = vec![self.cut_entry(locale), self.copy_entry(locale)];
        if spot.kind == Some(SelKind::Range) {
            let (id, row, col) = (spot.block_id, spot.rows.start, spot.cols.start);
            out.push(
                MenuEntry::item(locale.text("ctx_paste"), move |this, window, cx| {
                    let Some(idx) = this.block_index_of(id) else {
                        return;
                    };
                    this.table_ui.sel = None;
                    this.place_caret(cell_addr(idx, row, col), Caret::new(0), false);
                    this.paste_from_clipboard(window, cx);
                })
                .icon("icons/clipboard-paste.svg", None),
            );
        }
        let clear = spot.clone();
        out.extend([
            MenuEntry::item(locale.text("table_clear_cells"), move |this, _, cx| this.table_clear_spot(&clear, cx))
                .icon("icons/eraser.svg", None),
            sep(),
        ]);
        out.extend(insert_line_entries(locale, &spot));
        out.push(sep());
        match spot.kind {
            Some(SelKind::Rows) => {
                out.extend(self.shift_entries(locale, &spot, false));
                out.extend([sep(), remove_line_entry(locale, &spot, false)]);
            }
            Some(SelKind::Cols) => {
                out.extend(self.shift_entries(locale, &spot, true));
                out.push(align_menu(locale, self.align_entries(locale, &spot)));
                out.extend([sep(), remove_line_entry(locale, &spot, true)]);
            }
            _ => {
                let id = spot.block_id;
                let table = vec![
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
            select_table_entry(locale, spot.block_id),
            delete_block_entry(locale.text("table_delete_all"), spot.block_id),
        ]);
        Some(MenuEntry::submenu(locale.text("ctx_table"), items).icon("icons/table.svg", None))
    }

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
}

fn paste_entry(locale: Locale) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_paste"), |this, window, cx| this.paste_from_clipboard(window, cx))
        .icon("icons/clipboard-paste.svg", None)
}

fn paste_plain_entry(locale: Locale) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_paste_plain"), |this, window, cx| this.paste_plain_text(window, cx))
        .icon("icons/clipboard-paste.svg", None)
}

fn locate_entry(locale: Locale, source: Option<(LeafAddr, usize, f32)>) -> MenuEntry {
    MenuEntry::item(locale.text("ctx_locate_in_source"), move |this, window, cx| {
        if let Some((addr, offset, rel_y)) = source {
            this.locate_in_source(addr, offset, rel_y, window, cx);
        } else {
            this.set_mode(EditorViewMode::SourceCode, window, cx);
        }
    })
    .icon("icons/code-xml.svg", None)
}

fn delete_block_entry(label: &'static str, block_id: u64) -> MenuEntry {
    MenuEntry::item(label, move |this, _, cx| this.delete_block_by_id(block_id, cx))
        .icon("icons/trash.svg", None)
        .danger()
}

fn align_menu(locale: Locale, entries: Vec<MenuEntry>) -> MenuEntry {
    MenuEntry::submenu(locale.text("ctx_table_align"), entries).icon("icons/text-align-start.svg", None)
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
    let entry = |(kind, key, icon): (SlashKind, &'static str, &'static str)| {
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
    };
    let mut items: Vec<MenuEntry> = [
        (SlashKind::Paragraph, "blk_paragraph", "icons/pilcrow.svg"),
        (SlashKind::Heading(1), "blk_h1", "icons/heading-1.svg"),
        (SlashKind::Heading(2), "blk_h2", "icons/heading-2.svg"),
        (SlashKind::Heading(3), "blk_h3", "icons/heading-3.svg"),
        (SlashKind::Heading(4), "blk_h4", "icons/heading-4.svg"),
        (SlashKind::Heading(5), "blk_h5", "icons/heading-5.svg"),
        (SlashKind::Heading(6), "blk_h6", "icons/heading-6.svg"),
    ]
    .map(entry)
    .into();
    items.push(MenuEntry::separator());
    items.extend(
        [
            (SlashKind::Bullet, "blk_bullet", "icons/list.svg"),
            (SlashKind::Ordered, "blk_ordered", "icons/list-ordered.svg"),
            (SlashKind::Task, "blk_task", "icons/square-check.svg"),
            (SlashKind::Quote, "blk_quote", "icons/quote.svg"),
        ]
        .map(entry),
    );
    MenuEntry::submenu(locale.text("ctx_convert_to"), items).icon("icons/replace.svg", None)
}

/// 「插入」：名称、图标、执行都和 `/` 菜单同一套；`at_end` 时先在文档末尾备好空段落
fn insert_menu(locale: Locale, at_end: bool) -> MenuEntry {
    let items = [
        SlashKind::Link,
        SlashKind::ImageLocal,
        SlashKind::Table,
        SlashKind::CodeBlock,
        SlashKind::MathBlock,
        SlashKind::Mermaid,
        SlashKind::Whiteboard,
        SlashKind::CalloutMenu,
        SlashKind::Footnote,
        SlashKind::Divider,
    ]
    .into_iter()
    .map(|kind| {
        let spec = SLASH_SPECS.iter().find(|spec| spec.kind == kind);
        MenuEntry::item(MarkdownWorkspace::slash_label(locale, kind), move |this, window, cx| {
            if at_end {
                this.at_trailing_paragraph(|this| this.execute_slash_kind(kind, window, cx));
            } else {
                this.execute_slash_kind(kind, window, cx);
            }
        })
        .icon(spec.map_or("icons/plus.svg", |s| s.icon), spec.map(|s| rgb(s.color).into()))
    })
    .collect();
    MenuEntry::submenu(locale.text("ctx_insert"), items).icon("icons/plus.svg", None)
}

#[cfg(test)]
mod tests {
    use super::*;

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
