//! 随机测试：几台电脑任意改、删、改名，同步途中断网、被强制结束、别的电脑插进来同步。
//! 不管发生什么，用户写过又没亲手删掉的内容，最后都要在每台电脑的笔记里。
//!
//! 每次编辑往文件里加一行独一无二的编号，所以看一个文件就知道它包含哪几次编辑；
//! 合并冲突时两边的行都留下。有一次编辑被悄悄盖掉，最后就会少一个编号。

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use super::tests::{Cloud, Computer};
use super::*;
use crate::sync::config::Abilities;

/// 可重复的随机数（xorshift），出错时用种子就能重现
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % sides
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.roll(n) == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    None,
    /// 断网：这一步没有做成
    Offline,
    /// 断网：这一步做成了，但没收到应答
    LostAnswer,
    /// 程序在这一步之前被强制结束
    KilledBefore,
    /// 程序在这一步之后被强制结束
    KilledAfter,
    /// 这一步之前，另一台电脑完整同步了一次
    Interleaved,
}

/// 程序被强制结束。只用来展开调用栈，不会触发 panic 的输出
struct Killed;

/// 第 `at` 步出事。一步是一次云端请求，或一次写、删本机文件
struct Trouble<'a> {
    cloud: &'a Cloud,
    fault: Fault,
    at: usize,
    steps: AtomicUsize,
    dead: AtomicBool,
    other: Mutex<Option<Box<dyn FnOnce() + Send + 'a>>>,
}

impl<'a> Trouble<'a> {
    fn new(cloud: &'a Cloud, fault: Fault, at: usize) -> Self {
        Self { cloud, fault, at, steps: AtomicUsize::new(0), dead: AtomicBool::new(false), other: Mutex::default() }
    }

    fn die(&self) -> ! {
        self.dead.store(true, Ordering::SeqCst);
        resume_unwind(Box::new(Killed))
    }

    fn step<T>(&self, offline: impl FnOnce() -> T, act: impl FnOnce() -> T) -> T {
        // 一个线程“被结束”之后，别的线程也不能再做任何事
        if self.dead.load(Ordering::SeqCst) {
            self.die();
        }
        let now = self.steps.fetch_add(1, Ordering::SeqCst);
        let broken = now > self.at && matches!(self.fault, Fault::Offline | Fault::LostAnswer);
        if broken {
            return offline();
        }
        if now != self.at {
            return act();
        }
        match self.fault {
            Fault::None => act(),
            Fault::Offline => offline(),
            Fault::LostAnswer => {
                act();
                offline()
            }
            Fault::KilledBefore => self.die(),
            Fault::KilledAfter => {
                act();
                self.die()
            }
            Fault::Interleaved => {
                let other = guard(&self.other).take();
                if let Some(other) = other {
                    other();
                }
                act()
            }
        }
    }

    fn online<T>(&self, act: impl FnOnce() -> Result<T, RemoteError>) -> Result<T, RemoteError> {
        self.step(|| Err(RemoteError::Network("down".into())), act)
    }
}

impl Remote for Trouble<'_> {
    fn probe(&self) -> Result<Abilities, RemoteError> {
        self.cloud.probe()
    }

    fn list(&self) -> Result<Vec<RemoteFile>, RemoteError> {
        self.online(|| self.cloud.list())
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, RemoteError> {
        self.online(|| self.cloud.read(path))
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Expect<'_>) -> Result<RemoteVersion, RemoteError> {
        self.online(|| self.cloud.write(path, bytes, expect))
    }

    fn delete(&self, path: &str, version: &RemoteVersion) -> Result<(), RemoteError> {
        self.online(|| self.cloud.delete(path, version))
    }
}

/// 同步一次。返回有没有出错（断网、被结束都算）
fn sync(computer: &Computer, trouble: &Trouble<'_>, unsaved: Vec<PathBuf>) -> bool {
    let cancel = AtomicBool::new(false);
    let engine = Engine {
        root: computer.dir.join("notes"),
        remote: trouble,
        identity: "cloud".into(),
        state_file: computer.dir.join("state.json"),
        unsaved,
        cancel: &cancel,
    };
    // 本机的动作不受断网影响，但程序可能正好在这时被结束
    let local = |act: &dyn Fn() -> io::Result<()>| match trouble.fault {
        Fault::KilledBefore | Fault::KilledAfter => trouble.step(|| Ok(()), act),
        _ => act(),
    };
    let actions = LocalActions {
        write: &|p, b| local(&|| fileio::write_atomic(p, b)),
        trash: &|p| local(&|| std::fs::remove_file(p)),
    };
    // 冲突副本的名字精确到秒，每次同步都不一样
    static CLOCK: AtomicUsize = AtomicUsize::new(0);
    let stamp = format!("2026-01-01 {:06}", CLOCK.fetch_add(1, Ordering::Relaxed) % 1_000_000);
    let run = || engine.preview().and_then(|preview| engine.run(preview, &stamp, &actions, &|_, _| {}));
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(result) => result.is_err() || result.is_ok_and(|r| r.stopped.is_some() || !r.failed.is_empty()),
        // 工作线程被结束时，传上来的是标准库自己的一句话，所以看标志
        Err(_) if trouble.dead.load(Ordering::SeqCst) => true,
        Err(cause) => resume_unwind(cause),
    }
}

