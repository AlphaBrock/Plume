//! 全局搜索浮层（跨工作区全文搜索与替换，Ctrl+Shift+F）的纯状态：选项、结果、折叠的文件、后台任务版本号。
//!
//! 查找框、替换框是 GPUI 实体，留在工作区上；匹配和扫盘在 [`crate::search`]。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::search::{SearchOptions, SearchResults};

/// 结果列表里的一行：文件标题，或文件下的一行命中
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum GlobalSearchRow {
    File(usize),
    Line(usize, usize),
}

/// 点了一条结果、文件还在后台打开时，打开完成后要跳到的位置
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct PendingSearchJump {
    pub(in crate::workspace) path: PathBuf,
    pub(in crate::workspace) line: usize,
    pub(in crate::workspace) char_col: usize,
}

/// 预览区用的文件全文（按行切好）
#[derive(Clone, Debug)]
pub(in crate::workspace) struct SearchPreview {
    pub(in crate::workspace) path: PathBuf,
    pub(in crate::workspace) lines: Arc<Vec<String>>,
}

#[derive(Default)]
pub(in crate::workspace) struct GlobalSearchState {
    /// 浮层是否打开
    pub(in crate::workspace) open: bool,
    /// 当前选中的命中（文件序号, 行序号），方向键移动、回车打开
    pub(in crate::workspace) selected: Option<(usize, usize)>,
    pub(in crate::workspace) preview: Option<SearchPreview>,
    /// 预览读盘的序号，慢的旧请求作废
    pub(in crate::workspace) preview_seq: u64,
    pub(in crate::workspace) opts: SearchOptions,
    /// 替换框是否展开
    pub(in crate::workspace) replace_open: bool,
    /// 最近一次搜索的结果；还没搜过或查询为空时是 `None`
    pub(in crate::workspace) results: Option<Arc<SearchResults>>,
    /// 正则写错时的说明
    pub(in crate::workspace) error: Option<String>,
    pub(in crate::workspace) running: bool,
    /// 每发起一次搜索加一；后台任务据此判断自己是否已被新的搜索取代
    pub(in crate::workspace) generation: Arc<AtomicU64>,
    /// 输入防抖用的序号
    pub(in crate::workspace) debounce: u64,
    pub(in crate::workspace) collapsed: HashSet<PathBuf>,
    /// 「全部替换」的确认条正在显示
    pub(in crate::workspace) confirm_replace: bool,
    /// 正在执行全部替换（按钮置灰，防止连点）
    pub(in crate::workspace) replacing: bool,
    pub(in crate::workspace) pending_jump: Option<PendingSearchJump>,
}

impl GlobalSearchState {
    /// 发起新搜索：版本号加一（旧任务随之取消），返回新版本号
    pub(in crate::workspace) fn begin(&mut self) -> u64 {
        self.running = true;
        self.error = None;
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 后台任务完成：版本号还是自己的才采用结果，返回是否采用
    pub(in crate::workspace) fn finish(&mut self, generation: u64, results: SearchResults) -> bool {
        if self.generation.load(Ordering::Relaxed) != generation {
            return false;
        }
        self.running = false;
        self.collapsed.retain(|p| results.files.iter().any(|f| f.path == *p));
        self.results = Some(Arc::new(results));
        self.selected = self.line_rows().first().copied();
        true
    }

    /// 只含命中行的 (文件, 行) 列表，按显示顺序（折叠的文件跳过）
    pub(in crate::workspace) fn line_rows(&self) -> Vec<(usize, usize)> {
        self.rows()
            .into_iter()
            .filter_map(|r| match r {
                GlobalSearchRow::Line(f, l) => Some((f, l)),
                GlobalSearchRow::File(_) => None,
            })
            .collect()
    }

    /// 选中项上下移动 `delta` 行（到头不绕回），返回新选中项
    pub(in crate::workspace) fn move_selection(&mut self, delta: isize) -> Option<(usize, usize)> {
        let rows = self.line_rows();
        if rows.is_empty() {
            self.selected = None;
            return None;
        }
        let cur = self.selected.and_then(|s| rows.iter().position(|r| *r == s));
        let next = match cur {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, rows.len() as isize - 1) as usize,
        };
        self.selected = Some(rows[next]);
        self.selected
    }

