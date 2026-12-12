//! 侧边栏文件树扫描：支持 `gpui-kit` 原生 `Tree` 层次节点构建与扁平扫描（供命令面板快速检索）。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use gpui_kit::component::tree::TreeItem;

const MAX_DEPTH: usize = 8;
const MAX_ENTRIES: usize = 5000;

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

pub fn is_ignored_entry_name(name: &str) -> bool {
    name.starts_with('.') || name == "target" || name == "node_modules"
}

pub fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd" | "mdx" | "txt"
            )
        })
}

/// 可跨后台线程传递（`Send`）的目录树快照节点，在主线程再转换为 `gpui-kit` `TreeItem`。
#[derive(Clone, Debug)]
pub struct TreeNode {
    pub id: String,
    pub name: String,
    pub expanded: bool,
    pub children: Vec<TreeNode>,
}

/// 后台线程安全地扫描目录树结构。
pub fn scan_tree_nodes(root: &Path) -> Vec<TreeNode> {
    let mut budget = MAX_ENTRIES;
    scan_dir_nodes(root, 0, &mut budget)
}

/// 从已扫描的 `TreeNode` 内存中平铺派生 `FileEntry` 列表（含子目录文档），
/// 避免再次访问磁盘，同时让命令面板检索能够覆盖子文件夹内的文档。
pub fn tree_nodes_to_file_entries(nodes: &[TreeNode]) -> Vec<FileEntry> {
    fn walk(nodes: &[TreeNode], out: &mut Vec<FileEntry>) {
        for node in nodes {
            let (is_dir, raw_path) = if let Some(p) = node.id.strip_prefix("dir:") {
                (true, p)
            } else if let Some(p) = node.id.strip_prefix("file:") {
                (false, p)
            } else {
                continue;
            };
            out.push(FileEntry {
                path: PathBuf::from(raw_path),
                name: node.name.clone(),
                is_dir,
            });
            if is_dir && !node.children.is_empty() {
                walk(&node.children, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, &mut out);
    out
}

/// 将 `Send` 的目录快照转换为 `gpui_kit::component::tree::TreeItem`。
pub fn tree_nodes_to_items(nodes: &[TreeNode]) -> Vec<TreeItem> {
    nodes
        .iter()
        .map(|node| {
            let item = TreeItem::new(node.id.clone(), node.name.clone());
            if node.children.is_empty() && !node.id.starts_with("dir:") {
                item
            } else {
                item.expanded(node.expanded)
                    .children(tree_nodes_to_items(&node.children))
            }
        })
        .collect()
}

fn scan_dir_nodes(dir: &Path, depth: usize, budget: &mut usize) -> Vec<TreeNode> {
    if depth > MAX_DEPTH || *budget == 0 {
        return Vec::new();
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for item in read_dir.flatten() {
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let is_dir = ft.is_dir();
        if !is_dir && !ft.is_file() {
            continue;
        }
        let file_name = item.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if is_ignored_entry_name(name) {
            continue;
        }
        let path = item.path();
        if is_dir {
            dirs.push((name.to_string(), path));
        } else if is_markdown_file(&path) {
            files.push((name.to_string(), path));
        }
    }
    dirs.sort_by_cached_key(|(name, _)| name.to_lowercase());
    files.sort_by_cached_key(|(name, _)| name.to_lowercase());

    // 先为当前层的直属文件和直属子目录预留配额，防止深层子目录耗尽配额导致当前目录文件被截断消失。
    let file_take = files.len().min(*budget);
    *budget -= file_take;
    let dir_take = dirs.len().min(*budget);
    *budget -= dir_take;

    let mut out = Vec::with_capacity(dir_take + file_take);
    for (name, path) in dirs.into_iter().take(dir_take) {
        let children = scan_dir_nodes(&path, depth + 1, budget);
        out.push(TreeNode {
            id: format!("dir:{}", path.to_string_lossy()),
            name,
            expanded: depth == 0,
            children,
        });
    }
    for (name, path) in files.into_iter().take(file_take) {
        out.push(TreeNode {
            id: format!("file:{}", path.to_string_lossy()),
            name,
            expanded: false,
            children: Vec::new(),
        });
    }
    out
}

// ---- 工作区：根目录判定与文件操作 ----

/// `path` 是否在 `root` 之内（含 `root` 本身）。Windows 上路径不分大小写，按路径段比较。
pub fn path_within(path: &Path, root: &Path) -> bool {
    let mut path_parts = path.components();
    for root_part in root.components() {
        match path_parts.next() {
            Some(part) if part.as_os_str().eq_ignore_ascii_case(root_part.as_os_str()) => {}
            _ => return false,
        }
    }
    true
}

/// 两个路径是否指同一个目录/文件（Windows 不区分大小写）。
pub fn same_path(a: &Path, b: &Path) -> bool {
    path_within(a, b) && path_within(b, a)
}

/// 打开 `file` 时侧栏文件树要不要换根目录：
/// - 若 `file` 位于某个已显式登记的工作区中，优先选择最贴近它（最深）的工作区；
/// - 否则，若 `keep_current_if_within` 为真（例如直接从当前文件树中点开子目录文件）且 `file` 已在 `current` 内，则保持 `current` 不变；
/// - 其余情况使用 `file` 自身所在的直接父目录（避免无关或宽泛的历史目录误占侧栏）。
pub fn root_for_opened_file(
    file: &Path,
    current: Option<&Path>,
    workspaces: &[String],
) -> Option<PathBuf> {
    root_for_opened_file_opts(file, current, workspaces, false)
}

pub fn root_for_opened_file_opts(
    file: &Path,
    current: Option<&Path>,
    workspaces: &[String],
    keep_current_if_within: bool,
) -> Option<PathBuf> {
    if let Some(best_ws) = workspaces
        .iter()
        .map(PathBuf::from)
        .filter(|ws| path_within(file, ws) && ws.is_dir())
        .max_by_key(|ws| ws.components().count())
    {
        return (!current.is_some_and(|cur| same_path(cur, &best_ws))).then_some(best_ws);
    }
    if keep_current_if_within && current.is_some_and(|cur| path_within(file, cur)) {
        return None;
    }
    let parent = file.parent()?.to_path_buf();
    (!current.is_some_and(|cur| same_path(cur, &parent))).then_some(parent)
}

/// 启动时的工作区：若 `folder` 在已登记工作区之内，取最贴近它的工作区。
pub fn outermost_workspace(folder: &Path, workspaces: &[String]) -> PathBuf {
    workspaces
        .iter()
        .map(PathBuf::from)
        .filter(|ws| path_within(folder, ws) && ws.is_dir())
        .max_by_key(|ws| ws.components().count())
        .unwrap_or_else(|| folder.to_path_buf())
}

/// 为主页或目录树操作的目标目录 `dir` 确定归属的工作区根目录：
/// - 若 `dir` 位于某个已登记工作区之内，取最贴近它的工作区；
/// - 否则若仍在 `current_root` 之内，保持 `current_root` 不变；
/// - 其余情况退回 `dir` 本身。
pub fn owning_workspace_for_dir(
    dir: &Path,
    current_root: Option<&Path>,
    workspaces: &[String],
) -> PathBuf {
    if let Some(best_ws) = workspaces
        .iter()
        .map(PathBuf::from)
        .filter(|ws| path_within(dir, ws) && ws.is_dir())
        .max_by_key(|ws| ws.components().count())
    {
        return best_ws;
    }
    if let Some(cur) = current_root
        && path_within(dir, cur)
    {
        return cur.to_path_buf();
    }
    dir.to_path_buf()
}

/// 把目录树里 `expanded` 列出的文件夹设为展开、其余折叠（重新扫描后沿用用户原来的展开状态）。
pub fn apply_tree_expansion(nodes: &mut [TreeNode], expanded: &HashSet<String>) {
    for node in nodes {
        if node.id.starts_with("dir:") {
            node.expanded = expanded.contains(&node.id);
            apply_tree_expansion(&mut node.children, expanded);
        }
    }
}

/// 收集目录树里当前展开的文件夹 id（含被折叠的上级挡住、看不见的那些）。
pub fn collect_tree_expansion(items: &[TreeItem], out: &mut HashSet<String>) {
    for item in items {
        if item.is_expanded() && item.id.starts_with("dir:") {
            out.insert(item.id.to_string());
        }
        collect_tree_expansion(&item.children, out);
    }
}

/// 递归折叠目录树里的所有文件夹（零磁盘 IO，内存直接生成折叠后的 `TreeItem`）。
pub fn collapse_tree_items(items: &[TreeItem]) -> Vec<TreeItem> {
    items
        .iter()
        .map(|item| {
            let base = TreeItem::new(item.id.clone(), item.label.clone());
            if item.children.is_empty() && !item.id.starts_with("dir:") {
                base
            } else {
                base.expanded(false)
                    .children(collapse_tree_items(&item.children))
            }
        })
        .collect()
}

/// 若 `path` 位于 `root` 之下，返回相对路径（统一使用 `/` 分隔符）。
pub fn relative_display_path(path: &Path, root: Option<&Path>) -> Option<String> {
    let root = root?;
    if !path_within(path, root) {
        return None;
    }
    let rel: PathBuf = path.components().skip(root.components().count()).collect();
    let text = rel.to_string_lossy().replace('\\', "/");
    (!text.is_empty()).then_some(text)
}

/// 新建、重命名时用户输入的名字为什么不能用
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    Empty,
    Invalid,
}

/// 检查文件或文件夹名：去掉首尾空白，不能含路径分隔符和 Windows 不允许的字符，不能是保留名。
pub fn validate_entry_name(raw: &str) -> Result<String, NameError> {
    let name = raw.trim().trim_end_matches('.').trim_end().to_string();
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name == "." || name == ".." || name.chars().any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c)) {
        return Err(NameError::Invalid);
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(NameError::Invalid);
    }
    Ok(name)
}

/// 新建文件用的名字：没写扩展名或不是 Markdown/文本扩展名时补 `.md`。
pub fn markdown_file_name(name: &str) -> String {
    if is_markdown_file(Path::new(name)) {
        name.to_string()
    } else {
        format!("{name}.md")
    }
}

/// 在 `dir` 里新建空的 Markdown 文件；同名已存在时报错，不覆盖。
pub fn create_markdown_file(dir: &Path, raw_name: &str) -> std::io::Result<PathBuf> {
    let name = validate_entry_name(raw_name).map_err(name_error_to_io)?;
    let path = dir.join(markdown_file_name(&name));
    fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    Ok(path)
}

/// 在 `dir` 里新建文件夹；同名已存在时报错。
pub fn create_folder(dir: &Path, raw_name: &str) -> std::io::Result<PathBuf> {
    let name = validate_entry_name(raw_name).map_err(name_error_to_io)?;
    let path = dir.join(name);
    fs::create_dir(&path)?;
    Ok(path)
}

/// 重命名文件或文件夹（同目录内）。只改大小写也行；目标已被别的条目占用时报错，不覆盖。
pub fn rename_entry(path: &Path, raw_name: &str) -> std::io::Result<PathBuf> {
    let name = validate_entry_name(raw_name).map_err(name_error_to_io)?;
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent folder"))?;
    let target = parent.join(&name);
    if target == path {
        return Ok(target);
    }
    let case_only = target
        .to_string_lossy()
        .eq_ignore_ascii_case(&path.to_string_lossy());
    if target.exists() && !case_only {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, name));
    }
    fs::rename(path, &target)?;
    Ok(target)
}

