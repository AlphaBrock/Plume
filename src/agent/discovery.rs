//! 实例发现文件：每个 Plume 窗口进程写一份 `%APPDATA%/Plume/agent/instances/<pid>.json`（设计文档 8.1）。
//!
//! 和设计稿不同，文件里只放不会变的连接信息（管道名、token、版本、协议号）。打开的文件、工作区根目录和焦点
//! 这些会变的状态，桥接进程每次路由时通过管道的 `__status` 现问，免得每开关一个标签就写一次盘，也不会过期。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Instance {
    pub(crate) pid: u32,
    pub(crate) pipe: String,
    pub(crate) token: String,
    pub(crate) version: String,
    pub(crate) protocol: u64,
    pub(crate) started_ms: u64,
}

pub(crate) fn instances_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("agent").join("instances")
}

fn file_for(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{pid}.json"))
}

/// 登记本进程，返回文件路径（退出时删掉）
pub(crate) fn register(dir: &Path, instance: &Instance) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = file_for(dir, instance.pid);
    let bytes = serde_json::to_vec_pretty(instance)?;
    crate::storage::fileio::write_atomic(&path, &bytes)?;
    Ok(path)
}

/// 读出所有登记过的实例（新启动的在前）；解析不了的文件直接删掉
pub(crate) fn list(dir: &Path) -> Vec<Instance> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Instance> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Instance>(&b).ok()) {
            Some(inst) => out.push(inst),
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.started_ms));
    out
}

/// 删掉某个实例的登记（进程已经不在、连不上）
pub(crate) fn remove(dir: &Path, pid: u32) {
    let _ = fs::remove_file(file_for(dir, pid));
}

/// 进程是否还活着
#[cfg(windows)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code).is_ok();
        let _ = CloseHandle(handle);
        ok && code == STILL_ACTIVE.0 as u32
    }
}

#[cfg(not(windows))]
pub(crate) fn pid_alive(_pid: u32) -> bool {
    false
}

/// 清掉已经退出的进程留下的登记
pub(crate) fn prune(dir: &Path) {
    for inst in list(dir) {
        if inst.pid != std::process::id() && !pid_alive(inst.pid) {
            remove(dir, inst.pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_list_and_prune() {
        let dir = std::env::temp_dir().join(format!("plume-discovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let me = Instance {
            pid: std::process::id(),
            pipe: "p".into(),
            token: "t".into(),
            version: "1".into(),
            protocol: 1,
            started_ms: 2,
        };
        let dead = Instance { pid: u32::MAX - 7, started_ms: 3, ..me.clone() };
        register(&dir, &me).unwrap();
        register(&dir, &dead).unwrap();
        fs::write(dir.join("junk.json"), "not json").unwrap();
        let all = list(&dir);
        assert_eq!(all, vec![dead.clone(), me.clone()]);
        assert!(!dir.join("junk.json").exists());
        assert!(pid_alive(std::process::id()) || cfg!(not(windows)));
        prune(&dir);
        assert_eq!(list(&dir), vec![me]);
        let _ = fs::remove_dir_all(&dir);
    }
}
