//! 主页数据模型与后台快速摘要扫描（文档卡片 + 列表视图）：
//! - 在后台线程读取文档前 3 KB 生成标题与正文摘要，绝不阻塞 UI 线程
//! - 支持按文件夹浏览（含子文件夹进入与面包屑回退）和“最近打开”视图切换
//! - 支持宫格卡片 / 列表视图、按修改时间 / 名称排序与实时关键字筛选

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file, same_path};

const MAX_SNIPPET_BYTES: usize = 3072;
const MAX_SNIPPET_LINES: usize = 6;
const MAX_HOME_ITEMS: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HomeSort {
    #[default]
    Modified,
    Name,
}

#[derive(Clone, Debug)]
pub struct HomeFolderItem {
    pub path: PathBuf,
    pub name: String,
    pub doc_count: usize,
}

#[derive(Clone, Debug)]
pub struct HomeDocItem {
    pub path: PathBuf,
    pub file_name: String,
    pub title: String,
    pub preview_lines: Vec<String>,
    pub has_code: bool,
    pub has_table: bool,
    pub has_image: bool,
    pub parent_label: String,
    pub modified_secs: u64,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct HomeSnapshot {
    /// 工作区根目录的直接子文件夹（供主页左侧导航栏稳定展示，切进子目录时不会丢失）
    pub root_folders: Vec<HomeFolderItem>,
    /// 当前浏览目录的直接子文件夹（供主页右侧文件夹卡片区展示）
    pub folders: Vec<HomeFolderItem>,
    pub docs: Vec<HomeDocItem>,
    pub recent_docs: Vec<HomeDocItem>,
}

fn modified_unix_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn count_markdown_in_dir(dir: &Path, depth: usize) -> usize {
    if depth > 2 {
        return 0;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0usize;
    for entry in rd.flatten().take(120) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if is_ignored_entry_name(name) {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            total += count_markdown_in_dir(&path, depth + 1);
        } else if ft.is_file() && is_markdown_file(&path) {
            total += 1;
        }
    }
    total
}

/// 解码文件开头的一段。不是 UTF-8 就按 GBK 解（和打开文档时认的编码一样）；末尾的字可能只读到一半
fn decode_snippet(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        // `error_len` 为空说明只是最后一个字被截断了
        Err(e) if e.error_len().is_some() => encoding_rs::GB18030.decode_without_bom_handling(bytes).0,
        _ => String::from_utf8_lossy(bytes),
    }
}

/// 读取文件前 3 KB 提取文档标题、多行纯文本摘要及内容特征标签。
pub fn inspect_doc(path: &Path) -> Option<HomeDocItem> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let stem = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or(&file_name)
        .to_string();
    let parent_label = path
        .parent()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()))
        .unwrap_or("")
        .to_string();

    let mut raw_buf = Vec::with_capacity(MAX_SNIPPET_BYTES);
    if let Ok(file) = fs::File::open(path) {
        let _ = file.take(MAX_SNIPPET_BYTES as u64).read_to_end(&mut raw_buf);
    }
    let text = decode_snippet(&raw_buf);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

    let (title, preview_lines, has_code, has_table, has_image) = extract_summary(text, &stem);

    Some(HomeDocItem {
        path: path.to_path_buf(),
        file_name,
        title,
        preview_lines,
        has_code,
        has_table,
        has_image,
        parent_label,
        modified_secs: modified_unix_secs(&meta),
        size_bytes: meta.len(),
    })
}

fn strip_inline_syntax(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if matches!(c, '*' | '_' | '`' | '~') {
            i += 1;
            continue;
        }
        // 简化 [label](url) 为 label
        if c == '['
            && let Some(close_b) = chars[i + 1..].iter().position(|&ch| ch == ']')
        {
            let end_b = i + 1 + close_b;
            if chars.get(end_b + 1) == Some(&'(')
                && let Some(close_p) = chars[end_b + 2..].iter().position(|&ch| ch == ')')
            {
                for &ch in &chars[i + 1..end_b] {
                    out.push(ch);
                }
                i = end_b + 2 + close_p + 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out.trim().to_string()
}

fn extract_summary(text: &str, fallback_title: &str) -> (String, Vec<String>, bool, bool, bool) {
    let mut title: Option<String> = None;
    let mut preview = Vec::new();
    let mut has_code = false;
    let mut has_table = false;
    let mut has_image = false;

    let mut lines = text.lines().peekable();
    // 跳过 YAML Frontmatter
    if lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for line in lines.by_ref() {
            let trimmed = line.trim();
            if trimmed == "---" || trimmed == "..." {
                break;
            }
            if title.is_none()
                && let Some(val) = trimmed.strip_prefix("title:")
            {
                let clean = val.trim().trim_matches(|c| c == '"' || c == '\'');
                if !clean.is_empty() {
                    title = Some(clean.to_string());
                }
            }
        }
    }

    let mut in_fence = false;
    for raw in lines {
        let t = raw.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            has_code = true;
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if t.is_empty() || t == "---" || t == "***" || t == "___" {
            continue;
        }
        if t.contains("![") || t.to_ascii_lowercase().contains("<img ") {
            has_image = true;
        }
        if t.starts_with('|') && t.ends_with('|') {
            has_table = true;
            if t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
                continue;
            }
        }
        if let Some(rest) = t.strip_prefix("# ") {
            let clean = strip_inline_syntax(rest);
            if title.is_none() && !clean.is_empty() {
                title = Some(clean);
                continue;
            }
        }
        if preview.len() < MAX_SNIPPET_LINES {
            let cleaned_prefix = t
                .trim_start_matches('#')
                .trim_start_matches('>')
                .trim_start_matches("- [ ] ")
                .trim_start_matches("- [x] ")
                .trim_start_matches("- [X] ")
                .trim_start_matches("- ")
                .trim_start_matches("* ")
                .trim();
            if cleaned_prefix.starts_with("[!") && cleaned_prefix.ends_with(']') {
                continue;
            }
            let plain = strip_inline_syntax(cleaned_prefix);
            if !plain.is_empty() && !plain.starts_with("![") && !plain.starts_with("<img") {
                let truncated: String = plain.chars().take(120).collect();
                preview.push(truncated);
            }
        }
    }

    (
        title.unwrap_or_else(|| fallback_title.to_string()),
        preview,
        has_code,
        has_table,
        has_image,
    )
}

