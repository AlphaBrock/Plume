//! 操作系统级工作区文件系统监听（Windows `ReadDirectoryChangesW` / Linux `inotify` / macOS `FSEvents`）：
//! - 零轮询，空闲时 CPU 占用为 0%
//! - 资源管理器手动新建、删除、重命名文件/文件夹或外部修改 Markdown 文档时，通过无界通道通知 UI 防抖刷新
//! - 自动忽略隐藏目录（`.git` 等）、构建目录（`target` / `node_modules`）与临时交换文件，避免无谓重扫

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::channel::mpsc;
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file, path_within};

/// 过滤常见编辑器原子写入与下载器临时文件后缀。
pub(crate) fn is_temp_file_name(name: &str) -> bool {
    if name.ends_with('~') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".swp")
        || lower.ends_with(".swx")
}

/// 提取 `path` 相对 `root` 的普通路径段（忽略驱动器号/大小写差异），
/// 确保即使工作区本身位于 `.config` 等点目录下，也不会误忽略工作区内的正常事件。
fn relative_normal_segments<'a>(path: &'a Path, root: Option<&Path>) -> Vec<&'a OsStr> {
    let normal_only = |it: std::path::Components<'a>| -> Vec<&'a OsStr> {
        it.filter_map(|c| match c {
            Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect()
    };

    let Some(root) = root else {
        return normal_only(path.components());
    };

    let mut path_it = path.components();
    for root_comp in root.components() {
        match path_it.next() {
            Some(p_comp) if p_comp.as_os_str().eq_ignore_ascii_case(root_comp.as_os_str()) => {}
            _ => return normal_only(path.components()),
        }
    }
    normal_only(path_it)
}

fn is_ignored_path(path: &Path, root: Option<&Path>) -> bool {
    let segments = relative_normal_segments(path, root);
    if segments.is_empty() {
        return false;
    }
    for seg in &segments {
        let Some(name) = seg.to_str() else {
            continue;
        };
        if is_ignored_entry_name(name) {
            return true;
        }
    }
    segments
        .last()
        .and_then(|s| s.to_str())
        .is_some_and(is_temp_file_name)
}

/// 判断单条 OS 文件系统事件是否需要触发工作区目录树与主页快照刷新。
pub fn is_relevant_event(event: &Event, root: Option<&Path>) -> bool {
    if event.need_rescan() {
        return true;
    }
    match event.kind {
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_)) => false,
        EventKind::Create(_)
        | EventKind::Remove(_)
        | EventKind::Modify(ModifyKind::Name(_)) => {
            event.paths.iter().any(|p| !is_ignored_path(p, root))
        }
        EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any | ModifyKind::Other)
        | EventKind::Any
        | EventKind::Other => event
            .paths
            .iter()
            .any(|p| !is_ignored_path(p, root) && is_markdown_file(p)),
    }
}

fn same_dir(a: Option<&Path>, b: Option<&Path>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => path_within(a, b) && path_within(b, a),
        (None, None) => true,
        _ => false,
    }
}

/// 工作区根目录的 OS 原生递归监听器。
pub struct WorkspaceWatcher {
    watcher: Option<RecommendedWatcher>,
    watched_root: Option<PathBuf>,
    shared_root: Arc<Mutex<Option<PathBuf>>>,
}

