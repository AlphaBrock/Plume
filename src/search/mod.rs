//! 跨工作区全文搜索与替换的核心：匹配器、目录扫描、按行查找、按原字节替换。
//!
//! 不依赖 GPUI：界面（侧栏「搜索」页）和以后的 AI 工具（`search`）共用这一套。
//! 搜索的是磁盘上的 Markdown 原文（已打开且有未保存修改的文档由调用方传入内存里的内容），
//! 换行符先统一成 `\n` 再匹配，和编辑器里查找的结果一致。替换只改动命中的字节，
//! 其余内容（BOM、CRLF、混用的换行符）原样写回。

use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::storage::{fileio, history};
use crate::storage::sidebar::{is_ignored_entry_name, is_markdown_file, same_path};
use crate::sync::placeholder;

mod matcher;

pub use matcher::{Matcher, Piece, Replacement, SearchOptions, apply_edits};
use matcher::to_lf;

/// 单个文件超过这个大小就不搜（几十 MB 的日志改成 .md 之类）
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// 一次搜索最多收集的命中行数，超出后停止并标记 `truncated`
pub const MAX_MATCHED_LINES: usize = 10_000;
/// 扫描的最大目录深度与文件数，防止误把整个磁盘当工作区时卡住
const MAX_DEPTH: usize = 32;
const MAX_FILES: usize = 50_000;
/// 结果里每行预览最多保留的字符数（命中前留一点上下文）
const PREVIEW_CHARS: usize = 160;
const PREVIEW_LEAD_CHARS: usize = 40;

const BOM: &str = "\u{feff}";

/// 从某一行开始的命中
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch {
    /// 行号，从 0 开始（按 `\n` 分行）
    pub line: usize,
    /// 该行第一处命中在行内的字节偏移
    pub byte_col: usize,
    /// 该行第一处命中在行内的字符列（源码编辑器定位用）
    pub char_col: usize,
    /// 预览文字（太长时截掉首尾，制表符换成空格）
    pub preview: String,
    /// 命中在 `preview` 里的字节范围；跨行的命中只标到行尾，只命中换行符的没有可标的
    pub ranges: Vec<Range<usize>>,
    /// 同样这些命中在整行里的字节范围
    pub line_ranges: Vec<Range<usize>>,
    /// 这一行的命中数
    pub count: usize,
}

/// 一个文件的命中
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMatches {
    pub path: PathBuf,
    pub lines: Vec<LineMatch>,
}

