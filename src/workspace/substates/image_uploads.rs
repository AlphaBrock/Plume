//! 图片上传的状态：排队、上传中、失败、刚传完。只在内存里，不写进 Markdown。
//! 一次只传一张：PicGo 一次传多张时不说明哪张失败，同时传多张也没有保证。

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Pixels, RenderImage};

use crate::media::picgo::UploadError;

/// 自动上传超过这么久才在图上显示，很快传完的不闪一下
pub(in crate::workspace) const SHOW_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq)]
pub(in crate::workspace) enum UploadPhase {
    Queued,
    Uploading,
    Failed(UploadError),
    /// 地址已换成图床的，模糊图还在淡出
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum UploadOrigin {
    /// 插入时自动上传
    Insert,
    /// 用户对已有的本地图点了上传，可以撤销
    Manual,
    Batch(u64),
}

pub(in crate::workspace) struct ImageUpload {
    pub id: u64,
    pub tab_id: u64,
    /// 文档里现在写的地址
    pub url: String,
    pub path: PathBuf,
    pub phase: UploadPhase,
    pub origin: UploadOrigin,
    /// 本地文件是 Plume 为粘贴的图存的，传完可以清理；用户自己的文件绝不删
    pub owns_copy: bool,
    /// 从什么时候起在图上显示
    pub show_at: Instant,
    pub thumb: Option<Arc<RenderImage>>,
    pub translucent: bool,
    pub thumb_requested: Cell<bool>,
    /// 失败时图不在眼前，已改用通知告诉用户
    pub notified: bool,
    /// 最近一帧画在 HTML 卡片里的位置；正文里的图片按文字几何现找
    pub card_spot: Cell<Option<Bounds<Pixels>>>,
}

impl ImageUpload {
    pub fn is_active(&self) -> bool {
        matches!(self.phase, UploadPhase::Queued | UploadPhase::Uploading)
    }
}

/// 插入时自动上传过的图。撤销、重做把本地地址带回来时，靠它再换成图床的
#[derive(Clone, Debug, PartialEq)]
pub(in crate::workspace) struct AutoUpload {
    tab_id: u64,
    pub url: String,
    pub path: PathBuf,
    pub owns_copy: bool,
    /// 图床地址；`None` 是还没传成图就被撤销掉了
    pub remote: Option<String>,
}

/// 一次「上传全部本地图片」
struct Batch {
    id: u64,
    tab_id: u64,
    ok: usize,
    failed: usize,
    /// 这一批上次替换地址之后的文档版本：没变过就和上次并成一步撤销
    revision: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::workspace) struct BatchResult {
    pub tab_id: u64,
    pub ok: usize,
    pub failed: usize,
}

#[derive(Default)]
pub(in crate::workspace) struct ImageUploads {
    items: Vec<ImageUpload>,
    batches: Vec<Batch>,
    autos: Vec<AutoUpload>,
    next_id: u64,
}

impl ImageUploads {
    fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn iter(&self) -> impl Iterator<Item = &ImageUpload> {
        self.items.iter()
    }

