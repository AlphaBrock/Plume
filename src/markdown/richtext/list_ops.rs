//! 列表：切换列表类型、缩进和层级、回车与退格、有序列表的续号。

use std::collections::HashMap;

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::block::RichBlock;
use crate::markdown::richtext::rich_text::RichText;
use crate::markdown::richtext::RichDoc;

/// 记录某段有序列表在结构变更前的起始编号与书写风格（供变更后自动重编号）
#[derive(Clone, Copy, Debug)]
pub(super) struct OrderedRunInfo {
    pub(super) start: u32,
    /// 原列表是否为全写 `1.` 风格（如 `1. 一\n1. 二\n1. 三`），若是则保持每项为 `1.`
    pub(super) all_ones: bool,
}

impl RichDoc {
    /// `index` 上方是否有同一层（容器路径 `scope`、缩进 `level`）的列表项可以挂续行子块：
    /// 往上跳过更深的子项和已经挂在别的项下的内容，碰到同层项为是，碰到别的块为否。
    pub(super) fn has_list_item_above(&self, index: usize, scope: &[Ctn], level: u8) -> bool {
        for k in (0..index).rev() {
            let path = self.nest_of(k);
            if path.len() > scope.len() && path.starts_with(scope) {
                // 某个项的续行内容：挂在同层项下就说明同层项就在上面
                if path[scope.len()] == Ctn::Item(level) {
                    return true;
                }
                continue;
            }
            if path != scope {
                return false;
            }
            match self.blocks[k].list_indent() {
                Some(l) if l == level => return true,
                Some(l) if l > level => continue,
                _ => return false,
            }
        }
        false
    }

    /// 第 `index` 块若是列表项，马上要变成标题、段落或引用：它后面的子项脱离了列表，要重新排层级，
    /// 否则内存里还是深几层，保存后重新打开却浅了。
    pub(super) fn detach_children_of_former_item(&mut self, index: usize) {
        if !self.blocks.get(index).is_some_and(RichBlock::is_list_item) {
            return;
        }
        let mut meta = self.ordered_run_meta();
        meta.remove(&self.blocks[index].id());
        let scope = self.nest_of(index).to_vec();
        self.restart_list_levels_from(index + 1, &scope, &mut meta);
        self.restore_ordered_runs(&meta);
    }

    /// 列表在第 `start` 块前面断开了：后面这串列表项上面没有父项了，从最外层重新排层级，
    /// 原来谁是谁的子项、谁和谁同级都不变；挂在已断开那几层下面的续行块改挂到还在的上级，没有就移出列表。
    fn restart_list_levels_from(
        &mut self,
        start: usize,
        scope: &[Ctn],
        meta: &mut HashMap<u64, OrderedRunInfo>,
    ) {
        // 当前位置上方各级列表项原来的层级，下标就是新的层级
        let mut levels: Vec<u8> = Vec::new();
        for k in start..self.blocks.len() {
            let id = self.blocks[k].id();
            let path = self.nest_of(k).to_vec();
            if path == scope {
                let Some(old) = self.blocks[k].list_indent().filter(|&l| l > 0) else {
                    return;
                };
                while levels.last().is_some_and(|&l| l >= old) {
                    levels.pop();
                }
                let new = levels.len() as u8;
                levels.push(old);
                if new != old {
                    meta.remove(&id);
                    if let RichBlock::BulletListItem { indent, .. }
                    | RichBlock::OrderedListItem { indent, .. }
                    | RichBlock::TaskListItem { indent, .. } = &mut self.blocks[k]
                    {
                        *indent = new;
                    }
                }
            } else {
                let Some(&Ctn::Item(old)) = path.get(scope.len()).filter(|_| path.starts_with(scope)) else {
                    return;
                };
                let mut path = path;
                match levels.iter().rposition(|&l| l <= old) {
                    Some(new) => path[scope.len()] = Ctn::Item(new as u8),
                    None => {
                        path.remove(scope.len());
                    }
                }
                if path.is_empty() {
                    self.nest.remove(&id);
                } else {
                    self.nest.insert(id, path);
                }
            }
        }
    }

