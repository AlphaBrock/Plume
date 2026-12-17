//! 路径沙箱：AI 传来的路径先规范化（解开 `..`、符号链接与目录联接），再确认落在允许的工作区里。
//!
//! 允许的根目录由调用方给出：无界面模式下是用户在 Plume 里登记过的工作区（设置里的 `workspaces`）。

use std::path::{Component, Path, PathBuf};

use super::tools::ToolError;
use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file};

/// 把已存在的目录规范化，丢掉不存在的
pub(super) fn canonical_roots<I, S>(roots: I) -> Vec<PathBuf>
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
pub(super) fn resolve_existing_markdown(arg: &str, roots: &[PathBuf]) -> Result<PathBuf, ToolError> {
    if roots.is_empty() {
        return Err(ToolError::new(
            "outside_workspace",
            "No workspace folders are registered in Plume, so no documents can be accessed. \
             Ask the user to open the folder in Plume once (Open Folder), then try again.",
        ));
    }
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
    // 隐藏目录、target、node_modules 里的文件和全局搜索一样不对外开放
    if let Ok(rel) = path.strip_prefix(root)
        && rel.components().any(|c| match c {
            Component::Normal(name) => name.to_str().is_some_and(is_ignored_entry_name),
            _ => true,
        })
    {
        return Err(ToolError::new(
            "outside_workspace",
            "Files in hidden folders, `target` or `node_modules` are not accessible",
        ));
    }
    Ok(path)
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
pub(super) fn display(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}