/// 将文件或文件夹移动到目标目录 `target_dir` 中（拒绝移入自身或其子目录，也不覆盖同名文件）。
pub fn move_entry(src: &Path, target_dir: &Path) -> std::io::Result<PathBuf> {
    if !target_dir.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "target directory does not exist",
        ));
    }
    if path_within(target_dir, src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cannot move a folder into itself",
        ));
    }
    let name = src.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name")
    })?;
    let target = target_dir.join(name);
    if path_within(&target, src) && path_within(src, &target) {
        return Ok(src.to_path_buf());
    }
    if target.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            name.to_string_lossy().into_owned(),
        ));
    }
    fs::rename(src, &target)?;
    Ok(target)
}

/// 在同目录创建文件副本（如 `笔记 副本.md`、`笔记 副本 2.md`），绝不覆盖已有文件。
pub fn duplicate_file(src: &Path, copy_suffix: &str) -> std::io::Result<PathBuf> {
    if !src.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "source file does not exist",
        ));
    }
    let parent = src
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent folder"))?;
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name"))?;
    let ext = src.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty());
    let suffix = match copy_suffix.trim() {
        "" => "copy",
        s => s,
    };
    for n in 1u32..=999 {
        let name = match (n, ext) {
            (1, Some(e)) => format!("{stem} {suffix}.{e}"),
            (1, None) => format!("{stem} {suffix}"),
            (_, Some(e)) => format!("{stem} {suffix} {n}.{e}"),
            (_, None) => format!("{stem} {suffix} {n}"),
        };
        let target = parent.join(name);
        if !target.exists() {
            fs::copy(src, &target)?;
            return Ok(target);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many duplicate copies",
    ))
}