    pub fn toggle_bullet_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let scope = self.nest_of(index).to_vec();
        match block {
            RichBlock::BulletListItem { .. } => {
                self.blocks[index] = RichBlock::Paragraph { id, content };
                self.restart_list_levels_from(index + 1, &scope, &mut meta);
            }
            other => {
                let indent = if let Some(cur) = other.list_indent() {
                    cur
                } else if let Some(cont_level) = self.pop_trailing_item_nest(id) {
                    (cont_level + 1).min(5)
                } else {
                    0
                };
                meta.remove(&id);
                self.blocks[index] = RichBlock::BulletListItem { id, indent, content };
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
    }

    pub fn toggle_ordered_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let scope = self.nest_of(index).to_vec();
        match block {
            RichBlock::OrderedListItem { .. } => {
                meta.remove(&id);
                self.blocks[index] = RichBlock::Paragraph { id, content };
                self.restart_list_levels_from(index + 1, &scope, &mut meta);
            }
            other => {
                let indent = if let Some(cur) = other.list_indent() {
                    cur
                } else if let Some(cont_level) = self.pop_trailing_item_nest(id) {
                    (cont_level + 1).min(5)
                } else {
                    0
                };
                let new_scope = self.nest_of(index).to_vec();
                let next_num = index
                    .checked_sub(1)
                    .and_then(|p| self.list_item_at_level_above_in_scope(p, indent, &new_scope))
                    .and_then(|p| {
                        matches!(self.blocks[p], RichBlock::OrderedListItem { .. })
                            .then(|| self.display_numbers().get(&p).copied().unwrap_or(1) + 1)
                    })
                    .unwrap_or(1);
                meta.remove(&id);
                self.blocks[index] = RichBlock::OrderedListItem {
                    id,
                    indent,
                    number: next_num,
                    content,
                };
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
    }

    pub fn toggle_task_list(&mut self, index: usize) {
        let Some(block) = self.blocks.get(index).cloned() else {
            return;
        };
        let Some(content) = block.rich_text().cloned() else {
            return;
        };
        let id = block.id();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let scope = self.nest_of(index).to_vec();
        match block {
            RichBlock::TaskListItem { .. } => {
                self.blocks[index] = RichBlock::Paragraph { id, content };
                self.restart_list_levels_from(index + 1, &scope, &mut meta);
            }
            other => {
                let indent = if let Some(cur) = other.list_indent() {
                    cur
                } else if let Some(cont_level) = self.pop_trailing_item_nest(id) {
                    (cont_level + 1).min(5)
                } else {
                    0
                };
                meta.remove(&id);
                self.blocks[index] = RichBlock::TaskListItem {
                    id,
                    indent,
                    checked: false,
                    content,
                };
            }
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
    }

    /// 如果 `id` 的容器路径末尾是 `Ctn::Item(level)`，弹出它并返回 `Some(level)`（空路径同步清理）
    pub(super) fn pop_trailing_item_nest(&mut self, id: u64) -> Option<u8> {
        let path = self.nest.get_mut(&id)?;
        let level = match path.last() {
            Some(&Ctn::Item(l)) => l,
            _ => return None,
        };
        path.pop();
        if path.is_empty() {
            self.nest.remove(&id);
        }
        Some(level)
    }

    /// 在指定外层作用域 `scope`（如顶层 `[]` 或引用内 `[Ctn::Quote]`）内，第 `k` 块所处的列表层级：
    /// 同作用域列表项返回自身缩进；同作用域列表项内容区内的续行块返回该作用域下一层的 `Ctn::Item(l)`。
    pub(super) fn item_level_in_scope(&self, k: usize, scope: &[Ctn]) -> Option<u8> {
        let b = self.blocks.get(k)?;
        let p = self.nest_of(k);
        if p == scope {
            return b.list_indent();
        }
        if p.starts_with(scope)
            && let Some(&Ctn::Item(l)) = p.get(scope.len())
        {
            return Some(l);
        }
        None
    }

    /// 从第 `from` 块往上找同一作用域 `scope`、同一串列表里第 `level` 层的列表项（碰到更浅的项或列表外/跨作用域块就停）
    fn list_item_at_level_above_in_scope(&self, from: usize, level: u8, scope: &[Ctn]) -> Option<usize> {
        for k in (0..=from.min(self.blocks.len().checked_sub(1)?)).rev() {
            let p = self.nest_of(k);
            if p == scope {
                match self.blocks[k].list_indent() {
                    Some(l) if l == level => return Some(k),
                    Some(l) if l < level => return None,
                    Some(_) => {}
                    None => return None,
                }
            } else if p.starts_with(scope) {
                match p.get(scope.len()) {
                    Some(&Ctn::Item(l)) if l >= level => {}
                    _ => return None,
                }
            } else {
                return None;
            }
        }
        None
    }

    /// 当位于 `scope`、层级 `parent_level` 的列表项被删除或降级为列表外段落时，
    /// 清理紧跟其后从属于它的子块，避免残留无父列表项的孤儿 `Ctn::Item` 或越级子项。
    pub(super) fn detach_orphaned_list_children_from(
        &mut self,
        start_idx: usize,
        parent_level: u8,
        scope: &[Ctn],
        meta: &mut HashMap<u64, OrderedRunInfo>,
    ) {
        let mut k = start_idx;
        while k < self.blocks.len() {
            let id = self.blocks[k].id();
            let p = self.nest_of(k).to_vec();
            if p == scope {
                match self.blocks[k].list_indent() {
                    Some(l) if l > parent_level => {
                        meta.remove(&id);
                        match &mut self.blocks[k] {
                            RichBlock::BulletListItem { indent, .. }
                            | RichBlock::OrderedListItem { indent, .. }
                            | RichBlock::TaskListItem { indent, .. } => {
                                *indent = l.saturating_sub(1);
                            }
                            _ => {}
                        }
                        k += 1;
                    }
                    _ => break,
                }
            } else if p.starts_with(scope) {
                match p.get(scope.len()) {
                    Some(&Ctn::Item(l)) if l >= parent_level => {
                        meta.remove(&id);
                        if let Some(nest) = self.nest.get_mut(&id) {
                            if l == parent_level {
                                if parent_level == 0 {
                                    nest.remove(scope.len());
                                } else {
                                    nest[scope.len()] = Ctn::Item(parent_level - 1);
                                }
                            } else {
                                nest[scope.len()] = Ctn::Item(l - 1);
                            }
                            if nest.is_empty() {
                                self.nest.remove(&id);
                            }
                        }
                        k += 1;
                    }
                    _ => break,
                }
            } else {
                break;
            }
        }
    }

    /// 列表项落在 `prev` 和 `next` 两块之间时该在第几层，以及该学哪一项的列表类型：
    /// 下面紧跟的是列表项就当它的同级（最多比上面深一层），否则当上面那项的同级；
    /// 上面不是列表就回到最外层
    fn drop_level(&self, prev: Option<usize>, next: Option<usize>, scope: &[Ctn]) -> (u8, Option<usize>) {
        let pl = prev.and_then(|k| self.item_level_in_scope(k, scope));
        let next_item = next.filter(|&k| {
            self.blocks.get(k).is_some_and(RichBlock::is_list_item) && self.nest_of(k) == scope
        });
        let nl = next_item.and_then(|k| self.blocks[k].list_indent());
        match (prev, pl, nl) {
            (Some(p), Some(pl), Some(nl)) => {
                let level = nl.min(pl + 1);
                let like = if level == nl {
                    next_item
                } else {
                    self.list_item_at_level_above_in_scope(p, level, scope)
                };
                (level, like)
            }
            (Some(p), Some(pl), None) => (pl, self.list_item_at_level_above_in_scope(p, pl, scope)),
            (_, _, Some(0)) => (0, next_item),
            _ => (0, None),
        }
    }

    /// 第 `k` 个列表项改成和第 `like` 项一样的列表类型（有序/无序互换；`with_task` 时也跟着变成或变回任务项，
    /// 任务项的勾选状态会丢，所以只在内容为空时用）
    fn adopt_list_kind(&mut self, k: usize, like: usize, with_task: bool) {
        #[derive(PartialEq)]
        enum Kind {
            Bullet,
            Ordered,
            Task,
        }
        let kind = |b: &RichBlock| match b {
            RichBlock::BulletListItem { .. } => Some(Kind::Bullet),
            RichBlock::OrderedListItem { .. } => Some(Kind::Ordered),
            RichBlock::TaskListItem { .. } => Some(Kind::Task),
            _ => None,
        };
        let (Some(want), Some(have)) = (kind(&self.blocks[like]), kind(&self.blocks[k])) else {
            return;
        };
        // 任务项和无序项在 GFM 里本来就是同一串列表，平常只在有序/无序之间换；
        // 有勾选状态的任务项不变成有序项
        let want = if with_task {
            want
        } else {
            match (want == Kind::Ordered, &have) {
                (true, Kind::Bullet) => Kind::Ordered,
                (false, Kind::Ordered) => Kind::Bullet,
                _ => return,
            }
        };
        if want == have {
            return;
        }
        let (id, indent, content) = match &mut self.blocks[k] {
            RichBlock::BulletListItem { id, indent, content }
            | RichBlock::OrderedListItem { id, indent, content, .. }
            | RichBlock::TaskListItem { id, indent, content, .. } => (*id, *indent, std::mem::take(content)),
            _ => return,
        };
        self.blocks[k] = match want {
            Kind::Bullet => RichBlock::BulletListItem { id, indent, content },
            Kind::Ordered => RichBlock::OrderedListItem { id, indent, number: 1, content },
            Kind::Task => RichBlock::TaskListItem { id, indent, checked: false, content },
        };
    }

    /// 把 `span` 这组块在 `scope` 作用域内整体从第 `cur` 层挪到第 `next` 层：列表项改缩进，续行段落等改容器里的层级。
    /// 挪了的有序项不再算原来那段的：编号由它们落进的那段决定
    fn shift_span_levels(
        &mut self,
        span: std::ops::Range<usize>,
        cur: u8,
        next: u8,
        scope: &[Ctn],
        meta: &mut HashMap<u64, OrderedRunInfo>,
    ) {
        let d = i16::from(next) - i16::from(cur);
        let shift = |l: u8| (i16::from(l) + d).clamp(0, 5) as u8;
        for k in span {
            let id = self.blocks[k].id();
            meta.remove(&id);
            if d == 0 {
                continue;
            }
            let same_scope = self.nest_of(k) == scope;
            if same_scope {
                match &mut self.blocks[k] {
                    RichBlock::BulletListItem { indent, .. }
                    | RichBlock::OrderedListItem { indent, .. }
                    | RichBlock::TaskListItem { indent, .. } => {
                        *indent = shift(*indent);
                        continue;
                    }
                    _ => {}
                }
            }
            if let Some(nest) = self.nest.get_mut(&id)
                && nest.starts_with(scope)
                && let Some(Ctn::Item(l)) = nest.get_mut(scope.len())
                && *l >= cur
            {
                *l = shift(*l);
            }
        }
    }

    /// 搬到新位置的一组块：领头的是列表项就按新邻居定层级和列表类型（子项跟着一起挪层），
    /// 编号交给落进的那段列表重新数
    pub(super) fn relevel_moved(&mut self, span: std::ops::Range<usize>, meta: &mut HashMap<u64, OrderedRunInfo>) {
        let Some(cur) = self.blocks.get(span.start).and_then(RichBlock::list_indent) else {
            for k in span {
                meta.remove(&self.blocks[k].id());
            }
            return;
        };
        let scope = self.nest_of(span.start).to_vec();
        let (level, like) = self.drop_level(span.start.checked_sub(1), Some(span.end), &scope);
        let first = span.start;
        self.shift_span_levels(span, cur, level, &scope, meta);
        if let Some(like) = like {
            self.adopt_list_kind(first, like, false);
        }
    }

    /// 拖动中预览用：一组块落在插入点 `to`（挪动前的下标）时，领头的列表项会挪几层
    pub fn drop_level_delta(&self, span: &std::ops::Range<usize>, to: usize) -> i16 {
        let Some(cur) = self.blocks.get(span.start).and_then(RichBlock::list_indent) else {
            return 0;
        };
        let scope = self.nest_of(span.start);
        let (level, _) = self.drop_level(to.checked_sub(1), Some(to), scope);
        i16::from(level) - i16::from(cur)
    }

    /// 空列表项回车：深层的退回上一层，跟着上一层那串列表的类型往下编号；已在最外层返回 false
    pub fn outdent_empty_list_item(&mut self, index: usize) -> bool {
        let Some(cur) = self.blocks.get(index).and_then(RichBlock::list_indent) else {
            return false;
        };
        if cur == 0 {
            return false;
        }
        let scope = self.nest_of(index).to_vec();
        let target = cur - 1;
        let like = index
            .checked_sub(1)
            .and_then(|p| self.list_item_at_level_above_in_scope(p, target, &scope));
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let span = self.drag_span(index);
        self.shift_span_levels(span, cur, target, &scope, &mut meta);
        if let Some(like) = like {
            self.adopt_list_kind(index, like, true);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 空顶层列表项回车：退出列表变为同作用域普通段落，清理可能存在的孤儿续行子块，并重排后续有序列表编号。
    pub fn exit_empty_top_level_list_item(&mut self, index: usize) -> bool {
        let Some(cur) = self.blocks.get(index) else {
            return false;
        };
        if cur.list_indent() != Some(0) || !cur.rich_text().is_some_and(RichText::is_empty) {
            return false;
        }
        let id = cur.id();
        let scope = self.nest_of(index).to_vec();
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        meta.remove(&id);
        self.blocks[index] = RichBlock::Paragraph {
            id,
            content: RichText::default(),
        };
        self.detach_orphaned_list_children_from(index + 1, 0, &scope, &mut meta);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 空列表子内容段落（`Paragraph[.., Ctn::Item(level)]`）按 Enter（Typora 双回车体验）：
    /// 升级为第 `level` 层的下一个同级列表项（自动匹配父列表的有序/无序/任务类型并连续编号）；
    /// 若找不到父列表项则兜底剥离 `Ctn::Item` 回到普通段落。
    pub fn enter_on_empty_list_continuation(&mut self, index: usize) -> bool {
        let Some(RichBlock::Paragraph { id, content }) = self.blocks.get(index) else {
            return false;
        };
        if !content.is_empty() {
            return false;
        }
        let id = *id;
        let path = self.nest_of(index);
        let Some(&Ctn::Item(level)) = path.last() else {
            return false;
        };
        let scope = path[..path.len() - 1].to_vec();
        let parent = index
            .checked_sub(1)
            .and_then(|p| self.list_item_at_level_above_in_scope(p, level, &scope));
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        if scope.is_empty() {
            self.nest.remove(&id);
        } else {
            self.nest.insert(id, scope);
        }
        if let Some(p_idx) = parent {
            match &self.blocks[p_idx] {
                RichBlock::OrderedListItem { .. } => {
                    let next_num = self.display_numbers().get(&p_idx).copied().unwrap_or(1).saturating_add(1);
                    self.blocks[index] = RichBlock::OrderedListItem {
                        id,
                        indent: level,
                        number: next_num,
                        content: RichText::default(),
                    };
                }
                RichBlock::BulletListItem { .. } => {
                    self.blocks[index] = RichBlock::BulletListItem {
                        id,
                        indent: level,
                        content: RichText::default(),
                    };
                }
                RichBlock::TaskListItem { .. } => {
                    self.blocks[index] = RichBlock::TaskListItem {
                        id,
                        indent: level,
                        checked: false,
                        content: RichText::default(),
                    };
                }
                _ => {}
            }
        }
        meta.remove(&id);
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 列表项行首按 Backspace（Typora 列表子内容核心体验）：
    /// - 若上方（同引用作用域内）存在前驱列表项或列表续行块：移除当前列表序号/圆点/复选框，
    ///   将其转为所属前驱列表项的子内容段落（`Paragraph[.., Ctn::Item(target)]`），不打断列表且自动重排后续编号；
    /// - 若本身已是列表第一项：转为同作用域普通段落，清理可能残留的孤儿续行，并让剩余有序列表从原起始号重新编号。
    pub fn backspace_at_start_of_list_item(&mut self, index: usize) -> bool {
        let Some(cur_indent) = self.blocks.get(index).and_then(RichBlock::list_indent) else {
            return false;
        };
        let scope = self.nest_of(index).to_vec();
        let prev_level = index
            .checked_sub(1)
            .and_then(|p| self.item_level_in_scope(p, &scope));
        self.push_undo();
        let mut meta = self.ordered_run_meta();
        let span = self.drag_span(index);
        let (id, content) = match &mut self.blocks[index] {
            RichBlock::BulletListItem { id, content, .. }
            | RichBlock::OrderedListItem { id, content, .. }
            | RichBlock::TaskListItem { id, content, .. } => (*id, std::mem::take(content)),
            _ => return false,
        };
        meta.remove(&id);
        self.blocks[index] = RichBlock::Paragraph { id, content };
        if let Some(pl) = prev_level {
            let target = pl.min(cur_indent);
            if target < cur_indent && span.end > index + 1 {
                self.shift_span_levels(index + 1..span.end, cur_indent, target, &scope, &mut meta);
            }
            let mut cont_path = scope;
            cont_path.push(Ctn::Item(target));
            self.nest.insert(id, cont_path);
        } else if span.end > index + 1 {
            self.detach_orphaned_list_children_from(index + 1, cur_indent, &scope, &mut meta);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 单个段落在列表上下文中执行 Tab / Shift+Tab（不压撤销，供单块和跨块批量共用）：
    /// - `delta > 0`（Tab）：若前一块（同作用域）处于列表项或续行内，按层逐步缩进为列表子内容 `Ctn::Item(level)`；
    /// - `delta < 0`（Shift+Tab）：从列表子内容逐层退回，直到回到同作用域普通段落。
    fn try_indent_paragraph_inner(&mut self, index: usize, delta: i8) -> Option<Vec<Ctn>> {
        if !matches!(self.blocks.get(index), Some(RichBlock::Paragraph { .. })) || delta == 0 {
            return None;
        }
        let path = self.nest_of(index);
        let (scope, cur_item) = match path.last() {
            Some(&Ctn::Item(l)) => (&path[..path.len() - 1], Some(l)),
            _ => (path, None),
        };
        let next_item = if delta > 0 {
            let prev_level = index
                .checked_sub(1)
                .and_then(|p| self.item_level_in_scope(p, scope))?;
            match cur_item {
                None => Some(0),
                Some(l) if l < prev_level => Some(l + 1),
                _ => return None,
            }
        } else {
            let l = cur_item?;
            if l > 0 { Some(l - 1) } else { None }
        };
        let mut new_path = scope.to_vec();
        if let Some(l) = next_item {
            new_path.push(Ctn::Item(l));
        }
        Some(new_path)
    }

    /// 单段落 Tab / Shift+Tab 进出列表子内容（单步撤销并自动重排有序列表）。
    pub fn indent_paragraph_in_list(&mut self, index: usize, delta: i8) -> bool {
        let Some(new_path) = self.try_indent_paragraph_inner(index, delta) else {
            return false;
        };
        self.push_undo();
        let meta = self.ordered_run_meta();
        let id = self.blocks[index].id();
        if new_path.is_empty() {
            self.nest.remove(&id);
        } else {
            self.nest.insert(id, new_path);
        }
        self.restore_ordered_runs(&meta);
        self.dirty = true;
        true
    }

    /// 有序列表一段段地找出来：每段是同一外层作用域、同一缩进、中间只隔着更深内容或续行块的那些有序项（下标）
    fn ordered_runs(&self) -> Vec<Vec<usize>> {
        let mut done = Vec::new();
        let mut open: Vec<(Vec<Ctn>, u8, Vec<usize>)> = Vec::new();
        for (i, b) in self.blocks.iter().enumerate() {
            let path = self.nest_of(i);
            let is_ordered = matches!(b, RichBlock::OrderedListItem { .. });
            let list_indent = b.list_indent();
            while let Some((scope, level, _)) = open.last() {
                let stays = if let Some(bl) = list_indent {
                    if path == scope.as_slice() {
                        bl > *level || (bl == *level && is_ordered)
                    } else {
                        path.starts_with(scope)
                            && matches!(path.get(scope.len()), Some(Ctn::Item(l)) if *l >= *level)
                    }
                } else {
                    path.starts_with(scope)
                        && matches!(path.get(scope.len()), Some(Ctn::Item(l)) if *l >= *level)
                };
                if stays {
                    break;
                }
                if let Some((_, _, run)) = open.pop() {
                    done.push(run);
                }
            }
            if let RichBlock::OrderedListItem { indent, .. } = b {
                match open.last_mut() {
                    Some((scope, level, run)) if scope.as_slice() == path && *level == *indent => {
                        run.push(i);
                    }
                    _ => open.push((path.to_vec(), *indent, vec![i])),
                }
            }
        }
        while let Some((_, _, run)) = open.pop() {
            done.push(run);
        }
        done
    }

    /// 结构变更前记下每个有序项所在那段列表的起始编号与是否全写 `1.` 风格
    pub(super) fn ordered_run_meta(&self) -> HashMap<u64, OrderedRunInfo> {
        let mut meta = HashMap::new();
        for run in self.ordered_runs() {
            let first = run.first().and_then(|&i| match &self.blocks[i] {
                RichBlock::OrderedListItem { number, .. } => Some(*number),
                _ => None,
            });
            if let Some(start) = first {
                let all_ones = run.len() >= 2
                    && run
                        .iter()
                        .all(|&i| matches!(self.blocks[i], RichBlock::OrderedListItem { number: 1, .. }));
                let info = OrderedRunInfo { start, all_ones };
                for i in run {
                    meta.insert(self.blocks[i].id(), info);
                }
            }
        }
        meta
    }

    /// 结构变更后重排每段有序列表的编号：
    /// - 保留每段原本的起始号（新冒出来的子列表默认从 1 开始）；
    /// - 若原段是“全写 `1.`”风格则维持全 `1.` 不破坏原文风格；
    /// - 其余常规递增列表按位置连续重排（仅改写编号实际发生变化的项，未触碰的列表保持原文无损）。
    pub(super) fn restore_ordered_runs(&mut self, meta: &HashMap<u64, OrderedRunInfo>) {
        for run in self.ordered_runs() {
            let start = run
                .iter()
                .filter_map(|&i| meta.get(&self.blocks[i].id()).map(|m| m.start))
                .min()
                .unwrap_or(1);
            let all_ones = start == 1
                && run
                    .iter()
                    .filter_map(|&i| meta.get(&self.blocks[i].id()))
                    .any(|m| m.all_ones);
            for (pos, &idx) in run.iter().enumerate() {
                let want = if all_ones {
                    1
                } else {
                    start.saturating_add(pos as u32)
                };
                if let RichBlock::OrderedListItem { number, .. } = &mut self.blocks[idx]
                    && *number != want
                {
                    *number = want;
                }
            }
        }
    }

    pub fn indent_list_item(&mut self, index: usize, delta: i8) -> bool {
        self.indent_list_items(index, index, delta)
    }

    /// 第 `index` 块最多能缩进到第几层：上面紧挨着的是同作用域列表项（或列表项里的续行段落）时，
    /// 最多比那一项深一层；上面不是同作用域列表就不能缩进
    fn max_list_indent(&self, index: usize) -> Option<u8> {
        let prev = index.checked_sub(1)?;
        let scope = self.nest_of(index);
        self.item_level_in_scope(prev, scope).map(|l| (l + 1).min(5))
    }

    /// Tab / Shift+Tab：把 `first..=last` 里的列表项及列表子内容段落缩进或取消缩进一层（一次撤销）。
    /// 列表项的子项和续行段落跟着一起挪；缩进最多比上一项深一层；有序列表缩进后重新编号
    /// （新冒出来的子列表从 1 开始，原来那段接着往下数）。
    pub fn indent_list_items(&mut self, first: usize, last: usize, delta: i8) -> bool {
        let mut meta = self.ordered_run_meta();
        let mut changed = false;
        let mut i = first;
        while i <= last && i < self.blocks.len() {
            if let Some(cur) = self.blocks[i].list_indent() {
                let span = self.drag_span(i);
                let scope = self.nest_of(i).to_vec();
                let next = if delta > 0 {
                    self.max_list_indent(i)
                        .map_or(cur, |max| cur.saturating_add(delta as u8).min(max).max(cur))
                } else {
                    cur.saturating_sub(delta.unsigned_abs())
                };
                if next != cur {
                    if !changed {
                        self.push_undo();
                        changed = true;
                    }
                    self.shift_span_levels(span.clone(), cur, next, &scope, &mut meta);
                }
                i = span.end.max(i + 1);
            } else if let Some(new_path) = self.try_indent_paragraph_inner(i, delta) {
                if !changed {
                    self.push_undo();
                    changed = true;
                }
                let id = self.blocks[i].id();
                if new_path.is_empty() {
                    self.nest.remove(&id);
                } else {
                    self.nest.insert(id, new_path);
                }
                i += 1;
            } else {
                i += 1;
            }
        }
        if changed {
            self.restore_ordered_runs(&meta);
            self.dirty = true;
        }
        changed
    }

    pub fn set_task_checked(&mut self, index: usize, value: bool) {
        if let Some(RichBlock::TaskListItem { checked, .. }) = self.blocks.get(index)
            && *checked != value
        {
            self.push_undo();
            if let Some(RichBlock::TaskListItem { checked, .. }) = self.blocks.get_mut(index) {
                *checked = value;
            }
            self.dirty = true;
        }
    }
}
