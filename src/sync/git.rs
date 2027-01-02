//! 用装好的 Git 同步工作区：看状态、提交、取回、合并、推送。
//!
//! - 只在用户为这个工作区开启 Git 同步之后才会执行任何命令：Git 会运行仓库配置里写的钩子等程序；
//! - 账号和密码由 Git 自己（Git Credential Manager、ssh）处理，Plume 不经手；
//! - 合并有冲突时不把仓库停在半路：有冲突的地方先留本机的写法，对方那份完整存成冲突副本交给用户处理；
//! - 一律不强制推送、不变基、不丢弃工作区里的修改。

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::conflicts;

pub mod graph;
pub mod history;

pub const DOWNLOAD_URL: &str = "https://git-scm.com/download/win";

/// `git merge-tree --write-tree` 从这一版开始有
const MIN_VERSION: (u32, u32) = (2, 38);
/// 大多数托管服务单个文件的上限；超过就推不上去，提交之前先拦下
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);
/// 取回和推送：登录窗口可能要等用户操作；没有流量时由 `http.lowSpeedTime` 先断开
const NETWORK_TIMEOUT: Duration = Duration::from_secs(600);
/// 看历史：提交很多时要找一会儿，用户随时可以关掉
const HISTORY_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    /// 没装 Git
    NotInstalled,
    /// 版本太旧，带上现在的版本号
    TooOld(String),
    NotARepository,
    /// 仓库属于别的用户，Git 出于安全拒绝操作
    UntrustedOwner,
    /// 正停在别的工具开始的合并、变基里
    OperationInProgress,
    /// 没有在任何分支上
    DetachedHead,
    NoRemote,
    /// 有冲突副本还没处理
    UnresolvedCopies(usize),
    /// 文件超过托管服务的上限
    FileTooLarge(String),
    /// 两边没有共同的历史
    Unrelated,
    LoginFailed,
    Network,
    /// 别人刚推送过，而且再试一次还是这样
    Rejected,
    Cancelled,
    TimedOut,
    /// Git 自己报的错（最后几行）
    Other(String),
}

pub type Result<T> = std::result::Result<T, GitError>;

// ---- 找到 Git ----

/// 一个能用的 Git
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Git {
    program: PathBuf,
    pub version: String,
}

fn candidates() -> Vec<PathBuf> {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    let mut out: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(name)).collect())
        .unwrap_or_default();
    // Plume 开着的时候才装好 Git 的话，PATH 还是旧的：再看默认的安装位置
    for (var, sub) in [("ProgramFiles", "Git"), ("ProgramW6432", "Git"), ("ProgramFiles(x86)", "Git"), ("LOCALAPPDATA", "Programs/Git")] {
        if let Some(base) = std::env::var_os(var) {
            out.push(Path::new(&base).join(sub).join("cmd").join(name));
        }
    }
    out
}

/// `git version 2.43.0.windows.1` → (2, 43)
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.trim().strip_prefix("git version ")?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

impl Git {
    /// 找装好的 Git 并确认版本够新。在临时文件夹里运行，不碰任何仓库
    pub fn find() -> Result<Self> {
        let program = candidates().into_iter().find(|p| p.is_file()).ok_or(GitError::NotInstalled)?;
        let out = run(
            Command::new(&program).arg("--version").current_dir(std::env::temp_dir()),
            None,
            Duration::from_secs(20),
            &AtomicBool::new(false),
        )
        .map_err(|_| GitError::NotInstalled)?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let version = text.strip_prefix("git version ").unwrap_or(&text).to_string();
        match parse_version(&text) {
            Some(v) if v >= MIN_VERSION => Ok(Self { program, version }),
            Some(_) => Err(GitError::TooOld(version)),
            None => Err(GitError::NotInstalled),
        }
    }
}

/// 工作区是不是在 Git 仓库里。只看有没有 `.git`，不运行 Git
pub fn inside_repository(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

// ---- 运行命令 ----

struct Output {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

/// 在后台线程里读完一个管道
fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

fn spawn(cmd: &mut Command, input: Option<Vec<u8>>, cancel: &AtomicBool) -> Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(GitError::Cancelled);
    }
    let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
    let mut child: Child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { GitError::NotInstalled } else { GitError::Other(e.to_string()) })?;
    if let (Some(bytes), Some(mut pipe)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }
    Ok(child)
}

