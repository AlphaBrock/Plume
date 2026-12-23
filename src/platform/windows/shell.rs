//! 资源管理器相关：回收站、定位文件、打开文件夹和本地文件。

use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
use windows::core::{HSTRING, PCWSTR};

/// 把文件或文件夹移到回收站（可以从回收站恢复），不弹系统确认框和进度框。
pub fn move_to_recycle_bin(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
        SHFILEOPSTRUCTW, SHFileOperationW,
    };
    // pFrom 是以两个 NUL 结尾的路径列表
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        // 放不进回收站（网络盘、部分移动盘）时系统会先问是否永久删除，不会悄悄删掉
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0 | FOF_WANTNUKEWARNING.0)
            as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(std::io::Error::other(format!("SHFileOperation failed: {code:#x}")));
    }
    Ok(())
}

/// 换成资源管理器认得的写法：绝对路径、只用反斜杠、不带 `.` 和 `..`。
/// 文档里的相对地址拼出来是 `D:\笔记\./assets/图.png`，读文件没问题，但外壳接口和 `explorer.exe` 都不认，会打开别的文件夹。
fn shell_path(path: &std::path::Path) -> std::path::PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 在资源管理器里打开所在文件夹并选中它。
/// 优先使用 `SHOpenFolderAndSelectItems`（支持含逗号/引号/Unicode 的文件名且复用已有窗口），失败再回退 `explorer.exe`。
pub fn reveal_in_explorer(path: &std::path::Path) {
    let path = shell_path(path);
    let _ = std::thread::Builder::new()
        .name("plume-reveal-explorer".into())
        .spawn(move || {
            let ok = unsafe {
                let com_ok = OleInitialize(None).is_ok();
                let target = HSTRING::from(path.as_os_str());
                let pidl = ILCreateFromPathW(&target);
                let res = if !pidl.is_null() {
                    let hr = SHOpenFolderAndSelectItems(pidl, None, 0);
                    ILFree(Some(pidl));
                    hr.is_ok()
                } else {
                    false
                };
                if com_ok {
                    OleUninitialize();
                }
                res
            };
            if !ok {
                use std::os::windows::process::CommandExt as _;
                let _ = std::process::Command::new("explorer.exe")
                    .raw_arg(format!("/select,\"{}\"", path.display()))
                    .spawn();
            }
        });
}

/// 在资源管理器中直接打开指定目录（目录尚不存在时自动创建）。
pub fn open_folder_in_explorer(path: &std::path::Path) {
    let path = shell_path(path);
    let _ = std::fs::create_dir_all(&path);
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}

/// 判断本地路径是否属于可直接触发程序执行或 NTLM 凭据泄漏的危险目标（可执行脚本/二进制或 UNC 网络路径）。
pub fn is_dangerous_local_target(path: &std::path::Path) -> bool {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\") || raw.starts_with("//") {
        return true;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe"
            | "bat"
            | "cmd"
            | "com"
            | "msi"
            | "msp"
            | "ps1"
            | "psm1"
            | "vbs"
            | "vbe"
            | "js"
            | "jse"
            | "wsf"
            | "wsh"
            | "scr"
            | "pif"
            | "lnk"
            | "hta"
            | "reg"
            | "msc"
            | "cpl"
            | "jar"
            | "dll"
            | "ocx"
            | "inf"
            | "scf"
            | "url"
    )
}

/// 使用 Windows 默认关联程序打开本地文件或目录（无黑框闪烁，支持空格与中文路径）。
pub fn open_local_path(path: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    (res.0 as usize) > 32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell_accepts(path: &std::path::Path) -> bool {
        unsafe {
            let pidl = ILCreateFromPathW(&HSTRING::from(path.as_os_str()));
            if pidl.is_null() {
                return false;
            }
            ILFree(Some(pidl));
            true
        }
    }

    #[test]
    fn relative_image_paths_become_paths_the_shell_accepts() {
        let root = std::env::temp_dir().join(format!("plume-shell-path-{}", std::process::id()));
        let docs = root.join("文档");
        let image = root.join("assets").join("图 1.png");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        std::fs::write(&image, b"x").unwrap();

        let cases = [
            (&root, "assets/图 1.png"),
            (&root, "./assets/图 1.png"),
            (&root, r".\assets\图 1.png"),
            (&docs, "../assets/图%201.png"),
        ];
        let results: Vec<_> = cases
            .iter()
            .map(|(base, url)| {
                let resolved = crate::media::image_cache::resolve_local_image_path(url, Some(base)).unwrap();
                let path = shell_path(&resolved);
                let accepted = shell_accepts(&path);
                (*url, path, accepted)
            })
            .collect();
        let _ = std::fs::remove_dir_all(&root);

        for (url, path, accepted) in results {
            assert_eq!(path.as_os_str(), image.as_os_str(), "{url}");
            assert!(accepted, "{url}");
        }
    }
}
