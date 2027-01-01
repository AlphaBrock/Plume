//! 几台“电脑”（文件夹）通过内存里的假云端同步。

use super::*;
use crate::sync::config::Abilities;
use crate::sync::crypto::md5_hex;
use crate::sync::test_util::temp_dir;

#[derive(Default)]
pub(super) struct Cloud {
    pub(super) files: Mutex<BTreeMap<String, (Vec<u8>, RemoteVersion)>>,
    counter: AtomicUsize,
    reads: AtomicUsize,
    /// 再过几次写入就断网
    fail_after: Mutex<Option<usize>>,
    /// 断网前那次写入其实已经成功
    lost_answer: AtomicBool,
    /// 下一次读之前，别的电脑抢先做的事
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Cloud {
    fn put(&self, path: &str, text: &str) {
        self.store(path, text.as_bytes());
    }

    fn store(&self, path: &str, bytes: &[u8]) -> RemoteVersion {
        self.insert(&mut guard(&self.files), path, bytes)
    }

    fn insert(&self, files: &mut BTreeMap<String, (Vec<u8>, RemoteVersion)>, path: &str, bytes: &[u8]) -> RemoteVersion {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let v = RemoteVersion::new(Some(&format!("v{n}-{}", md5_hex(bytes))), None, bytes.len() as u64);
        files.insert(path.into(), (bytes.to_vec(), v.clone()));
        v
    }

    fn content(&self, path: &str) -> Option<String> {
        guard(&self.files).get(path).map(|(b, _)| String::from_utf8(b.clone()).unwrap())
    }
}

impl Remote for Cloud {
    fn probe(&self) -> Result<Abilities, RemoteError> {
        Ok(Abilities::default())
    }

    fn list(&self) -> Result<Vec<RemoteFile>, RemoteError> {
        Ok(guard(&self.files).iter().map(|(p, (_, v))| RemoteFile { path: p.clone(), version: v.clone() }).collect())
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, RemoteError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if let Some(f) = guard(&self.meanwhile).take() {
            f();
        }
        guard(&self.files).get(path).map(|(b, _)| b.clone()).ok_or(RemoteError::NotFound)
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Expect<'_>) -> Result<RemoteVersion, RemoteError> {
        // 检查版本和写入之间一直占着锁：真的服务器也是一步完成的
        let mut files = guard(&self.files);
        let now = files.get(path).map(|(_, v)| v.clone());
        let fits = match (expect, &now) {
            (Expect::Absent, None) => true,
            (Expect::Version(v), Some(now)) => now.same_as(v),
            _ => false,
        };
        if !fits {
            return Err(RemoteError::Changed);
        }
        if let Some(left) = guard(&self.fail_after).as_mut() {
            if *left == 0 {
                if self.lost_answer.load(Ordering::Relaxed) {
                    self.insert(&mut files, path, bytes);
                }
                return Err(RemoteError::Network("down".into()));
            }
            *left -= 1;
        }
        Ok(self.insert(&mut files, path, bytes))
    }

    fn delete(&self, path: &str, version: &RemoteVersion) -> Result<(), RemoteError> {
        let mut files = guard(&self.files);
        match files.get(path) {
            Some((_, v)) if !v.same_as(version) => return Err(RemoteError::Changed),
            _ => files.remove(path),
        };
        Ok(())
    }
}

pub(super) struct Computer {
    pub(super) dir: PathBuf,
    trashed: Mutex<Vec<PathBuf>>,
    unsaved: Vec<PathBuf>,
}

impl Computer {
    pub(super) fn new(name: &str) -> Self {
        let dir = temp_dir(name);
        std::fs::create_dir_all(dir.join("notes")).unwrap();
        Self { dir, trashed: Mutex::default(), unsaved: Vec::new() }
    }

    fn path(&self, rel: &str) -> PathBuf {
        scan::local_path(&self.dir.join("notes"), rel)
    }