/// 该停下的话结束进程并说明原因
fn stop_if_needed(child: &mut Child, started: Instant, timeout: Duration, cancel: &AtomicBool) -> Result<()> {
    let reason = if cancel.load(Ordering::Relaxed) {
        GitError::Cancelled
    } else if started.elapsed() > timeout {
        GitError::TimedOut
    } else {
        return Ok(());
    };
    crate::platform::kill_with_grace(child);
    Err(reason)
}

fn wait(child: &mut Child, started: Instant, timeout: Duration, cancel: &AtomicBool) -> Result<Option<i32>> {
    let mut pause = Duration::from_millis(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.code()),
            Ok(None) => {}
            Err(e) => return Err(GitError::Other(e.to_string())),
        }
        stop_if_needed(child, started, timeout, cancel)?;
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(50));
    }
}

/// Git 退出后，它留下的后台进程（凭据助手等）可能还占着错误输出的管道，不无限等
const PIPE_WAIT: Duration = Duration::from_secs(10);

fn error_text(pipe: &mpsc::Receiver<Vec<u8>>) -> String {
    String::from_utf8_lossy(&pipe.recv_timeout(PIPE_WAIT).unwrap_or_default()).into_owned()
}

fn run(cmd: &mut Command, input: Option<Vec<u8>>, timeout: Duration, cancel: &AtomicBool) -> Result<Output> {
    let mut child = spawn(cmd, input, cancel)?;
    let (stdout, stderr) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let code = wait(&mut child, Instant::now(), timeout, cancel)?;
    Ok(Output {
        code,
        // 正常输出没读完就不能用：空的会被当成“没有改动”
        stdout: stdout.recv_timeout(PIPE_WAIT).map_err(|_| GitError::TimedOut)?,
        stderr: error_text(&stderr),
    })
}

/// 边运行边把输出交给 `read`，返回退出码和报错
fn stream(cmd: &mut Command, timeout: Duration, cancel: &AtomicBool, read: &mut dyn FnMut(&[u8])) -> Result<(Option<i32>, String)> {
    let mut child = spawn(cmd, None, cancel)?;
    let stderr = drain(child.stderr.take());
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(16);
    let stdout = child.stdout.take();
    std::thread::spawn(move || {
        let Some(mut pipe) = stdout else { return };
        let mut buf = vec![0; 64 * 1024];
        while let Ok(n @ 1..) = pipe.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    let started = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(bytes) => read(&bytes),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        stop_if_needed(&mut child, started, timeout, cancel)?;
    }
    let code = wait(&mut child, started, timeout, cancel)?;
    Ok((code, error_text(&stderr)))
}

/// 从 Git 的报错里认出常见的几种，其余留最后几行给用户看
fn classify(stderr: &str) -> GitError {
    let text = stderr.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    if has(&["detected dubious ownership"]) {
        GitError::UntrustedOwner
    } else if has(&["not a git repository"]) {
        GitError::NotARepository
    } else if has(&["[rejected]", "non-fast-forward", "fetch first", "cannot lock ref"]) {
        GitError::Rejected
    } else if has(&[
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied (publickey",
        "host key verification failed",
        "access denied",
        "error: 403",
        "error: 401",
        "invalid credentials",
        "invalid username or",
    ]) {
        GitError::LoginFailed
    } else if has(&[
        "could not resolve host",
        "could not resolve hostname",
        "failed to connect",
        "couldn't connect",
        "connection timed out",
        "connection refused",
        "connection was reset",
        "connection reset",
        "operation too slow",
        "operation timed out",
        "network is unreachable",
        "ssl_connect",
        "schannel",
        "gnutls_handshake",
        "recv failure",
        "send failure",
        "early eof",
    ]) {
        GitError::Network
    } else {
        let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("hint:")).collect();
        GitError::Other(lines[lines.len().saturating_sub(4)..].join("\n"))
    }
}

// ---- 仓库 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// 相对仓库根目录，`/` 分隔
    pub path: String,
    pub kind: ChangeKind,
}

