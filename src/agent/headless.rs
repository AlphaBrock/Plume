//! 无界面模式：Plume 窗口没有连上时，工具直接读写磁盘上的文件（设计文档 6.4 第一行）。
//!
//! 写入按 [`doc_ops`] 在原始字节上拼接，再 `write_atomic` 写回；BOM、换行符和没改动的字节原样保留。
//! 写之前再读一次文件和开始时比较，期间被别人改过就报 `conflict`，不覆盖别人的修改。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Value, json};

use super::activity;
use super::board_ops::{self, WriteArgs};
use super::doc_ops::{self, BlockEdit, Layout, Source};
use super::paths;
use super::tools::{self, Args, MAX_BLOCKS, MAX_LIST_FILES, MAX_SEARCH_LINES, ToolError, block_kind, block_ref};
use crate::markdown::richtext::{RichBlock, RichDoc};
use crate::search::{Matcher, SearchOptions, collect_markdown_files, search_text};
use crate::storage::{AgentConfirmLevel, fileio, history};

/// 默认按 Markdown 全文返回的最大字节数；更大的文档不指定 `view` 时先给大纲
const DEFAULT_MARKDOWN_LIMIT: usize = 256 * 1024;
/// 显式要 Markdown 全文时的上限，超过就要求分页
const MAX_MARKDOWN_BYTES: usize = 1024 * 1024;
/// 读写文件的上限（和全局搜索一致）
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_MAX_BLOCKS: usize = 200;
const DEFAULT_LIST_FILES: usize = 200;
const DEFAULT_SEARCH_LINES: usize = 100;
const MAX_EDITS: usize = 500;

/// 每次调用时从设置里读出的环境
pub(crate) struct HeadlessEnv {
    /// 允许访问的工作区根目录（已规范化）
    pub(crate) roots: Vec<PathBuf>,
    /// 新建文件用 CRLF（设置里“新建文件的默认换行符”）
    pub(crate) new_file_crlf: bool,
    /// 设置里允许 AI 工具连接（默认关闭）
    pub(crate) enabled: bool,
    /// 哪些操作要先在 Plume 里确认；无界面模式没法确认，要确认的操作直接拒绝
    pub(crate) confirm: AgentConfirmLevel,
}

impl HeadlessEnv {
    /// 测试用：允许连接、不用确认
    #[cfg(test)]
    pub(crate) fn open(roots: Vec<PathBuf>, new_file_crlf: bool) -> Self {
        Self { roots, new_file_crlf, enabled: true, confirm: AgentConfirmLevel::Relaxed }
    }
}

/// 设置里没允许 AI 工具连接时，每个工具都返回这个错误
pub(crate) fn disabled_error() -> ToolError {
    ToolError::new(
        "denied",
        "AI tool access is turned off in Plume. Ask the user to turn on Settings → AI Tools → \"Allow AI tools to connect\" in Plume (it is off by default), then retry.",
    )
}

pub(crate) struct Ctx<'a> {
    pub(crate) env: &'a HeadlessEnv,
    /// 客户端在 `initialize` 里报的名字
    pub(crate) client: Option<&'a str>,
    /// 活动日志目录；`None` 时不记
    pub(crate) log_dir: Option<&'a Path>,
    /// `"headless"`，或 Plume 窗口借用这里的磁盘实现处理没打开的文件时为 `"live"`
    pub(crate) mode: &'static str,
    /// 已打开文档的内存内容（搜索时代替磁盘内容）
    pub(crate) overlay: &'a [(PathBuf, String)],
    /// 会话编号（桥接进程的 pid），活动页按它分组
    pub(crate) session: Option<u32>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn headless(env: &'a HeadlessEnv, client: Option<&'a str>, log_dir: Option<&'a Path>) -> Self {
        Self { env, client, log_dir, mode: "headless", overlay: &[], session: Some(std::process::id()) }
    }
}

