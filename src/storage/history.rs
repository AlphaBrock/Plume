//! 文档的版本历史：每次保存在 `%APPDATA%/Plume/history/` 记下写进文件的原始字节。
//!
//! 一篇文档一个文件夹（名字由路径算出），没有索引文件：
//! - `<内容哈希>.z`：压缩后的内容，相同的内容只存一份；
//! - `<时间>-<内容哈希>-<字节数>`：空文件，一个就是一个版本；
//! - `path.txt`：属于哪篇文档，改名、清理时用。
//!
//! 版本全靠文件名，写到一半中断最多多出一份没人用的内容，不会让别的版本读不出来。

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Once, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use super::fileio;

/// 一篇文档最多留多少个版本
const MAX_VERSIONS: usize = 100;
/// 版本超过上限时，最近这么多个不参与抽稀
const KEEP_RECENT: usize = 30;
/// 版本被后一个取代之后还留多久
const MAX_AGE_MS: u64 = 90 * 24 * 3600 * 1000;
/// 太大的文件不记，读写和对比都太慢
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

const PATH_FILE: &str = "path.txt";

/// 历史里的一个版本
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    /// 保存的时间（Unix 毫秒）
    pub time_ms: u64,
    pub hash: u128,
    /// 文件的字节数
    pub size: u64,
}

impl Version {
    fn file_name(&self) -> String {
        format!("{:013}-{:032x}-{}", self.time_ms, self.hash, self.size)
    }

    fn parse(name: &str) -> Option<Self> {
        let mut parts = name.split('-');
        let version = Self {
            time_ms: parts.next()?.parse().ok()?,
            hash: u128::from_str_radix(parts.next()?, 16).ok()?,
            size: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(version)
    }
}

/// FNV-1a，128 位
fn fnv128(bytes: impl IntoIterator<Item = u8>) -> u128 {
    bytes.into_iter().fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d, |hash, b| {
        (hash ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
    })
}

fn now_ms() -> u64 {
    to_ms(SystemTime::now())
}

fn to_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// 版本太多时去掉哪个：最近的一批不动，其余里去掉和前后两个版本挨得最近的，
/// 于是近期的密、早先的稀，一天里连着保存很多次也不会把上周的版本全挤掉。`times` 从旧到新
fn most_crowded(times: &[u64]) -> usize {
    let end = times.len().saturating_sub(KEEP_RECENT).max(1);
    (0..end)
        .min_by_key(|&i| match i {
            // 最早的一个只看它和后一个的距离，加倍后和别的可比
            0 => times.get(1).map_or(u64::MAX, |t| (t - times[0]).saturating_mul(2)),
            _ => times.get(i + 1).map_or(u64::MAX, |t| t - times[i - 1]),
        })
        .unwrap_or(0)
}

struct Store {
    root: PathBuf,
}

/// 写历史的唯一线程：保存、改名都按发生的先后排队处理。
/// 各开一个线程的话谁先记没有保证，旧内容可能排成最新的版本
struct Queue(mpsc::Sender<Job>);

type Job = Box<dyn FnOnce() + Send>;

static QUEUE: LazyLock<Queue> = LazyLock::new(Queue::new);

impl Queue {
    fn new() -> Self {
        let (jobs, inbox) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in inbox {
                // 一次没记成不影响后面的
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        Self(jobs)
    }

    fn push(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.0.send(Box::new(job));
    }

    /// 等排在前面的都做完
    fn wait(&self) {
        let (done, finished) = mpsc::channel::<()>();
        self.push(move || drop(done));
        let _ = finished.recv();
    }
}

impl Store {
    /// 测试里没有全局的历史，免得写进用户自己的数据目录
    fn global() -> Option<Self> {
        if cfg!(test) {
            return None;
        }
        Some(Self { root: super::data_dir()?.join("history") })
    }

    fn dir(&self, doc: &Path) -> PathBuf {
        // 和恢复文件一样，不分大小写和斜杠方向
        let key = plain_path(doc).replace('\\', "/").to_lowercase();
        self.root.join(format!("{:032x}", fnv128(key.bytes())))
    }

