//! AI 活动记录落盘：`%APPDATA%/Plume/agent/activity.log`，每行一条 JSON，超过 1 MB 轮转成 `activity.log.1`。
//!
//! 无界面模式下的写操作也记在这里，Plume 以后可以在“AI 活动”页里显示离线期间改过哪些文件（设计文档 7.3）。
//! 写日志失败不影响工具本身的结果。

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

const FILE_NAME: &str = "activity.log";
const ROTATED_NAME: &str = "activity.log.1";
const MAX_BYTES: u64 = 1024 * 1024;

/// 默认的日志目录
pub(crate) fn default_dir() -> Option<PathBuf> {
    crate::storage::data_dir().map(|d| d.join("agent"))
}

/// 追加一条记录
pub(crate) fn append(dir: &Path, entry: &Value) {
    let _ = try_append(dir, entry);
}

fn try_append(dir: &Path, entry: &Value) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(FILE_NAME);
    if fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        let rotated = dir.join(ROTATED_NAME);
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&path, &rotated);
    }
    let mut line = entry.to_string();
    line.push('\n');
    // 一次写完整行，几个桥接进程同时追加也不会把行拆开
    fs::OpenOptions::new().create(true).append(true).open(&path)?.write_all(line.as_bytes())
}

/// 读最近的 `limit` 条记录（旧的在前），连同轮转出去的那一份；坏行跳过
pub(crate) fn read_recent(dir: &Path, limit: usize) -> Vec<Value> {
    let mut out: Vec<Value> = [ROTATED_NAME, FILE_NAME]
        .iter()
        .filter_map(|name| fs::read_to_string(dir.join(name)).ok())
        .flat_map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(Value::is_object)
                .collect::<Vec<_>>()
        })
        .collect();
    let skip = out.len().saturating_sub(limit);
    out.drain(..skip);
    out
}

/// 当前时间（Unix 毫秒）
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_lines_and_rotates_when_large() {
        let dir = std::env::temp_dir().join(format!("plume-activity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        append(&dir, &serde_json::json!({"tool": "edit_doc", "n": 1}));
        append(&dir, &serde_json::json!({"tool": "create_doc", "n": 2}));
        let text = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["tool"], "create_doc");
        let recent = read_recent(&dir, 1);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0]["n"], 2);

        fs::write(dir.join(FILE_NAME), vec![b'x'; MAX_BYTES as usize]).unwrap();
        append(&dir, &serde_json::json!({"n": 3}));
        assert_eq!(fs::metadata(dir.join(ROTATED_NAME)).unwrap().len(), MAX_BYTES);
        assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), "{\"n\":3}\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
