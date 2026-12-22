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

#[derive(Clone, Copy, Debug)]
pub(in crate::workspace) struct HomeLayoutInput {
    pub(in crate::workspace) page: HomePage,
    pub(in crate::workspace) grid: bool,
    /// 内容宽度（不含两侧留白）
    pub(in crate::workspace) width: f32,
    pub(in crate::workspace) folders: usize,
    pub(in crate::workspace) docs: usize,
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

pub(super) fn is_compact(width: f32) -> bool {
    width < COMPACT_W
}

impl HomeLayout {
    pub(in crate::workspace) fn new(input: HomeLayoutInput) -> Self {
        let mut out = Self::default();
        let HomeLayoutInput { page, grid, width, folders, docs, .. } = input;
        let total = folders + docs;
        let mut next = 0;
        if page == HomePage::Recent && docs > 0 {
            let columns = columns_for(width, CONTINUE_MIN_W).min(CONTINUE_MAX);
            next = columns.min(docs);
            out.push(RowKind::ContinueHeading, HEADING_H, 0..0);
            out.push(RowKind::Cards { columns, continue_writing: true }, CONTINUE_H, 0..next);
            if next == total {
                return out;
            }
            out.height += SECTION_GAP;
            out.push(RowKind::RecentHeading, HEADING_H, 0..0);
        }
        if input.capped {
            out.push(RowKind::CappedNote, HEADING_H, 0..0);
        }
        // 文件夹始终是列表最上面的几行；宫格只管文档
        let listed_to = if grid { folders } else { total };
        if next < listed_to {
            let top = out.height;
            out.push(RowKind::TableHead, TABLE_HEAD_H, 0..0);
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
        if page == HomePage::Search && total > 0 && input.can_search_bodies {
            out.height += CARD_GAP;
            out.push(RowKind::SearchBodies, ROW_H, 0..0);
        }
        out
    }

    fn push(&mut self, kind: RowKind, h: f32, items: Range<usize>) {
        self.rows.push(HomeRow { kind, y: self.height, h, items });
        self.height += h;
    }

    /// 视口里看得见的行。`top` 是视口上边在内容里的位置
    pub(super) fn visible(&self, top: f32, viewport_h: f32) -> &[HomeRow] {
        let start = self.rows.partition_point(|r| r.y + r.h < top - OVERSCAN);
        let end = self.rows.partition_point(|r| r.y <= top + viewport_h + OVERSCAN);
        &self.rows[start..end.max(start)]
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
            capped: false,
            can_search_bodies: true,
        })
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