    /// 从旧到新
    fn versions_in(dir: &Path) -> Vec<Version> {
        let mut found: Vec<Version> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Version::parse(e.file_name().to_str()?))
            .collect();
        found.sort_unstable_by_key(|v| v.time_ms);
        found
    }

    /// 记一个版本；和最近一个版本内容相同就不记
    fn record(&self, doc: &Path, bytes: &[u8], time_ms: u64) -> io::Result<()> {
        if bytes.len() > MAX_FILE_BYTES {
            return Ok(());
        }
        let dir = self.dir(doc);
        let latest = Self::versions_in(&dir).pop();
        let hash = content_hash(bytes);
        if latest.is_some_and(|v| v.hash == hash) {
            return Ok(());
        }
        fs::create_dir_all(&dir)?;
        let path_file = dir.join(PATH_FILE);
        if !path_file.exists() {
            fs::write(path_file, plain_path(doc).as_bytes())?;
        }
        let blob = blob_path(&dir, hash);
        if !blob.exists() {
            fileio::write_atomic(&blob, &miniz_oxide::deflate::compress_to_vec(bytes, 6))?;
        }
        // 时钟往回拨过也要排在最后
        let time_ms = latest.map_or(time_ms, |v| time_ms.max(v.time_ms + 1));
        fs::write(dir.join(Version { time_ms, hash, size: bytes.len() as u64 }.file_name()), b"")
    }

    fn load(&self, doc: &Path, version: &Version) -> io::Result<Vec<u8>> {
        let packed = fs::read(blob_path(&self.dir(doc), version.hash))?;
        let bytes = miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, MAX_FILE_BYTES)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        if content_hash(&bytes) != version.hash {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the stored version is damaged"));
        }
        Ok(bytes)
    }

    /// 清掉过期的和超出数量的版本，以及不再有版本用到的内容。最新的一个总是留着。
    /// 过期从被后一个版本取代时算起：很久没改的文档刚改了一次，改之前的内容要留着
    fn prune(dir: &Path, now: u64) {
        let mut keep = Self::versions_in(dir);
        let mut drop = Vec::new();
        while keep.len() > 1 && now.saturating_sub(keep[1].time_ms) > MAX_AGE_MS {
            drop.push(keep.remove(0));
        }
        while keep.len() > MAX_VERSIONS {
            let times: Vec<u64> = keep.iter().map(|v| v.time_ms).collect();
            drop.push(keep.remove(most_crowded(&times)));
        }
        if drop.is_empty() {
            return;
        }
        let used: HashSet<u128> = keep.iter().map(|v| v.hash).collect();
        for v in drop {
            let _ = fs::remove_file(dir.join(v.file_name()));
            if !used.contains(&v.hash) {
                let _ = fs::remove_file(blob_path(dir, v.hash));
            }
        }
    }

    /// 整个历史里很久没动过的文档：连最后一个版本都过期了，整个文件夹删掉
    fn sweep(&self, now: u64) {
        for entry in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            let dir = entry.path();
            if !dir.join(PATH_FILE).is_file() {
                continue;
            }
            match Self::versions_in(&dir).last() {
                Some(v) if now.saturating_sub(v.time_ms) <= MAX_AGE_MS => {}
                _ => {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
        }
    }

    /// 文档或文件夹（`is_dir`）改名、移动后，历史跟到新路径下
    fn relocate(&self, old: &Path, new: &Path, is_dir: bool) {
        self.relocate_one(old, new);
        if !is_dir {
            return;
        }
        for entry in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            let Ok(doc) = fs::read_to_string(entry.path().join(PATH_FILE)) else { continue };
            if let Some(rest) = strip_dir(Path::new(&doc), old) {
                self.relocate_one(Path::new(&doc), &new.join(rest));
            }
        }
    }

    fn relocate_one(&self, old: &Path, new: &Path) {
        let (from, to) = (self.dir(old), self.dir(new));
        if !from.is_dir() {
            return;
        }
        if from != to {
            // 新路径下原来有过别的文档：两边的版本并到一起
            if fs::rename(&from, &to).is_err() {
                for entry in fs::read_dir(&from).into_iter().flatten().flatten() {
                    let _ = fs::rename(entry.path(), to.join(entry.file_name()));
                }
                let _ = fs::remove_dir_all(&from);
            }
        }
        let _ = fs::write(to.join(PATH_FILE), plain_path(new).as_bytes());
    }
}