/// 执行一个工具；写操作不论成败都记一条活动日志
pub(crate) fn call(name: &str, args: &Value, ctx: &Ctx) -> Result<Value, ToolError> {
    let empty = serde_json::Map::new();
    let args = Args(args.as_object().unwrap_or(&empty));
    let env = ctx.env;
    if !env.enabled {
        return Err(disabled_error());
    }
    // 要确认的操作只能在 Plume 窗口里确认；窗口转来的（mode 为 live）已经确认过
    if ctx.mode == "headless" && env.confirm.requires(name) {
        let result = Err(ToolError::new(
            "needs_confirmation",
            "Plume's settings require the user to confirm this operation in the Plume window, but Plume is not running. Ask the user to open Plume, then retry; they will be asked to allow it there.",
        ));
        if let Some(dir) = ctx.log_dir {
            activity::append(dir, &log_entry(ctx.mode, ctx.session, name, ctx.client, &args, &result));
        }
        return result;
    }
    let result = match name {
        "get_context" => Ok(get_context(env)),
        "report_progress" => report_progress(&args),
        "list_files" => list_files(&args, env),
        "search" => search(&args, env, ctx.overlay),
        "read_doc" => read_doc(&args, env),
        "read_board" => read_board(&args, env),
        "draw_board" => write_board(&args, board_ops::draw_args, env),
        "edit_board" => write_board(&args, board_ops::edit_args, env),
        "create_doc" => create_doc(&args, env),
        "edit_doc" => edit_doc(&args, env),
        "replace_text" => replace_text(&args, env),
        "append_doc" => append_doc(&args, env),
        "rename_doc" => rename_doc(&args, env),
        "delete_doc" => delete_doc(&args, env),
        "open_doc" => open_doc(&args, env),
        other => Err(ToolError::new("unknown_tool", format!("unknown tool `{other}`"))),
    };
    let mut result = result;
    if ctx.mode != "headless"
        && let Ok(Value::Object(obj)) = &mut result
        && obj.contains_key("mode")
    {
        obj.insert("mode".into(), json!(ctx.mode));
    }
    if tools::is_write(name)
        && let Some(dir) = ctx.log_dir
    {
        activity::append(dir, &log_entry(ctx.mode, ctx.session, name, ctx.client, &args, &result));
    }
    result
}

/// 进度上报的参数（窗口侧显示在顶栏胶囊和活动页）
pub(crate) struct Progress {
    pub(crate) message: String,
    pub(crate) step: Option<usize>,
    pub(crate) total: Option<usize>,
    pub(crate) done: bool,
}

pub(crate) fn progress_args(args: &Args) -> Result<Progress, ToolError> {
    let message = args.str("message")?.trim();
    if message.is_empty() {
        return Err(ToolError::invalid("`message` must not be empty"));
    }
    Ok(Progress {
        message: truncate_chars(message, 200),
        step: args.opt_usize("step")?,
        total: args.opt_usize("total")?,
        done: args.opt_bool("done")?.unwrap_or(false),
    })
}

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// 没有窗口时进度无处显示：参数照样检查，告诉 AI 不用再报
fn report_progress(args: &Args) -> Result<Value, ToolError> {
    progress_args(args)?;
    Ok(json!({
        "shown": false,
        "note": "The Plume window is not running, so progress is not shown. You can skip further progress reports.",
    }))
}

/// 一条写操作的活动日志
pub(crate) fn log_entry(
    mode: &str,
    session: Option<u32>,
    tool: &str,
    client: Option<&str>,
    args: &Args,
    result: &Result<Value, ToolError>,
) -> Value {
    let mut entry = json!({
        "ts": activity::now_ms(),
        "mode": mode,
        "session": session,
        "client": client,
        "tool": tool,
    });
    match result {
        Ok(out) => {
            entry["ok"] = json!(true);
            for key in ["path", "new_path", "changed_count", "removed_count", "replaced", "saved"] {
                if let Some(v) = out.get(key) {
                    entry[key] = v.clone();
                }
            }
        }
        Err(err) => {
            entry["ok"] = json!(false);
            entry["code"] = json!(err.code);
            if let Ok(Some(p)) = args.opt_str("path") {
                entry["path"] = json!(p);
            }
        }
    }
    entry
}

// ---------- 只读工具 ----------

fn get_context(env: &HeadlessEnv) -> Value {
    json!({
        "plume_version": env!("CARGO_PKG_VERSION"),
        "mode": "headless",
        "workspaces": env.roots.iter().map(|r| paths::display(r)).collect::<Vec<_>>(),
        "open_tabs": [],
        "selection": null,
        "note": "The Plume window is not connected, so tools read and write the files on disk directly.",
    })
}

