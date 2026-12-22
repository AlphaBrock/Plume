//! 双链的界面状态：`[[` 补全、大纲页底部的反向链接、打开链接后要跳到的标题。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::links::{Files, Unrelated};
use crate::markdown::richtext::LeafAddr;
use crate::search::FileMatches;

/// 补全里的一条
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct WikiSuggestion {
    pub(in crate::workspace) path: PathBuf,
    /// 不含扩展名的文件名
    pub(in crate::workspace) name: String,
    /// 相对工作区根目录的文件夹，根目录下的为空
    pub(in crate::workspace) dir: String,
}

/// 输入 `[[` 后的文件名补全浮层
#[derive(Clone)]
pub(in crate::workspace) struct WikiAutocomplete {
    pub(in crate::workspace) addr: LeafAddr,
    /// `[[` 在叶子渲染文本中的字节偏移
    pub(in crate::workspace) trigger: usize,
    pub(in crate::workspace) query: String,
    pub(in crate::workspace) items: Rc<Vec<WikiSuggestion>>,
    pub(in crate::workspace) selected: usize,
}

/// 最近看过的这么多篇文档留着上次的结果，切回来马上能显示，也不用重读整个工作区
const RECENT: usize = 8;

/// 一篇文档上次扫描的结果
struct Scanned {
    target: PathBuf,
    files: Arc<Vec<FileMatches>>,
    unrelated: Arc<Unrelated>,
}

/// 大纲页底部的反向链接
#[derive(Default)]
pub(in crate::workspace) struct Backlinks {
    /// 结果属于哪篇文档
    pub(in crate::workspace) target: Option<PathBuf>,
    pub(in crate::workspace) files: Option<Arc<Vec<FileMatches>>>,
    /// 工作区里的文件变过，结果可能过时
    pub(in crate::workspace) stale: bool,
    /// 正在扫描的那一轮；换文档、又有改动时递增，旧的一轮随之停下
    pub(in crate::workspace) generation: Arc<AtomicU64>,
    pub(in crate::workspace) running: bool,
    /// 最近扫过的在最后
    recent: VecDeque<Scanned>,
}

impl Backlinks {
    /// 要显示 `target` 的反向链接，需要扫描时返回新的轮次，和上次记下的不相干的文件
    pub(in crate::workspace) fn begin(&mut self, target: &PathBuf) -> Option<(u64, Arc<Unrelated>)> {
        let same = self.target.as_ref() == Some(target);
        if same && !self.stale && (self.running || self.files.is_some()) {
            return None;
        }
        let last = self.recent.iter().find(|s| s.target == *target);
        let unrelated = last.map(|s| s.unrelated.clone()).unwrap_or_default();
        if !same {
            // 换了文档：先显示这一篇上次的结果，没有就空着
            self.files = last.map(|s| s.files.clone());
            self.target = Some(target.clone());
        }
        self.stale = false;
        self.running = true;
        Some((self.generation.fetch_add(1, Ordering::Relaxed) + 1, unrelated))
    }

    pub(in crate::workspace) fn finish(&mut self, generation: u64, (files, unrelated): (Vec<FileMatches>, Unrelated)) -> bool {
        if self.generation.load(Ordering::Relaxed) != generation {
            return false;
        }
        self.running = false;
        let files = Arc::new(files);
        self.files = Some(files.clone());
        if let Some(target) = self.target.clone() {
            self.recent.retain(|s| s.target != target);
            self.recent.push_back(Scanned { target, files, unrelated: Arc::new(unrelated) });
            if self.recent.len() > RECENT {
                self.recent.pop_front();
            }
        }
        true
    }

    /// 大纲页没显示着：停掉扫描
    pub(in crate::workspace) fn release(&mut self) {
        if self.target.is_some() || self.running {
            self.generation.fetch_add(1, Ordering::Relaxed);
            self.target = None;
            self.files = None;
            self.running = false;
        }
    }
}

#[derive(Default)]
pub(in crate::workspace) struct LinksState {
    pub(in crate::workspace) autocomplete: Option<WikiAutocomplete>,
    pub(in crate::workspace) autocomplete_epoch: u64,
    /// 补全用的文件清单：打开补全时后台扫描，关掉后释放
    pub(in crate::workspace) files: Option<Rc<Files>>,
    pub(in crate::workspace) files_loading: bool,
    pub(in crate::workspace) backlinks: Backlinks,
    /// 打开链接指向的文档之后要跳到的标题
    pub(in crate::workspace) pending_heading: Option<(PathBuf, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backlinks_rescan_only_when_needed() {
        let mut b = Backlinks::default();
        let (x, y) = (PathBuf::from("x.md"), PathBuf::from("y.md"));
        let g1 = b.begin(&x).unwrap().0;
        assert!(b.begin(&x).is_none(), "已经在扫");
        assert!(b.finish(g1, (Vec::new(), Unrelated::from([7]))));
        assert!(b.begin(&x).is_none(), "结果还新鲜");
        b.stale = true;
        let (g2, known) = b.begin(&x).unwrap();
        assert!(known.contains(&7), "没变的文件不用再读");
        assert!(b.files.is_some(), "刷新时留着旧结果");
        let (g3, known) = b.begin(&y).unwrap();
        assert!(known.is_empty());
        assert!(b.files.is_none());
        assert!(!b.finish(g2, Default::default()), "旧的一轮作废");
        assert!(b.finish(g3, Default::default()));
        b.release();
        assert!(b.files.is_none());
        assert!(b.begin(&x).is_some_and(|(_, known)| known.contains(&7)));
        assert!(b.files.is_some(), "切回来先显示上次的结果");
        for i in 0..RECENT {
            let (g, _) = b.begin(&PathBuf::from(format!("{i}.md"))).unwrap();
            assert!(b.finish(g, Default::default()));
        }
        assert_eq!(b.recent.len(), RECENT);
        assert!(b.begin(&x).is_some_and(|(_, known)| known.is_empty()));
    }
}