/// `\\?\C:\a.md` 和 `C:\a.md` 是同一篇
fn plain_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    }
}

fn blob_path(dir: &Path, hash: u128) -> PathBuf {
    dir.join(format!("{hash:032x}.z"))
}

/// `path` 在文件夹 `dir` 里面时，返回相对部分（不分大小写）
fn strip_dir(path: &Path, dir: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for want in dir.components() {
        let have = parts.next()?;
        if have.as_os_str().to_string_lossy().to_lowercase() != want.as_os_str().to_string_lossy().to_lowercase() {
            return None;
        }
    }
    let rest = parts.as_path();
    (!rest.as_os_str().is_empty()).then(|| rest.to_path_buf())
}

/// 写进文件之前磁盘上的内容和修改时间
type Before = Option<(Vec<u8>, u64)>;

fn read_before(path: &Path) -> Before {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE_BYTES as u64 {
        return None;
    }
    Some((fs::read(path).ok()?, meta.modified().map_or(0, to_ms)))
}

fn record_save(store: &Store, path: &Path, before: Before, after: &[u8], now: u64) {
    static SWEEP: Once = Once::new();
    // 第一次保存、或文件被别的程序改过：先留下保存前的样子
    if let Some((bytes, modified)) = before {
        let _ = store.record(path, &bytes, modified.min(now.saturating_sub(1)));
    }
    let _ = store.record(path, after, now);
    Store::prune(&store.dir(path), now);
    SWEEP.call_once(|| store.sweep(now));
}

/// 写文件，并在历史里记一个版本，记完才返回。历史记不下来不影响保存。会压缩内容，在后台线程调用；
/// 打开着的文档用 [`write_detached`]
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_detached(path, bytes.to_vec())?;
    flush();
    Ok(())
}

/// 把另一份内容也记成这篇文档的一个版本，最新的版本仍是文件现在的内容。
/// 处理冲突副本时用：副本删掉之后还能从版本历史里找回来
pub fn keep_other(path: &Path, other: &[u8]) {
    let Some(store) = Store::global() else { return };
    let (path, other, now) = (path.to_path_buf(), other.to_vec(), now_ms());
    QUEUE.push(move || record_other(&store, &path, &other, now));
    flush();
}

fn record_other(store: &Store, path: &Path, other: &[u8], now: u64) {
    let _ = store.record(path, other, now.saturating_sub(1));
    if let Some((bytes, _)) = read_before(path) {
        let _ = store.record(path, &bytes, now);
    }
    Store::prune(&store.dir(path), now);
}

/// 内容的哈希，和 [`Version::hash`] 比较能知道是不是同一份内容
pub fn content_hash(bytes: &[u8]) -> u128 {
    fnv128(bytes.iter().copied())
}

/// 同 [`write`]，但写完文件就返回，历史放到后台线程去记。打开着的文档都用它：调用方要马上记下文件的
/// 修改时间，晚了会把自己的保存当成别的程序改的，也会漏掉别的程序紧接着的修改
pub fn write_detached(path: &Path, bytes: Vec<u8>) -> io::Result<()> {
    let Some(store) = Store::global() else {
        return fileio::write_atomic(path, &bytes);
    };
    let before = read_before(path);
    fileio::write_atomic(path, &bytes)?;
    let (path, now) = (path.to_path_buf(), now_ms());
    QUEUE.push(move || record_save(&store, &path, before, &bytes, now));
    Ok(())
}

/// 等已经发生的保存、改名都记进历史。退出前调用，免得最后一次丢了
pub fn flush() {
    if Store::global().is_some() {
        QUEUE.wait();
    }
}

/// 一篇文档的所有版本，从新到旧
pub fn versions(path: &Path) -> Vec<Version> {
    let Some(store) = Store::global() else { return Vec::new() };
    // 刚保存的那个版本可能还在记
    flush();
    let mut found = Store::versions_in(&store.dir(path));
    found.reverse();
    found
}

