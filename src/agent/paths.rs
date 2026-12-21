//! 路径沙箱：AI 传来的路径先规范化（解开 `..`、符号链接与目录联接），再确认落在允许的工作区里。
//!
//! 允许的根目录由调用方给出：无界面模式下是用户在 Plume 里登记过的工作区（设置里的 `workspaces`）。

use std::path::{Component, Path, PathBuf};

use super::tools::ToolError;
use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file};

/// 把已存在的目录规范化，丢掉不存在的
pub(crate) fn canonical_roots<I, S>(roots: I) -> Vec<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<Path>,
{
    let mut out: Vec<PathBuf> = Vec::new();
    for root in roots {
        if let Ok(canon) = std::fs::canonicalize(root.as_ref())
            && canon.is_dir()
            && !out.contains(&canon)
        {
            out.push(canon);
        }
    }
    out
}

/// 解析要读的 Markdown 文件：绝对路径，或相对某个工作区根目录的路径（只有一个工作区里有这个文件时才认）。
pub(crate) fn resolve_existing_markdown(arg: &str, roots: &[PathBuf]) -> Result<PathBuf, ToolError> {
    require_roots(roots)?;
    let arg = arg.trim();
    if arg.is_empty() {
        return Err(ToolError::invalid("`path` must not be empty"));
    }
    let given = Path::new(arg);
    let mut found: Vec<(PathBuf, &PathBuf)> = Vec::new();
    if given.is_absolute() {
        let canon = canonicalize_file(given)?;
        match roots.iter().find(|r| canon.starts_with(r)) {
            Some(root) => found.push((canon, root)),
            None => return Err(outside_workspace(roots)),
        }
    } else {
        for root in roots {
            if let Ok(canon) = std::fs::canonicalize(root.join(given))
                && canon.starts_with(root)
                && !found.iter().any(|(p, _)| *p == canon)
            {
                found.push((canon, root));
            }
        }
        if found.len() > 1 {
            let list = found.iter().map(|(p, _)| display(p)).collect::<Vec<_>>().join(", ");
            return Err(ToolError::new(
                "ambiguous",
                format!("`{arg}` exists in more than one workspace ({list}); pass an absolute path"),
            ));
        }
        if found.is_empty() {
            return Err(ToolError::new(
                "not_found",
                format!("`{arg}` was not found in any workspace: {}", root_list(roots)),
            ));
        }
    }
    let (path, root) = found.remove(0);
    if !path.is_file() {
        return Err(ToolError::new("not_found", format!("`{}` is not a file", display(&path))));
    }
    if !is_markdown_file(&path) {
        return Err(ToolError::new(
            "unsupported_file",
            "Only Markdown files (.md, .markdown, .mdown, .mkd, .mdx, .txt) can be read",
        ));
    }
    check_not_ignored(&path, root)?;
    Ok(path)
}

/// 解析写入工具要改的已有文件：在工作区内，且是 `.md` / `.markdown`
pub(super) fn resolve_writable_markdown(arg: &str, roots: &[PathBuf]) -> Result<PathBuf, ToolError> {
    let path = resolve_existing_markdown(arg, roots)?;
    ensure_writable(&path)?;
    Ok(path)
}

/// 解析新文件的路径（新建、重命名的目标）：文件和父目录都可以还不存在。
/// 已存在的部分规范化（解开符号链接与目录联接），不存在的部分只允许普通的文件名。
pub(super) fn resolve_new_markdown(arg: &str, roots: &[PathBuf]) -> Result<PathBuf, ToolError> {
    require_roots(roots)?;
    let arg = arg.trim();
    if arg.is_empty() {
        return Err(ToolError::invalid("`path` must not be empty"));
    }
    let given = Path::new(arg);
    if given.components().any(|c| c == Component::ParentDir) {
        return Err(ToolError::new("outside_workspace", "Paths may not contain `..`"));
    }
    let mut found: Vec<(PathBuf, &PathBuf)> = Vec::new();
    if given.is_absolute() {
        let path = resolve_partially(given)?;
        match roots.iter().find(|r| path.starts_with(r)) {
            Some(root) => found.push((path, root)),
            None => return Err(outside_workspace(roots)),
        }
    } else {
        let mut last_err = None;
        for root in roots {
            match resolve_partially(&root.join(given)) {
                Ok(path) if path.starts_with(root) => found.push((path, root)),
                Ok(_) => last_err = Some(outside_workspace(roots)),
                Err(err) => last_err = Some(err),
            }
        }
        if found.is_empty() {
            return Err(last_err.unwrap_or_else(|| outside_workspace(roots)));
        }
        // 多个工作区时，只认父目录已经存在的那个；仍不唯一就要求绝对路径
        if found.len() > 1 {
            let existing: Vec<_> = found.iter().filter(|(p, _)| p.parent().is_some_and(Path::is_dir)).cloned().collect();
            if !existing.is_empty() {
                found = existing;
            }
        }
        if found.len() != 1 {
            return Err(ToolError::new(
                "ambiguous",
                format!(
                    "`{arg}` could be in more than one workspace ({}); pass an absolute path",
                    root_list(roots)
                ),
            ));
        }
    }
    let (path, root) = found.remove(0);
    if path == *root {
        return Err(ToolError::invalid("`path` must name a file inside the workspace"));
    }
    check_not_ignored(&path, root)?;
    ensure_writable(&path)?;
    Ok(path)
}