    /// 查询清空或出错：取消进行中的搜索，清掉结果
    pub(in crate::workspace) fn clear(&mut self, error: Option<String>) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.running = false;
        self.results = None;
        self.selected = None;
        self.error = error;
    }

    pub(in crate::workspace) fn toggle_collapsed(&mut self, path: &Path) {
        if !self.collapsed.remove(path) {
            self.collapsed.insert(path.to_path_buf());
        }
    }

    /// 结果列表按显示顺序摊平成行（折叠的文件只留标题）
    pub(in crate::workspace) fn rows(&self) -> Vec<GlobalSearchRow> {
        let Some(results) = &self.results else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for (fi, file) in results.files.iter().enumerate() {
            rows.push(GlobalSearchRow::File(fi));
            if !self.collapsed.contains(&file.path) {
                rows.extend((0..file.lines.len()).map(|li| GlobalSearchRow::Line(fi, li)));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{FileMatches, LineMatch};

    fn results(files: &[(&str, usize)]) -> SearchResults {
        SearchResults {
            files: files
                .iter()
                .map(|(p, n)| FileMatches {
                    path: PathBuf::from(p),
                    lines: (0..*n)
                        .map(|i| LineMatch {
                            line: i,
                            byte_col: 0,
                            char_col: 0,
                            preview: "x".into(),
                            ranges: std::iter::once(0..1).collect(),
                            count: 1,
                        })
                        .collect(),
                })
                .collect(),
            scanned: files.len(),
            truncated: false,
        }
    }

    #[test]
    fn stale_results_are_dropped() {
        let mut s = GlobalSearchState::default();
        let first = s.begin();
        let second = s.begin();
        assert!(!s.finish(first, results(&[("a.md", 1)])));
        assert!(s.results.is_none() && s.running);
        assert!(s.finish(second, results(&[("b.md", 2)])));
        assert!(!s.running);
        assert_eq!(s.results.as_ref().unwrap().files[0].path, PathBuf::from("b.md"));
        // 清空后迟到的结果也不采用
        let third = s.begin();
        s.clear(Some("bad regex".into()));
        assert!(!s.finish(third, results(&[("c.md", 1)])));
        assert!(s.results.is_none());
        assert_eq!(s.error.as_deref(), Some("bad regex"));
    }

    #[test]
    fn rows_respect_collapsed_files() {
        let mut s = GlobalSearchState::default();
        let g = s.begin();
        s.finish(g, results(&[("a.md", 2), ("b.md", 1)]));
        assert_eq!(
            s.rows(),
            vec![
                GlobalSearchRow::File(0),
                GlobalSearchRow::Line(0, 0),
                GlobalSearchRow::Line(0, 1),
                GlobalSearchRow::File(1),
                GlobalSearchRow::Line(1, 0),
            ]
        );
        s.toggle_collapsed(Path::new("a.md"));
        assert_eq!(
            s.rows(),
            vec![GlobalSearchRow::File(0), GlobalSearchRow::File(1), GlobalSearchRow::Line(1, 0)]
        );
        // 新结果里没有的文件不再记着折叠
        let g = s.begin();
        s.finish(g, results(&[("b.md", 1)]));
        assert!(s.collapsed.is_empty());
    }

    #[test]
    fn selection_moves_over_hit_lines_only() {
        let mut s = GlobalSearchState::default();
        let g = s.begin();
        s.finish(g, results(&[("a.md", 2), ("b.md", 1)]));
        assert_eq!(s.selected, Some((0, 0)));
        assert_eq!(s.move_selection(1), Some((0, 1)));
        assert_eq!(s.move_selection(1), Some((1, 0)));
        assert_eq!(s.move_selection(1), Some((1, 0)), "stops at the end");
        assert_eq!(s.move_selection(-5), Some((0, 0)));
        s.toggle_collapsed(Path::new("a.md"));
        assert_eq!(s.move_selection(1), Some((1, 0)), "collapsed files are skipped");
    }
}