/// 某个版本的文件内容
pub fn load(path: &Path, version: &Version) -> io::Result<Vec<u8>> {
    Store::global().ok_or(io::ErrorKind::NotFound)?.load(path, version)
}

/// 文档或文件夹改名、移动之后马上调用：排在改名前的保存后面、改名后的保存前面。不等它做完
pub fn relocate(old: &Path, new: &Path) {
    if let Some(store) = Store::global() {
        let (old, new, is_dir) = (old.to_path_buf(), new.to_path_buf(), new.is_dir());
        QUEUE.push(move || store.relocate(&old, &new, is_dir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600 * 1000;

    fn store(name: &str) -> Store {
        let root = std::env::temp_dir().join(format!("plume-history-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Store { root }
    }

    fn texts(s: &Store, doc: &Path) -> Vec<String> {
        Store::versions_in(&s.dir(doc)).iter().map(|v| String::from_utf8(s.load(doc, v).unwrap()).unwrap()).collect()
    }

    #[test]
    fn saves_are_recorded_with_the_content_before_the_first_save() {
        let s = store("record");
        let doc = Path::new("C:/notes/a.md");
        record_save(&s, doc, Some((b"old".to_vec(), 1_000)), b"one", 5_000);
        record_save(&s, doc, Some((b"one".to_vec(), 5_000)), b"two", 6_000);
        // 内容没变不记；路径写法不同是同一篇
        record_save(&s, Path::new("c:\\Notes\\a.md"), Some((b"two".to_vec(), 6_000)), b"two", 7_000);
        assert_eq!(texts(&s, doc), ["old", "one", "two"]);
        assert_eq!(texts(&s, Path::new(r"\\?\C:\notes\a.md")).len(), 3);
        // 中间被别的程序改过：改过的内容也留一份
        record_save(&s, doc, Some((b"outside".to_vec(), 8_000)), b"one", 9_000);
        assert_eq!(texts(&s, doc), ["old", "one", "two", "outside", "one"]);
        let blobs = fs::read_dir(s.dir(doc)).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "z")).count();
        assert_eq!(blobs, 4, "相同的内容只存一份");
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn a_conflict_copy_can_be_found_in_the_history() {
        let s = store("other");
        fs::create_dir_all(&s.root).unwrap();
        let doc = s.root.join("a.md");
        fs::write(&doc, "mine").unwrap();
        record_other(&s, &doc, b"theirs", 5_000);
        assert_eq!(texts(&s, &doc), ["theirs", "mine"], "文件现在的内容排在最后");
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn keeps_exact_bytes_and_detects_damage() {
        let s = store("bytes");
        let doc = Path::new("x.md");
        let bytes = [b"\xef\xbb\xbf# a\r\n\xc4\xe3".as_slice(), &[0xff; 5000]].concat();
        s.record(doc, &bytes, 1).unwrap();
        let v = Store::versions_in(&s.dir(doc))[0];
        assert_eq!(s.load(doc, &v).unwrap(), bytes);
        assert_eq!(v.size, bytes.len() as u64);
        let blob = blob_path(&s.dir(doc), v.hash);
        assert!(fs::metadata(&blob).unwrap().len() < 200, "压缩过");
        fs::write(&blob, miniz_oxide::deflate::compress_to_vec(b"other", 6)).unwrap();
        assert!(s.load(doc, &v).is_err());
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn old_versions_expire_but_the_latest_stays() {
        let s = store("age");
        let doc = Path::new("x.md");
        for (i, day) in [1, 2, 50, 100].into_iter().enumerate() {
            s.record(doc, format!("v{i}").as_bytes(), day * DAY).unwrap();
        }
        // 从被取代时算：v1 在第 50 天才被取代，还没过期
        Store::prune(&s.dir(doc), 130 * DAY);
        assert_eq!(texts(&s, doc), ["v1", "v2", "v3"]);
        Store::prune(&s.dir(doc), 1000 * DAY);
        assert_eq!(texts(&s, doc), ["v3"]);
        // 很久没动的文档在整体清理时一起删掉，别的文件夹不碰
        fs::create_dir_all(s.root.join("other")).unwrap();
        s.sweep(120 * DAY);
        assert!(s.dir(doc).exists());
        s.sweep(1000 * DAY);
        assert!(!s.dir(doc).exists() && s.root.join("other").exists());
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn first_save_of_an_old_document_keeps_the_original() {
        let s = store("old-doc");
        let doc = Path::new("x.md");
        record_save(&s, doc, Some((b"original".to_vec(), 10 * DAY)), b"edited", 210 * DAY);
        assert_eq!(texts(&s, doc), ["original", "edited"]);
        record_save(&s, doc, Some((b"edited".to_vec(), 210 * DAY)), b"again", 211 * DAY);
        assert_eq!(texts(&s, doc), ["original", "edited", "again"]);
        // 被取代满 90 天后才清掉
        record_save(&s, doc, Some((b"again".to_vec(), 211 * DAY)), b"later", 301 * DAY);
        assert_eq!(texts(&s, doc), ["edited", "again", "later"]);
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn queued_saves_and_renames_are_recorded_in_order() {
        let s = store("queue");
        let (a, b) = (s.root.join("docs").join("a.md"), s.root.join("docs").join("b.md"));
        let queue = Queue::new();
        let push = |doc: &Path, before: String, after: String| {
            let (store, doc) = (Store { root: s.root.clone() }, doc.to_path_buf());
            queue.push(move || {
                // 先来的更慢，也不能被后来的抢先
                if after == "v1" {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                record_save(&store, &doc, Some((before.into_bytes(), 1)), after.as_bytes(), 5_000);
            });
        };
        for i in 1..=5 {
            push(&a, format!("v{}", i - 1), format!("v{i}"));
        }
        let (store, old, new) = (Store { root: s.root.clone() }, a.clone(), b.clone());
        queue.push(move || store.relocate(&old, &new, false));
        queue.push(|| panic!("one failed job must not stop the others"));
        push(&b, "v5".into(), "v6".into());
        queue.wait();
        assert_eq!(texts(&s, &b), ["v0", "v1", "v2", "v3", "v4", "v5", "v6"]);
        assert!(texts(&s, &a).is_empty());
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn many_saves_in_a_day_do_not_push_out_last_week() {
        let s = store("count");
        let doc = Path::new("x.md");
        for day in 0..7 {
            s.record(doc, format!("day{day}").as_bytes(), day * DAY + 1).unwrap();
        }
        for i in 0..150 {
            s.record(doc, format!("save{i}").as_bytes(), 7 * DAY + i * 60_000).unwrap();
            Store::prune(&s.dir(doc), 7 * DAY + i * 60_000);
        }
        let kept = texts(&s, doc);
        assert_eq!(kept.len(), MAX_VERSIONS);
        for day in 0..7 {
            assert!(kept.contains(&format!("day{day}")), "{day}");
        }
        for i in 120..150 {
            assert!(kept.contains(&format!("save{i}")), "最近的不抽稀：{i}");
        }
        let blobs = fs::read_dir(s.dir(doc)).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "z")).count();
        assert_eq!(blobs, MAX_VERSIONS, "没人用的内容也删掉了");
        let _ = fs::remove_dir_all(&s.root);
    }

    #[test]
    fn history_follows_renames_and_folder_moves() {
        let s = store("rename");
        let base = s.root.join("docs");
        let (a, b) = (base.join("a.md"), base.join("b.md"));
        s.record(&a, b"1", 10).unwrap();
        s.record(&b, b"0", 5).unwrap();
        s.relocate(&a, &b, false);
        assert!(texts(&s, &a).is_empty());
        assert_eq!(texts(&s, &b), ["0", "1"], "新路径下原有的版本并到一起");
        // 文件夹改名：里面的文档都跟着走，同名开头的别的文件夹不动
        let other = s.root.join("docs2").join("c.md");
        s.record(&other, b"x", 1).unwrap();
        let moved = s.root.join("moved");
        fs::create_dir_all(&moved).unwrap();
        s.relocate(&base, &moved, true);
        assert_eq!(texts(&s, &moved.join("b.md")), ["0", "1"]);
        assert!(texts(&s, &b).is_empty());
        assert_eq!(texts(&s, &other), ["x"]);
        let _ = fs::remove_dir_all(&s.root);
    }
}