/// 仓库现在的样子
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: String,
    /// 远端分支，如 `origin/main`；还没有推送过时为空
    pub upstream: Option<String>,
    /// 远端的名字和地址；没有设置远端时为空。地址里的账号密码已经去掉
    pub remote: Option<(String, String)>,
    /// 本机有、还没推送的提交数
    pub ahead: usize,
    /// 远端有、本机还没有的提交数（按上次取回的算）
    pub behind: usize,
    /// 工作区里还没提交的改动
    pub local: Vec<Change>,
    /// 取回后会改动的文件
    pub incoming: Vec<Change>,
    /// 不提交的冲突副本
    pub copies: usize,
}

/// 一次同步的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub committed: usize,
    pub received: usize,
    pub pushed: bool,
    /// 有冲突、对方那份存成了冲突副本的文件（绝对路径）；这时还没有推送
    pub conflicts: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Commit,
    Fetch,
    Merge,
    Push,
}

/// 写回本机文件之前要做的事，由调用方决定（记进版本历史）
pub type BeforeOverwrite<'a> = &'a dyn Fn(&Path);

pub struct Repo<'a> {
    git: &'a Git,
    root: PathBuf,
    /// 工作区相对仓库根目录的位置；就是根目录时为空。只提交这里面的改动
    scope: String,
    /// 每条命令都带上的设置
    options: Vec<String>,
    cancel: &'a AtomicBool,
}

fn zero_separated(bytes: &[u8]) -> impl Iterator<Item = String> + '_ {
    bytes.split(|&b| b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned())
}