/// 规范化已存在的最深一级祖先目录，再拼上后面还不存在的文件名。
/// 使用 `symlink_metadata` 而非 `exists()`，确保悬空符号链接或目录联接不会被跳过而在工作区外建文件。
fn resolve_partially(path: &Path) -> Result<PathBuf, ToolError> {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    canonicalize_file(&existing).map_err(|_| {
                        ToolError::new(
                            "outside_workspace",
                            format!("`{}` points through a broken symbolic link", path.display()),
                        )
                    })?;
                }
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name() else {
                    return Err(ToolError::new("not_found", format!("`{}` is not a valid path", path.display())));
                };
                let name_str = name.to_string_lossy();
                // Windows 会悄悄去掉结尾的点和空格；`:` 会写进备用数据流。都不允许，免得写到意料之外的文件
                if name_str.ends_with(['.', ' '])
                    || name_str.contains(['<', '>', ':', '"', '|', '?', '*'])
                    || name_str.chars().any(char::is_control)
                {
                    return Err(ToolError::invalid(format!("`{name_str}` is not a valid file name")));
                }
                rest.push(name.to_os_string());
                if !existing.pop() {
                    return Err(ToolError::new("not_found", format!("`{}` is not a valid path", path.display())));
                }
            }
            Err(err) => {
                return Err(ToolError::new("io_error", format!("Cannot inspect `{}`: {err}", existing.display())));
            }
        }
    }
    let mut out = canonicalize_file(&existing)?;
    for name in rest.into_iter().rev() {
        out.push(name);
    }
    Ok(out)
}

fn require_roots(roots: &[PathBuf]) -> Result<(), ToolError> {
    if roots.is_empty() {
        return Err(ToolError::new(
            "outside_workspace",
            "No workspace folders are registered in Plume, so no documents can be accessed. \
             Ask the user to open the folder in Plume once (Open Folder), then try again.",
        ));
    }
    Ok(())
}

/// 隐藏目录、target、node_modules 里的文件和全局搜索一样不对外开放
fn check_not_ignored(path: &Path, root: &Path) -> Result<(), ToolError> {
    if let Ok(rel) = path.strip_prefix(root)
        && rel.components().any(|c| match c {
            Component::Normal(name) => name.to_str().is_none_or(is_ignored_entry_name),
            _ => true,
        })
    {
        return Err(ToolError::new(
            "outside_workspace",
            "Files in hidden folders, `target` or `node_modules` are not accessible",
        ));
    }
    Ok(())
}

/// 写入工具只写 `.md` / `.markdown`
pub(crate) fn ensure_writable(path: &Path) -> Result<(), ToolError> {
    let ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"));
    if ok {
        Ok(())
    } else {
        Err(ToolError::new("unsupported_file", "Plume only writes .md and .markdown files"))
    }
}

fn canonicalize_file(path: &Path) -> Result<PathBuf, ToolError> {
    std::fs::canonicalize(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => {
            ToolError::new("not_found", format!("`{}` does not exist", path.display()))
        }
        _ => ToolError::new("io_error", format!("cannot open `{}`: {err}", path.display())),
    })
}

fn outside_workspace(roots: &[PathBuf]) -> ToolError {
    ToolError::new(
        "outside_workspace",
        format!(
            "The path is outside the workspaces Plume allows: {}. Only files inside these folders can be accessed.",
            root_list(roots)
        ),
    )
}

fn root_list(roots: &[PathBuf]) -> String {
    roots.iter().map(|r| display(r)).collect::<Vec<_>>().join(", ")
}

/// 去掉 `canonicalize` 在 Windows 上加的 `\\?\` 前缀，给 AI 和用户看普通路径
pub(crate) fn display(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}
