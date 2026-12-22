//! 主页内容区的行表：把“最近”“文件库”和搜索结果都排成一列高度已知的行。
//! 只画看得见的行（一个文件夹最多 200 篇，全画一遍要排几千个元素），方向键也按这张表移动。

use std::ops::Range;

/// 列表里文件夹行、文档行的高度
pub(in crate::workspace) const ROW_H: f32 = 40.0;
pub(super) const TABLE_HEAD_H: f32 = 32.0;
pub(super) const HEADING_H: f32 = 28.0;
pub(super) const CARD_GAP: f32 = 16.0;
/// 宫格卡片：最窄多宽时少排一列，和它的高度
const CARD_MIN_W: f32 = 232.0;
pub(super) const CARD_H: f32 = 164.0;
/// “继续写”的卡片，最多一排三张
const CONTINUE_MIN_W: f32 = 250.0;
const CONTINUE_MAX: usize = 3;
pub(super) const CONTINUE_H: f32 = 136.0;
const SECTION_GAP: f32 = 22.0;
/// 内容比这窄时列表不显示位置和大小，标题优先
const COMPACT_W: f32 = 640.0;
/// 可见范围上下各多画这么高，快速滚动时不露白
const OVERSCAN: f32 = 240.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum HomePage {
    Recent,
    Library,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowKind {
    ContinueHeading,
    PinnedHeading,
    RecentHeading,
    /// “只列出最近修改的 200 篇”
    CappedNote,
    TableHead,
    Folder,
    Doc,
    /// 一排卡片；`columns` 是满一排的张数
    Cards { columns: usize, continue_writing: bool },
    /// “在正文里搜索”
    SearchBodies,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::workspace) struct HomeRow {
    pub(super) kind: RowKind,
    pub(super) y: f32,
    pub(super) h: f32,
    /// 这一行放的是第几项到第几项（先是文件夹，后是文档）；标题之类是空的
    pub(super) items: Range<usize>,
}

/// 一个文件夹或一篇文档画在内容里的哪一块
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::workspace) struct ItemSlot {
    pub(super) kind: RowKind,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) w: f32,
    pub(super) h: f32,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::workspace) struct HomeLayoutInput {
    pub(in crate::workspace) page: HomePage,
    pub(in crate::workspace) grid: bool,
    /// 内容宽度（不含两侧留白）
    pub(in crate::workspace) width: f32,
    pub(in crate::workspace) folders: usize,
    pub(in crate::workspace) docs: usize,
    /// “最近”页的文档里，开头几篇放在“继续写”，接着几篇是置顶的
    pub(in crate::workspace) lead: usize,
    pub(in crate::workspace) pinned: usize,
    pub(in crate::workspace) capped: bool,
    /// 搜索时能不能接着搜正文（没有工作区就不能）
    pub(in crate::workspace) can_search_bodies: bool,
}

#[derive(Clone, Debug, Default)]
pub(in crate::workspace) struct HomeLayout {
    pub(super) rows: Vec<HomeRow>,
    /// 每张表格的上边和高度，用来画圆角底板
    pub(super) tables: Vec<(f32, f32)>,
    pub(super) height: f32,
}

fn columns_for(width: f32, min_w: f32) -> usize {
    (((width + CARD_GAP) / (min_w + CARD_GAP)).floor() as usize).max(1)
}

/// “继续写”放几篇
pub(in crate::workspace) fn lead_count(width: f32, recent: usize) -> usize {
    columns_for(width, CONTINUE_MIN_W).min(CONTINUE_MAX).min(recent)
}

pub(super) fn is_compact(width: f32) -> bool {
    width < COMPACT_W
}