fn parse_changes(name_status: &[u8]) -> Vec<Change> {
    let mut fields = zero_separated(name_status);
    let mut out = Vec::new();
    while let (Some(state), Some(path)) = (fields.next(), fields.next()) {
        let kind = match state.as_bytes().first() {
            Some(b'A') => ChangeKind::Added,
            Some(b'D') => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        out.push(Change { path, kind });
    }
    out
}

/// `https://用户:密码@主机/…` 里的账号部分不显示出来
fn without_credentials(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://")
        && let Some((user, host)) = rest.split_once('@')
        && !user.contains('/')
        && scheme.starts_with("http")
    {
        return format!("{scheme}://{host}");
    }
    url.to_string()
}

impl<'a> Repo<'a> {
    /// 打开工作区所在的仓库。`dir` 可以是仓库里的子文件夹
    pub fn open(git: &'a Git, dir: &Path, cancel: &'a AtomicBool) -> Result<Self> {
        let mut repo = Self::open_read_only(git, dir, cancel)?;
        repo.options = repo.line_ending_options()?;
        Ok(repo)
    }

    /// 只看历史用：不碰工作区里的文件，换行符怎么转换都没有影响，省掉逐个文件的检查
    pub fn open_read_only(git: &'a Git, dir: &Path, cancel: &'a AtomicBool) -> Result<Self> {
        let mut repo = Self { git, root: dir.to_path_buf(), scope: String::new(), options: Vec::new(), cancel };
        let top = repo.text(&["rev-parse", "--show-toplevel"])?;
        let prefix = repo.text(&["rev-parse", "--show-prefix"])?;
        if top.is_empty() {
            return Err(GitError::NotARepository);
        }
        // 按工作区的写法往上退，不用 Git 给的路径：大小写、映射盘符的写法会和侧栏里的不一样
        let prefix = prefix.trim_end_matches('/').to_string();
        let up = prefix.split('/').filter(|s| !s.is_empty()).count();
        repo.root = dir.ancestors().nth(up).map_or_else(|| PathBuf::from(&top), Path::to_path_buf);
        repo.scope = prefix;
        Ok(repo)
    }

    /// `core.autocrlf` 会在检出和提交时改换行符。默认关掉，文件在每台电脑上逐字节一样；
    /// 但仓库要是已经按它转换过（库里 LF、本机 CRLF），关掉反而会把整篇都算成改过，这时沿用用户的设置
    fn line_ending_options(&self) -> Result<Vec<String>> {
        let off = || vec!["-c".into(), "core.autocrlf=false".into(), "-c".into(), "core.safecrlf=false".into()];
        let setting = self.raw(&["config", "--get", "core.autocrlf"], LOCAL_TIMEOUT)?;
        let setting = String::from_utf8_lossy(&setting.stdout).trim().to_lowercase();
        if matches!(setting.as_str(), "" | "false" | "no" | "off" | "0") {
            return Ok(off());
        }
        let listed = self.bytes(&["ls-files", "--eol", "-z"])?;
        let converted = zero_separated(&listed).any(|line| {
            let mut parts = line.split_whitespace();
            parts.next() == Some("i/lf") && parts.next() == Some("w/crlf")
        });
        Ok(if converted { Vec::new() } else { off() })
    }

    fn command(&self, args: &[impl AsRef<OsStr>]) -> Command {
        let mut cmd = Command::new(&self.git.program);
        cmd.current_dir(&self.root)
            .args(["-c", "core.quotePath=false", "-c", "color.ui=false", "-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=60"])
            .args(["-c", "core.longPaths=true"])
            .args(&self.options)
            .args(args)
            // 没有终端可以输入密码：不提示，让凭据助手弹自己的窗口
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_EDITOR", "true")
            .env("GIT_MERGE_AUTOEDIT", "no")
            // 报错要按英文认
            .env("LC_ALL", "C");
        // 从 Git 自己的命令窗口启动 Plume 时会带着这些，指向别的仓库
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX", "GIT_COMMON_DIR"] {
            cmd.env_remove(var);
        }
        cmd
    }

    fn raw(&self, args: &[impl AsRef<OsStr>], timeout: Duration) -> Result<Output> {
        run(&mut self.command(args), None, timeout, self.cancel)
    }

    fn checked(&self, args: &[impl AsRef<OsStr>], input: Option<Vec<u8>>, timeout: Duration) -> Result<Vec<u8>> {
        let out = run(&mut self.command(args), input, timeout, self.cancel)?;
        if out.code == Some(0) {
            return Ok(out.stdout);
        }
        // `git commit` 把“没什么可提交”之类写在标准输出里
        let text = if out.stderr.trim().is_empty() { String::from_utf8_lossy(&out.stdout).into_owned() } else { out.stderr };
        Err(classify(&text))
    }

    fn bytes(&self, args: &[impl AsRef<OsStr>]) -> Result<Vec<u8>> {
        self.checked(args, None, LOCAL_TIMEOUT)
    }

    fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes(args)?).trim_end_matches(['\r', '\n']).to_string())
    }

    /// 命令成功时的输出；不成功（没有这一项）时为 `None`
    fn maybe(&self, args: &[&str]) -> Result<Option<String>> {
        let out = self.raw(args, LOCAL_TIMEOUT)?;
        Ok((out.code == Some(0)).then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string()))
    }

    /// 仓库里的路径在本机的位置
    pub fn file(&self, path: &str) -> PathBuf {
        path.split('/').fold(self.root.clone(), |p, part| p.join(part))
    }

    fn has_commits(&self) -> Result<bool> {
        Ok(self.maybe(&["rev-parse", "--verify", "--quiet", "HEAD"])?.is_some())
    }

    /// 还没提交的改动，和不提交的冲突副本的数量
    fn local_changes(&self) -> Result<(Vec<Change>, usize)> {
        let scope = if self.scope.is_empty() { "." } else { &self.scope };
        let listed = self.bytes(&["status", "--porcelain=v1", "-z", "--untracked-files=all", "--no-renames", "--", scope])?;
        let mut copies = 0;
        let mut out = Vec::new();
        for entry in zero_separated(&listed) {
            let Some((state, path)) = entry.split_at_checked(3) else { continue };
            if conflicts::is_pending_own_copy(&self.file(path)) {
                copies += 1;
                continue;
            }
            let kind = if state.contains('?') || state.contains('A') {
                ChangeKind::Added
            } else if state.contains('D') {
                ChangeKind::Deleted
            } else {
                ChangeKind::Modified
            };
            // 先 `git add` 再删掉的文件：两边都没有了，不算改动
            if kind == ChangeKind::Added && !self.file(path).symlink_metadata().is_ok() {
                continue;
            }
            // 里面还有一个独立的仓库：不能当普通文件提交
            if path.ends_with('/') {
                continue;
            }
            out.push(Change { path: path.to_string(), kind });
        }
        Ok((out, copies))
    }

    fn branch(&self) -> Result<String> {
        self.maybe(&["symbolic-ref", "--short", "--quiet", "HEAD"])?.filter(|b| !b.is_empty()).ok_or(GitError::DetachedHead)
    }

    /// 推送到哪个远端：当前分支设过的，否则 `origin`，否则唯一的那个
    fn remote(&self, branch: &str) -> Result<Option<(String, String)>> {
        let listed = self.text(&["remote"])?;
        let names: Vec<&str> = listed.lines().collect();
        let set = self.maybe(&["config", "--get", &format!("branch.{branch}.remote")])?;
        let name = match set.filter(|r| names.contains(&r.as_str())) {
            Some(r) => r,
            None if names.contains(&"origin") => "origin".to_string(),
            None if names.len() == 1 => names[0].to_string(),
            None => return Ok(None),
        };
        let url = self.maybe(&["remote", "get-url", &name])?.unwrap_or_default();
        Ok(Some((name, without_credentials(&url))))
    }

    /// 当前分支对应的远端分支（`refs/remotes/…`），本机还没有它的记录时为 `None`
    fn upstream(&self, branch: &str, remote: &str) -> Result<Option<String>> {
        let set = self.maybe(&["rev-parse", "--symbolic-full-name", "--verify", "--quiet", "@{upstream}"])?;
        if let Some(name) = set.filter(|u| !u.is_empty()) {
            return Ok(Some(name));
        }
        let guess = format!("refs/remotes/{remote}/{branch}");
        Ok(self.maybe(&["rev-parse", "--verify", "--quiet", &guess])?.map(|_| guess))
    }

    fn ensure_idle(&self) -> Result<()> {
        let dir = PathBuf::from(self.text(&["rev-parse", "--absolute-git-dir"])?);
        let busy = ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply", "BISECT_LOG"];
        if busy.iter().any(|f| dir.join(f).exists()) { Err(GitError::OperationInProgress) } else { Ok(()) }
    }

    pub fn status(&self) -> Result<Status> {
        self.ensure_idle()?;
        let branch = self.branch()?;
        let remote = self.remote(&branch)?;
        let upstream = match &remote {
            Some((name, _)) => self.upstream(&branch, name)?,
            None => None,
        };
        let (local, copies) = self.local_changes()?;
        let mut status = Status { branch, remote, local, copies, ..Status::default() };
        if let Some(up) = upstream {
            if self.has_commits()? {
                let counts = self.text(&["rev-list", "--left-right", "--count", &format!("HEAD...{up}")])?;
                let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
                (status.ahead, status.behind) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
                if status.behind > 0 {
                    status.incoming = self.incoming(&up)?;
                }
            } else {
                status.behind = self.text(&["rev-list", "--count", &up])?.parse().unwrap_or(0);
                let listed = self.bytes(&["ls-tree", "-r", "-z", "--name-only", &up])?;
                status.incoming = zero_separated(&listed).map(|path| Change { path, kind: ChangeKind::Added }).collect();
            }
            status.upstream = Some(up.trim_start_matches("refs/remotes/").to_string());
        }
        Ok(status)
    }

    /// 远端相对共同祖先改了哪些文件
    fn incoming(&self, up: &str) -> Result<Vec<Change>> {
        let from = match self.maybe(&["merge-base", "HEAD", up])? {
            Some(base) => base,
            None => "HEAD".into(),
        };
        Ok(parse_changes(&self.bytes(&["diff", "--name-status", "-z", "--no-renames", &from, up])?))
    }

    /// 取回远端的提交，不动本机的文件
    pub fn fetch(&self) -> Result<()> {
        let branch = self.branch()?;
        let (name, _) = self.remote(&branch)?.ok_or(GitError::NoRemote)?;
        self.checked(&["fetch", "--no-tags", "--prune", "--", &name], None, NETWORK_TIMEOUT).map(|_| ())
    }

    /// 提交里某个文件的内容；没有这个文件时为 `None`。`rev` 为空时取本机最近一次提交
    pub fn content(&self, rev: Option<&str>, path: &str) -> Result<Option<Vec<u8>>> {
        let out = self.raw(&["cat-file", "blob", &format!("{}:{path}", rev.unwrap_or("HEAD"))], LOCAL_TIMEOUT)?;
        Ok((out.code == Some(0)).then_some(out.stdout))
    }

    /// 没有设置过名字和邮箱的电脑上，提交会失败；这时用不含个人信息的占位身份
    fn identity(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (key, env, fallback) in
            [("user.name", "GIT_AUTHOR_NAME", "Plume"), ("user.email", "GIT_AUTHOR_EMAIL", "plume@localhost")]
        {
            if self.maybe(&["config", "--get", key])?.is_none_or(|v| v.is_empty()) && std::env::var_os(env).is_none() {
                out.extend(["-c".to_string(), format!("{key}={fallback}")]);
            }
        }
        Ok(out)
    }

    /// 提交工作区里的改动，返回提交了几个文件。只提交 `local_changes` 列出来的，用户暂存的别的内容不动
    fn commit(&self, message: &str) -> Result<usize> {
        let (changes, _) = self.local_changes()?;
        if changes.is_empty() {
            return Ok(0);
        }
        for change in changes.iter().filter(|c| c.kind != ChangeKind::Deleted) {
            if self.file(&change.path).symlink_metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
                return Err(GitError::FileTooLarge(change.path.clone()));
            }
        }
        let list = || changes.iter().flat_map(|c| c.path.bytes().chain([0])).collect::<Vec<u8>>();
        let from_stdin = ["--pathspec-from-file=-", "--pathspec-file-nul"];
        // 路径里的 `*`、`[` 按字面算
        let add = ["--literal-pathspecs", "add", "--all", from_stdin[0], from_stdin[1]];
        self.checked(&add, Some(list()), LOCAL_TIMEOUT)?;
        // 加进去之后可能和上次提交一样了（只是时间变了，或者换行符按设置转换之后相同）
        let mut args = self.identity()?;
        args.extend(["--literal-pathspecs", "commit", "--quiet", "-m", message, "--only", from_stdin[0], from_stdin[1]].map(String::from));
        let out = run(&mut self.command(&args), Some(list()), LOCAL_TIMEOUT, self.cancel)?;
        if out.code == Some(0) {
            return Ok(changes.len());
        }
        let said = String::from_utf8_lossy(&out.stdout);
        if said.contains("nothing to commit") || said.contains("nothing added to commit") || said.contains("no changes added") {
            return Ok(0);
        }
        Err(classify(if out.stderr.trim().is_empty() { &said } else { &out.stderr }))
    }

    /// 提交、取回、合并、推送。合并有冲突时停在推送之前
    pub fn sync(
        &self,
        message: &str,
        stamp: &str,
        before_overwrite: BeforeOverwrite<'_>,
        on_step: &dyn Fn(Step),
    ) -> Result<Synced> {
        self.ensure_idle()?;
        let branch = self.branch()?;
        let (remote, _) = self.remote(&branch)?.ok_or(GitError::NoRemote)?;
        let (_, copies) = self.local_changes()?;
        if copies > 0 {
            return Err(GitError::UnresolvedCopies(copies));
        }
        on_step(Step::Commit);
        let mut done = Synced { committed: self.commit(message)?, ..Synced::default() };
        // 取回之后、推送之前别人又推了一次的话，再来一遍
        for attempt in 0..2 {
            on_step(Step::Fetch);
            self.fetch()?;
            if let Some(up) = self.upstream(&branch, &remote)? {
                on_step(Step::Merge);
                let (received, conflicts) = self.merge(&up, stamp, before_overwrite)?;
                done.received += received;
                done.conflicts.extend(conflicts);
                if !done.conflicts.is_empty() {
                    return Ok(done);
                }
                if self.text(&["rev-list", "--count", &format!("{up}..HEAD")])? == "0" {
                    return Ok(done);
                }
            } else if !self.has_commits()? {
                return Ok(done);
            }
            on_step(Step::Push);
            match self.push(&branch, &remote) {
                Ok(()) => {
                    done.pushed = true;
                    return Ok(done);
                }
                Err(GitError::Rejected) if attempt == 0 => {}
                Err(e) => return Err(e),
            }
        }
        Err(GitError::Rejected)
    }

    fn push(&self, branch: &str, remote: &str) -> Result<()> {
        // 远端分支可能和本机的不同名
        let set = self.maybe(&["config", "--get", &format!("branch.{branch}.merge")])?;
        let target = set.filter(|t| t.starts_with("refs/heads/")).unwrap_or_else(|| format!("refs/heads/{branch}"));
        let refspec = format!("refs/heads/{branch}:{target}");
        self.checked(&["push", "--porcelain", "--set-upstream", "--", remote, &refspec], None, NETWORK_TIMEOUT).map(|_| ())
    }

    /// 把远端分支并进来，返回（远端带来的改动数，写出的冲突副本对应的文件）
    fn merge(&self, up: &str, stamp: &str, before_overwrite: BeforeOverwrite<'_>) -> Result<(usize, Vec<PathBuf>)> {
        if !self.has_commits()? {
            // 本机还没有提交（工作区是空的）：直接检出远端的内容。有同名的未跟踪文件时 Git 会拒绝
            let incoming = self.text(&["ls-tree", "-r", "--name-only", up])?.lines().count();
            self.bytes(&["merge", "--ff-only", "--quiet", up])?;
            return Ok((incoming, Vec::new()));
        }
        if self.text(&["rev-list", "--count", &format!("HEAD..{up}")])? == "0" {
            return Ok((0, Vec::new()));
        }
        let related = self.maybe(&["merge-base", "HEAD", up])?.is_some();
        let linked = self.maybe(&["config", "--get", LINKED_KEY])?.is_some();
        if !related && !linked {
            return Err(GitError::Unrelated);
        }
        let incoming = self.incoming(up)?;
        for change in &incoming {
            let file = self.file(&change.path);
            if file.is_file() {
                before_overwrite(&file);
            }
        }
        if self.raw(&["merge-base", "--is-ancestor", "HEAD", up], LOCAL_TIMEOUT)?.code == Some(0) {
            self.bytes(&["merge", "--ff-only", "--quiet", up])?;
            return Ok((incoming.len(), Vec::new()));
        }

        // 先在对象库里试合并一遍，不动工作区，看哪些文件有冲突
        let mut trial = vec!["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z"];
        if !related {
            trial.push("--allow-unrelated-histories");
        }
        trial.extend(["HEAD", up]);
        let out = self.raw(&trial, LOCAL_TIMEOUT)?;
        let conflicted: Vec<String> = match out.code {
            Some(0) => Vec::new(),
            // 第一项是合出来的目录树
            Some(1) => zero_separated(&out.stdout).skip(1).collect(),
            _ => return Err(classify(&out.stderr)),
        };

        let identity = self.identity()?;
        let with_identity = |args: &[&str]| identity.iter().cloned().chain(args.iter().map(|s| s.to_string())).collect::<Vec<_>>();
        let mut args = vec!["merge", "--no-ff", "--no-commit", "--quiet"];
        if !conflicted.is_empty() {
            args.extend(["-X", "ours"]);
        }
        if !related {
            args.push("--allow-unrelated-histories");
        }
        args.push(up);
        let merged = self.raw(&with_identity(&args), LOCAL_TIMEOUT)?;
        let started = self.maybe(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])?.is_some();
        if !started {
            // 还没开始就失败了（有未提交的改动挡着等），工作区没有动过
            return Err(classify(if merged.stderr.trim().is_empty() {
                std::str::from_utf8(&merged.stdout).unwrap_or_default()
            } else {
                &merged.stderr
            }));
        }
        let mut written = Vec::new();
        let finished = self.settle_conflicts(up, &conflicted, stamp, &mut written).and_then(|files| {
            self.bytes(&with_identity(&["commit", "--no-edit", "--quiet"]))?;
            Ok(files)
        });
        match finished {
            Ok(files) => Ok((incoming.len(), files)),
            Err(e) => {
                // 退回合并之前；写出来的副本这时没有用了
                let _ = self.raw(&["merge", "--abort"], LOCAL_TIMEOUT);
                for copy in written {
                    let _ = std::fs::remove_file(copy);
                }
                Err(e)
            }
        }
    }

    /// 合并途中有冲突的文件：本机的写法留在原处，对方那份存成冲突副本
    fn settle_conflicts(&self, up: &str, conflicted: &[String], stamp: &str, written: &mut Vec<PathBuf>) -> Result<Vec<PathBuf>> {
        // `-X ours` 解决不了的（一边删了、一边改了等）还留在索引里：路径 → 有哪几方
        let listed = self.bytes(&["ls-files", "--unmerged", "-z"])?;
        let mut unmerged: BTreeMap<String, [bool; 4]> = BTreeMap::new();
        for entry in zero_separated(&listed) {
            if let Some((info, path)) = entry.split_once('\t')
                && let Some(stage @ 1..=3) = info.rsplit(' ').next().and_then(|s| s.parse::<usize>().ok())
            {
                unmerged.entry(path.to_string()).or_default()[stage] = true;
            }
        }
        let mut files = Vec::new();
        for path in conflicted {
            let file = self.file(path);
            let theirs = self.content(Some(up), path)?;
            let ours = self.content(None, path)?;
            match (ours, theirs) {
                (Some(ours), Some(theirs)) if ours != theirs => {
                    let copy = conflicts::copy_path(&file, stamp, &|p| p.exists());
                    std::fs::write(&copy, &theirs).map_err(|e| GitError::Other(e.to_string()))?;
                    written.push(copy);
                    files.push(file);
                }
                _ => {}
            }
        }
        for (path, stages) in unmerged {
            // 一边删了一边改了：留改过的那份。两边都有就留本机的
            let side = match stages {
                [_, _, true, _] => "--ours",
                [_, _, _, true] => "--theirs",
                _ => {
                    self.bytes(&["--literal-pathspecs", "rm", "--quiet", "--cached", "--ignore-unmatch", "--", &path])?;
                    continue;
                }
            };
            self.bytes(&["--literal-pathspecs", "checkout", "--quiet", side, "--", &path])?;
            self.bytes(&["--literal-pathspecs", "add", "--", &path])?;
        }
        Ok(files)
    }
}

