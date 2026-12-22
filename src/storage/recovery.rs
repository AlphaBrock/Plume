//! 未保存内容的自动恢复快照持久化：按文档独立落盘，带代数防乱序覆盖保护。

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use super::{data_dir, fileio};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryData {
    pub file_path: Option<String>,
    /// 未命名标签页的独立恢复槽标识，防止多篇未命名草稿互相覆盖或误删。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untitled_id: Option<String>,
    pub content: String,
    pub saved_at: String,
    /// 原文件的 BOM 和换行符，恢复后保存时照原样写回
    #[serde(default)]
    pub bom: bool,
    #[serde(default)]
    pub crlf: bool,
    /// 原文件的编码（旧版本写的恢复数据没有这项，按 UTF-8）
    #[serde(default)]
    pub encoding: fileio::TextEncoding,
}

impl RecoveryData {
    /// 用于区分落盘恢复文件的逻辑键：优先文件路径，其次未命名槽标识。
    pub fn storage_key(&self) -> Option<&str> {
        self.file_path.as_deref().or(self.untitled_id.as_deref())
    }
}

/// 旧版本只有这一份，打开时挪到按文档分开的位置
const LEGACY_RECOVERY: &str = "recovery.json";
const RECOVERY_PREFIX: &str = "recovery-";

fn recovery_file_in(dir: &Path, key_str: Option<&str>) -> PathBuf {
    let key = match key_str {
        Some(path) => {
            // FNV-1a：统一路径分隔符与大小写，避免 `C:\a.md` 与 `c:/a.md` 落到两份恢复文件
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in path.replace('\\', "/").to_lowercase().bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            format!("{hash:016x}")
        }
        None => "untitled".to_string(),
    };
    dir.join(format!("{RECOVERY_PREFIX}{key}.json"))
}

fn save_recovery_in(dir: &Path, data: &RecoveryData) -> io::Result<()> {
    let json = serde_json::to_string_pretty(data)?;
    fileio::write_atomic(&recovery_file_in(dir, data.storage_key()), json.as_bytes())
}

fn migrate_legacy_in(dir: &Path) {
    let legacy = dir.join(LEGACY_RECOVERY);
    let Ok(raw) = fs::read_to_string(&legacy) else {
        return;
    };
    if let Ok(data) = serde_json::from_str::<RecoveryData>(&raw)
        && save_recovery_in(dir, &data).is_err()
    {
        return;
    }
    let _ = fs::remove_file(legacy);
}

fn load_recovery_in(dir: &Path, file_path: Option<&str>) -> Option<RecoveryData> {
    migrate_legacy_in(dir);
    let raw = fs::read_to_string(recovery_file_in(dir, file_path)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 目录里所有读得出来的恢复数据，按写入时间从旧到新排。
fn all_recoveries_in(dir: &Path) -> Vec<RecoveryData> {
    migrate_legacy_in(dir);
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, RecoveryData)> = entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(RECOVERY_PREFIX) && name.ends_with(".json")
        })
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            let data = serde_json::from_str(&fs::read_to_string(entry.path()).ok()?).ok()?;
            Some((modified, data))
        })
        .collect();
    found.sort_by_key(|(modified, _)| *modified);
    found.into_iter().map(|(_, data)| data).collect()
}

/// 最近写的那份满足 `predicate` 的恢复数据；空的未命名草稿不算（不值得当成“已恢复”的文档打开，启动时会被清掉）。
fn latest_recovery_matching_in(
    dir: &Path,
    mut predicate: impl FnMut(&RecoveryData) -> bool,
) -> Option<RecoveryData> {
    all_recoveries_in(dir)
        .into_iter()
        .rev()
        .find(|data| {
            (data.file_path.is_some() || !data.content.trim().is_empty()) && predicate(data)
        })
}

/// 最近写的那份；空的未命名草稿不算（不值得当成“已恢复”的文档打开，启动时会被清掉）。
#[cfg(test)]
fn latest_recovery_in(dir: &Path) -> Option<RecoveryData> {
    latest_recovery_matching_in(dir, |_| true)
}

fn untitled_recoveries_in(dir: &Path) -> Vec<RecoveryData> {
    all_recoveries_in(dir)
        .into_iter()
        .filter(|data| data.file_path.is_none())
        .collect()
}

// 每份恢复文件各自持有独立的原子代数与文件级 IO 锁：
// - 全局表锁仅用于纳秒级查找/创建槽位，绝不跨越 `write_atomic` / `sync_all` 阻塞 UI 线程；
// - 同步写入和删除都会原子递增代数，已过时的后台写入在拿锁前后均会立即放弃。
#[derive(Default)]
struct RecoverySlot {
    epoch: AtomicU64,
    io_lock: Mutex<()>,
}