fn scan_subfolders(dir: &Path) -> Vec<HomeFolderItem> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut raw_dirs = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().map(str::to_string) else {
            continue;
        };
        if is_ignored_entry_name(&name) {
            continue;
        }
        raw_dirs.push((name, entry.path()));
    }
    raw_dirs.sort_by_cached_key(|(name, _)| name.to_lowercase());
    raw_dirs
        .into_iter()
        .map(|(name, path)| {
            let doc_count = count_markdown_in_dir(&path, 0);
            HomeFolderItem {
                path,
                name,
                doc_count,
            }
        })
        .collect()
}

fn scan_browse_dir(dir: &Path) -> (Vec<HomeFolderItem>, Vec<HomeDocItem>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut raw_dirs = Vec::new();
    let mut md_paths = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str().map(str::to_string) else {
            continue;
        };
        if is_ignored_entry_name(&name) {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            raw_dirs.push((name, path));
        } else if ft.is_file() && is_markdown_file(&path) {
            md_paths.push(path);
        }
    }

    raw_dirs.sort_by_cached_key(|(name, _)| name.to_lowercase());
    let folders: Vec<HomeFolderItem> = raw_dirs
        .into_iter()
        .map(|(name, path)| {
            let doc_count = count_markdown_in_dir(&path, 0);
            HomeFolderItem {
                path,
                name,
                doc_count,
            }
        })
        .collect();

    // 文档超过上限时按修改时间保留最新的 MAX_HOME_ITEMS 篇，避免刚新建的中文/靠后文件被截断
    if md_paths.len() > MAX_HOME_ITEMS {
        let mut stamped: Vec<(u64, PathBuf)> = md_paths
            .into_iter()
            .map(|p| {
                let secs = fs::metadata(&p)
                    .map(|m| modified_unix_secs(&m))
                    .unwrap_or(0);
                (secs, p)
            })
            .collect();
        stamped.sort_by_key(|a| std::cmp::Reverse(a.0));
        stamped.truncate(MAX_HOME_ITEMS);
        md_paths = stamped.into_iter().map(|(_, p)| p).collect();
    }

    let docs: Vec<HomeDocItem> = md_paths
        .iter()
        .filter_map(|path| inspect_doc(path))
        .collect();
    (folders, docs)
}

/// 在后台线程扫描当前主页目录（含空子目录与文档）、工作区根子目录及最近打开列表。
pub fn scan_home_with_root(
    browse_dir: Option<&Path>,
    root_dir: Option<&Path>,
    recent_paths: &[String],
) -> HomeSnapshot {
    let (folders, docs) = browse_dir.map(scan_browse_dir).unwrap_or_default();
    let root_folders = match root_dir {
        Some(root) => {
            if browse_dir.is_some_and(|b| same_path(b, root)) {
                folders.clone()
            } else {
                scan_subfolders(root)
            }
        }
        None => folders.clone(),
    };

    let mut recent_docs = Vec::new();
    for raw in recent_paths {
        let p = PathBuf::from(raw);
        if p.is_file()
            && let Some(doc) = inspect_doc(&p)
        {
            recent_docs.push(doc);
        }
    }

    HomeSnapshot {
        root_folders,
        folders,
        docs,
        recent_docs,
    }
}

/// 测试与基准辅助：以同一目录同时作为浏览目录与工作区根目录扫描主页快照。
#[cfg(test)]
pub fn scan_home(dir: Option<&Path>, recent_paths: &[String]) -> HomeSnapshot {
    scan_home_with_root(dir, dir, recent_paths)
}

