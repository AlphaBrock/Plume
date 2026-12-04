//! 主页数据模型与后台快速摘要扫描（文档卡片 + 列表视图）：
//! - 在后台线程读取文档前 3 KB 生成标题与正文摘要，绝不阻塞 UI 线程
//! - 支持按文件夹浏览（含子文件夹进入与面包屑回退）和“最近打开”视图切换
//! - 支持宫格卡片 / 列表视图、按修改时间 / 名称排序与实时关键字筛选

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file};

const MAX_SNIPPET_BYTES: usize = 3072;
const MAX_SNIPPET_LINES: usize = 6;
const MAX_HOME_ITEMS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HomeSort {
    Modified,
    Name,
}

impl Default for HomeSort {
    fn default() -> Self {
        Self::Modified
    }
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
    let text = String::from_utf8_lossy(&raw_buf);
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
        if c == '[' {
            if let Some(close_b) = chars[i + 1..].iter().position(|&ch| ch == ']') {
                let end_b = i + 1 + close_b;
                if chars.get(end_b + 1) == Some(&'(') {
                    if let Some(close_p) = chars[end_b + 2..].iter().position(|&ch| ch == ')') {
                        for &ch in &chars[i + 1..end_b] {
                            out.push(ch);
                        }
                        i = end_b + 2 + close_p + 1;
                        continue;
                    }
                }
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
            if title.is_none() {
                if let Some(val) = trimmed.strip_prefix("title:") {
                    let clean = val.trim().trim_matches(|c| c == '"' || c == '\'');
                    if !clean.is_empty() {
                        title = Some(clean.to_string());
                    }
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

/// 在后台线程扫描当前主页目录（含直接子目录与文档）以及最近打开列表。
pub fn scan_home(dir: Option<&Path>, recent_paths: &[String]) -> HomeSnapshot {
    let mut folders = Vec::new();
    let mut docs = Vec::new();

    if let Some(folder) = dir {
        if let Ok(rd) = fs::read_dir(folder) {
            for entry in rd.flatten().take(MAX_HOME_ITEMS * 2) {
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
                    let doc_count = count_markdown_in_dir(&path, 0);
                    if doc_count > 0 {
                        folders.push(HomeFolderItem {
                            path,
                            name,
                            doc_count,
                        });
                    }
                } else if ft.is_file() && is_markdown_file(&path) && docs.len() < MAX_HOME_ITEMS {
                    if let Some(doc) = inspect_doc(&path) {
                        docs.push(doc);
                    }
                }
            }
        }
    }

    let mut recent_docs = Vec::new();
    for raw in recent_paths {
        let p = PathBuf::from(raw);
        if p.is_file() {
            if let Some(doc) = inspect_doc(&p) {
                recent_docs.push(doc);
            }
        }
    }

    HomeSnapshot {
        folders,
        docs,
        recent_docs,
    }
}

/// 格式化相对修改时间（如 `刚刚`、`12 分钟前`、`3 小时前`、`5 天前`）。
pub fn format_relative_time(modified_secs: u64, chinese: bool) -> String {
    if modified_secs == 0 {
        return if chinese { "—".into() } else { "—".into() };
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
}