/// glob 转正则：`**/` 跨任意层目录，`*` / `?` 不跨 `/`，`{a,b}` 任选其一；不区分大小写（Windows 文件名）
fn glob_regex(glob: &str) -> Result<Regex, ToolError> {
    let mut re = String::from("(?i)^");
    let chars: Vec<char> = glob.trim().replace('\\', "/").chars().collect();
    let mut i = 0;
    let mut depth = 0usize;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    re.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    re.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            '{' => {
                depth += 1;
                re.push_str("(?:");
            }
            '}' if depth > 0 => {
                depth -= 1;
                re.push(')');
            }
            ',' if depth > 0 => re.push('|'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    if depth > 0 {
        return Err(ToolError::invalid("`glob` has an unclosed `{`"));
    }
    re.push('$');
    Regex::new(&re).map_err(|err| ToolError::invalid(format!("invalid `glob`: {err}")))
}

/// 不含 `/` 的模式按文件名匹配，否则按相对路径匹配
fn glob_matches(re: &Regex, glob: &str, relative: &str) -> bool {
    if glob.contains(['/', '\\']) {
        re.is_match(relative)
    } else {
        re.is_match(relative.rsplit('/').next().unwrap_or(relative))
    }
}

/// 所有工作区里的 Markdown 文件：(绝对路径, 工作区, 相对路径)。嵌套的工作区不重复列出。
fn workspace_files(env: &HeadlessEnv, glob: Option<&str>) -> Result<Vec<(PathBuf, PathBuf, String)>, ToolError> {
    let re = glob.filter(|g| !g.trim().is_empty()).map(glob_regex).transpose()?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in &env.roots {
        for path in collect_markdown_files(root, &|| false) {
            let rel = path
                .strip_prefix(root)
                .map(|r| r.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
                .unwrap_or_default();
            if let (Some(re), Some(g)) = (&re, glob)
                && !glob_matches(re, g, &rel)
            {
                continue;
            }
            if seen.insert(path.clone()) {
                out.push((path, root.clone(), rel));
            }
        }
    }
    Ok(out)
}

fn list_files(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let limit = args.opt_usize("limit")?.unwrap_or(DEFAULT_LIST_FILES).clamp(1, MAX_LIST_FILES);
    let files = workspace_files(env, args.opt_str("glob")?)?;
    let total = files.len();
    let list: Vec<Value> = files
        .into_iter()
        .take(limit)
        .map(|(path, root, rel)| {
            let meta = fs::metadata(&path).ok();
            let modified = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            json!({
                "path": paths::display(&path),
                "workspace": paths::display(&root),
                "relative": rel,
                "bytes": meta.map(|m| m.len()),
                "modified_unix": modified,
            })
        })
        .collect();
    Ok(json!({ "files": list, "total": total, "truncated": total > limit }))
}

fn search(args: &Args, env: &HeadlessEnv, overlay: &[(PathBuf, String)]) -> Result<Value, ToolError> {
    let query = args.str("query")?;
    let opts = SearchOptions {
        case_sensitive: args.opt_bool("case_sensitive")?.unwrap_or(false),
        whole_word: args.opt_bool("whole_word")?.unwrap_or(false),
        regex: args.opt_bool("regex")?.unwrap_or(false),
    };
    let matcher = Matcher::new(query, &opts)
        .map_err(|err| ToolError::invalid(format!("invalid regular expression: {err}")))?
        .ok_or_else(|| ToolError::invalid("`query` must not be empty"))?;
    let limit = args.opt_usize("limit")?.unwrap_or(DEFAULT_SEARCH_LINES).clamp(1, MAX_SEARCH_LINES);
    let mut budget = limit;
    let mut scanned = 0usize;
    let mut matches = 0usize;
    let mut truncated = false;
    let mut out = Vec::new();
    for (path, _, _) in workspace_files(env, args.opt_str("glob")?)? {
        let src = match overlay.iter().find(|(p, _)| *p == path) {
            Some((_, text)) => Source::from_text(text.clone()),
            None => match load(&path) {
                Ok((_, src)) => src,
                Err(_) => continue,
            },
        };
        if budget == 0 {
            if !search_text(&src.norm, &matcher, 1).is_empty() {
                truncated = true;
                break;
            }
            continue;
        }
        scanned += 1;
        let mut lines = search_text(&src.norm, &matcher, budget + 1);
        if lines.is_empty() {
            continue;
        }
        if lines.len() > budget {
            lines.truncate(budget);
            truncated = true;
        }
        budget -= lines.len();
        let layout = Layout::parse(&src.norm);
        let line_starts: Vec<usize> =
            std::iter::once(0).chain(src.norm.match_indices('\n').map(|(i, _)| i + 1)).collect();
        let hits: Vec<Value> = lines
            .iter()
            .map(|lm| {
                matches += lm.count;
                let offset = line_starts.get(lm.line).copied().unwrap_or(0) + lm.byte_col;
                let r = layout.as_ref().and_then(|l| {
                    let i = l.spans.partition_point(|s| s.end <= offset);
                    (i < l.spans.len() && l.spans[i].start <= offset).then(|| block_ref(i, &l.doc.blocks[i]))
                });
                json!({ "line": lm.line + 1, "ref": r, "preview": lm.preview, "count": lm.count })
            })
            .collect();
        out.push(json!({ "path": paths::display(&path), "matches": hits }));
        if truncated {
            break;
        }
    }
    Ok(json!({
        "files": out,
        "match_count": matches,
        "files_scanned": scanned,
        "truncated": truncated,
    }))
}

/// `read_doc` 的参数
pub(crate) struct ReadArgs<'a> {
    pub(crate) path: &'a str,
    view: Option<&'a str>,
    start_block: usize,
    max_blocks: usize,
}

pub(crate) fn read_args<'a>(args: &Args<'a>) -> Result<ReadArgs<'a>, ToolError> {
    let path = args.str("path")?;
    let view = match args.opt_str("view") {
        Ok(None) => None,
        Ok(Some(v @ ("markdown" | "blocks" | "outline"))) => Some(v),
        _ => return Err(ToolError::invalid("`view` must be \"markdown\", \"blocks\" or \"outline\"")),
    };
    Ok(ReadArgs {
        path,
        view,
        start_block: args.opt_usize("start_block")?.unwrap_or(0),
        max_blocks: args.opt_usize("max_blocks")?.unwrap_or(DEFAULT_MAX_BLOCKS).clamp(1, MAX_BLOCKS),
    })
}