/// 格式化相对修改时间（如 `刚刚`、`12 分钟前`、`3 小时前`、`5 天前`）。
pub fn format_relative_time(modified_secs: u64, chinese: bool) -> String {
    if modified_secs == 0 {
        return "—".into();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(modified_secs);
    let diff = now.saturating_sub(modified_secs);
    if diff < 60 {
        if chinese { "刚刚".into() } else { "Just now".into() }
    } else if diff < 3600 {
        let m = diff / 60;
        if chinese { format!("{m} 分钟前") } else { format!("{m}m ago") }
    } else if diff < 86_400 {
        let h = diff / 3600;
        if chinese { format!("{h} 小时前") } else { format!("{h}h ago") }
    } else {
        let d = diff / 86_400;
        if chinese { format!("{d} 天前") } else { format!("{d}d ago") }
    }
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "plume-home-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn snippets_of_gbk_documents_are_readable() {
        let (gbk, _, _) = encoding_rs::GBK.encode("# 会议纪要\n\n今天讨论");
        assert_eq!(decode_snippet(&gbk), "# 会议纪要\n\n今天讨论");
        // UTF-8 文档末尾的字被截断，不能因此当成 GBK
        let cut = &"# 会议纪要".as_bytes()[..13];
        assert!(decode_snippet(cut).starts_with("# 会议纪"));
    }

    #[test]
    fn extract_summary_reads_h1_frontmatter_and_features() {
        let md = "---\ntitle: \"架构笔记\"\n---\n\n# 忽略这个次级\n\n这是 **正文** 和 [链接](https://example.com)。\n\n```rust\nfn a() {}\n```\n\n| A | B |\n| - | - |\n| 1 | 2 |\n";
        let (title, preview, has_code, has_table, has_image) = extract_summary(md, "fallback");
        assert_eq!(title, "架构笔记");
        assert!(has_code);
        assert!(has_table);
        assert!(!has_image);
        assert!(preview.iter().any(|l| l.contains("这是 正文 和 链接")));
    }

    #[test]
    fn scan_home_includes_empty_folders_and_does_not_truncate_behind_non_md_files() {
        let dir = temp_home_dir("empty-folder");
        // 420 个非 Markdown 噪声文件排在 ASCII 前面，模拟含大量附件的工作区
        for i in 0..420 {
            fs::write(dir.join(format!("a-{i:04}.png")), b"").unwrap();
        }
        fs::create_dir(dir.join(".hidden")).unwrap();
        fs::create_dir(dir.join("node_modules")).unwrap();
        let with_doc = dir.join("alpha");
        fs::create_dir(&with_doc).unwrap();
        fs::write(with_doc.join("doc.md"), "# Hello").unwrap();
        let empty = dir.join("新建文件夹");
        fs::create_dir(&empty).unwrap();
        let new_doc = dir.join("新建文档.md");
        fs::write(&new_doc, "# 新建文档").unwrap();

        let snap = scan_home(Some(&dir), &[]);
        let folder_names: Vec<&str> = snap.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(folder_names, vec!["alpha", "新建文件夹"]);
        assert_eq!(snap.folders[0].doc_count, 1);
        assert_eq!(snap.folders[1].doc_count, 0);
        assert_eq!(snap.root_folders.len(), 2);
        assert!(snap.docs.iter().any(|d| d.file_name == "新建文档.md"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_home_with_root_keeps_root_folders_when_browsing_subfolder() {
        let root = temp_home_dir("root-and-sub");
        let sub1 = root.join("sub1");
        let sub2 = root.join("sub2");
        let nested = sub1.join("nested_empty");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&sub2).unwrap();
        fs::write(sub1.join("note.md"), "# Note").unwrap();

        let snap = scan_home_with_root(Some(&sub1), Some(&root), &[]);
        let root_names: Vec<&str> = snap.root_folders.iter().map(|f| f.name.as_str()).collect();
        let browse_names: Vec<&str> = snap.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(root_names, vec!["sub1", "sub2"]);
        assert_eq!(snap.root_folders[0].doc_count, 1);
        assert_eq!(snap.root_folders[1].doc_count, 0);
        assert_eq!(browse_names, vec!["nested_empty"]);
        assert_eq!(snap.folders[0].doc_count, 0);
        assert_eq!(snap.docs.len(), 1);
        assert_eq!(snap.docs[0].file_name, "note.md");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_home_keeps_newest_docs_when_exceeding_cap() {
        let dir = temp_home_dir("cap-newest");
        for i in 0..205 {
            fs::write(dir.join(format!("a-{i:03}.md")), "# old").unwrap();
        }
        // 确保新建文档的修改时间严格晚于前 205 篇旧文档（部分文件系统 mtime 粒度较粗，用显式等待太慢，改用 FileTimes）
        let older = SystemTime::now() - std::time::Duration::from_secs(120);
        for i in 0..205 {
            if let Ok(f) = fs::OpenOptions::new()
                .write(true)
                .open(dir.join(format!("a-{i:03}.md")))
            {
                let _ = f.set_modified(older);
            }
        }
        fs::write(dir.join("新建笔记.md"), "# new").unwrap();

        let snap = scan_home(Some(&dir), &[]);
        assert_eq!(snap.docs.len(), MAX_HOME_ITEMS);
        assert!(
            snap.docs.iter().any(|d| d.file_name == "新建笔记.md"),
            "newly created file must not be truncated by MAX_HOME_ITEMS"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