/// `path` 在被改名/移走的 `old` 之内时，换成 `new` 下对应的位置；不相关返回 `None`。
pub fn remap_moved_path(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    if !path_within(path, old) {
        return None;
    }
    let rest: PathBuf = path.components().skip(old.components().count()).collect();
    Some(if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) })
}

fn name_error_to_io(err: NameError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{err:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "md-sidebar-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn opening_a_file_inside_the_workspace_keeps_the_root() {
        let dir = temp_dir("root");
        let sub = dir.join("日志易");
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("splog.txt");
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
        // 在已登记工作区内：保持该工作区根目录不动（大小写不同也算同一个目录）
        let ws_outer = vec![dir.to_string_lossy().into_owned()];
        assert_eq!(root_for_opened_file(&file, Some(&dir), &ws_outer), None);
        assert_eq!(root_for_opened_file(&file, Some(&upper), &ws_outer), None);
        // 同时登记了外层和子目录工作区时，优先取最贴近该文件的子工作区
        let other = temp_dir("other");
        let ws_both = vec![sub.to_string_lossy().into_owned(), dir.to_string_lossy().into_owned()];
        assert_eq!(root_for_opened_file(&file, Some(&other), &ws_both), Some(sub.clone()));
        assert_eq!(outermost_workspace(&sub, &ws_both), sub);
        assert_eq!(outermost_workspace(&other, &ws_both), other);
        assert_eq!(root_for_opened_file(&file, Some(&other), &ws_outer), Some(dir.clone()));
        // 主页右键操作目录归属工作区判定：优先匹配已登记工作区，其次沿用当前工作区
        let other_sub = other.join("nested");
        fs::create_dir_all(&other_sub).unwrap();
        let ws_two = vec![
            dir.to_string_lossy().into_owned(),
            other.to_string_lossy().into_owned(),
        ];
        assert_eq!(owning_workspace_for_dir(&other, Some(&dir), &ws_two), other);
        assert_eq!(owning_workspace_for_dir(&other_sub, Some(&dir), &ws_two), other);
        assert_eq!(owning_workspace_for_dir(&sub, Some(&other), &ws_two), dir);
        assert_eq!(owning_workspace_for_dir(&sub, Some(&dir), &[]), dir);
        assert_eq!(owning_workspace_for_dir(&other_sub, Some(&dir), &[]), other_sub);
        // 未登记工作区时：从侧栏内部打开保持当前目录，从外部/首页卡片打开切换到文件直接父目录
        assert_eq!(root_for_opened_file_opts(&file, Some(&dir), &[], true), None);
        assert_eq!(root_for_opened_file(&file, Some(&dir), &[]), Some(sub.clone()));
        assert_eq!(root_for_opened_file(&file, Some(&sub), &[]), None);
        // 都不包含：用文件所在文件夹
        let loose = other.join("a.md");
        assert_eq!(root_for_opened_file(&loose, Some(&dir), &ws_outer), Some(other.clone()));
        // 前缀相同但不是子目录不算
        assert!(!path_within(Path::new(r"C:\docs-old\a.md"), Path::new(r"C:\docs")));
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn rescanned_tree_keeps_expansion() {
        let node = |id: &str, children: Vec<TreeNode>| TreeNode {
            id: id.to_string(),
            name: id.to_string(),
            expanded: false,
            children,
        };
        let mut nodes = vec![
            node("dir:a", vec![node("dir:a/b", vec![node("file:a/b/x.md", vec![])])]),
            node("dir:c", vec![]),
        ];
        nodes[1].expanded = true;
        let expanded: HashSet<String> = ["dir:a".to_string(), "dir:a/b".to_string()].into();
        apply_tree_expansion(&mut nodes, &expanded);
        assert!(nodes[0].expanded && nodes[0].children[0].expanded);
        assert!(!nodes[1].expanded, "folders the user collapsed stay collapsed");

        let items = tree_nodes_to_items(&nodes);
        let mut seen = HashSet::new();
        collect_tree_expansion(&items, &mut seen);
        assert_eq!(seen, expanded);
    }

    #[test]
    fn workspace_entry_operations() {
        let dir = temp_dir("ops");
        assert_eq!(validate_entry_name("  "), Err(NameError::Empty));
        assert_eq!(validate_entry_name("a/b"), Err(NameError::Invalid));
        assert_eq!(validate_entry_name("con"), Err(NameError::Invalid));
        assert_eq!(validate_entry_name("COM1.md"), Err(NameError::Invalid));
        assert_eq!(validate_entry_name(" 笔记. "), Ok("笔记".to_string()));
        assert_eq!(markdown_file_name("笔记"), "笔记.md");
        assert_eq!(markdown_file_name("log.txt"), "log.txt");
        assert_eq!(markdown_file_name("v1.2"), "v1.2.md");

        let f = create_markdown_file(&dir, "笔记").unwrap();
        assert_eq!(f, dir.join("笔记.md"));
        fs::write(&f, "keep").unwrap();
        assert!(create_markdown_file(&dir, "笔记.md").is_err(), "never overwrites");
        assert_eq!(fs::read_to_string(&f).unwrap(), "keep");

        let sub = create_folder(&dir, "资料").unwrap();
        assert!(sub.is_dir());
        assert!(create_folder(&dir, "资料").is_err());

        let renamed = rename_entry(&f, "日报.md").unwrap();
        assert!(renamed.is_file() && !f.exists());
        let g = create_markdown_file(&dir, "其他").unwrap();
        assert!(rename_entry(&g, "日报.md").is_err(), "rename never overwrites");
        let cased = rename_entry(&renamed, "日报.MD").unwrap();
        assert!(cased.is_file());

        let inner = sub.join("x.md");
        fs::write(&inner, "").unwrap();
        let moved = rename_entry(&sub, "归档").unwrap();
        assert_eq!(remap_moved_path(&inner, &sub, &moved), Some(moved.join("x.md")));
        assert_eq!(remap_moved_path(&sub, &sub, &moved), Some(moved.clone()));
        assert_eq!(remap_moved_path(&g, &sub, &moved), None);

        // 拖拽移动：跨目录移动、禁止移入自身/子目录、禁止覆盖同名目标、同目录无操作
        let dest_dir = create_folder(&dir, "目标").unwrap();
        let nested_in_dest = create_folder(&dest_dir, "子层").unwrap();
        assert!(move_entry(&dest_dir, &dest_dir).is_err());
        assert!(move_entry(&dest_dir, &nested_in_dest).is_err());
        let moved_file = move_entry(&g, &dest_dir).unwrap();
        assert_eq!(moved_file, dest_dir.join("其他.md"));
        assert!(moved_file.is_file() && !g.exists());
        // 移到当前所在目录应保持不变
        assert_eq!(move_entry(&moved_file, &dest_dir).unwrap(), moved_file);
        // 目标已有同名文件时拒绝覆盖
        let dup = create_markdown_file(&dir, "其他").unwrap();
        assert_eq!(
            move_entry(&dup, &dest_dir).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );

        // 相对路径格式化（统一 `/`）
        assert_eq!(
            relative_display_path(&moved_file, Some(&dir)).as_deref(),
            Some("目标/其他.md")
        );
        assert_eq!(relative_display_path(&dir, Some(&dir)), None);

        // 创建副本：自动编号、不覆盖、支持无扩展名文件且保留原文件内容
        let copy1 = duplicate_file(&cased, "副本").unwrap();
        assert_eq!(copy1, dir.join("日报 副本.MD"));
        assert_eq!(fs::read_to_string(&copy1).unwrap(), "keep");
        let copy2 = duplicate_file(&cased, "副本").unwrap();
        assert_eq!(copy2, dir.join("日报 副本 2.MD"));
        assert_eq!(fs::read_to_string(&copy2).unwrap(), "keep");
        let no_ext = dir.join("README");
        fs::write(&no_ext, "plain").unwrap();
        let no_ext_copy = duplicate_file(&no_ext, "副本").unwrap();
        assert_eq!(no_ext_copy, dir.join("README 副本"));
        assert_eq!(fs::read_to_string(&no_ext_copy).unwrap(), "plain");

        // 一键折叠全部目录
        let expanded_tree = vec![
            TreeItem::new("dir:a", "a")
                .expanded(true)
                .children(vec![
                    TreeItem::new("dir:a/b", "b")
                        .expanded(true)
                        .children(vec![TreeItem::new("file:a/b/c.md", "c.md")]),
                ]),
        ];
        let collapsed = collapse_tree_items(&expanded_tree);
        assert!(!collapsed[0].is_expanded());
        assert!(!collapsed[0].children[0].is_expanded());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scan_tree_nodes_preserves_root_files_under_heavy_subdirs() {
        let dir = temp_dir("heavy");
        let sub = dir.join("aaa-many");
        fs::create_dir_all(&sub).unwrap();
        for i in 0..400 {
            fs::write(sub.join(format!("f-{i:04}.md")), "# a").unwrap();
        }
        let root_file = dir.join("zzz-root.md");
        fs::write(&root_file, "# root").unwrap();

        let mut budget = 100usize;
        let nodes = scan_dir_nodes(&dir, 0, &mut budget);
        let entries = tree_nodes_to_file_entries(&nodes);
        assert!(
            entries.iter().any(|e| e.name == "zzz-root.md"),
            "root-level file must never be starved by deep subdirectories"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