fn read_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let ra = read_args(args)?;
    let path = paths::resolve_existing_markdown(ra.path, &env.roots)?;
    let (raw, src) = load(&path)?;
    let meta = json!({
        "mode": "headless",
        "unsaved": false,
        "bytes": raw.len(),
        "line_ending": if src.is_crlf() { "crlf" } else { "lf" },
        "bom": src.has_bom(),
    });
    read_output(&path, &src.norm, None, &ra, meta)
}

fn read_board(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_existing_markdown(args.str("path")?, &env.roots)?;
    let options = board_ops::read_board_args(args)?;
    let (_, src) = load(&path)?;
    let layout = Layout::parse(&src.norm);
    // 定位不了每一块的原文时照样能读，只是不能改
    let (layout, norm) = match layout {
        Some(layout) => (layout, src.norm),
        None => Layout::from_doc(RichDoc::from_markdown(&src.norm, None)),
    };
    let found = board_ops::find(&layout, &norm, args.opt_str("ref")?)?;
    board_ops::read(found, &options, &json!({ "path": paths::display(&path), "mode": "headless" }))
}

/// 按 `view` 组织 `read_doc` 的结果。`doc` 是这段文本对应的文档（已打开的标签直接给内存文档，
/// 块引用和之后 `edit_doc` 定位用的是同一份）；`None` 时按需解析。`meta` 里的字段原样带上。
pub(crate) fn read_output(path: &Path, text: &str, doc: Option<&RichDoc>, ra: &ReadArgs, meta: Value) -> Result<Value, ToolError> {
    let view = ra.view.unwrap_or(if text.len() <= DEFAULT_MARKDOWN_LIMIT { "markdown" } else { "outline" });
    if view == "markdown" && text.len() > MAX_MARKDOWN_BYTES {
        return Err(ToolError::new(
            "too_large",
            "The document is larger than 1 MB; read it with `view: \"outline\"` or page through it with `view: \"blocks\"`",
        ));
    }
    let mut out = json!({ "path": paths::display(path), "view": view });
    if let Value::Object(extra) = meta {
        for (k, v) in extra {
            out[k.as_str()] = v;
        }
    }
    if view == "markdown" {
        out["markdown"] = Value::String(text.to_string());
        return Ok(out);
    }

    let parsed;
    let doc = match doc {
        Some(d) => d,
        None => {
            parsed = RichDoc::from_markdown(text, Some(path.to_path_buf()));
            &parsed
        }
    };
    out["block_count"] = json!(doc.blocks.len());
    if view == "outline" {
        let outline: Vec<Value> = doc
            .outline()
            .into_iter()
            .map(|item| {
                json!({
                    "ref": block_ref(item.block_index, &doc.blocks[item.block_index]),
                    "level": item.level,
                    "title": item.title,
                })
            })
            .collect();
        out["outline"] = Value::Array(outline);
        if text.len() > DEFAULT_MARKDOWN_LIMIT {
            out["note"] = json!(
                "Large document: showing the outline. Use `view: \"blocks\"` with `start_block` / `max_blocks` to read parts of it."
            );
        }
        return Ok(out);
    }
    let (emitted, spans) = doc.emit_with_spans();
    let end = ra.start_block.saturating_add(ra.max_blocks).min(doc.blocks.len());
    let blocks: Vec<Value> = (ra.start_block.min(end)..end)
        .map(|i| {
            let block = &doc.blocks[i];
            let markdown = spans.get(i).and_then(|r| emitted.get(r.clone())).unwrap_or_default();
            let mut b = json!({ "ref": block_ref(i, block), "kind": block_kind(block), "markdown": markdown });
            if let RichBlock::Heading { level, .. } = block {
                b["level"] = json!(level);
            }
            b
        })
        .collect();
    out["start_block"] = json!(ra.start_block);
    out["blocks"] = Value::Array(blocks);
    if end < doc.blocks.len() {
        out["next_block"] = json!(end);
    }
    Ok(out)
}