fn recovery_slot_for(file: &Path) -> Arc<RecoverySlot> {
    static SLOTS: OnceLock<Mutex<HashMap<PathBuf, Arc<RecoverySlot>>>> = OnceLock::new();
    let mut map = SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(file.to_path_buf())
        .or_insert_with(|| Arc::new(RecoverySlot::default()))
        .clone()
}

pub fn save_recovery(data: &RecoveryData) -> io::Result<()> {
    save_recovery_locked_in(&recovery_dir()?, data)
}

fn recovery_dir() -> io::Result<PathBuf> {
    data_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no data dir"))
}

/// 同步写入：先递增代数让排队中的后台写入作废，再在单文件锁下落盘。
fn save_recovery_locked_in(dir: &Path, data: &RecoveryData) -> io::Result<()> {
    let file = recovery_file_in(dir, data.storage_key());
    let slot = recovery_slot_for(&file);
    slot.epoch.fetch_add(1, Ordering::SeqCst);
    let _io = slot
        .io_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    save_recovery_in(dir, data)
}

/// 文档换了恢复键（改名、移动、文件被删后变成未命名）：先把 `data` 写到新键下，写成功才删旧键那份。
/// 新旧键落在同一份文件上（比如只改了大小写）时只覆盖、不删除；写失败时旧的那份留着，内容不会丢。
pub fn move_recovery(old_key: Option<&str>, data: &RecoveryData) -> io::Result<()> {
    move_recovery_in(&recovery_dir()?, old_key, data)
}

fn move_recovery_in(dir: &Path, old_key: Option<&str>, data: &RecoveryData) -> io::Result<()> {
    save_recovery_locked_in(dir, data)?;
    if recovery_file_in(dir, old_key) != recovery_file_in(dir, data.storage_key()) {
        clear_recovery_in(dir, old_key);
    }
    Ok(())
}

/// 把旧键下已落盘的恢复数据换到新身份（`file_path`，或未命名时的 `untitled_id`）下，旧键那份删掉。
/// 旧键下还没落盘的话只作废旧键上排队中的后台写入，免得它随后又在旧路径写出一份过期的。
pub fn relocate_recovery(
    old_key: &str,
    file_path: Option<&str>,
    untitled_id: Option<&str>,
) -> io::Result<()> {
    relocate_recovery_in(&recovery_dir()?, Some(old_key), file_path, untitled_id)
}

fn relocate_recovery_in(
    dir: &Path,
    old_key: Option<&str>,
    file_path: Option<&str>,
    untitled_id: Option<&str>,
) -> io::Result<()> {
    let Some(mut data) = load_recovery_in(dir, old_key) else {
        let new_key = file_path.or(untitled_id);
        if recovery_file_in(dir, old_key) != recovery_file_in(dir, new_key) {
            clear_recovery_in(dir, old_key);
        }
        return Ok(());
    };
    data.file_path = file_path.map(str::to_string);
    data.untitled_id = if file_path.is_none() {
        untitled_id.map(str::to_string)
    } else {
        None
    };
    move_recovery_in(dir, old_key, &data)
}

/// 所有未命名文档的恢复数据（按写入时间从旧到新），启动时每份恢复成一个标签。
pub fn untitled_recoveries() -> Vec<RecoveryData> {
    data_dir().map_or_else(Vec::new, |dir| untitled_recoveries_in(&dir))
}

/// 为一次后台写入领取代数；之后再有写入或删除，这次写入就作废。
pub fn reserve_recovery_write(file_path: Option<&str>) -> u64 {
    data_dir().map_or(0, |dir| reserve_recovery_write_in(&dir, file_path))
}

fn reserve_recovery_write_in(dir: &Path, file_path: Option<&str>) -> u64 {
    let slot = recovery_slot_for(&recovery_file_in(dir, file_path));
    slot.epoch.fetch_add(1, Ordering::SeqCst) + 1
}

/// 领取代数之后没有更新的写入或删除时才落盘；已作废返回 `Ok(false)`。
pub fn save_recovery_reserved(data: &RecoveryData, epoch: u64) -> io::Result<bool> {
    let dir = data_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no data dir"))?;
    save_recovery_reserved_in(&dir, data, epoch)
}

fn save_recovery_reserved_in(dir: &Path, data: &RecoveryData, epoch: u64) -> io::Result<bool> {
    let file = recovery_file_in(dir, data.storage_key());
    let slot = recovery_slot_for(&file);
    if slot.epoch.load(Ordering::SeqCst) != epoch {
        return Ok(false);
    }
    let _io = slot
        .io_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.epoch.load(Ordering::SeqCst) != epoch {
        return Ok(false);
    }
    save_recovery_in(dir, data)?;
    Ok(true)
}

