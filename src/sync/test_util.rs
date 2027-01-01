//! 同步各模块的测试共用的小工具。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// 一个空的临时文件夹，用完由测试自己删
pub fn temp_dir(name: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("plume-sync-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 不该发请求的测试用它
pub struct NoNetwork;

impl super::http::Transport for NoNetwork {
    fn send(&self, request: &super::http::Request) -> Result<super::http::Response, String> {
        panic!("unexpected request: {} {}", request.method, request.url)
    }
}