    pub(super) fn write(&self, rel: &str, text: &str) {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        // 同样大小的内容在同一刻写两次，时间可能一样
        let file = std::fs::File::options().write(true).open(&p).unwrap();
        static TICK: AtomicUsize = AtomicUsize::new(1);
        let tick = TICK.fetch_add(1, Ordering::Relaxed) as u64;
        file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000 + tick)).unwrap();
    }

    fn content(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.path(rel)).ok()
    }

    fn with<R>(&self, cloud: &Cloud, f: impl FnOnce(&Engine<'_>, &LocalActions<'_>) -> R) -> R {
        let cancel = AtomicBool::new(false);
        let engine = Engine {
            root: self.dir.join("notes"),
            remote: cloud,
            identity: "cloud".into(),
            state_file: self.dir.join("state.json"),
            unsaved: self.unsaved.clone(),
            cancel: &cancel,
        };
        let trash = |p: &Path| {
            guard(&self.trashed).push(p.to_path_buf());
            std::fs::remove_file(p)
        };
        f(&engine, &LocalActions { write: &|p, b| fileio::write_atomic(p, b), trash: &trash })
    }

    fn preview(&self, cloud: &Cloud) -> Preview {
        self.with(cloud, |e, _| e.preview().unwrap())
    }

    fn sync(&self, cloud: &Cloud) -> Report {
        self.with(cloud, |e, actions| e.run(e.preview().unwrap(), "2026-01-01 093012", actions, &|_, _| {}).unwrap())
    }

    fn actions(&self, cloud: &Cloud) -> Vec<(String, Action)> {
        self.preview(cloud).visible().map(|i| (i.path.clone(), i.action)).collect()
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn edits_and_deletions_travel_both_ways() {
    let (cloud, a, b) = (Cloud::default(), Computer::new("a"), Computer::new("b"));
    a.write("one.md", "1");
    a.write("sub/二.md", "2");
    assert_eq!(a.sync(&cloud).uploaded, 2);
    assert_eq!(b.sync(&cloud).downloaded, 2);
    assert_eq!(b.content("sub/二.md").as_deref(), Some("2"));
    assert!(a.actions(&cloud).is_empty() && b.actions(&cloud).is_empty());

    b.write("one.md", "1 changed");
    std::fs::remove_file(b.path("sub/二.md")).unwrap();
    let r = b.sync(&cloud);
    assert_eq!((r.uploaded, r.deleted_remote), (1, 1));
    let r = a.sync(&cloud);
    assert_eq!((r.downloaded, r.deleted_local), (1, 1));
    assert_eq!(a.content("one.md").as_deref(), Some("1 changed"));
    assert!(!a.path("sub").exists(), "空文件夹一起去掉");
    assert_eq!(guard(&a.trashed).len(), 1, "进回收站，不是直接删");
}

#[test]
fn a_first_sync_merges_and_compares_without_deleting() {
    let (cloud, a) = (Cloud::default(), Computer::new("first"));
    cloud.put("same.md", "same");
    cloud.put("theirs.md", "t");
    cloud.put("both.md", "aaa");
    a.write("same.md", "same");
    a.write("ours.md", "o");
    a.write("both.md", "bbb");
    let r = a.sync(&cloud);
    assert_eq!((r.uploaded, r.downloaded, r.deleted_local, r.deleted_remote), (1, 1, 0, 0));
    assert_eq!(r.conflicts, [a.path("both.md")]);
    assert_eq!(a.content("both.md").as_deref(), Some("bbb"));
    assert_eq!(a.content("both (conflict copy 2026-01-01 093012).md").as_deref(), Some("aaa"));
    assert!(!a.path("same (conflict copy 2026-01-01 093012).md").exists());
}

#[test]
fn a_conflict_waits_for_the_user_then_goes_up() {
    let (cloud, a, b) = (Cloud::default(), Computer::new("ca"), Computer::new("cb"));
    a.write("n.md", "base");
    a.sync(&cloud);
    b.sync(&cloud);
    a.write("n.md", "from a");
    b.write("n.md", "from b");
    a.sync(&cloud);
    assert_eq!(b.sync(&cloud).conflicts.len(), 1);
    assert_eq!(cloud.content("n.md").as_deref(), Some("from a"));
    // 没处理之前再同步多少次都不动，副本也不上传
    let waiting = b.preview(&cloud);
    assert_eq!(waiting.visible().count(), 0);
    assert_eq!(waiting.skipped, [Skipped { path: "n.md".into(), reason: SkipReason::PendingConflict }]);
    b.sync(&cloud);
    assert_eq!(guard(&cloud.files).len(), 1);
    // 合并好、去掉副本之后上传
    b.write("n.md", "from a and b");
    std::fs::remove_file(b.path("n (conflict copy 2026-01-01 093012).md")).unwrap();
    assert_eq!(b.sync(&cloud).uploaded, 1);
    a.sync(&cloud);
    assert_eq!(a.content("n.md").as_deref(), Some("from a and b"));
}

#[test]
fn taking_the_other_side_of_a_conflict_needs_no_upload() {
    let (cloud, a) = (Cloud::default(), Computer::new("take"));
    a.write("n.md", "ours!");
    cloud.put("n.md", "theirs");
    a.sync(&cloud);
    a.write("n.md", "theirs");
    std::fs::remove_file(a.path("n (conflict copy 2026-01-01 093012).md")).unwrap();
    assert!(a.actions(&cloud).is_empty());
}

#[test]
fn an_edit_beats_a_deletion() {
    let (cloud, a, b) = (Cloud::default(), Computer::new("da"), Computer::new("db"));
    for n in ["x.md", "y.md", "z.md", "w.md"] {
        a.write(n, "base");
    }
    a.sync(&cloud);
    b.sync(&cloud);
    std::fs::remove_file(a.path("x.md")).unwrap();
    a.write("y.md", "edited");
    a.sync(&cloud);
    b.write("x.md", "edited");
    std::fs::remove_file(b.path("y.md")).unwrap();
    let r = b.sync(&cloud);
    assert_eq!((r.uploaded, r.downloaded, r.deleted_local, r.deleted_remote), (1, 1, 0, 0));
    assert_eq!(cloud.content("x.md").as_deref(), Some("edited"));
    assert_eq!(b.content("y.md").as_deref(), Some("edited"));
}

#[test]
fn emptied_folders_ask_before_deleting() {
    let (cloud, a) = (Cloud::default(), Computer::new("empty"));
    for n in 0..5 {
        a.write(&format!("{n}.md"), "x");
    }
    a.sync(&cloud);
    for n in 0..5 {
        std::fs::remove_file(a.path(&format!("{n}.md"))).unwrap();
    }
    assert!(a.preview(&cloud).needs_delete_confirmation());
    // 整个文件夹不见了（移动硬盘没插上）：报错，不当成全删了
    std::fs::remove_dir_all(a.dir.join("notes")).unwrap();
    assert!(matches!(a.with(&cloud, |e, _| e.preview()), Err(SyncError::Local(_))));
    assert_eq!(guard(&cloud.files).len(), 5);
}

#[test]
fn a_lost_connection_continues_next_time() {
    let (cloud, a) = (Cloud::default(), Computer::new("cut"));
    for n in 0..20 {
        a.write(&format!("{n}.md"), &n.to_string());
    }
    *guard(&cloud.fail_after) = Some(7);
    cloud.lost_answer.store(true, Ordering::Relaxed);
    let r = a.sync(&cloud);
    assert!(matches!(r.stopped, Some(RemoteError::Network(_))));
    assert_eq!(r.uploaded, 7);
    *guard(&cloud.fail_after) = None;
    // 断网那次其实写进去了：内容一样，不算冲突
    let r = a.sync(&cloud);
    assert!(r.conflicts.is_empty() && r.stopped.is_none() && r.failed.is_empty(), "{r:?}");
    assert_eq!(guard(&cloud.files).len(), 20);
    assert!(a.actions(&cloud).is_empty());
}

#[test]
fn changes_made_during_a_sync_are_not_overwritten() {
    let (cloud, a) = (Cloud::default(), Computer::new("race"));
    a.write("n.md", "base");
    a.sync(&cloud);
    cloud.put("n.md", "newer");
    let path = a.path("n.md");
    *guard(&cloud.meanwhile) = Some(Box::new(move || std::fs::write(path, "typed just now").unwrap()));
    let r = a.sync(&cloud);
    assert_eq!(r.failed, [("n.md".to_string(), Failure::ChangedMeanwhile)]);
    assert_eq!(a.content("n.md").as_deref(), Some("typed just now"));
    // 预览之后云端又变了
    a.with(&cloud, |e, actions| {
        let preview = e.preview().unwrap();
        cloud.put("n.md", "newest, longer");
        let r = e.run(preview, "s", actions, &|_, _| {}).unwrap();
        assert_eq!(r.failed.len(), 1);
    });
    // 预览之后别的窗口已经同步过
    a.with(&cloud, |e, actions| {
        let preview = e.preview().unwrap();
        a.sync(&cloud);
        assert_eq!(e.run(preview, "s", actions, &|_, _| {}).unwrap_err(), SyncError::OutOfDate);
    });
}

#[test]
fn unsaved_dangerous_and_duplicate_names_are_left_alone() {
    let (cloud, mut a) = (Cloud::default(), Computer::new("names"));
    a.write("open.md", "1");
    a.sync(&cloud);
    cloud.put("open.md", "2 from elsewhere");
    for bad in ["../evil.md", "C:/evil.md", "nul.md", "a\\b.md", ".git/config", "what?.md"] {
        cloud.put(bad, "x");
    }
    cloud.put("Case.md", "upper");
    cloud.put("case.md", "lower");
    a.unsaved = vec![a.path("open.md")];
    let p = a.preview(&cloud);
    let visible: Vec<_> = p.visible().map(|i| i.remote_path.as_str()).collect();
    assert_eq!(visible, ["Case.md"]);
    // `..` 和 `.git` 开头的直接忽略，不用列出来
    assert!(p.skipped.contains(&Skipped { path: "open.md".into(), reason: SkipReason::Unsaved }));
    assert_eq!(p.skipped.iter().filter(|s| s.reason == SkipReason::BadName).count(), 4);
    a.sync(&cloud);
    assert!(!a.dir.join("evil.md").exists());
    assert_eq!(a.content("open.md").as_deref(), Some("1"));
    // 云端多出来的那个写法不会被删掉
    a.sync(&cloud);
    assert_eq!(cloud.content("case.md").as_deref(), Some("lower"));
    a.unsaved.clear();
    a.sync(&cloud);
    assert_eq!(a.content("open.md").as_deref(), Some("2 from elsewhere"));
}

#[test]
fn touched_files_are_not_sent_again() {
    let (cloud, a) = (Cloud::default(), Computer::new("touch"));
    a.write("n.md", "same");
    a.sync(&cloud);
    let before = cloud.counter.load(Ordering::Relaxed);
    a.write("n.md", "same");
    assert!(a.actions(&cloud).is_empty());
    a.sync(&cloud);
    assert_eq!(cloud.counter.load(Ordering::Relaxed), before);
    assert_eq!(cloud.reads.load(Ordering::Relaxed), 0);
}

#[test]
fn big_and_deep_folders_sync_completely() {
    let (cloud, a, b) = (Cloud::default(), Computer::new("big-a"), Computer::new("big-b"));
    // 目录树最多显示 5000 个文件、8 层，同步不能受它限制
    let deep = (1..=15).map(|n| format!("{n}/")).collect::<String>() + "最深.md";
    a.write(&deep, "deep");
    for n in 0..5200 {
        let p = a.path(&format!("{}/{n}.md", n % 50));
        if n < 50 {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        }
        std::fs::write(p, n.to_string()).unwrap();
    }
    assert_eq!(a.sync(&cloud).uploaded, 5201);
    assert_eq!(b.sync(&cloud).downloaded, 5201);
    assert_eq!((b.content(&deep).as_deref(), b.content("49/5199.md").as_deref()), (Some("deep"), Some("5199")));
    // 再看一遍时什么都不用做，也不用再读云端
    let reads = cloud.reads.load(Ordering::Relaxed);
    assert!(a.actions(&cloud).is_empty() && b.actions(&cloud).is_empty());
    assert_eq!(cloud.reads.load(Ordering::Relaxed), reads);
}