/// 一台电脑里的全部文件
fn files(computer: &Computer) -> BTreeMap<String, String> {
    let root = computer.dir.join("notes");
    let found = scan::scan(&root, &AtomicBool::new(false)).unwrap();
    let skipped = found.skipped.into_iter().map(|s| s.path);
    let paths = found.files.into_values().map(|f| f.path).chain(skipped);
    paths.map(|p| (p.clone(), std::fs::read_to_string(scan::local_path(&root, &p)).unwrap())).collect()
}

fn union(a: &str, b: &str) -> String {
    let lines: BTreeSet<&str> = a.lines().chain(b.lines()).collect();
    lines.into_iter().map(|l| format!("{l}\n")).collect()
}

/// 用户处理完所有冲突副本：两边的行都留下
fn resolve(computer: &Computer) {
    let root = computer.dir.join("notes");
    for found in scan::find_conflict_copies(&root, &AtomicBool::new(false)).unwrap() {
        let theirs = std::fs::read_to_string(&found.copy).unwrap();
        let ours = std::fs::read_to_string(&found.original).unwrap_or_default();
        let rel = found.original.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        computer.write(&rel, &union(&ours, &theirs));
        std::fs::remove_file(&found.copy).unwrap();
    }
}

const PATHS: [&str; 6] = ["a.md", "b.md", "夹/c.md", "夹/深/d.md", "e f.md", "夹/图.png"];

fn story(seed: u64, steps: usize) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let cloud = Cloud::default();
    let computers: Vec<Computer> = (0..2 + dice.roll(2)).map(|i| Computer::new(&format!("chaos-{seed}-{i}"))).collect();
    let mut next = 0;
    // 写过的编号，和用户亲手删掉的编号
    let (mut written, mut deleted) = (BTreeSet::new(), BTreeSet::new());
    let mut log = Vec::new();
    for _ in 0..steps {
        let who = dice.roll(computers.len());
        let c = &computers[who];
        let path = PATHS[dice.roll(PATHS.len())];
        let existing = std::fs::read_to_string(scan::local_path(&c.dir.join("notes"), path)).ok();
        match (dice.roll(10), existing) {
            (0..4, old) => {
                let id = format!("{next:05}");
                next += 1;
                log.push(format!("{who} edits {path}: {id}"));
                c.write(path, &union(&old.unwrap_or_default(), &id));
                written.insert(id);
            }
            (4, Some(old)) => {
                log.push(format!("{who} deletes {path}"));
                deleted.extend(old.lines().map(str::to_string));
                std::fs::remove_file(scan::local_path(&c.dir.join("notes"), path)).unwrap();
            }
            (5, Some(old)) => {
                let to = PATHS[dice.roll(PATHS.len())];
                let target = scan::local_path(&c.dir.join("notes"), to);
                if !target.exists() {
                    log.push(format!("{who} renames {path} to {to}"));
                    c.write(to, &old);
                    std::fs::remove_file(scan::local_path(&c.dir.join("notes"), path)).unwrap();
                }
            }
            (6, _) => {
                log.push(format!("{who} resolves"));
                resolve(c);
            }
            _ => {
                let fault = [Fault::None, Fault::Offline, Fault::LostAnswer, Fault::KilledBefore, Fault::KilledAfter, Fault::Interleaved][dice.roll(6)];
                let trouble = Trouble::new(&cloud, fault, dice.roll(12));
                let other = (who + 1) % computers.len();
                let (calm, neighbour) = (&cloud, &computers[other]);
                *guard(&trouble.other) = Some(Box::new(move || {
                    sync(neighbour, &Trouble::new(calm, Fault::None, 0), Vec::new());
                }));
                let unsaved = if dice.one_in(4) { vec![scan::local_path(&c.dir.join("notes"), path)] } else { Vec::new() };
                let failed = sync(c, &trouble, unsaved);
                log.push(format!("{who} syncs, {fault:?} at {}{}", trouble.at, if failed { ", failed" } else { "" }));
            }
        }
    }
    // 都恢复正常，各自处理完冲突，几轮之内应该一致
    let settled = (0..12).any(|_| {
        for c in &computers {
            resolve(c);
            sync(c, &Trouble::new(&cloud, Fault::None, 0), Vec::new());
        }
        let first = files(&computers[0]);
        let on_cloud: BTreeMap<String, String> =
            guard(&cloud.files).iter().map(|(p, (b, _))| (p.clone(), String::from_utf8(b.clone()).unwrap())).collect();
        computers.iter().all(|c| files(c) == first) && first == on_cloud
    });
    let story = log.join("\n");
    assert!(settled, "seed {seed} never settles\n{story}");
    let left: BTreeSet<String> = files(&computers[0]).values().flat_map(|t| t.lines().map(str::to_string).collect::<Vec<_>>()).collect();
    let lost: Vec<_> = written.iter().filter(|id| !deleted.contains(*id) && !left.contains(*id)).collect();
    assert!(lost.is_empty(), "seed {seed} lost {lost:?}\n{story}");
}

#[test]
fn nothing_is_lost_whatever_happens() {
    // 改同步规则时把次数调大多跑一会儿：PLUME_CHAOS=5000。几个线程同时传文件，先后顺序每次不同，
    // 所以用同一个种子重现时可能要多跑几次
    let stories: u64 = std::env::var("PLUME_CHAOS").ok().and_then(|n| n.parse().ok()).unwrap_or(40);
    let next = Mutex::new(1..=stories);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let Some(seed) = guard(&next).next() else { break };
                    story(seed, 60);
                }
            });
        }
    });
}
