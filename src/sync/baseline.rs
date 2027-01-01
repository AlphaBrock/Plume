//! 上次同步之后每个文件的样子。有了它才分得清“这边新建的”和“那边删掉的”。
//!
//! 存在 `%LOCALAPPDATA%/Plume/sync/`：只对这台电脑有意义，不能跟着漫游配置跑到别的电脑上。
//! 文件坏了或丢了就当第一次同步，只合并、不删除。

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::crypto::sha256_hex;
use super::remote::RemoteVersion;
use super::scan::Stamp;
use crate::storage::fileio;

const FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseEntry {
    /// 云端用的写法（大小写）
    pub path: String,
    pub hash: String,
    /// 本机文件当时的大小和修改时间：没变就不用重新读内容
    pub size: u64,
    pub modified: u64,
    pub remote: RemoteVersion,
}

impl BaseEntry {
    pub fn stamp(&self) -> Stamp {
        Stamp { size: self.size, modified: self.modified }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    format: u32,
    /// 云端是哪一份数据，见 `RemoteConfig::identity`
    identity: String,
    /// 每写一次加一，用来发现预览之后别的窗口已经同步过
    pub revision: u64,
    /// 上次成功同步的时间（Unix 秒）
    pub synced_at: u64,
    /// 键是小写的路径
    pub files: BTreeMap<String, BaseEntry>,
}

impl Baseline {
    fn empty(identity: &str) -> Self {
        Self { format: FORMAT, identity: identity.into(), ..Self::default() }
    }

    pub fn load(file: &Path, identity: &str) -> Self {
        std::fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .filter(|b| b.format == FORMAT && b.identity == identity)
            .unwrap_or_else(|| Self::empty(identity))
    }

    pub fn save(&mut self, file: &Path) -> io::Result<()> {
        self.revision += 1;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        fileio::write_atomic(file, &serde_json::to_vec(self).map_err(io::Error::other)?)
    }
}

/// 这个工作区和这份云端数据的记录文件
pub fn file_for(state_dir: &Path, folder: &Path, identity: &str) -> PathBuf {
    let folder = folder.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_lowercase();
    state_dir.join(format!("{}.json", &sha256_hex(format!("{folder}\n{identity}").as_bytes())[..32]))
}

/// 占住一份记录，放掉时解锁
pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // 系统关闭文件时也会解锁，但不保证马上
        let _ = self.0.unlock();
    }
}

/// 同步期间占住这份记录。别的 Plume 进程正在同步同一个工作区时返回 `None`
pub fn lock(file: &Path) -> io::Result<Option<Lock>> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let lock = File::options().create(true).truncate(false).write(true).open(file.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(Lock(lock))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::test_util::temp_dir;

    #[test]
    fn broken_or_foreign_records_count_as_a_first_sync() {
        let dir = temp_dir("baseline");
        let file = file_for(&dir, Path::new("D:\\Notes\\"), "s3");
        assert_eq!(file, file_for(&dir, Path::new("d:/notes"), "s3"));
        assert_ne!(file, file_for(&dir, Path::new("d:/notes"), "other"));
        let mut b = Baseline::load(&file, "s3");
        assert!(b.files.is_empty());
        let entry = BaseEntry { path: "A.md".into(), hash: "h".into(), size: 1, modified: 2, remote: RemoteVersion::new(Some("\"e\""), None, 1) };
        b.files.insert("a.md".into(), entry);
        b.save(&file).unwrap();
        assert_eq!(Baseline::load(&file, "s3"), b);
        assert!(Baseline::load(&file, "other").files.is_empty());
        std::fs::write(&file, "{\"format\":1").unwrap();
        assert!(Baseline::load(&file, "s3").files.is_empty());
        let held = lock(&file).unwrap();
        assert!(held.is_some() && lock(&file).unwrap().is_none());
        drop(held);
        assert!(lock(&file).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
