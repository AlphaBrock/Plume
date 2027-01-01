//! 主页数据模型与后台快速摘要扫描（文档卡片 + 列表视图）：
//! - 在后台线程读取文档前 3 KB 生成标题与正文摘要，绝不阻塞 UI 线程
//! - 支持按文件夹浏览（含子文件夹进入与面包屑回退）和“最近打开”视图切换
//! - 支持宫格卡片 / 列表视图、按修改时间 / 名称排序与实时关键字筛选

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file, path_within, same_path};

const MAX_SNIPPET_BYTES: usize = 3072;
const MAX_SNIPPET_LINES: usize = 6;
const MAX_HOME_ITEMS: usize = 200;
/// 统计一个文件夹里的文档数时最多往下几层、最多看多少个目录项（和侧栏目录树的上限一致）
const MAX_COUNT_DEPTH: usize = 8;
const MAX_COUNT_ENTRIES: usize = 5000;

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
    /// 含子文件夹里的
    pub doc_count: usize,
    /// 离工作区根目录几层，根目录的直接子文件夹是 0
    pub depth: usize,
    pub has_children: bool,
}

#[derive(Clone, Debug)]
pub struct HomeDocItem {
    pub path: PathBuf,
    pub file_name: String,
    pub title: String,
    pub preview_lines: Vec<PreviewLine>,
    pub has_code: bool,
    pub has_table: bool,
    pub has_image: bool,
    pub parent_label: String,
    pub modified_secs: u64,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct HomeSnapshot {
    /// 这份快照扫的是哪个目录
    pub dir: Option<PathBuf>,
    /// 工作区里的全部文件夹，父在前、子紧随其后（左栏的文件夹树）
    pub tree: Vec<HomeFolderItem>,
    /// `dir` 的直接子文件夹
    pub folders: Vec<HomeFolderItem>,
    /// `docs` 里也有子文件夹中的文档
    pub subfolders: bool,
    /// 当前浏览目录包含的文档，超过 `MAX_HOME_ITEMS` 篇时只有最近修改的那些
    pub docs: Vec<HomeDocItem>,
    /// 当前浏览目录包含的文档总数（不受 `docs` 的上限影响）
    pub dir_doc_total: usize,
    /// 整个工作区的文档总数（含子文件夹）
    pub workspace_doc_total: usize,
    /// 按打开时间从新到旧
    pub recent_docs: Vec<HomeDocItem>,
    /// 置顶的文档，先置顶的在前
    pub pinned_docs: Vec<HomeDocItem>,
}

impl HomeSnapshot {
    /// “最近”页一共列出多少篇：最近打开的，加上不在其中的置顶文档
    pub fn recent_page_total(&self) -> usize {
        let only_pinned = |d: &&HomeDocItem| !self.recent_docs.iter().any(|r| same_path(&r.path, &d.path));
        self.recent_docs.len() + self.pinned_docs.iter().filter(only_pinned).count()
    }
}

fn modified_unix_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 目录里的一层：子文件夹（按名字排好）和直接包含的 Markdown 文档
#[derive(Default)]
struct DirEntries {
    dirs: Vec<(String, PathBuf)>,
    docs: Vec<PathBuf>,
}

fn read_entries(dir: &Path, budget: &mut usize) -> DirEntries {
    let mut out = DirEntries::default();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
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
            out.dirs.push((name.to_string(), path));
        } else if ft.is_file() && is_markdown_file(&path) {
            out.docs.push(path);
        }
    }
    out.dirs.sort_by_cached_key(|(name, _)| name.to_lowercase());
    out
}