    pub fn get(&self, id: u64) -> Option<&ImageUpload> {
        self.items.iter().find(|u| u.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut ImageUpload> {
        self.items.iter_mut().find(|u| u.id == id)
    }

    pub fn find(&self, tab_id: u64, url: &str) -> Option<&ImageUpload> {
        self.items.iter().find(|u| u.tab_id == tab_id && u.url == url)
    }

    pub fn find_mut(&mut self, tab_id: u64, url: &str) -> Option<&mut ImageUpload> {
        self.items.iter_mut().find(|u| u.tab_id == tab_id && u.url == url)
    }

    /// 排队上传。同一篇里同一个地址已在排队或上传就不重复；失败过的重新排队，仍记得本地文件是不是 Plume 存的
    pub fn push(&mut self, tab_id: u64, url: String, path: PathBuf, origin: UploadOrigin) -> Option<u64> {
        let now = Instant::now();
        if let Some(old) = self.items.iter_mut().find(|u| u.tab_id == tab_id && u.url == url) {
            if old.is_active() {
                return None;
            }
            (old.path, old.phase, old.origin) = (path, UploadPhase::Queued, origin);
            (old.show_at, old.notified) = (now, false);
            return Some(old.id);
        }
        let id = self.alloc_id();
        self.items.push(ImageUpload {
            id,
            tab_id,
            url,
            path,
            phase: UploadPhase::Queued,
            origin,
            owns_copy: false,
            show_at: if origin == UploadOrigin::Insert { now + SHOW_DELAY } else { now },
            thumb: None,
            translucent: false,
            thumb_requested: Cell::new(false),
            notified: false,
            card_spot: Cell::new(None),
        });
        Some(id)
    }

    /// 没有正在传的，就取下一张开始传，返回 `(id, 文件)`
    pub fn start_next(&mut self) -> Option<(u64, PathBuf)> {
        if self.items.iter().any(|u| u.phase == UploadPhase::Uploading) {
            return None;
        }
        let next = self.items.iter_mut().find(|u| u.phase == UploadPhase::Queued)?;
        next.phase = UploadPhase::Uploading;
        Some((next.id, next.path.clone()))
    }

    /// 还在排队的
    pub fn queued(&self) -> Vec<u64> {
        self.items.iter().filter(|u| u.phase == UploadPhase::Queued).map(|u| u.id).collect()
    }

    pub fn remove(&mut self, id: u64) -> Option<ImageUpload> {
        let at = self.items.iter().position(|u| u.id == id)?;
        Some(self.items.remove(at))
    }

    /// 标签关了：它的上传全部作废，结果回来也没地方写
    pub fn remove_tab(&mut self, tab_id: u64) -> Vec<ImageUpload> {
        self.batches.retain(|b| b.tab_id != tab_id);
        self.autos.retain(|a| a.tab_id != tab_id);
        self.items.extract_if(.., |u| u.tab_id == tab_id).collect()
    }

    /// 记下自动上传的这张图传到了哪；手动和批量上传的不记，它们撤销后就该是本地图
    pub fn note_auto(&mut self, id: u64, remote: Option<String>) {
        let Some(item) = self.items.iter().find(|u| u.id == id && u.origin == UploadOrigin::Insert) else {
            return;
        };
        let ImageUpload { tab_id, url, path, owns_copy, .. } = item;
        let auto =
            AutoUpload { tab_id: *tab_id, url: url.clone(), path: path.clone(), owns_copy: *owns_copy, remote };
        self.forget_auto(auto.tab_id, &auto.url);
        self.autos.push(auto);
    }

    /// 用户要留着本地图：以后也不再自动换
    pub fn forget_auto(&mut self, tab_id: u64, url: &str) {
        self.autos.retain(|a| a.tab_id != tab_id || a.url != url);
    }

    pub fn autos_in(&self, tab_id: u64) -> impl Iterator<Item = &AutoUpload> {
        self.autos.iter().filter(move |a| a.tab_id == tab_id)
    }

    pub fn active_in(&self, tab_id: u64) -> usize {
        self.items.iter().filter(|u| u.tab_id == tab_id && u.is_active()).count()
    }

    pub fn failed_in(&self, tab_id: u64) -> Vec<u64> {
        let failed = |u: &&ImageUpload| u.tab_id == tab_id && matches!(u.phase, UploadPhase::Failed(_));
        self.items.iter().filter(failed).map(|u| u.id).collect()
    }

    pub fn begin_batch(&mut self, tab_id: u64) -> u64 {
        let id = self.alloc_id();
        self.batches.push(Batch { id, tab_id, ok: 0, failed: 0, revision: None });
        id
    }

    /// 记下这一批里一张的结果
    pub fn count_in_batch(&mut self, batch: u64, ok: bool) {
        if let Some(b) = self.batches.iter_mut().find(|b| b.id == batch) {
            if ok { b.ok += 1 } else { b.failed += 1 }
        }
    }

    pub fn batch_revision(&self, batch: u64) -> Option<u64> {
        self.batches.iter().find(|b| b.id == batch)?.revision
    }

    pub fn set_batch_revision(&mut self, batch: u64, revision: u64) {
        if let Some(b) = self.batches.iter_mut().find(|b| b.id == batch) {
            b.revision = Some(revision);
        }
    }

    /// 取出已经全部传完的批次；整批都被取消的不用报
    pub fn finished_batches(&mut self) -> Vec<BatchResult> {
        let items = &self.items;
        let done = |b: &mut Batch| !items.iter().any(|u| u.is_active() && u.origin == UploadOrigin::Batch(b.id));
        self.batches
            .extract_if(.., done)
            .filter(|b| b.ok + b.failed > 0)
            .map(|b| BatchResult { tab_id: b.tab_id, ok: b.ok, failed: b.failed })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::picgo::UploadErrorKind;

    fn failed() -> UploadPhase {
        UploadPhase::Failed(UploadError::new(UploadErrorKind::Timeout, "slow"))
    }

    fn add(q: &mut ImageUploads, tab: u64, url: &str, origin: UploadOrigin) -> Option<u64> {
        q.push(tab, url.into(), PathBuf::from(url), origin)
    }

    #[test]
    fn uploads_one_at_a_time_and_never_the_same_image_twice() {
        let mut q = ImageUploads::default();
        let a = add(&mut q, 1, "a.png", UploadOrigin::Manual).unwrap();
        let b = add(&mut q, 1, "b.png", UploadOrigin::Manual).unwrap();
        assert_eq!(add(&mut q, 1, "a.png", UploadOrigin::Manual), None);
        assert!(add(&mut q, 2, "a.png", UploadOrigin::Manual).is_some(), "另一篇文档要单独传");
        assert_eq!(q.start_next().unwrap().0, a);
        assert!(q.start_next().is_none());
        assert_eq!((q.active_in(1), q.active_in(2), q.active_in(3)), (2, 1, 0));
        q.remove(a);
        assert_eq!(q.start_next().unwrap().0, b);
    }

    #[test]
    fn retry_requeues_and_still_knows_the_copy_is_ours() {
        let mut q = ImageUploads::default();
        let id = add(&mut q, 1, "a.png", UploadOrigin::Insert).unwrap();
        q.get_mut(id).unwrap().owns_copy = true;
        assert!(q.get(id).unwrap().show_at > Instant::now(), "自动上传晚一点才显示");
        q.start_next();
        q.get_mut(id).unwrap().phase = failed();
        assert_eq!((q.active_in(1), q.failed_in(1)), (0, vec![id]));
        assert_eq!(add(&mut q, 1, "a.png", UploadOrigin::Manual), Some(id));
        let again = q.get(id).unwrap();
        assert!(again.owns_copy && again.is_active() && again.show_at <= Instant::now());
        // 用户自己的文件怎么重试都不算 Plume 的
        let own = add(&mut q, 1, "mine.png", UploadOrigin::Insert).unwrap();
        q.get_mut(own).unwrap().phase = failed();
        add(&mut q, 1, "mine.png", UploadOrigin::Manual);
        assert!(!q.get(own).unwrap().owns_copy);
    }

    #[test]
    fn a_batch_reports_once_when_everything_is_settled() {
        let mut q = ImageUploads::default();
        let batch = q.begin_batch(1);
        let ids: Vec<u64> =
            ["a", "b", "c"].iter().map(|u| add(&mut q, 1, u, UploadOrigin::Batch(batch)).unwrap()).collect();
        q.remove(ids[0]);
        q.count_in_batch(batch, true);
        assert!(q.finished_batches().is_empty());
        q.get_mut(ids[1]).unwrap().phase = failed();
        q.count_in_batch(batch, false);
        assert!(q.finished_batches().is_empty());
        // 最后一张被取消：不算成功也不算失败
        q.remove(ids[2]);
        assert_eq!(q.finished_batches(), [BatchResult { tab_id: 1, ok: 1, failed: 1 }]);
        assert!(q.finished_batches().is_empty());

        let cancelled = q.begin_batch(1);
        let id = add(&mut q, 1, "d", UploadOrigin::Batch(cancelled)).unwrap();
        q.remove(id);
        assert!(q.finished_batches().is_empty(), "整批取消不提示");
    }

    #[test]
    fn remembers_only_automatic_uploads_for_undo_and_redo() {
        let mut q = ImageUploads::default();
        let auto = add(&mut q, 1, "a", UploadOrigin::Insert).unwrap();
        let manual = add(&mut q, 1, "b", UploadOrigin::Manual).unwrap();
        q.note_auto(auto, None);
        q.note_auto(auto, Some("https://i/a".into()));
        q.note_auto(manual, Some("https://i/b".into()));
        let known: Vec<_> = q.autos_in(1).map(|a| (a.url.as_str(), a.remote.as_deref())).collect();
        assert_eq!(known, [("a", Some("https://i/a"))]);
        assert_eq!(q.autos_in(2).count(), 0);
        q.forget_auto(1, "a");
        assert_eq!(q.autos_in(1).count(), 0);
        q.note_auto(auto, None);
        q.remove_tab(1);
        assert_eq!(q.autos_in(1).count(), 0);
    }

    #[test]
    fn closing_a_tab_drops_its_uploads() {
        let mut q = ImageUploads::default();
        add(&mut q, 1, "a", UploadOrigin::Manual);
        add(&mut q, 2, "b", UploadOrigin::Manual);
        q.start_next();
        assert_eq!(q.remove_tab(1).len(), 1);
        assert_eq!(q.active_in(1), 0);
        // 正在传的那张没了，下一篇的可以开始
        assert!(q.start_next().is_some());
        assert!(q.remove_tab(1).is_empty());
    }
}
