//! 用本机装的 Git 和一个裸仓库当远端，两个工作区互相同步。没装 Git 的机器上跳过。

use std::cell::RefCell;
use std::fs;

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