impl WorkspaceWatcher {
    /// 创建监听器与零轮询唤醒接收端（由 GPUI 异步任务消费并做 250ms 合并防抖）。
    pub fn new() -> (Self, mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = mpsc::unbounded();
        let shared_root: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let callback_root = Arc::clone(&shared_root);

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            let root = callback_root
                .lock()
                .ok()
                .and_then(|guard| guard.clone());
            if is_relevant_event(&event, root.as_deref()) {
                let _ = tx.unbounded_send(());
            }
        })
        .ok();

        (
            Self {
                watcher,
                watched_root: None,
                shared_root,
            },
            rx,
        )
    }

    /// 将监听目标同步到新的工作区根目录（路径不变时零开销跳过；传入 `None` 时自动取消监听）。
    pub fn sync_root(&mut self, next: Option<&Path>) {
        let next = next.filter(|p| p.is_dir());
        if same_dir(self.watched_root.as_deref(), next) {
            return;
        }
        let Some(watcher) = self.watcher.as_mut() else {
            self.watched_root = None;
            return;
        };
        if let Some(old) = self.watched_root.take() {
            let _ = watcher.unwatch(&old);
        }
        if let Ok(mut guard) = self.shared_root.lock() {
            *guard = next.map(Path::to_path_buf);
        }
        if let Some(dir) = next {
            if watcher.watch(dir, RecursiveMode::Recursive).is_ok() {
                self.watched_root = Some(dir.to_path_buf());
            } else if let Ok(mut guard) = self.shared_root.lock() {
                *guard = None;
            }
        }
    }

    /// 当前是否已成功挂载操作系统级目录监听。
    pub fn is_watching(&self) -> bool {
        self.watched_root.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};
    use std::time::{Duration, Instant};

    fn make_event(kind: EventKind, paths: Vec<PathBuf>) -> Event {
        let mut ev = Event::new(kind);
        ev.paths = paths;
        ev
    }

    #[test]
    fn relevant_event_filters_noise_and_respects_root_prefix() {
        let root = PathBuf::from(r"C:\Users\Alice\.config\notes");
        // 工作区本身位于点目录下，内部新建文档不应被误拦截
        let created_md = make_event(
            EventKind::Create(CreateKind::File),
            vec![root.join("sub").join("hello.md")],
        );
        assert!(is_relevant_event(&created_md, Some(&root)));

        // 资源管理器重命名：新建文本文档.txt -> 笔记.md
        let renamed = make_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            vec![root.join("笔记.md")],
        );
        assert!(is_relevant_event(&renamed, Some(&root)));

        // 删除目录或文件
        let removed = make_event(
            EventKind::Remove(RemoveKind::Folder),
            vec![root.join("archive.v1")],
        );
        assert!(is_relevant_event(&removed, Some(&root)));

        // .git、node_modules、target 和临时文件必须忽略
        for ignored in [
            root.join(".git").join("index.lock"),
            root.join("node_modules").join("pkg").join("README.md"),
            root.join("target").join("debug").join("doc.md"),
            root.join("draft.md.tmp"),
            root.join("draft.md~"),
        ] {
            let ev = make_event(EventKind::Create(CreateKind::File), vec![ignored]);
            assert!(!is_relevant_event(&ev, Some(&root)));
        }

        // 读访问与纯元数据变更绝不触发刷新循环
        let access = make_event(EventKind::Access(AccessKind::Any), vec![root.join("a.md")]);
        assert!(!is_relevant_event(&access, Some(&root)));
        let meta = make_event(
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
            vec![root.join("a.md")],
        );
        assert!(!is_relevant_event(&meta, Some(&root)));

        // 内容写入仅关注 Markdown / 文本文件，忽略大体积二进制写入
        let md_write = make_event(
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            vec![root.join("a.md")],
        );
        assert!(is_relevant_event(&md_write, Some(&root)));
        let bin_write = make_event(
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            vec![root.join("assets").join("demo.mp4")],
        );
        assert!(!is_relevant_event(&bin_write, Some(&root)));
    }

    #[test]
    fn os_watcher_notifies_on_external_file_creation() {
        let dir = std::env::temp_dir().join(format!(
            "plume_fs_watch_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");

        let (mut watcher, mut rx) = WorkspaceWatcher::new();
        watcher.sync_root(Some(&dir));
        assert!(watcher.is_watching());

        std::fs::write(dir.join("external_note.md"), "# Hello\n").expect("write test md");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut received = false;
        while Instant::now() < deadline {
            if rx.try_recv().is_ok() {
                received = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        watcher.sync_root(None);
        assert!(!watcher.is_watching());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(received, "expected OS watcher notification on file creation");
    }
}