impl FileMatches {
    pub fn match_count(&self) -> usize {
        self.lines.iter().map(|l| l.count).sum()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub files: Vec<FileMatches>,
    /// 扫描过的文件数
    pub scanned: usize,
    /// 命中太多被截断
    pub truncated: bool,
    /// 没能搜索的文件：超过 `MAX_FILE_BYTES`、读不了，或编码既不是 UTF-8 也不是 GBK
    pub skipped: Vec<PathBuf>,
}

impl SearchResults {
    pub fn match_count(&self) -> usize {
        self.files.iter().map(FileMatches::match_count).sum()
    }
}

/// 查找一段文本，把命中按所在行（跨行的算在开始那一行）归到一起，最多收集 `limit` 行。
pub fn search_text(text: &str, matcher: &Matcher, limit: usize) -> Vec<LineMatch> {
    let text = to_lf(text.strip_prefix(BOM).unwrap_or(text));
    let mut out = Vec::new();
    let mut hits = matcher.find_iter(&text).peekable();
    let (mut line, mut line_start) = (0, 0);
    while out.len() < limit
        && let Some(first) = hits.next()
    {
        line += text[line_start..first.start].matches('\n').count();
        line_start = text[line_start..first.start].rfind('\n').map_or(line_start, |i| line_start + i + 1);
        let line_end = text[first.start..].find('\n').map_or(text.len(), |i| first.start + i);
        let content = &text[line_start..line_end];
        let in_line = |r: Range<usize>| r.start - line_start..r.end.min(line_end) - line_start;
        let byte_col = first.start - line_start;
        // 一行可能有几百万处命中（几 MB 的内嵌图片里找一个字符），只留预览里放得下的那些
        let keep_until = byte_col + PREVIEW_CHARS * 4;
        let mut ranges = vec![in_line(first)];
        let mut count = 1;
        while let Some(next) = hits.next_if(|r| r.start <= line_end) {
            count += 1;
            if next.start - line_start <= keep_until {
                ranges.push(in_line(next));
            }
        }
        let char_col = content[..byte_col].chars().count();
        let (preview, preview_ranges) = make_preview(content, &ranges);
        out.push(LineMatch { line, byte_col, char_col, preview, ranges: preview_ranges, line_ranges: ranges, count });
    }
    out
}

/// 截出一行的预览：第一处命中前最多留 `PREVIEW_LEAD_CHARS` 个字符，总长不超过 `PREVIEW_CHARS`。
pub(crate) fn make_preview(line: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let first = ranges[0].start;
    let lead_start = {
        let before: Vec<(usize, char)> = line[..first].char_indices().collect();
        let skip = before.len().saturating_sub(PREVIEW_LEAD_CHARS);
        let mut s = before.get(skip).map_or(first, |(i, _)| *i);
        // 行首缩进没有信息量，去掉
        if skip == 0 {
            s = line.len() - line.trim_start().len();
            s = s.min(first);
        }
        s
    };
    let end = line[lead_start..]
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(line.len(), |(i, _)| lead_start + i);
    let mut preview = String::new();
    let ellipsis_front = lead_start > 0 && !line[..lead_start].trim().is_empty();
    if ellipsis_front {
        preview.push('…');
    }
    let offset = preview.len();
    // 制表符换成空格：字节长度不变，范围不用重算
    preview.push_str(&line[lead_start..end].replace('\t', " "));
    if end < line.len() {
        preview.push('…');
    }
    let mapped = ranges
        .iter()
        .filter(|r| !r.is_empty() && r.start >= lead_start && r.end <= end)
        .map(|r| (r.start - lead_start + offset)..(r.end - lead_start + offset))
        .collect();
    (preview, mapped)
}

/// 工作区里要搜的 Markdown 文件，忽略规则和文件监听一致（点开头的目录和文件、`target`、`node_modules`、临时文件）。
/// 结果按路径排序；`cancelled` 返回真时尽快停下。
pub fn collect_markdown_files(root: &Path, cancelled: &dyn Fn() -> bool) -> Vec<PathBuf> {
    collect_markdown_entries(root, cancelled).into_iter().map(|(path, _)| path).collect()
}

/// 同 [`collect_markdown_files`]，另带上列目录时顺便拿到的大小和修改时间（Windows 上不用再访问文件本身）
pub(crate) fn collect_markdown_entries(root: &Path, cancelled: &dyn Fn() -> bool) -> Vec<(PathBuf, Option<FileStamp>)> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if cancelled() || out.len() >= MAX_FILES {
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if is_ignored_entry_name(name) || crate::storage::fs_watch::is_temp_file_name(name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            // 不跟随符号链接和目录联接，避免绕出工作区或进入循环
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file() && is_markdown_file(&path) {
                let stamp = entry.metadata().ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
                out.push((path, stamp));
            }
        }
    }
    out.sort_by_cached_key(|(p, _)| p.to_string_lossy().to_lowercase());
    out
}

/// 文件大小和修改时间
pub(crate) type FileStamp = (u64, std::time::SystemTime);

/// 已打开的文档。有未保存修改时带上内存内容，用它代替磁盘内容；没有修改的照样读磁盘
pub struct OpenDocText {
    pub path: PathBuf,
    pub text: Option<String>,
}