impl HomeLayout {
    pub(in crate::workspace) fn new(input: HomeLayoutInput) -> Self {
        let mut out = Self::default();
        let HomeLayoutInput { page, grid, width, folders, docs, lead, pinned, .. } = input;
        let total = folders + docs;
        if page == HomePage::Recent {
            if lead > 0 {
                out.push(RowKind::ContinueHeading, HEADING_H, 0..0);
                out.push(RowKind::Cards { columns: lead, continue_writing: true }, CONTINUE_H, 0..lead);
            }
            let rest = lead + pinned;
            for (heading, items) in [(RowKind::PinnedHeading, lead..rest), (RowKind::RecentHeading, rest..total)] {
                if items.is_empty() {
                    continue;
                }
                if out.height > 0.0 {
                    out.height += SECTION_GAP;
                }
                out.push(heading, HEADING_H, 0..0);
                out.push_items(grid, width, 0, items);
            }
            return out;
        }
        if input.capped {
            out.push(RowKind::CappedNote, HEADING_H, 0..0);
        }
        out.push_items(grid, width, folders, 0..total);
        if page == HomePage::Search && total > 0 && input.can_search_bodies {
            out.height += CARD_GAP;
            out.push(RowKind::SearchBodies, ROW_H, 0..0);
        }
        out
    }

    /// 一段文件夹和文档，画成表格或一排排卡片；前 `folders` 项是文件夹
    fn push_items(&mut self, grid: bool, width: f32, folders: usize, items: Range<usize>) {
        let out = self;
        let (mut next, total) = (items.start, items.end);
        // 文件夹始终是列表最上面的几行；宫格只管文档
        let listed_to = if grid { next + folders } else { total };
        if next < listed_to {
            let top = out.height;
            // 宫格里这张表只有文件夹，没有时间和大小可写
            if !grid {
                out.push(RowKind::TableHead, TABLE_HEAD_H, 0..0);
            }
            for ix in next..listed_to {
                let kind = if ix < folders { RowKind::Folder } else { RowKind::Doc };
                out.push(kind, ROW_H, ix..ix + 1);
            }
            out.tables.push((top, out.height - top));
            next = listed_to;
        }
        if next < total {
            if folders > 0 {
                out.height += SECTION_GAP;
            }
            let columns = columns_for(width, CARD_MIN_W);
            while next < total {
                let end = (next + columns).min(total);
                out.push(RowKind::Cards { columns, continue_writing: false }, CARD_H, next..end);
                next = end;
                if next < total {
                    out.height += CARD_GAP;
                }
            }
        }
    }

    fn push(&mut self, kind: RowKind, h: f32, items: Range<usize>) {
        self.rows.push(HomeRow { kind, y: self.height, h, items });
        self.height += h;
    }

    pub(in crate::workspace) fn height(&self) -> f32 {
        self.height
    }

    /// 视口里看得见的行。`top` 是视口上边在内容里的位置
    pub(super) fn visible(&self, top: f32, viewport_h: f32) -> &[HomeRow] {
        let start = self.rows.partition_point(|r| r.y + r.h < top - OVERSCAN);
        let end = self.rows.partition_point(|r| r.y <= top + viewport_h + OVERSCAN);
        &self.rows[start..end.max(start)]
    }

    /// 每一项的位置，顺序和项目一样
    pub(in crate::workspace) fn slots(&self, width: f32) -> Vec<ItemSlot> {
        self.rows
            .iter()
            .flat_map(|row| {
                let columns = if let RowKind::Cards { columns, .. } = row.kind { columns } else { 1 };
                let w = (width - CARD_GAP * (columns - 1) as f32) / columns as f32;
                (0..row.items.len()).map(move |column| ItemSlot {
                    kind: row.kind,
                    x: column as f32 * (w + CARD_GAP),
                    y: row.y,
                    w,
                    h: row.h,
                })
            })
            .collect()
    }

    /// 键盘打开第 `item` 项的右键菜单时，菜单左上角在内容里的位置：标题左边、标题下面，不挡住标题
    pub(in crate::workspace) fn menu_anchor(&self, item: usize, width: f32) -> Option<(f32, f32)> {
        let slot = self.slots(width).get(item).copied()?;
        Some(match slot.kind {
            RowKind::Cards { .. } => (slot.x + 16.0, slot.y + 40.0),
            _ => (slot.x + 42.0, slot.y + slot.h - 4.0),
        })
    }