/// 把 `dirs` 和它们下面的文件夹依次放进 `tree`，每个文件夹里的文档交给 `found`，返回一共有多少文档
fn walk_folders(
    dirs: Vec<(String, PathBuf)>,
    depth: usize,
    budget: &mut usize,
    tree: &mut Vec<HomeFolderItem>,
    found: &mut dyn FnMut(Vec<PathBuf>),
) -> usize {
    let mut total = 0;
    for (name, path) in dirs {
        // 根目录下每个文件夹各有一份额度，前面的大文件夹不会让后面的都数成 0
        let mut own = MAX_COUNT_ENTRIES;
        let budget = if depth == 0 { &mut own } else { &mut *budget };
        let ix = tree.len();
        tree.push(HomeFolderItem { path, name, doc_count: 0, depth, has_children: false });
        if depth >= MAX_COUNT_DEPTH {
            continue;
        }
        let entries = read_entries(&tree[ix].path, budget);
        let own_docs = entries.docs.len();
        found(entries.docs);
        let count = own_docs + walk_folders(entries.dirs, depth + 1, budget, tree, found);
        tree[ix].has_children = tree.len() > ix + 1;
        tree[ix].doc_count = count;
        total += count;
    }
    total
}

/// `root` 下的全部文件夹（见 `HomeSnapshot::tree`）和文档总数
fn scan_tree(root: &Path) -> (Vec<HomeFolderItem>, usize) {
    let entries = read_entries(root, &mut { usize::MAX });
    let mut tree = Vec::new();
    let total = entries.docs.len() + walk_folders(entries.dirs, 0, &mut 0, &mut tree, &mut |_| {});
    (tree, total)
}

/// 解码文件开头的一段。不是 UTF-8 就按 GBK 解（和打开文档时认的编码一样）；末尾的字可能只读到一半
fn decode_snippet(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        // `error_len` 为空说明只是最后一个字被截断了
        Err(e) if e.error_len().is_some() => encoding_rs::GB18030.decode_without_bom_handling(bytes).0,
        _ => String::from_utf8_lossy(bytes),
    }
}

