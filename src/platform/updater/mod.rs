//! 方案 A：状态无损无缝热切换（Live Handoff Hot-Update）核心引擎。
//!
//! 工作流：
//! 1. 解析 GitHub Releases 最新版本及可热更新资产（优先 `Plume-<ver>-windows-<arch>.zip`，兼容旧版裸 `Plume.exe`）与 `.sha256` 校验资产；
//! 2. 后台流式下载更新包，执行纯 Rust SHA-256 校验，zip 包解压出 `Plume.exe` 并核对 CRC-32 与 PE 头部；
//! 3. 将当前所有打开标签页（含未保存正文、光标、滚动、窗口几何与界面状态）写入临时 `HotHandoffSnapshot`；
//! 4. 利用 NTFS 允许重命名运行中 exe 的特性执行原子换壳（`Plume.exe` → `Plume.exe.old.<时间戳>.<pid>`，写入新 `Plume.exe`）；
//! 5. 拉起新版本 `Plume.exe --hot-handoff <snapshot> --handoff-token <token>` 并监听一次性命名管道等待 `READY`；
//! 6. 收到 `READY` 后旧进程静默退出；若超时或启动失败，`SwapGuard` 自动将 `.old` 原子回滚，旧进程毫发无损继续运行。

mod handoff;
mod package;
mod release;
mod swap;

pub use handoff::{
    HandoffListener, HandoffTabSnapshot, HandoffWindowGeometry, HotHandoffSnapshot,
    generate_handoff_token, load_and_remove_handoff_snapshot, save_handoff_snapshot,
    signal_handoff_ready, spawn_hot_handoff_process,
};
pub use package::{parse_sha256_text, sha256_hex, unpack_downloaded_update};
pub(crate) use package::sha256_bytes;
pub use release::{
    GITHUB_RELEASES_PAGE_URL, ReleaseCheckOutcome, ReleaseUpdateInfo, check_github_release_update,
    is_trusted_release_asset_url, is_trusted_release_page_url,
};
#[cfg(test)]
pub use release::{compare_semver, parse_github_release};
pub use swap::{SwapGuard, cleanup_stale_old_binary, staging_path_for};

#[cfg(test)]
mod tests;
