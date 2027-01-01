//! 多端同步（路线图 R22，设计见 `docs/design/SYNC_DESIGN.md`）。
//!
//! 三种方式各自独立，都不需要 Plume 的账号和服务器：
//! - 同步盘（OneDrive、Syncthing 等）自己同步文件夹，Plume 认出它们留下的冲突副本（[`conflicts`]）、
//!   不去读还在云端的文件（[`placeholder`]）；
//! - Git：调用用户装好的 `git`（[`git`]）；
//! - 对象存储和 WebDAV：[`engine`] 按上次同步后的记录（[`baseline`]）算出要传什么（[`plan`]）。
//!
//! 这里的代码不依赖界面，也不依赖 GPUI。

pub mod baseline;
pub mod config;
pub mod conflicts;
pub mod crypto;
pub mod engine;
pub mod git;
pub mod http;
pub mod merge;
pub mod placeholder;
pub mod plan;
pub mod remote;
pub mod s3;
pub mod scan;
pub mod webdav;

#[cfg(test)]
mod test_util;

/// 同步记录放在哪：`%LOCALAPPDATA%/Plume/sync/`，不跟着漫游配置走
pub fn state_dir() -> Option<std::path::PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Plume"));
    Some(local.or_else(crate::storage::data_dir)?.join("sync"))
}