// ---------- 写入工具 ----------

fn io_error(err: &std::io::Error) -> ToolError {
    match err.kind() {
        std::io::ErrorKind::NotFound => ToolError::new("not_found", "The file no longer exists"),
        std::io::ErrorKind::PermissionDenied => {
            ToolError::new("io_error", "Access denied: the file may be read-only or open in another program")
        }
        _ => ToolError::new("io_error", format!("file system error: {err}")),
    }
}

/// 读文件：原始字节和拆好换行的文本
fn load(path: &Path) -> Result<(Vec<u8>, Source), ToolError> {
    let size = fs::metadata(path).map_err(|e| io_error(&e))?.len();
    if size > MAX_FILE_BYTES {
        return Err(ToolError::new("too_large", "The file is larger than 16 MB"));
    }
    let bytes = fs::read(path).map_err(|e| io_error(&e))?;
    let src = Source::from_bytes(bytes.clone())?;
    Ok((bytes, src))
}

/// 写回。内容没变就不写；开始编辑后文件被别人改过就报错，不覆盖。
fn store(path: &Path, original: &[u8], new: &[u8]) -> Result<bool, ToolError> {
    if new == original {
        return Ok(false);
    }
    let current = fs::read(path).map_err(|e| io_error(&e))?;
    if current != original {
        return Err(ToolError::new(
            "conflict",
            "The file changed on disk while Plume was editing it. Read it again and retry.",
        ));
    }
    history::write(path, new).map_err(|e| io_error(&e))?;
    Ok(true)
}

fn write_result(path: &Path, old_doc: &RichDoc, new_norm: &str, written: bool) -> Value {
    let mut out = doc_ops::change_summary(old_doc, new_norm);
    out["path"] = json!(paths::display(path));
    out["mode"] = json!("headless");
    out["saved"] = json!(true);
    if !written {
        out["note"] = json!("The document already had this content; nothing was written.");
    }
    out
}

pub(crate) fn unmappable() -> ToolError {
    ToolError::new(
        "unsupported_layout",
        "Plume cannot map the blocks of this document back to its text exactly. Use `replace_text` instead.",
    )
}

fn create_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_new_markdown(args.str("path")?, &env.roots)?;
    let markdown = args.str("markdown")?;
    args.opt_bool("open")?;
    let already = || ToolError::new("already_exists", format!("`{}` already exists; use edit_doc or replace_text to change it", paths::display(&path)));
    if path.exists() {
        return Err(already());
    }
    let mut text = markdown.replace("\r\n", "\n");
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let bytes = fileio::encode(&text, fileio::FileFormat { bom: false, crlf: env.new_file_crlf, ..Default::default() });
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io_error(&e))?;
    }
    let write = || -> std::io::Result<()> {
        use std::io::Write as _;
        let mut file = fs::File::create_new(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()
    };
    write().map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists { already() } else { io_error(&e) }
    })?;
    let mut out = doc_ops::change_summary(&RichDoc::from_markdown("", None), &text);
    if let Some(obj) = out.as_object_mut() {
        obj.remove("removed_count");
    }
    out["path"] = json!(paths::display(&path));
    out["mode"] = json!("headless");
    out["created"] = json!(true);
    out["opened"] = json!(false);
    Ok(out)
}