/// 记在仓库设置里：这个仓库是 Plume 建的、第一次连到远端，允许把两边没有共同历史的内容并到一起
const LINKED_KEY: &str = "plume.linked";

/// 把还不是仓库的工作区建成 Git 仓库并连到 `url`，随后取回远端已有的内容（不合并，由用户看过再同步）
pub fn create_repository(git: &Git, dir: &Path, url: &str, cancel: &AtomicBool) -> Result<()> {
    let url = url.trim();
    if !is_remote_url(url) {
        return Err(GitError::NoRemote);
    }
    // 已经在仓库里（刚用别的工具建好）：什么都不做，免得失败时把别人的 `.git` 撤掉
    if inside_repository(dir) {
        return Ok(());
    }
    let fresh = Repo { git, root: dir.to_path_buf(), scope: String::new(), options: Vec::new(), cancel };
    fresh.bytes(&["init", "--quiet", "--initial-branch=main"])?;
    let linked = (|| {
        // 之后别的工具在这个仓库里也按原样存取，不换行符转换
        fresh.bytes(&["config", "core.autocrlf", "false"])?;
        fresh.bytes(&["config", LINKED_KEY, "true"])?;
        fresh.bytes(&["remote", "add", "origin", url])?;
        fresh.fetch()?;
        // 远端的默认分支不一定叫 main
        let heads = fresh.checked(&["ls-remote", "--symref", "origin", "HEAD"], None, NETWORK_TIMEOUT)?;
        let heads = String::from_utf8_lossy(&heads).into_owned();
        let default = heads.lines().find_map(|l| l.strip_prefix("ref: refs/heads/")?.split_whitespace().next());
        if let Some(name) = default.filter(|n| *n != "main") {
            fresh.bytes(&["symbolic-ref", "HEAD", &format!("refs/heads/{name}")])?;
        }
        Ok(())
    })();
    if linked.is_err() {
        // 地址写错、登录失败：撤掉刚建的空仓库，改好地址可以再来一次
        let _ = std::fs::remove_dir_all(dir.join(".git"));
    }
    linked
}

/// 远端地址看起来对不对。挡掉以 `-` 开头（会被当成命令参数）和 `ext::`（会执行命令）的写法
pub fn is_remote_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') || url.contains("::") || url.chars().any(char::is_control) {
        return false;
    }
    let lower = url.to_lowercase();
    if ["https://", "http://", "ssh://", "git://", "file://"].iter().any(|s| lower.starts_with(s) && lower.len() > s.len()) {
        return true;
    }
    // git@github.com:me/notes.git，或者本机、局域网上的文件夹
    let scp = |(host, path): (&str, &str)| host.len() > 1 && !host.contains(['/', '\\']) && !path.is_empty();
    !url.contains("://") && url.split_once(':').is_some_and(scp) || Path::new(url).is_absolute()
}

#[cfg(test)]
mod tests;