/// 在工作区里搜索。`open_docs` 里的文件用内存内容；不在工作区里的已打开文档也一并搜。
pub fn search_workspace(
    root: Option<&Path>,
    matcher: &Matcher,
    open_docs: &[OpenDocText],
    cancelled: &dyn Fn() -> bool,
) -> SearchResults {
    let mut files = root
        .map(|r| collect_markdown_files(r, cancelled))
        .unwrap_or_default();
    for doc in open_docs {
        if !files.iter().any(|f| same_path(f, &doc.path)) {
            files.push(doc.path.clone());
        }
    }
    let mut results = SearchResults::default();
    let mut budget = MAX_MATCHED_LINES;
    for path in files {
        if cancelled() {
            break;
        }
        let text = match open_docs.iter().find(|d| same_path(&d.path, &path)).and_then(|d| d.text.clone()) {
            Some(text) => text,
            None => match read_text(&path) {
                Some(t) => t,
                None => {
                    results.skipped.push(path);
                    continue;
                }
            },
        };
        results.scanned += 1;
        // 多要一行：刚好用满和还有剩的才分得开
        let mut lines = search_text(&text, matcher, budget + 1);
        results.truncated = lines.len() > budget;
        lines.truncate(budget);
        if !lines.is_empty() {
            budget -= lines.len();
            results.files.push(FileMatches { path, lines });
        }
        if results.truncated {
            break;
        }
    }
    results
}

/// 读 UTF-8 或 GBK 文本文件；太大、读不了或编码认不出时返回 `None`。
/// 内容还在同步盘云端的也不读：一读就会触发下载，搜一次就把整个网盘拉到本机了
pub(crate) fn read_text(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE_BYTES || placeholder::is_online_only(&meta) {
        return None;
    }
    fileio::decode_text(fs::read(path).ok()?).ok().map(|(text, _)| text)
}

/// 替换一段文本里所有命中，返回新文本和替换次数。没命中的字节原样保留；
/// 换进去的换行（`\n` 或捕获组里带的）用原文里占多数的换行符。
pub fn replace_in_text(text: &str, matcher: &Matcher, replacement: &str) -> (String, usize) {
    let lf = to_lf(text);
    let mut edits = matcher.edits(&lf, replacement);
    let count = edits.len();
    if count > 0 && lf.len() != text.len() {
        let crlf_count = text.len() - lf.len();
        let crlf = crlf_count * 2 >= text.matches('\n').count();
        // 统一换行符时去掉了 CRLF 里的 `\r`，把范围换回原文的位置。命中和 CRLF 都是从前往后的，一起往前走
        let mut dropped = lf.match_indices('\n').zip(text.match_indices('\n')).filter_map(|((at, _), (orig, _))| {
            text[..orig].ends_with('\r').then_some(at)
        });
        let mut next = dropped.next();
        let mut passed = 0;
        let mut to_orig = |at: usize| {
            while next.is_some_and(|n| n < at) {
                passed += 1;
                next = dropped.next();
            }
            at + passed
        };
        for (range, new) in &mut edits {
            *range = to_orig(range.start)..to_orig(range.end);
            if crlf && new.contains('\n') {
                *new = new.replace('\n', "\r\n");
            }
        }
    }
    (apply_edits(text, &edits), count)
}

/// 替换磁盘上一个文件里的所有命中并原子写回；编码、BOM 和每一处换行符都保持原样。返回替换次数（0 时不写盘）。
pub fn replace_in_file(path: &Path, matcher: &Matcher, replacement: &str) -> io::Result<usize> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    edit_file(path, |body| replace_in_text(body, matcher, replacement))
}

/// 按 `edit` 改磁盘上的一个文件并原子写回，编码和 BOM 保持原样。`edit` 收到不带 BOM 的原文（换行符没动过），
/// 返回新内容和改了几处；0 处时不写盘
pub fn edit_file(path: &Path, edit: impl FnOnce(&str) -> (String, usize)) -> io::Result<usize> {
    let (text, encoding) = fileio::decode_text(fs::read(path)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "neither UTF-8 nor GBK encoded"))?;
    let (bom, body) = match text.strip_prefix(BOM) {
        Some(rest) => (BOM, rest),
        None => ("", text.as_str()),
    };
    let (replaced, count) = edit(body);
    if count > 0 {
        let mut bytes = Vec::with_capacity(bom.len() + replaced.len());
        bytes.extend_from_slice(&fileio::encode_text(bom, encoding));
        bytes.extend_from_slice(&fileio::encode_text(&replaced, encoding));
        history::write(path, &bytes)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests;