/// 指定文档的恢复数据（`None` 表示未命名文档）。不删除，保存或放弃时再删。
pub fn load_recovery_for(file_path: Option<&str>) -> Option<RecoveryData> {
    load_recovery_in(&data_dir()?, file_path)
}

/// 最近写的那份满足过滤条件的恢复数据，不带文件启动时恢复它（可用于跳过其他存活窗口正在编辑的未命名草稿）。不删除。
pub fn latest_recovery_matching(predicate: impl FnMut(&RecoveryData) -> bool) -> Option<RecoveryData> {
    latest_recovery_matching_in(&data_dir()?, predicate)
}

pub fn clear_recovery_for(file_path: Option<&str>) {
    if let Some(dir) = data_dir() {
        clear_recovery_in(&dir, file_path);
    }
}

fn clear_recovery_in(dir: &Path, file_path: Option<&str>) {
    let file = recovery_file_in(dir, file_path);
    let slot = recovery_slot_for(&file);
    // 先原子递增代数使排队中的后台写入立刻失效，再在单文件锁下删盘（不阻塞其他文档）
    slot.epoch.fetch_add(1, Ordering::SeqCst);
    let _io = slot
        .io_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = fs::remove_file(file);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("plume-recovery-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn draft(path: Option<&str>, content: &str) -> RecoveryData {
        RecoveryData {
            file_path: path.map(str::to_string),
            untitled_id: None,
            content: content.to_string(),
            saved_at: "now".into(),
            bom: false,
            crlf: true,
            encoding: Default::default(),
        }
    }

    #[test]
    fn each_document_keeps_its_own_recovery() {
        let dir = temp_dir("per-doc");
        save_recovery_in(&dir, &draft(Some("C:/a.md"), "A")).unwrap();
        save_recovery_in(&dir, &draft(Some("C:/b.md"), "B")).unwrap();
        save_recovery_in(&dir, &draft(None, "untitled")).unwrap();
        assert_eq!(load_recovery_in(&dir, Some("C:/a.md")).unwrap().content, "A");
        assert_eq!(load_recovery_in(&dir, Some("c:/B.md")).unwrap().content, "B");
        assert_eq!(load_recovery_in(&dir, None).unwrap().content, "untitled");
        assert!(load_recovery_in(&dir, Some("C:/a.md")).unwrap().crlf);
        assert!(latest_recovery_in(&dir).is_some());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_background_recovery_never_lands_after_clear() {
        let dir = temp_dir("epoch");
        let e1 = reserve_recovery_write_in(&dir, Some("C:/e.md"));
        clear_recovery_in(&dir, Some("C:/e.md"));
        assert!(!save_recovery_reserved_in(&dir, &draft(Some("C:/e.md"), "旧"), e1).unwrap());
        assert!(load_recovery_in(&dir, Some("C:/e.md")).is_none());
        let e2 = reserve_recovery_write_in(&dir, Some("C:/e.md"));
        let e3 = reserve_recovery_write_in(&dir, Some("C:/e.md"));
        assert!(save_recovery_reserved_in(&dir, &draft(Some("C:/e.md"), "新"), e3).unwrap());
        assert!(!save_recovery_reserved_in(&dir, &draft(Some("C:/e.md"), "旧"), e2).unwrap());
        assert_eq!(load_recovery_in(&dir, Some("C:/e.md")).unwrap().content, "新");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_recovery_is_migrated() {
        let dir = temp_dir("legacy");
        fs::write(
            dir.join(LEGACY_RECOVERY),
            r#"{"file_path":"C:/old.md","content":"旧草稿","saved_at":"t"}"#,
        )
        .unwrap();
        let data = latest_recovery_in(&dir).unwrap();
        assert_eq!(data.content, "旧草稿");
        assert!(!dir.join(LEGACY_RECOVERY).exists());
        assert_eq!(load_recovery_in(&dir, Some("C:/old.md")).unwrap().content, "旧草稿");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn multiple_untitled_tabs_keep_isolated_recovery_files() {
        let dir = temp_dir("multi-untitled");
        let mut d1 = draft(None, "Draft 1");
        d1.untitled_id = Some("untitled-1".into());
        let mut d2 = draft(None, "Draft 2");
        d2.untitled_id = Some("untitled-2".into());
        save_recovery_in(&dir, &d1).unwrap();
        save_recovery_in(&dir, &d2).unwrap();

        assert_eq!(load_recovery_in(&dir, Some("untitled-1")).unwrap().content, "Draft 1");
        assert_eq!(load_recovery_in(&dir, Some("untitled-2")).unwrap().content, "Draft 2");
        clear_recovery_in(&dir, Some("untitled-1"));
        assert!(load_recovery_in(&dir, Some("untitled-1")).is_none());
        assert_eq!(load_recovery_in(&dir, Some("untitled-2")).unwrap().content, "Draft 2");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn relocating_moves_recovery_to_the_new_path_and_drops_the_old_one() {
        let dir = temp_dir("relocate");
        save_recovery_in(&dir, &draft(Some("C:/w/old.md"), "未保存")).unwrap();
        relocate_recovery_in(&dir, Some("C:/w/old.md"), Some("C:/w/new.md"), Some("untitled-9")).unwrap();
        assert!(load_recovery_in(&dir, Some("C:/w/old.md")).is_none());
        let moved = load_recovery_in(&dir, Some("C:/w/new.md")).unwrap();
        assert_eq!(moved.content, "未保存");
        assert_eq!(moved.file_path.as_deref(), Some("C:/w/new.md"));
        assert_eq!(moved.untitled_id, None);
        // 没有恢复数据时什么都不写，但旧路径上排队中的后台写入要作废
        let epoch = reserve_recovery_write_in(&dir, Some("C:/w/none.md"));
        relocate_recovery_in(&dir, Some("C:/w/none.md"), Some("C:/w/x.md"), None).unwrap();
        assert!(load_recovery_in(&dir, Some("C:/w/x.md")).is_none());
        assert!(!save_recovery_reserved_in(&dir, &draft(Some("C:/w/none.md"), "旧"), epoch).unwrap());
        assert!(load_recovery_in(&dir, Some("C:/w/none.md")).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn case_only_rename_keeps_the_recovery() {
        let dir = temp_dir("relocate-case");
        save_recovery_in(&dir, &draft(Some("C:/w/note.md"), "内容")).unwrap();
        relocate_recovery_in(&dir, Some("C:/w/note.md"), Some("C:/w/Note.md"), None).unwrap();
        let kept = load_recovery_in(&dir, Some("C:/w/Note.md")).unwrap();
        assert_eq!(kept.content, "内容");
        assert_eq!(kept.file_path.as_deref(), Some("C:/w/Note.md"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleted_file_recovery_becomes_an_untitled_draft() {
        let dir = temp_dir("relocate-untitled");
        save_recovery_in(&dir, &draft(Some("C:/w/gone.md"), "删掉前的修改")).unwrap();
        relocate_recovery_in(&dir, Some("C:/w/gone.md"), None, Some("untitled-1-7")).unwrap();
        assert!(load_recovery_in(&dir, Some("C:/w/gone.md")).is_none());
        let drafts = untitled_recoveries_in(&dir);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].untitled_id.as_deref(), Some("untitled-1-7"));
        assert_eq!(drafts[0].content, "删掉前的修改");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_untitled_draft_is_listed() {
        let dir = temp_dir("all-untitled");
        for (id, text) in [("untitled-1-1", "一"), ("untitled-1-2", "二")] {
            let mut d = draft(None, text);
            d.untitled_id = Some(id.into());
            save_recovery_in(&dir, &d).unwrap();
        }
        save_recovery_in(&dir, &draft(Some("C:/w/a.md"), "有路径")).unwrap();
        let mut contents: Vec<String> =
            untitled_recoveries_in(&dir).into_iter().map(|d| d.content).collect();
        contents.sort();
        assert_eq!(contents, ["一", "二"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn latest_recovery_matching_skips_live_other_window_draft() {
        let dir = temp_dir("matching-filter");
        let mut crashed = draft(None, "已崩溃窗口草稿");
        crashed.untitled_id = Some("untitled-1111-1".into());
        save_recovery_in(&dir, &crashed).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));

        let mut live_other = draft(None, "另一存活窗口正在编辑");
        live_other.untitled_id = Some("untitled-2222-1".into());
        save_recovery_in(&dir, &live_other).unwrap();

        // 模拟 pid 2222 仍在运行：过滤掉它后应选中较早但属于已退出进程的草稿，绝不抢占存活窗口的草稿
        let picked = latest_recovery_matching_in(&dir, |d| {
            d.untitled_id.as_deref() != Some("untitled-2222-1")
        })
        .expect("should fall back to crashed draft");
        assert_eq!(picked.untitled_id.as_deref(), Some("untitled-1111-1"));
        assert_eq!(picked.content, "已崩溃窗口草稿");
        fs::remove_dir_all(&dir).unwrap();
    }
}