/// 文档所在位置的显示名：在某个已登记工作区里时是「工作区 / 子文件夹」，否则只有所在文件夹名。
/// “最近打开”跨工作区，只写文件夹名分不清是哪一个
pub fn location_label(doc: &HomeDocItem, workspaces: &[String]) -> String {
    let owner = workspaces
        .iter()
        .map(Path::new)
        .filter(|ws| path_within(&doc.path, ws))
        .max_by_key(|ws| ws.components().count());
    let (Some(ws), Some(parent)) = (owner, doc.path.parent()) else {
        return doc.parent_label.clone();
    };
    let ws_name = ws.file_name().unwrap_or(ws.as_os_str()).to_string_lossy().into_owned();
    std::iter::once(ws_name)
        .chain(
            parent
                .components()
                .skip(ws.components().count())
                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>()
        .join(" / ")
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
    // 内容还在同步盘云端的不读，免得打开主页就触发下载；只显示文件名
    if !crate::sync::placeholder::is_online_only(&meta)
        && let Ok(file) = fs::File::open(path)
    {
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

/// 摘要里的一行
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewLine {
    pub text: String,
    /// 任务项：是否完成；不是任务项时为 `None`
    pub task: Option<bool>,
}

/// 任务项：是否完成，和后面的文字。`- [ ] 甲`、`* [x] 乙`、`1. [X] 丙` 都算
fn task_item(line: &str) -> Option<(bool, &str)> {
    let rest = match line.strip_prefix(['-', '*', '+']) {
        Some(rest) => rest,
        None => line.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix(['.', ')'])?,
    };
    let rest = rest.strip_prefix(' ')?.trim_start();
    let (done, text) = match rest.strip_prefix("[ ]") {
        Some(text) => (false, text),
        None => (true, rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]"))?),
    };
    (text.is_empty() || text.starts_with(' ')).then(|| (done, text.trim()))
}

/// 表格的一行写成「甲 · 乙」，不把竖线原样放进摘要
fn table_row_text(row: &str) -> String {
    let row = row.replace("\\|", "\u{0}");
    row.split('|')
        .map(|cell| strip_inline_syntax(cell).replace('\u{0}', "|"))
        .filter(|cell| !cell.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn extract_summary(text: &str, fallback_title: &str) -> (String, Vec<PreviewLine>, bool, bool, bool) {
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
        if t.starts_with('|') {
            has_table |= t.ends_with('|');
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
            let body = t.trim_start_matches('#').trim_start_matches('>').trim_start();
            let (task, cleaned_prefix) = match task_item(body) {
                Some((done, text)) => (Some(done), text),
                None => (None, body.trim_start_matches("- ").trim_start_matches("* ").trim()),
            };
            if cleaned_prefix.starts_with("[!") && cleaned_prefix.ends_with(']') {
                continue;
            }
            // 读到 3 KB 处截断的那一行可能没有结尾的竖线，只看开头
            let plain = if t.starts_with('|') {
                table_row_text(t)
            } else {
                strip_inline_syntax(cleaned_prefix)
            };
            if !plain.is_empty() && !plain.starts_with("![") && !plain.starts_with("<img") {
                preview.push(PreviewLine { text: plain.chars().take(120).collect(), task });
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

/// 读出这些文档的摘要（有上限），并返回文档总数
fn scan_docs(mut paths: Vec<PathBuf>) -> (Vec<HomeDocItem>, usize) {
    let total = paths.len();
    // 文档超过上限时按修改时间保留最新的 MAX_HOME_ITEMS 篇，避免刚新建的中文/靠后文件被截断
    if total > MAX_HOME_ITEMS {
        let mut stamped: Vec<(u64, PathBuf)> = paths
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
        paths = stamped.into_iter().map(|(_, p)| p).collect();
    }
    (paths.iter().filter_map(|path| inspect_doc(path)).collect(), total)
}

fn inspect_all(paths: &[String]) -> Vec<HomeDocItem> {
    paths.iter().filter_map(|raw| inspect_doc(Path::new(raw))).collect()
}

/// 在后台线程扫描主页要显示的内容：当前目录、整个工作区的文件夹树、最近打开的和置顶的文档。
/// `subfolders` 为真时把子文件夹里的文档也列进来
pub fn scan_home_with_root(
    browse_dir: Option<&Path>,
    root_dir: Option<&Path>,
    subfolders: bool,
    recent_paths: &[String],
    pinned_paths: &[String],
) -> HomeSnapshot {
    let (tree, workspace_doc_total) = root_dir.map(scan_tree).unwrap_or_default();
    let mut entries = browse_dir
        .map(|dir| read_entries(dir, &mut { usize::MAX }))
        .unwrap_or_default();
    if subfolders {
        let docs = &mut entries.docs;
        walk_folders(entries.dirs.clone(), 0, &mut 0, &mut Vec::new(), &mut |more| docs.extend(more));
    }
    let folders = entries
        .dirs
        .into_iter()
        .map(|(name, path)| {
            // 篇数在扫文件夹树时已经数过；树里没有（太深，或不在工作区里）才单独数
            tree.iter().find(|f| f.path == path).cloned().unwrap_or_else(|| {
                let (sub, doc_count) = scan_tree(&path);
                HomeFolderItem { path, name, doc_count, depth: 0, has_children: !sub.is_empty() }
            })
        })
        .collect();
    let (docs, dir_doc_total) = scan_docs(entries.docs);

    HomeSnapshot {
        dir: browse_dir.map(Path::to_path_buf),
        tree,
        folders,
        subfolders,
        docs,
        dir_doc_total,
        workspace_doc_total,
        recent_docs: inspect_all(recent_paths),
        pinned_docs: inspect_all(pinned_paths),
    }
}

/// 名字相关的命中排在前面：0 = 标题或文件名，1 = 开头几行，`None` = 不匹配。`query` 要先转成小写
pub fn match_rank(doc: &HomeDocItem, query: &str) -> Option<u8> {
    if doc.title.to_lowercase().contains(query) || doc.file_name.to_lowercase().contains(query) {
        Some(0)
    } else if doc.preview_lines.iter().any(|line| line.text.to_lowercase().contains(query)) {
        Some(1)
    } else {
        None
    }
}

/// 在这些文件里按标题、文件名和开头几行找，标题命中的在前，同一档里最近修改的在前，最多 `MAX_HOME_ITEMS` 篇
pub fn find_docs(paths: &[PathBuf], query: &str, cancelled: &dyn Fn() -> bool) -> Vec<HomeDocItem> {
    let mut found: Vec<(u8, HomeDocItem)> = paths
        .iter()
        .take_while(|_| !cancelled())
        .filter_map(|path| {
            let doc = inspect_doc(path)?;
            Some((match_rank(&doc, query)?, doc))
        })
        .collect();
    found.sort_by_key(|(rank, doc)| (*rank, std::cmp::Reverse(doc.modified_secs)));
    found.truncate(MAX_HOME_ITEMS);
    found.into_iter().map(|(_, doc)| doc).collect()
}

/// 测试与基准辅助：以同一目录同时作为浏览目录与工作区根目录扫描主页快照。
#[cfg(test)]
pub fn scan_home(dir: Option<&Path>, recent_paths: &[String]) -> HomeSnapshot {
    scan_home_with_root(dir, dir, false, recent_paths, &[])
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
        assert!(preview.iter().any(|l| l.text.contains("这是 正文 和 链接")));
        assert!(preview.iter().any(|l| l.text == "A · B"), "{preview:?}");
        assert!(preview.iter().all(|l| !l.text.contains('|')), "{preview:?}");
    }

    #[test]
    fn tasks_in_summaries_show_whether_they_are_done() {
        let md = "# 清单\n\n- [ ] 写**初稿**\n- [x] 定题目\n* [X] 找资料\n1. [ ] 校对\n> - [x] 引用里的\n- 普通一项\n";
        let (_, preview, ..) = extract_summary(md, "fallback");
        let shown: Vec<_> = preview.iter().map(|l| (l.text.as_str(), l.task)).collect();
        assert_eq!(
            shown,
            [
                ("写初稿", Some(false)),
                ("定题目", Some(true)),
                ("找资料", Some(true)),
                ("校对", Some(false)),
                ("引用里的", Some(true)),
                ("普通一项", None),
            ]
        );

        // 空任务不占一行；不是任务的方括号照原样
        let (_, preview, ..) = extract_summary("- [ ]\n- [x](https://e.com)\n2024. 年\n", "fallback");
        let shown: Vec<_> = preview.iter().map(|l| (l.text.as_str(), l.task)).collect();
        assert_eq!(shown, [("x", None), ("2024. 年", None)]);
    }

    #[test]
    fn table_rows_in_summaries_have_no_pipes() {
        assert_eq!(table_row_text("| **项目** | 状态 |"), "项目 · 状态");
        assert_eq!(table_row_text("| 甲 |  | 完"), "甲 · 完");
        assert_eq!(table_row_text(r"| a \| b | c |"), "a | b · c");
    }

    #[test]
    fn recent_docs_keep_open_order_and_show_their_workspace() {
        let root = temp_home_dir("recent-order");
        let sub = root.join("归档").join("2025");
        fs::create_dir_all(&sub).unwrap();
        let (old, new) = (sub.join("old.md"), root.join("new.md"));
        fs::write(&old, "# Old").unwrap();
        fs::write(&new, "# New").unwrap();
        // 先打开的文件修改时间更新，也不能排到前面
        let f = fs::OpenOptions::new().write(true).open(&old).unwrap();
        f.set_modified(SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
        let recent = [&old, &new].map(|p| p.to_string_lossy().into_owned());

        let snap = scan_home(Some(&root), &recent);
        let names: Vec<&str> = snap.recent_docs.iter().map(|d| d.file_name.as_str()).collect();
        assert_eq!(names, vec!["old.md", "new.md"]);

        let ws_name = root.file_name().unwrap().to_string_lossy().into_owned();
        let workspaces = [root.to_string_lossy().into_owned()];
        assert_eq!(location_label(&snap.recent_docs[0], &workspaces), format!("{ws_name} / 归档 / 2025"));
        assert_eq!(location_label(&snap.recent_docs[1], &workspaces), ws_name);
        assert_eq!(location_label(&snap.recent_docs[0], &[]), "2025");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn doc_totals_cover_the_whole_workspace() {
        let root = temp_home_dir("totals");
        let deep = root.join("a").join("b").join("c").join("d");
        fs::create_dir_all(&deep).unwrap();
        fs::write(root.join("top.md"), "# T").unwrap();
        fs::write(deep.join("deep.md"), "# D").unwrap();
        for i in 0..150 {
            fs::write(root.join("a").join(format!("{i:03}.md")), "").unwrap();
        }

        let at_root = scan_home(Some(&root), &[]);
        assert_eq!(at_root.tree[0].doc_count, 151);
        assert_eq!((at_root.dir_doc_total, at_root.workspace_doc_total), (1, 152));
        // 进了子文件夹，工作区总数不变
        let in_sub = scan_home_with_root(Some(&root.join("a")), Some(&root), false, &[], &[]);
        assert_eq!((in_sub.dir_doc_total, in_sub.workspace_doc_total), (150, 152));

        // 包含子文件夹：最深的也列出来，总数和左栏的一致；置顶的不必在当前文件夹里
        let pinned = [root.join("top.md").to_string_lossy().into_owned()];
        let all = scan_home_with_root(Some(&root.join("a")), Some(&root), true, &[], &pinned);
        assert!(all.subfolders);
        assert_eq!(all.dir_doc_total, all.tree[0].doc_count);
        assert!(all.docs.iter().any(|d| d.file_name == "deep.md"));
        assert_eq!(all.pinned_docs.len(), 1);
        assert_eq!(all.recent_page_total(), 1);
        let again = scan_home_with_root(None, None, false, &pinned, &pinned);
        assert_eq!(again.recent_page_total(), 1, "又置顶又最近打开的只算一篇");

        let _ = fs::remove_dir_all(&root);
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
        assert_eq!(snap.tree.len(), 2);
        assert!(snap.docs.iter().any(|d| d.file_name == "新建文档.md"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_folder_tree_stays_whole_when_browsing_a_subfolder() {
        let root = temp_home_dir("root-and-sub");
        let sub1 = root.join("sub1");
        let sub2 = root.join("sub2");
        let nested = sub1.join("nested_empty");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&sub2).unwrap();
        fs::write(sub1.join("note.md"), "# Note").unwrap();

        let snap = scan_home_with_root(Some(&sub1), Some(&root), false, &[], &[]);
        let tree: Vec<(&str, usize, usize, bool)> = snap
            .tree
            .iter()
            .map(|f| (f.name.as_str(), f.depth, f.doc_count, f.has_children))
            .collect();
        let browse_names: Vec<&str> = snap.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(tree, vec![("sub1", 0, 1, true), ("nested_empty", 1, 0, false), ("sub2", 0, 0, false)]);
        assert_eq!(snap.dir.as_deref(), Some(sub1.as_path()));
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
        assert_eq!(snap.dir_doc_total, 206);
        assert!(
            snap.docs.iter().any(|d| d.file_name == "新建笔记.md"),
            "newly created file must not be truncated by MAX_HOME_ITEMS"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_docs_puts_title_matches_first_and_stops_when_cancelled() {
        let dir = temp_home_dir("find");
        let body = dir.join("a.md");
        let title = dir.join("b.md");
        let other = dir.join("c.md");
        fs::write(&body, "# 周报\n\n提到了 API 迁移").unwrap();
        fs::write(&title, "# Api 错误码\n\n正文").unwrap();
        fs::write(&other, "# 无关").unwrap();
        let paths = [body, title, other];
        let names = |cancel: bool| -> Vec<String> {
            find_docs(&paths, "api", &|| cancel).into_iter().map(|d| d.file_name).collect()
        };
        assert_eq!(names(false), vec!["b.md", "a.md"]);
        assert!(names(true).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