pub(crate) fn parse_edits(value: Option<&Value>) -> Result<Vec<BlockEdit>, ToolError> {
    let Some(Value::Array(items)) = value else {
        return Err(ToolError::invalid("`edits` must be an array of `{op, ref, markdown}`"));
    };
    if items.len() > MAX_EDITS {
        return Err(ToolError::invalid(format!("At most {MAX_EDITS} edits per call")));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let obj = item
                .as_object()
                .ok_or_else(|| ToolError::invalid(format!("edits[{i}] must be an object")))?;
            let a = Args(obj);
            let r = a.str("ref")?.to_string();
            let markdown = || {
                a.opt_str("markdown")?
                    .map(str::to_string)
                    .ok_or_else(|| ToolError::invalid(format!("edits[{i}] needs `markdown`")))
            };
            Ok(match a.str("op")? {
                "replace" => BlockEdit::Replace { r, markdown: markdown()? },
                "insert_before" => BlockEdit::InsertBefore { r, markdown: markdown()? },
                "insert_after" => BlockEdit::InsertAfter { r, markdown: markdown()? },
                "delete" => BlockEdit::Delete { r },
                other => {
                    return Err(ToolError::invalid(format!(
                        "edits[{i}]: unknown op `{other}`; use replace, insert_before, insert_after or delete"
                    )));
                }
            })
        })
        .collect()
}

fn edit_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_writable_markdown(args.str("path")?, &env.roots)?;
    let edits = parse_edits(args.get("edits"))?;
    let (orig, src) = load(&path)?;
    let layout = Layout::parse(&src.norm).ok_or_else(unmappable)?;
    let splices = doc_ops::block_edits_to_splices(&layout, &src.norm, &edits)?;
    let (bytes, norm) = src.apply(&splices);
    let written = store(&path, &orig, &bytes)?;
    Ok(write_result(&path, &layout.doc, &norm, written))
}

fn replace_text(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_writable_markdown(args.str("path")?, &env.roots)?;
    let old_text = args.str("old_text")?;
    let new_text = args.str("new_text")?;
    let expected = args.opt_usize("expected_count")?.unwrap_or(1).max(1);
    let (orig, src) = load(&path)?;
    let splices = doc_ops::replace_text_splices(&src.norm, old_text, new_text, expected)?;
    let (bytes, norm) = src.apply(&splices);
    let written = store(&path, &orig, &bytes)?;
    let old_doc = RichDoc::from_markdown(&src.norm, None);
    let mut out = write_result(&path, &old_doc, &norm, written);
    out["replaced"] = json!(expected);
    Ok(out)
}

fn append_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_writable_markdown(args.str("path")?, &env.roots)?;
    let markdown = args.str("markdown")?;
    let heading = args.opt_str("after_heading")?;
    let (orig, src) = load(&path)?;
    let layout = Layout::parse(&src.norm).ok_or_else(unmappable)?;
    let splice = doc_ops::append_splice(&layout, &src.norm, markdown, heading)?;
    let (bytes, norm) = src.apply(&[splice]);
    let written = store(&path, &orig, &bytes)?;
    Ok(write_result(&path, &layout.doc, &norm, written))
}

/// `draw_board` 和 `edit_board`：只有读参数不一样
fn write_board(args: &Args, parse: fn(&Args) -> Result<WriteArgs, ToolError>, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_writable_markdown(args.str("path")?, &env.roots)?;
    let mut options = parse(args)?;
    let (orig, src) = load(&path)?;
    let layout = Layout::parse(&src.norm).ok_or_else(unmappable)?;
    options.look_up(&layout, &src.norm)?;
    let drawn = board_ops::draw(options)?;
    let splices = drawn.splices(&layout, &src.norm)?;
    let (bytes, norm) = src.apply(&splices);
    let written = store(&path, &orig, &bytes)?;
    let mut out = write_result(&path, &layout.doc, &norm, written);
    drawn.finish(&mut out);
    Ok(out)
}