    /// 第 `item` 项所在的行的上边和下边
    pub(in crate::workspace) fn span_of(&self, item: usize) -> Option<(f32, f32)> {
        self.rows.iter().find(|r| r.items.contains(&item)).map(|r| (r.y, r.y + r.h))
    }

    /// 方向键：上下按行移动并尽量保持列，左右在卡片之间移动。没有选中时从第一项开始
    pub(in crate::workspace) fn step(&self, from: Option<usize>, dir: HomeStep) -> Option<usize> {
        let rows: Vec<&Range<usize>> = self.rows.iter().map(|r| &r.items).filter(|r| !r.is_empty()).collect();
        let last = rows.last()?.end - 1;
        let Some(from) = from.filter(|ix| *ix <= last) else {
            return Some(if dir == HomeStep::Last { last } else { 0 });
        };
        let row = rows.iter().position(|r| r.contains(&from))?;
        let column = from - rows[row].start;
        let in_row = |r: &Range<usize>| (r.start + column).min(r.end - 1);
        Some(match dir {
            HomeStep::Up => row.checked_sub(1).map_or(from, |r| in_row(rows[r])),
            HomeStep::Down => rows.get(row + 1).map_or(from, |r| in_row(r)),
            HomeStep::Left => from.saturating_sub(1),
            HomeStep::Right => (from + 1).min(last),
            HomeStep::First => 0,
            HomeStep::Last => last,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum HomeStep {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(page: HomePage, grid: bool, width: f32, folders: usize, docs: usize) -> HomeLayout {
        HomeLayout::new(HomeLayoutInput {
            page,
            grid,
            width,
            folders,
            docs,
            lead: if page == HomePage::Recent { lead_count(width, docs) } else { 0 },
            pinned: 0,
            capped: false,
            can_search_bodies: true,
        })
    }

    #[test]
    fn pinned_documents_get_their_own_section() {
        let kinds = |lead: usize, pinned: usize, docs: usize, grid: bool| {
            let l = HomeLayout::new(HomeLayoutInput {
                page: HomePage::Recent,
                grid,
                width: 1064.0,
                folders: 0,
                docs,
                lead,
                pinned,
                capped: false,
                can_search_bodies: true,
            });
            let placed: Vec<usize> = l.rows.iter().flat_map(|r| r.items.clone()).collect();
            assert_eq!(placed, (0..docs).collect::<Vec<_>>());
            assert!(l.rows.windows(2).all(|w| w[0].y + w[0].h <= w[1].y));
            let headings: Vec<RowKind> = l
                .rows
                .iter()
                .map(|r| r.kind)
                .filter(|k| matches!(k, RowKind::ContinueHeading | RowKind::PinnedHeading | RowKind::RecentHeading))
                .collect();
            (headings, l.tables.len())
        };
        use RowKind::{ContinueHeading, PinnedHeading, RecentHeading};
        assert_eq!(kinds(3, 2, 9, false), (vec![ContinueHeading, PinnedHeading, RecentHeading], 2));
        assert_eq!(kinds(3, 2, 9, true), (vec![ContinueHeading, PinnedHeading, RecentHeading], 0));
        assert_eq!(kinds(3, 0, 9, false), (vec![ContinueHeading, RecentHeading], 1));
        assert_eq!(kinds(1, 2, 3, false), (vec![ContinueHeading, PinnedHeading], 1));
        assert_eq!(kinds(0, 2, 2, false), (vec![PinnedHeading], 1), "只有置顶、没有最近打开的");
        assert_eq!(kinds(2, 0, 2, false), (vec![ContinueHeading], 0));
        assert_eq!(kinds(0, 0, 0, false), (vec![], 0));
    }

    #[test]
    fn every_item_is_placed_once_and_rows_never_overlap() {
        for page in [HomePage::Recent, HomePage::Library, HomePage::Search] {
            for grid in [false, true] {
                for (width, folders, docs) in [(504.0, 0, 1), (504.0, 3, 9), (1064.0, 0, 200), (1064.0, 4, 0), (0.0, 1, 2)] {
                    let folders = if page == HomePage::Recent { 0 } else { folders };
                    let l = layout(page, grid, width, folders, docs);
                    let placed: Vec<usize> = l.rows.iter().flat_map(|r| r.items.clone()).collect();
                    assert_eq!(placed, (0..folders + docs).collect::<Vec<_>>(), "{page:?} {grid} {width}");
                    assert!(l.rows.windows(2).all(|w| w[0].y + w[0].h <= w[1].y));
                    assert!(l.rows.last().is_none_or(|r| r.y + r.h <= l.height));
                }
            }
        }
    }

    #[test]
    fn every_item_has_a_slot_inside_the_content() {
        for grid in [false, true] {
            let l = layout(HomePage::Library, grid, 1064.0, 2, 9);
            let slots = l.slots(1064.0);
            assert_eq!(slots.len(), 11);
            assert!(slots.iter().all(|s| s.x >= 0.0 && s.x + s.w <= 1064.01 && s.y + s.h <= l.height));
            assert!(slots.windows(2).all(|p| p[1].y > p[0].y || p[1].x >= p[0].x + p[0].w));
        }
    }

    #[test]
    fn a_keyboard_menu_opens_inside_the_item_it_is_for() {
        for grid in [false, true] {
            let layout = layout(HomePage::Library, grid, 900.0, 2, 9);
            for (ix, slot) in layout.slots(900.0).into_iter().enumerate() {
                let (x, y) = layout.menu_anchor(ix, 900.0).unwrap();
                assert!(x > slot.x && x < slot.x + slot.w, "item {ix}");
                assert!(y > slot.y && y < slot.y + slot.h, "item {ix}");
            }
            assert_eq!(layout.menu_anchor(11, 900.0), None);
        }
    }

    #[test]
    fn the_continue_row_follows_the_width() {
        let first = |width: f32| {
            layout(HomePage::Recent, false, width, 0, 9)
                .rows
                .iter()
                .find(|r| !r.items.is_empty())
                .map(|r| r.items.len())
        };
        assert_eq!((first(504.0), first(600.0), first(1064.0)), (Some(1), Some(2), Some(3)));
    }

    #[test]
    fn the_grid_lists_folders_without_a_table_head() {
        let heads = |grid: bool| {
            let l = layout(HomePage::Library, grid, 1064.0, 2, 3);
            assert_eq!(l.tables[0].0, 0.0);
            l.rows.iter().filter(|r| r.kind == RowKind::TableHead).count()
        };
        assert_eq!((heads(false), heads(true)), (1, 0));
    }

    #[test]
    fn only_rows_near_the_viewport_are_drawn() {
        let l = layout(HomePage::Library, false, 1064.0, 0, 200);
        assert!(l.visible(0.0, 800.0).len() < 40);
        let middle = l.visible(4000.0, 800.0);
        assert!(middle.first().is_some_and(|r| r.y <= 4000.0));
        assert!(middle.last().is_some_and(|r| r.y + r.h >= 4800.0));
        assert!(layout(HomePage::Library, false, 1064.0, 0, 0).visible(0.0, 800.0).is_empty());
    }

    #[test]
    fn arrows_move_by_row_and_keep_the_column() {
        // 两个文件夹，再是每排四张卡片
        let l = layout(HomePage::Library, true, 1064.0, 2, 6);
        assert_eq!(l.step(None, HomeStep::Down), Some(0));
        assert_eq!(l.step(Some(1), HomeStep::Down), Some(2));
        assert_eq!(l.step(Some(5), HomeStep::Down), Some(7), "最后一排不满时停在最后一张");
        assert_eq!(l.step(Some(7), HomeStep::Down), Some(7));
        assert_eq!(l.step(Some(4), HomeStep::Up), Some(1));
        assert_eq!(l.step(Some(0), HomeStep::Up), Some(0));
        assert_eq!(l.step(Some(7), HomeStep::Right), Some(7));
        assert_eq!(l.step(Some(0), HomeStep::Left), Some(0));
        assert_eq!(l.step(Some(3), HomeStep::Last), Some(7));
        assert_eq!(l.step(Some(99), HomeStep::Down), Some(0), "选中的项已经不在了");
        assert_eq!(HomeLayout::default().step(None, HomeStep::Down), None);
    }
}
