//! 用本机装的 Git 和一个裸仓库当远端，两个工作区互相同步。没装 Git 的机器上跳过。

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;

use super::history::FileVersion;
use super::*;
use crate::sync::test_util::temp_dir;

static RUN: AtomicBool = AtomicBool::new(false);

struct World {
    git: Git,
    dir: PathBuf,
}

fn sh(git: &Git, dir: &Path, args: &[&str]) -> String {
    let out = Command::new(&git.program)
        .current_dir(dir)
        // Windows 版 Git 装好就开着 autocrlf，不关掉的话克隆下来的文件已经被转换过
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl World {
    /// 远端 `hub.git` 和两个克隆 `a`、`b`，里面有 `note.md`
    fn new(name: &str) -> Option<Self> {
        let git = Git::find().ok()?;
        let dir = temp_dir(name);
        sh(&git, &dir, &["init", "-q", "--bare", "-b", "main", "hub.git"]);
        sh(&git, &dir, &["clone", "-q", "hub.git", "a"]);
        fs::write(dir.join("a/note.md"), "# 标题\n\n第一段\n\n第二段\n\n第三段\n").unwrap();
        sh(&git, &dir.join("a"), &["checkout", "-q", "-B", "main"]);
        sh(&git, &dir.join("a"), &["add", "-A"]);
        sh(&git, &dir.join("a"), &["commit", "-q", "-m", "first"]);
        sh(&git, &dir.join("a"), &["push", "-q", "-u", "origin", "main"]);
        sh(&git, &dir, &["clone", "-q", "hub.git", "b"]);
        Some(Self { git, dir })
    }

    fn repo(&self, name: &str) -> Repo<'_> {
        Repo::open(&self.git, &self.dir.join(name), &RUN).unwrap()
    }

    fn sync(&self, name: &str) -> Result<Synced> {
        self.repo(name).sync("update", "2026-01-01 093012", &|_| {}, &|_| {})
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        String::from_utf8(fs::read(self.dir.join(path)).unwrap()).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn versions_urls_and_messages() {
    assert_eq!(parse_version("git version 2.43.0.windows.1\n"), Some((2, 43)));
    assert_eq!(parse_version("git version 2.38.1"), Some((2, 38)));
    assert_eq!(parse_version("hub 1.0"), None);
    for ok in ["https://github.com/me/notes.git", "git@github.com:me/notes.git", "ssh://git@host:22/notes", "file:///srv/notes.git"] {
        assert!(is_remote_url(ok), "{ok}");
    }
    for bad in ["", "--upload-pack=calc", "ext::sh -c calc", "notes", "https://", "a\nb:c"] {
        assert!(!is_remote_url(bad), "{bad}");
    }
    assert_eq!(without_credentials("https://me:secret@github.com/me/n.git"), "https://github.com/me/n.git");
    assert_eq!(without_credentials("git@github.com:me/n.git"), "git@github.com:me/n.git");
    assert_eq!(classify("fatal: unable to access 'https://x/': Could not resolve host: x"), GitError::Network);
    assert_eq!(classify("remote: Invalid username or token.\nfatal: Authentication failed for 'https://x/'"), GitError::LoginFailed);
    assert_eq!(classify("fatal: detected dubious ownership in repository at 'D:/n'"), GitError::UntrustedOwner);
    assert_eq!(classify("! [rejected] main -> main (fetch first)"), GitError::Rejected);
    assert_eq!(classify("hint: x\nfatal: odd thing\n"), GitError::Other("fatal: odd thing".into()));
}

#[test]
fn edits_travel_both_ways_and_paragraph_edits_merge() {
    let Some(w) = World::new("travel") else { return };
    w.write("a/note.md", "# 标题\n\n第一段，a 改过\n\n第二段\n\n第三段\n");
    w.write("a/图 片/新 [1].png", [0u8, 1, 2, 255]);
    let status = w.repo("a").status().unwrap();
    assert_eq!(status.branch, "main");
    assert_eq!(status.upstream.as_deref(), Some("origin/main"));
    assert_eq!(status.local, [
        Change { path: "note.md".into(), kind: ChangeKind::Modified },
        Change { path: "图 片/新 [1].png".into(), kind: ChangeKind::Added },
    ]);
    let done = w.sync("a").unwrap();
    assert_eq!((done.committed, done.received, done.pushed), (2, 0, true));

    // b 在这期间改了另一段
    w.write("b/note.md", "# 标题\n\n第一段\n\n第二段\n\n第三段，b 改过\n");
    let repo = w.repo("b");
    repo.fetch().unwrap();
    let status = repo.status().unwrap();
    assert_eq!((status.ahead, status.behind, status.incoming.len()), (0, 1, 2));
    let saved = RefCell::new(Vec::new());
    let done = repo.sync("update", "2026-01-01 093012", &|p| saved.borrow_mut().push(p.to_path_buf()), &|_| {}).unwrap();
    assert_eq!((done.committed, done.received, done.pushed, done.conflicts.len()), (1, 2, true, 0));
    assert_eq!(*saved.borrow(), [w.dir.join("b").join("note.md")], "覆盖之前要留一份");
    assert_eq!(w.read("b/note.md"), "# 标题\n\n第一段，a 改过\n\n第二段\n\n第三段，b 改过\n");
    assert_eq!(fs::read(w.dir.join("b/图 片/新 [1].png")).unwrap(), [0u8, 1, 2, 255]);

    // a 只是落后：快进，不产生提交，也不推送
    let done = w.sync("a").unwrap();
    assert_eq!((done.committed, done.received, done.pushed), (0, 1, false));
    assert_eq!(w.read("a/note.md"), w.read("b/note.md"));
    assert_eq!(w.sync("a").unwrap(), Synced::default());
}

#[test]
fn a_conflict_keeps_both_versions_and_waits_before_pushing() {
    let Some(w) = World::new("conflict") else { return };
    w.write("a/note.md", "# 标题\n\n第一段 A\n\n第二段\n\n第三段 a\n");
    w.sync("a").unwrap();
    w.write("b/note.md", "# 标题\n\n第一段 B\n\n第二段\n\n第三段\n");
    let done = w.sync("b").unwrap();
    assert_eq!(done.conflicts, [w.dir.join("b").join("note.md")]);
    assert!(!done.pushed);
    // 有冲突的一段留本机的，没冲突的照常合进来；对方那份完整存着
    assert_eq!(w.read("b/note.md"), "# 标题\n\n第一段 B\n\n第二段\n\n第三段 a\n");
    let copy = "b/note (conflict copy 2026-01-01 093012).md";
    assert_eq!(w.read(copy), w.read("a/note.md"));
    // 没处理完不能接着同步，副本也不会被提交
    assert_eq!(w.repo("b").status().unwrap().copies, 1);
    assert_eq!(w.sync("b"), Err(GitError::UnresolvedCopies(1)));
    // 处理完再同步就推上去
    w.write("b/note.md", "# 标题\n\n第一段 A 和 B\n\n第二段\n\n第三段 a\n");
    fs::remove_file(w.dir.join(copy)).unwrap();
    assert!(w.sync("b").unwrap().pushed);
    w.sync("a").unwrap();
    assert_eq!(w.read("a/note.md"), w.read("b/note.md"));
}

#[test]
fn a_deleted_file_that_was_edited_elsewhere_comes_back() {
    let Some(w) = World::new("delete") else { return };
    w.write("a/other.md", "x\n");
    w.sync("a").unwrap();
    w.sync("b").unwrap();
    // 一边删、一边改，两个方向都试
    fs::remove_file(w.dir.join("a/note.md")).unwrap();
    w.write("a/other.md", "x edited in a\n");
    w.sync("a").unwrap();
    w.write("b/note.md", "b 改过\n");
    fs::remove_file(w.dir.join("b/other.md")).unwrap();
    let done = w.sync("b").unwrap();
    assert!(done.pushed && done.conflicts.is_empty(), "{done:?}");
    assert_eq!(w.read("b/note.md"), "b 改过\n");
    assert_eq!(w.read("b/other.md"), "x edited in a\n");
    w.sync("a").unwrap();
    assert_eq!(w.read("a/note.md"), "b 改过\n");
}

#[test]
fn both_sides_adding_the_same_name_or_binary_edits_conflict() {
    let Some(w) = World::new("addadd") else { return };
    w.write("a/new.md", "from a\n");
    w.write("a/pic.png", [0u8, 159, 146, 150, 1]);
    w.sync("a").unwrap();
    w.write("b/new.md", "from b\n");
    w.write("b/pic.png", [0u8, 159, 146, 150, 2]);
    let done = w.sync("b").unwrap();
    assert_eq!(done.conflicts.len(), 2, "{done:?}");
    assert_eq!(w.read("b/new.md"), "from b\n");
    assert_eq!(w.read("b/new (conflict copy 2026-01-01 093012).md"), "from a\n");
    assert_eq!(fs::read(w.dir.join("b/pic.png")).unwrap()[4], 2);
    assert_eq!(fs::read(w.dir.join("b/pic (conflict copy 2026-01-01 093012).png")).unwrap()[4], 1);
}

#[test]
fn line_endings_and_encodings_stay_byte_for_byte() {
    let Some(w) = World::new("eol") else { return };
    // 两台电脑都开着 autocrlf，仓库里还没有被它转换过的文件
    for name in ["a", "b"] {
        sh(&w.git, &w.dir.join(name), &["config", "core.autocrlf", "true"]);
    }
    let gbk = [b"\xd6\xd0\xce\xc4\r\n".as_slice(), b"\xb6\xce\xc2\xe4\r\n"].concat();
    w.write("a/gbk.md", &gbk);
    w.write("a/crlf.md", "a\r\n\r\nb\r\n");
    w.write("a/mixed.md", "a\r\nb\nc\r\n");
    w.write("a/bom.md", "\u{feff}# x\n");
    w.sync("a").unwrap();
    w.sync("b").unwrap();
    for f in ["gbk.md", "crlf.md", "mixed.md", "bom.md", "note.md"] {
        assert_eq!(fs::read(w.dir.join("a").join(f)).unwrap(), fs::read(w.dir.join("b").join(f)).unwrap(), "{f}");
    }
    assert_eq!(fs::read(w.dir.join("b/gbk.md")).unwrap(), gbk);
    assert_eq!(w.repo("b").status().unwrap().local, []);
}

#[test]
fn a_repository_already_converted_by_autocrlf_is_not_rewritten() {
    let Some(w) = World::new("converted") else { return };
    // 开着 autocrlf 克隆的：库里是 LF，本机是 CRLF
    sh(&w.git, &w.dir, &["-c", "core.autocrlf=true", "clone", "-q", "-c", "core.autocrlf=true", "hub.git", "c"]);
    assert!(w.read("c/note.md").contains("\r\n"));
    w.write("c/note.md", w.read("c/note.md").replace("第一段", "第一段改过"));
    assert!(w.sync("c").unwrap().pushed);
    let diff = sh(&w.git, &w.dir.join("c"), &["show", "--stat", "--format=", "HEAD"]);
    assert!(diff.contains("1 insertion(+), 1 deletion(-)"), "{diff}");
    w.sync("a").unwrap();
    assert!(!w.read("a/note.md").contains('\r'));
}

#[test]
fn nothing_is_lost_when_the_network_or_login_fails() {
    let Some(w) = World::new("offline") else { return };
    w.write("a/note.md", "offline edit\n");
    fs::rename(w.dir.join("hub.git"), w.dir.join("gone.git")).unwrap();
    assert!(w.sync("a").is_err());
    assert_eq!(w.read("a/note.md"), "offline edit\n");
    let status = w.repo("a").status().unwrap();
    assert_eq!((status.ahead, status.local.len()), (1, 0), "已经提交在本机");
    fs::rename(w.dir.join("gone.git"), w.dir.join("hub.git")).unwrap();
    assert!(w.sync("a").unwrap().pushed);
    assert_eq!(w.repo("a").status().unwrap().ahead, 0);
}

#[test]
fn only_the_workspace_folder_is_committed() {
    let Some(w) = World::new("scope") else { return };
    w.write("a/docs/in.md", "in\n");
    w.write("a/src/out.rs", "out\n");
    w.write("a/staged.txt", "staged by the user\n");
    sh(&w.git, &w.dir.join("a"), &["add", "staged.txt"]);
    let repo = w.repo("a/docs");
    assert_eq!(repo.status().unwrap().local, [Change { path: "docs/in.md".into(), kind: ChangeKind::Added }]);
    assert_eq!(repo.file("docs/in.md"), w.dir.join("a").join("docs").join("in.md"));
    w.sync("a/docs").unwrap();
    let committed = sh(&w.git, &w.dir.join("a"), &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed.trim(), "docs/in.md");
    let left = sh(&w.git, &w.dir.join("a"), &["status", "--porcelain"]);
    assert!(left.contains("A  staged.txt") && left.contains("?? src/"), "{left}");
}

#[test]
fn a_plain_folder_becomes_a_repository_and_joins_existing_notes() {
    let Some(w) = World::new("create") else { return };
    w.write("plain/mine.md", "mine\n");
    w.write("plain/note.md", "不同的内容\n");
    let plain = w.dir.join("plain");
    assert!(!inside_repository(&plain));
    // 地址不对：不留下半个仓库
    let missing = w.dir.join("missing.git");
    assert!(create_repository(&w.git, &plain, missing.to_str().unwrap(), &RUN).is_err());
    assert!(!inside_repository(&plain));
    create_repository(&w.git, &plain, w.dir.join("hub.git").to_str().unwrap(), &RUN).unwrap();
    let status = w.repo("plain").status().unwrap();
    assert_eq!((status.local.len(), status.incoming.len()), (2, 1));
    let done = w.sync("plain").unwrap();
    assert_eq!(done.conflicts.len(), 1, "{done:?}");
    assert!(w.read("plain/note (conflict copy 2026-01-01 093012).md").contains("第一段"));
    fs::remove_file(w.dir.join("plain/note (conflict copy 2026-01-01 093012).md")).unwrap();
    assert!(w.sync("plain").unwrap().pushed);
    w.sync("a").unwrap();
    assert_eq!(w.read("a/mine.md"), "mine\n");

    // 远端是空的、默认分支不叫 main
    sh(&w.git, &w.dir, &["init", "-q", "--bare", "-b", "trunk", "empty.git"]);
    w.write("fresh/one.md", "1\n");
    create_repository(&w.git, &w.dir.join("fresh"), w.dir.join("empty.git").to_str().unwrap(), &RUN).unwrap();
    assert!(w.sync("fresh").unwrap().pushed);
    assert_eq!(w.repo("fresh").status().unwrap().ahead, 0);
}

#[test]
fn refuses_states_it_should_not_touch() {
    let Some(w) = World::new("refuse") else { return };
    assert_eq!(Repo::open(&w.git, &w.dir, &RUN).err(), Some(GitError::NotARepository));
    sh(&w.git, &w.dir.join("a"), &["checkout", "-q", "--detach"]);
    assert_eq!(w.sync("a"), Err(GitError::DetachedHead));
    sh(&w.git, &w.dir.join("b"), &["remote", "remove", "origin"]);
    assert_eq!(w.sync("b"), Err(GitError::NoRemote));
    let status = w.repo("b").status().unwrap();
    assert_eq!((status.remote, status.upstream), (None, None));
    w.write("b/.git/MERGE_HEAD", "0");
    assert_eq!(w.repo("b").status(), Err(GitError::OperationInProgress));
    // 没有共同历史、又不是 Plume 建的仓库：不擅自合并
    sh(&w.git, &w.dir, &["init", "-q", "-b", "main", "alone"]);
    w.write("alone/x.md", "x\n");
    sh(&w.git, &w.dir.join("alone"), &["remote", "add", "origin", "../hub.git"]);
    assert_eq!(w.sync("alone"), Err(GitError::Unrelated));
    assert_eq!(w.read("alone/x.md"), "x\n");
    let cancelled = AtomicBool::new(true);
    assert_eq!(Repo::open(&w.git, &w.dir.join("a"), &cancelled).err(), Some(GitError::Cancelled));
}

fn versions(repo: &Repo<'_>, path: &str) -> Vec<FileVersion> {
    let mut out = Vec::new();
    repo.file_log(path, &mut |found| out.extend(found)).unwrap();
    out
}

#[test]
fn a_note_keeps_its_history_through_renames_and_merges() {
    let Some(w) = World::new("git-history") else { return };
    let commit = |name: &str, message: &str| {
        sh(&w.git, &w.dir.join(name), &["add", "-A"]);
        sh(&w.git, &w.dir.join(name), &["commit", "-q", "-m", message]);
    };
    // 两边改了同一段：留下本机的写法，对方那次改动也要能在历史里找到
    w.write("b/note.md", "# 标题\n\n第一段\n\n第二段\n\n对方的\n");
    commit("b", "theirs");
    sh(&w.git, &w.dir.join("b"), &["push", "-q"]);
    w.write("a/note.md", "# 标题\n\n第一段\n\n第二段\n\n本机的\n");
    commit("a", "ours");
    assert_eq!(w.sync("a").unwrap().conflicts.len(), 1);
    fs::create_dir_all(w.dir.join("a/笔记 [1]")).unwrap();
    fs::rename(w.dir.join("a/note.md"), w.dir.join("a/笔记 [1]/新 名.md")).unwrap();
    commit("a", "rename \"it\"");
    w.write("a/笔记 [1]/新 名.md", "# 标题\n\n第一段\n\n第二段\n\n本机的\n\n再加\n");
    commit("a", "last");

    let repo = w.repo("a");
    let path = repo.path_of(&w.dir.join("a/笔记 [1]/新 名.md")).unwrap();
    assert_eq!(path, "笔记 [1]/新 名.md");
    let found = versions(&repo, &path);
    let subjects: Vec<&str> = found.iter().map(|v| v.commit.subject.as_str()).collect();
    assert_eq!(subjects[..2], ["last", "rename \"it\""]);
    assert!(subjects.contains(&"theirs") && subjects.contains(&"ours") && subjects.last() == Some(&"first"), "{subjects:?}");
    for v in &found {
        let text = String::from_utf8(repo.content(Some(&v.commit.id), &v.path).unwrap().unwrap()).unwrap();
        assert!(text.starts_with("# 标题") && !v.deleted, "{v:?}");
        assert_eq!(text.contains("对方的"), v.commit.subject == "theirs", "{v:?}");
    }
    assert_eq!(found.last().unwrap().path, "note.md");
    assert!(versions(&repo, "没有.md").is_empty());
    assert_eq!(repo.path_of(&w.dir.join("b/note.md")), None);

    let cancelled = AtomicBool::new(false);
    let repo = Repo::open(&w.git, &w.dir.join("a"), &cancelled).unwrap();
    assert_eq!(repo.file_log(&path, &mut |_| cancelled.store(true, Ordering::Relaxed)), Err(GitError::Cancelled));
}

#[test]
fn the_log_marks_both_sides_and_lists_what_a_commit_changed() {
    let Some(w) = World::new("git-log") else { return };
    w.write("b/远端.md", "b\n");
    sh(&w.git, &w.dir.join("b"), &["add", "-A"]);
    sh(&w.git, &w.dir.join("b"), &["commit", "-q", "-m", "from b"]);
    sh(&w.git, &w.dir.join("b"), &["push", "-q"]);
    w.write("a/本机.md", "a\n");
    sh(&w.git, &w.dir.join("a"), &["add", "-A"]);
    sh(&w.git, &w.dir.join("a"), &["commit", "-q", "-m", "from a"]);
    let repo = w.repo("a");
    repo.fetch().unwrap();
    let start = repo.history_start().unwrap();
    let log = repo.log(&start, 0, 10).unwrap();
    assert_eq!(log.len(), 3);
    let by = |subject: &str| log.iter().find(|c| c.subject == subject).unwrap();
    assert_eq!((start.local.iter().collect::<Vec<_>>(), start.remote.iter().collect::<Vec<_>>()), (vec![&by("from a").id], vec![&by("from b").id]));
    assert!(!start.shallow && log[0].author == "t" && log[0].time_ms > 1_600_000_000_000);
    // 分批取和一次取完一样
    let batches: Vec<_> = (0..3).flat_map(|n| repo.log(&start, n, 1).unwrap()).collect();
    assert_eq!(batches, log);
    drop(repo);

    w.sync("a").unwrap();
    let repo = w.repo("a");
    let start = repo.history_start().unwrap();
    assert!(start.local.is_empty() && start.remote.is_empty());
    let log = repo.log(&start, 0, 10).unwrap();
    assert_eq!((log.len(), log[0].parents.len()), (4, 2));
    // 合并列出它带进来的；第一个提交列出全部
    let added = |path: &str| vec![Change { path: path.into(), kind: ChangeKind::Added }];
    assert_eq!(repo.commit_files(&log[0].id).unwrap(), added("远端.md"));
    assert_eq!(repo.commit_files(&log[3].id).unwrap(), added("note.md"));
    assert_eq!(repo.sides(&log[3].id, "note.md").unwrap().0, None);
    assert_eq!(repo.sides(&log[0].id, "远端.md").unwrap(), (None, Some(b"b\n".to_vec())));

    // 没有在分支上、只下载了一部分历史的仓库照样能看
    sh(&w.git, &w.dir.join("a"), &["checkout", "-q", "--detach"]);
    assert_eq!(w.repo("a").log(&w.repo("a").history_start().unwrap(), 0, 10).unwrap().len(), 4);
    let hub = format!("file://{}{}", if cfg!(windows) { "/" } else { "" }, w.dir.join("hub.git").to_string_lossy().replace('\\', "/"));
    sh(&w.git, &w.dir, &["clone", "-q", "--depth", "1", &hub, "c"]);
    let repo = w.repo("c");
    let start = repo.history_start().unwrap();
    assert!(start.shallow);
    assert_eq!(repo.log(&start, 0, 10).unwrap().len(), 1);
}

#[test]
fn a_workspace_inside_a_repository_only_sees_its_own_history() {
    let Some(w) = World::new("git-log-scope") else { return };
    let dir = w.dir.join("a");
    let save = |path: &str, text: &str, message: &str| {
        w.write(&format!("a/{path}"), text);
        sh(&w.git, &dir, &["add", "-A"]);
        sh(&w.git, &dir, &["commit", "-q", "-m", message]);
    };
    save("笔记/n.md", "1\n", "in 1");
    sh(&w.git, &dir, &["checkout", "-q", "-b", "side"]);
    save("笔记/n.md", "side\n", "in side");
    save("other.md", "side\n", "out side");
    sh(&w.git, &dir, &["checkout", "-q", "main"]);
    save("笔记/n.md", "main\n", "in main");
    save("other2.md", "main\n", "out main");
    sh(&w.git, &dir, &["merge", "-q", "-X", "ours", "--no-edit", "side"]);
    let repo = Repo::open(&w.git, &dir.join("笔记"), &RUN).unwrap();
    let log = repo.log(&repo.history_start().unwrap(), 0, 100).unwrap();
    let subjects: HashSet<&str> = log.iter().map(|c| c.subject.as_str()).collect();
    assert!(["in 1", "in side", "in main"].iter().all(|s| subjects.contains(s)) && !subjects.contains("first"), "{subjects:?}");
    // 父提交都换成了列表里有的
    assert!(log.iter().flat_map(|c| &c.parents).all(|p| log.iter().any(|c| c.id == *p)), "{log:?}");
    assert!(log.iter().all(|c| repo.commit_files(&c.id).unwrap().iter().all(|f| f.path.starts_with("笔记/"))));
    assert_eq!(repo.path_of(&dir.join("笔记").join("n.md")).as_deref(), Some("笔记/n.md"));
}

/// 别人给的仓库可能带着“运行某个程序”的设置，看历史时一个都不能运行
#[test]
fn looking_at_history_never_runs_programs_from_the_repository() {
    let Some(w) = World::new("git-log-safe") else { return };
    let dir = w.dir.join("a");
    let tool = w.dir.join(if cfg!(windows) { "tool.cmd" } else { "tool.sh" });
    let ran = w.dir.join("ran.txt");
    let body = if cfg!(windows) { format!("@echo x> \"{}\"\r\n", ran.display()) } else { format!("#!/bin/sh\necho x > '{}'\n", ran.display()) };
    fs::write(&tool, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let tool = tool.to_string_lossy().replace('\\', "/");
    w.write("a/.gitattributes", "*.md diff=evil\n");
    w.write("a/note.md", "changed\n");
    sh(&w.git, &dir, &["add", "-A"]);
    // 带签名的提交才会触发检查：直接写一个提交对象
    let tree = sh(&w.git, &dir, &["write-tree"]);
    let parent = sh(&w.git, &dir, &["rev-parse", "HEAD"]);
    let signed = format!(
        "tree {}\nparent {}\nauthor t <t@e.com> 1700000000 +0000\ncommitter t <t@e.com> 1700000000 +0000\n\
         gpgsig -----BEGIN PGP SIGNATURE-----\n \n iQ==\n -----END PGP SIGNATURE-----\n\nsigned\n",
        tree.trim(),
        parent.trim()
    );
    fs::write(w.dir.join("commit.txt"), signed).unwrap();
    let id = sh(&w.git, &dir, &["hash-object", "-t", "commit", "-w", "--no-filters", "../commit.txt"]);
    sh(&w.git, &dir, &["reset", "-q", "--hard", id.trim()]);
    for (key, value) in [
        ("log.showSignature", "true"),
        ("gpg.program", tool.as_str()),
        ("diff.external", &tool),
        ("diff.evil.command", &tool),
        ("diff.evil.textconv", &tool),
    ] {
        sh(&w.git, &dir, &["config", key, value]);
    }
    let _ = Command::new(&w.git.program).current_dir(&dir).args(["log", "-1"]).output();
    assert!(ran.exists(), "这个陷阱对普通的 git log 应该有效");
    fs::remove_file(&ran).unwrap();

    let repo = w.repo("a");
    let log = repo.log(&repo.history_start().unwrap(), 0, 10).unwrap();
    assert_eq!(log[0].subject, "signed");
    assert_eq!(versions(&repo, "note.md").len(), 2);
    assert_eq!(repo.commit_files(&log[0].id).unwrap().len(), 2);
    assert_eq!(repo.sides(&log[0].id, "note.md").unwrap().1.as_deref(), Some(&b"changed\n"[..]));
    assert!(!ran.exists());
}