fn rename_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let from = paths::resolve_writable_markdown(args.str("path")?, &env.roots)?;
    let new_arg = args.str("new_path")?;
    let mut to = paths::resolve_new_markdown(new_arg, &env.roots)?;
    let mut case_only = false;
    if to == from {
        // Windows 大小写不敏感文件系统上，`a.md` -> `A.md` 经 canonicalize 会解析为同一路径；
        // 若用户显式给出了大小写不同的文件名，按纯大小写重命名放行。
        let req_leaf = Path::new(new_arg.trim()).file_name().and_then(|n| n.to_str());
        let from_leaf = from.file_name().and_then(|n| n.to_str());
        if let (Some(req_leaf), Some(from_leaf)) = (req_leaf, from_leaf)
            && req_leaf != from_leaf
            && req_leaf.to_lowercase() == from_leaf.to_lowercase()
        {
            to = from.with_file_name(req_leaf);
            case_only = true;
        } else {
            return Err(ToolError::invalid("`new_path` is the same file as `path`"));
        }
    }
    if !case_only && fs::symlink_metadata(&to).is_ok() {
        return Err(ToolError::new("already_exists", format!("`{}` already exists", paths::display(&to))));
    }
    // 新建出来的目录，改名没成的话要删掉
    let missing: Vec<&Path> = to.ancestors().skip(1).take_while(|dir| !dir.exists()).collect();
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| io_error(&e))?;
    }
    if let Err(err) = rename_no_clobber(&from, &to, case_only) {
        for dir in missing {
            // 只删得掉空目录
            let _ = fs::remove_dir(dir);
        }
        return Err(err);
    }
    history::relocate(&from, &to);
    history::flush();
    Ok(json!({
        "path": paths::display(&from),
        "new_path": paths::display(&to),
        "mode": "headless",
        "renamed": true,
        "note": "Links to this document from other documents were not updated.",
    }))
}

fn rename_no_clobber(from: &Path, to: &Path, case_only: bool) -> Result<(), ToolError> {
    if case_only {
        return fs::rename(from, to).map_err(|e| io_error(&e));
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
        use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
        use windows::core::HSTRING;

        let src = HSTRING::from(from.as_os_str());
        let dst = HSTRING::from(to.as_os_str());
        // 不设 MOVEFILE_REPLACE_EXISTING：若并发期间目标已被创建则原子返回已存在错误，杜绝 TOCTOU 覆盖
        match unsafe { MoveFileExW(&src, &dst, MOVE_FILE_FLAGS(0)) } {
            Ok(()) => Ok(()),
            Err(err) => {
                let code = err.code().0 as u32 & 0xFFFF;
                if code == ERROR_ALREADY_EXISTS.0 || code == ERROR_FILE_EXISTS.0 {
                    Err(ToolError::new("already_exists", format!("`{}` already exists", paths::display(to))))
                } else {
                    Err(ToolError::new("io_error", err.to_string()))
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to).map_err(|e| io_error(&e))
    }
}

fn delete_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_writable_markdown(args.str("path")?, &env.roots)?;
    // 回收站（SHFileOperation）不认 `\\?\` 开头的规范化路径，要换回普通写法
    #[cfg(windows)]
    crate::platform::move_to_recycle_bin(Path::new(&paths::display(&path))).map_err(|e| io_error(&e))?;
    #[cfg(not(windows))]
    return Err(ToolError::new("unsupported", "Deleting is only supported on Windows"));
    #[cfg(windows)]
    {
        if path.exists() {
            return Err(ToolError::new("io_error", "The file could not be moved to the Recycle Bin"));
        }
        Ok(json!({
            "path": paths::display(&path),
            "mode": "headless",
            "deleted": true,
            "recycle_bin": true,
        }))
    }
}

fn open_doc(args: &Args, env: &HeadlessEnv) -> Result<Value, ToolError> {
    let path = paths::resolve_existing_markdown(args.str("path")?, &env.roots)?;
    let r = args.opt_str("ref")?;
    let exe = std::env::current_exe().map_err(|e| io_error(&e))?;
    // 不继承标准输入输出：Plume 窗口进程不能占着 AI 客户端的管道
    std::process::Command::new(exe)
        .arg(paths::display(&path))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| ToolError::new("io_error", format!("cannot start Plume: {e}")))?;
    let mut out = json!({ "path": paths::display(&path), "mode": "headless", "opened": true });
    if r.is_some() {
        out["note"] = json!("Plume was asked to open the document; scrolling to a block needs the Plume window to be connected.");
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
