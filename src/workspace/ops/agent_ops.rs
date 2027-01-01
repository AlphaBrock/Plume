//! AI 工具接入的窗口侧（设计文档 6 / 7.1 / 7.2 / 8.4）：桥接进程经命名管道转来的工具调用在 UI 线程执行。
//!
//! - 打开着（已加载）的标签改内存文档：一次调用一个撤销步骤，没变的块沿用块 ID（界面不闪、光标跟着块走），
//!   原本没有未保存修改的立即保存，有未保存修改的只改内存不保存（用户的决定，见设计文档 6.4 / 14）；
//! - 源码模式的当前标签改源码编辑器里的文本，交给编辑器自己的撤销栈；
//! - 文档里的白板正打开着时，白板工具读写的是画布：一次调用是画布上的一步撤销，关闭白板时一起写回文档；
//! - 没打开的文件（含延迟加载、已休眠的标签）走和无界面模式相同的磁盘实现。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use std::cell::RefCell;
use std::rc::Rc;

use futures::channel::oneshot;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Context, Entity, Window};
use serde_json::{Map, Value, json};

use crate::agent::board_ops::{self, BoardDone, BoardJob, Content, Drawn, Found, OPEN_BOARD};
use crate::agent::doc_ops::{self, Layout, Splice};
use crate::agent::headless::{self, Ctx, HeadlessEnv};
use crate::agent::pipe::{SESSION_END_TOOL, STATUS_TOOL};
use crate::agent::tools::{self, Args, ToolError, block_ref};
use crate::agent::{activity, paths};
use gpui_kit::base::text::editor_host::Caret;
use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, RichText, encode_table_cell_key, next_global_block_id};
use crate::storage::{self, fileio, history, sidebar};
use crate::agent::word_diff;
use crate::workspace::substates::agent::{
    ACTIVE_FOR, AgentActivity, AgentFlash, AgentLogItem, BlockDiff, CellDiff, ChangeDiff, EditTrace, GhostAnchor, GhostBlock, OldBlock,
    PROGRESS_FOR, PendingConfirm, ProgressNote, ReviewChange, friendly_client_name,
};
use crate::workspace::substates::ReclaimTier;
use crate::workspace::{EditorViewMode, MarkdownWorkspace, tabs};
use crate::whiteboard::session::WhiteboardSession;

fn closed_meanwhile() -> ToolError {
    ToolError::new("busy", "The document or whiteboard was closed in Plume while the figure was being drawn. Read it again and retry.")
}

/// 按块序号把旧文档里的位置映射到新文档：块没变就是它的新序号（`true`），
/// 块被改掉了就落到前一个没变的块后面（`false`，光标回到块开头）
pub(in crate::workspace) fn remap_leaf(addr: LeafAddr, pairs: &[(usize, usize)], new_len: usize) -> (LeafAddr, bool) {
    let old = addr.block_index();
    let (new_index, exact) = match pairs.binary_search_by_key(&old, |&(o, _)| o) {
        Ok(i) => (pairs[i].1, true),
        Err(0) => (0, false),
        Err(i) => (pairs[i - 1].1 + 1, false),
    };
    let new_index = new_index.min(new_len.saturating_sub(1));
    let leaf = match addr {
        LeafAddr::Block(_) => LeafAddr::Block(new_index),
        LeafAddr::TableCell { row, col, .. } if exact => LeafAddr::TableCell { block: new_index, row, col },
        LeafAddr::TableCell { .. } => LeafAddr::Block(new_index),
    };
    (leaf, exact)
}

/// 一块显示的文字；表格这类没有纯文字的块用它的 Markdown 原文
pub(in crate::workspace) fn block_text(doc: &RichDoc, index: usize, markdown: Option<&str>) -> String {
    if let Some(text) = board_text(&doc.blocks[index]) {
        return text;
    }
    let text = doc.leaf_rendered_text(LeafAddr::Block(index));
    if !text.trim().is_empty() {
        return text;
    }
    markdown.map(|m| m.trim_end().to_string()).unwrap_or_default()
}

/// 白板按画面里写的字比较，不比较场景 JSON：不然改一个框就算几千个词。读不出来的按原文比
fn board_text(block: &RichBlock) -> Option<String> {
    let RichBlock::CodeBlock { code, .. } = block else { return None };
    if !block.is_whiteboard() {
        return None;
    }
    let loaded = crate::whiteboard::codec::file::load(code.trim())?;
    let texts = loaded.elements.iter().map(|element| element.text.trim()).filter(|text| !text.is_empty());
    Some(texts.collect::<Vec<_>>().join("\n"))
}

/// 留一份改前的块给审阅时画（见 [`OldBlock`]）
fn old_block(doc: &RichDoc, index: usize) -> OldBlock {
    let mut block = doc.blocks[index].clone();
    block.set_id(next_global_block_id());
    OldBlock { block: block.into(), nest: doc.nest_of(index).into() }
}

/// 逐格比较两张表：开头和结尾一样的行先对齐，中间剩下的行按顺序对应；列数变了就不比
fn diff_table_cells(old: &RichBlock, new: &RichBlock, budget: &mut usize, out: &mut Vec<CellDiff>) {
    let (RichBlock::Table { headers: old_head, rows: old_rows, .. }, RichBlock::Table { headers: new_head, rows: new_rows, .. }) = (old, new)
    else {
        return;
    };
    if old_head.len() != new_head.len() {
        return;
    }
    let texts = |row: &[RichText]| row.iter().map(RichText::rendered_text).collect::<Vec<_>>();
    let olds: Vec<_> = old_rows.iter().map(|r| texts(r)).collect();
    let news: Vec<_> = new_rows.iter().map(|r| texts(r)).collect();
    let head = olds.iter().zip(&news).take_while(|(a, b)| a == b).count();
    let tail = olds[head..].iter().rev().zip(news[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (old_mid, new_mid) = (head..olds.len() - tail, head..news.len() - tail);
    let mut compare = |or: Option<usize>, nr: Option<usize>, a: &[String], b: &[String]| {
        for (col, (x, y)) in a.iter().zip(b).enumerate().filter(|(_, (x, y))| x != y) {
            let d = word_diff::diff_words_within(x, y, budget);
            if !d.deleted.is_empty() {
                out.push(CellDiff { key: encode_table_cell_key(old.id(), or, col), now: None, text: x.clone(), ranges: d.deleted });
            }
            if !d.inserted.is_empty() {
                let now = Some((new.id(), nr, col));
                out.push(CellDiff { key: encode_table_cell_key(new.id(), nr, col), now, text: y.clone(), ranges: d.inserted });
            }
        }
    };
    compare(None, None, &texts(old_head), &texts(new_head));
    // 多出来的行整行都是新加（删掉）的，每一格都标
    for i in 0..old_mid.len().max(new_mid.len()) {
        let (o, n) = (old_mid.clone().nth(i), new_mid.clone().nth(i));
        let blank = vec![String::new(); old_head.len()];
        compare(o, n, o.map_or(&blank, |r| &olds[r]), n.map_or(&blank, |r| &news[r]));
    }
}

/// 算出一次修改的前后对比：没变的块按 `pairs` 对齐，两个对齐点之间改前改后的块按顺序一一配对比较，
/// 多出来的旧块是整块删掉（记下它在新文档里的位置），多出来的新块是整块新加
pub(in crate::workspace) fn change_diff(old: &Layout<'_>, old_norm: &str, new: &RichDoc, pairs: &[(usize, usize)]) -> ChangeDiff {
    let mut out = ChangeDiff::default();
    let (old_len, new_len) = (old.doc.blocks.len(), new.blocks.len());
    let (mut po, mut pn) = (0usize, 0usize);
    let mut excerpt_deleted: Option<String> = None;
    // 整篇改写时每个旧块都可能要和很多新块比，在界面线程上算，得有个上限：
    // 找配对用一份，配上之后标出改动处另用一份，前者用完了后者还在
    let (mut search_budget, mut mark_budget) = (12_000_000usize, 30_000_000usize);
    for &(o, n) in pairs.iter().chain(std::iter::once(&(old_len, new_len))) {
        let (olds, news) = (po..o.max(po), pn..n.max(pn));
        let old_texts: Vec<String> = olds.clone().map(|oi| block_text(&old.doc, oi, Some(old.block_markdown(old_norm, oi)))).collect();
        let new_texts: Vec<String> = news
            .clone()
            .map(|ni| board_text(&new.blocks[ni]).unwrap_or_else(|| new.leaf_rendered_text(LeafAddr::Block(ni))))
            .collect();
        // 两个对齐点之间：按顺序给每个旧块找后面第一个足够像的新块配对，找不到就是整块删掉；没配上的新块是整块新加
        let mut next_new = 0usize;
        // 两边都有上千块要配时只往后找一段，免得比较次数按平方涨
        let reach = (1_000_000 / old_texts.len().max(1)).max(50);
        let mut inserted_new: Vec<usize> = Vec::new();
        let ghosts_before = out.ghosts.len();
        let bags = word_diff::word_bags(old_texts.iter().chain(&new_texts));
        let (old_bags, new_bags) = bags.split_at(old_texts.len());
        for (t, old_text) in old_texts.iter().enumerate() {
            let oi = olds.start + t;
            let found = (next_new..new_texts.len().min(next_new + reach)).find_map(|k| {
                // 连共有的词都不够多，就不用逐词对比了
                let bound = old_bags[t].similarity_bound(&new_bags[k]);
                if bound < 0.3 {
                    return None;
                }
                if search_budget < word_diff::LCS_CELLS {
                    // 预算用完：共有的词占大多数就当是同一块
                    return (bound >= 0.6).then(|| (k, word_diff::diff_words_within(old_text, &new_texts[k], &mut mark_budget)));
                }
                let d = word_diff::diff_words_within(old_text, &new_texts[k], &mut search_budget);
                (word_diff::similarity(old_text, &new_texts[k], &d) >= 0.3).then_some((k, d))
            });
            match found {
                Some((k, d)) => {
                    inserted_new.extend(next_new..k);
                    next_new = k + 1;
                    let ni = news.start + k;
                    let new_text = new_texts[k].clone();
                    out.words_added += d.words_added;
                    out.words_removed += d.words_removed;
                    if out.excerpt.is_none()
                        && let Some(r) = d.inserted.first()
                    {
                        out.excerpt = Some((new_text[r.clone()].to_string(), false));
                    }
                    if excerpt_deleted.is_none()
                        && let Some(r) = d.deleted.first()
                    {
                        excerpt_deleted = Some(old_text[r.clone()].to_string());
                    }
                    out.blocks.push(BlockDiff {
                        block: new.blocks[ni].id(),
                        new_text,
                        inserted: d.inserted,
                        old_index: oi,
                        old_text: old_text.clone(),
                        deleted: d.deleted,
                        old: old_block(&old.doc, oi),
                    });
                }
                None => {
                    // 整块删掉：显示在新文档里它原来的位置上（前一个保留下来的块后面）
                    out.words_removed += word_diff::count_words(old_text);
                    if excerpt_deleted.is_none() {
                        excerpt_deleted = Some(old_text.clone());
                    }
                    let before = news.start + next_new;
                    let anchor = if before > 0 {
                        GhostAnchor::After(new.blocks[before - 1].id())
                    } else if let Some(first) = new.blocks.first() {
                        GhostAnchor::Before(first.id())
                    } else {
                        continue;
                    };
                    out.ghosts.push(GhostBlock { anchor, text: old_text.clone(), old: old_block(&old.doc, oi) });
                }
            }
        }
        inserted_new.extend(next_new..new_texts.len());
        // 表格没有自己的文字，配不上对；同一段里的旧表格和新表格按顺序一一对应，逐格比较
        let old_tables: Vec<OldBlock> = out.ghosts[ghosts_before..]
            .iter()
            .filter(|g| matches!(&*g.old.block, RichBlock::Table { .. }))
            .map(|g| g.old.clone())
            .collect();
        let new_tables = inserted_new.iter().map(|k| &new.blocks[news.start + k]).filter(|b| matches!(b, RichBlock::Table { .. }));
        for (o, n) in old_tables.iter().zip(new_tables) {
            diff_table_cells(&o.block, n, &mut mark_budget, &mut out.cells);
        }
        // 整块新加的新块：块标记就够了，不再逐字高亮
        for k in inserted_new {
            let text = &new_texts[k];
            out.words_added += word_diff::count_words(text);
            if out.excerpt.is_none() && !text.trim().is_empty() {
                out.excerpt = Some((text.clone(), false));
            }
        }
        po = o + 1;
        pn = n + 1;
    }
    if out.excerpt.is_none() {
        out.excerpt = excerpt_deleted.map(|t| (t, true));
    }
    if let Some((t, _)) = out.excerpt.as_mut() {
        let one_line = t.lines().next().unwrap_or_default().trim().to_string();
        *t = if one_line.chars().count() > 80 { one_line.chars().take(80).collect::<String>() + "…" } else { one_line };
    }
    out
}

fn canonical_display(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).map_or_else(|_| path.to_path_buf(), |p| PathBuf::from(paths::display(&p)))
}

/// 用户怎么答复确认卡片
pub(in crate::workspace) enum ConfirmAnswer {
    Allowed,
    Declined,
    TimedOut,
}

/// 等确认的最长时间：客户端的工具调用超时（Antigravity 默认 3 分钟）要远大于它
pub(in crate::workspace) const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

const UNSAVED_NOTE: &str = "The document has unsaved changes in Plume, so the edit was applied in the editor but not saved. The file on disk still has the old content.";

fn not_saved_note(reason: &dyn std::fmt::Display) -> String {
    format!("The edit was applied in the editor but was not saved ({reason}); the file on disk does not have it.")
}

impl ConfirmAnswer {
    pub(in crate::workspace) fn error(&self) -> Option<ToolError> {
        match self {
            Self::Allowed => None,
            Self::Declined => Some(ToolError::new("denied", "The user declined this operation in Plume.")),
            Self::TimedOut => Some(ToolError::new(
                "denied",
                "The user did not confirm this operation in Plume within 60 seconds, so it was not done.",
            )),
        }
    }
}

/// 一次修改要做的事：拼接，以及拼接所基于的文本和布局
struct Plan<'a> {
    layout: Layout<'a>,
    norm: String,
    splices: Vec<Splice>,
}

/// 需要在后台线程执行的纯磁盘 AI 工具作业（避免 `list_files` / `search` / 大文件读写阻塞 GPUI 主线程）
pub(in crate::workspace) struct AgentDiskJob {
    tool: String,
    args: Value,
    client: Option<String>,
    session: Option<u32>,
    env: HeadlessEnv,
    overlay: Vec<(PathBuf, String)>,
    log_dir: Option<PathBuf>,
}

impl AgentDiskJob {
    pub(in crate::workspace) fn execute(self) -> (AgentDiskMeta, Result<Value, ToolError>) {
        let ctx = Ctx {
            env: &self.env,
            client: self.client.as_deref(),
            log_dir: self.log_dir.as_deref(),
            mode: "live",
            overlay: &self.overlay,
            session: self.session,
        };
        let result = headless::call(&self.tool, &self.args, &ctx);
        let meta = AgentDiskMeta {
            tool: self.tool,
            args: self.args,
            client: self.client,
            session: self.session,
        };
        (meta, result)
    }
}

pub(in crate::workspace) struct AgentDiskMeta {
    tool: String,
    args: Value,
    client: Option<String>,
    session: Option<u32>,
}

pub(in crate::workspace) enum AgentCallOutcome {
    Ready(Result<Value, ToolError>),
    Disk(AgentDiskJob),
    Board(AgentBoardJob),
}

/// 读、画已打开文档里的白板：排版、检查、出图放到后台，画好再回界面线程写进文档
pub(in crate::workspace) struct AgentBoardJob {
    meta: AgentDiskMeta,
    job: BoardJob,
}

impl AgentBoardJob {
    pub(in crate::workspace) fn execute(self) -> (AgentDiskMeta, Result<BoardDone, ToolError>) {
        (self.meta, self.job.execute())
    }
}

impl MarkdownWorkspace {
    /// 开始执行一个工具调用（UI 线程）：内存/界面操作当场完成；纯磁盘读写与全库搜索打包为 [`AgentDiskJob`] 交由后台线程执行。
    pub(in crate::workspace) fn agent_begin_call(
        &mut self,
        tool: &str,
        args: &Value,
        client: Option<&str>,
        session: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AgentCallOutcome {
        if tool == STATUS_TOOL {
            return AgentCallOutcome::Ready(Ok(self.agent_status(window)));
        }
        if tool == SESSION_END_TOOL {
            if let Some(s) = session {
                self.agent.ended_sessions.insert(s);
                cx.notify();
            }
            return AgentCallOutcome::Ready(Ok(json!({})));
        }
        if !self.prefs.agent_enabled {
            return AgentCallOutcome::Ready(Err(headless::disabled_error()));
        }
        let empty = Map::new();
        let a = Args(args.as_object().unwrap_or(&empty));
        let progress = if tool == "report_progress" {
            match headless::progress_args(&a) {
                Ok(p) => Some(p),
                Err(err) => return AgentCallOutcome::Ready(Err(err)),
            }
        } else {
            None
        };
        if tools::is_known(tool) {
            self.note_agent_activity(client, tool, a.opt_str("path").ok().flatten(), progress.as_ref(), window, cx);
        }
        let env = self.agent_env();
        let log_dir = activity::default_dir();
        self.agent.last_edit = None;

        let make_job = |this: &Self, env: HeadlessEnv, log_dir: Option<PathBuf>| -> AgentDiskJob {
            let overlay = if tool == "search" { this.agent_open_texts(cx) } else { Vec::new() };
            AgentDiskJob {
                tool: tool.to_string(),
                args: args.clone(),
                client: client.map(str::to_string),
                session,
                env,
                overlay,
                log_dir,
            }
        };

        let result = match tool {
            "get_context" => Ok(self.agent_context(&env, cx)),
            "report_progress" => Ok(json!({ "shown": true })),
            "read_doc" => match a.str("path").and_then(|p| self.agent_target(p, &env)) {
                Ok(Some(ix)) => self.agent_read_open(ix, &a, cx),
                Ok(None) => return AgentCallOutcome::Disk(make_job(self, env, log_dir)),
                Err(err) => Err(err),
            },
            "read_board" | "draw_board" | "edit_board" => match a.str("path").and_then(|p| self.agent_target(p, &env)) {
                Ok(Some(ix)) => match self.agent_board_job(tool, ix, &a, cx) {
                    Ok(job) => {
                        let meta = AgentDiskMeta { tool: tool.to_string(), args: args.clone(), client: client.map(str::to_string), session };
                        return AgentCallOutcome::Board(AgentBoardJob { meta, job });
                    }
                    Err(err) => Err(err),
                },
                Ok(None) => return AgentCallOutcome::Disk(make_job(self, env, log_dir)),
                Err(err) => Err(err),
            },
            "edit_doc" | "replace_text" | "append_doc" => {
                match a.str("path").and_then(|p| self.agent_target(p, &env)) {
                    Ok(Some(ix)) => {
                        let result = self.agent_edit_open(tool, ix, &a, None, window, cx);
                        if let Some(dir) = log_dir.as_deref() {
                            activity::append(dir, &headless::log_entry("live", session, tool, client, &a, &result));
                        }
                        result
                    }
                    Ok(None) => return AgentCallOutcome::Disk(make_job(self, env, log_dir)),
                    Err(err) => Err(err),
                }
            }
            "open_doc" => self.agent_open_doc(&a, &env, window, cx),
            _ => return AgentCallOutcome::Disk(make_job(self, env, log_dir)),
        };
        if tools::is_known(tool) {
            self.agent_record(tool, client, session, &a, &result, progress);
        }
        cx.notify();
        AgentCallOutcome::Ready(result)
    }

    /// 后台磁盘作业完成后回到 UI 线程同步标签、目录树与活动记录。
    pub(in crate::workspace) fn agent_finish_disk_call(
        &mut self,
        meta: AgentDiskMeta,
        mut result: Result<Value, ToolError>,
        cx: &mut Context<Self>,
    ) -> Result<Value, ToolError> {
        let empty = Map::new();
        let a = Args(meta.args.as_object().unwrap_or(&empty));
        match meta.tool.as_str() {
            "create_doc" => {
                if let Ok(out) = &mut result {
                    let should_open = a.opt_bool("open").ok().flatten() != Some(false);
                    if should_open && let Some(path) = out["path"].as_str() {
                        self.agent_open_in_background(PathBuf::from(path), cx);
                    }
                    out["opened"] = json!(should_open);
                }
            }
            "rename_doc" => {
                if let Ok(out) = &result
                    && let (Some(from), Some(to)) = (out["path"].as_str(), out["new_path"].as_str())
                {
                    self.agent_after_rename(Path::new(from), Path::new(to), cx);
                }
            }
            "delete_doc" => {
                if let Ok(out) = &result
                    && let Some(path) = out["path"].as_str()
                {
                    self.agent_after_delete(Path::new(path), cx);
                }
            }
            _ => {}
        }
        if tools::is_known(&meta.tool) {
            self.agent_record(&meta.tool, meta.client.as_deref(), meta.session, &a, &result, None);
        }
        cx.notify();
        result
    }

    /// 标签里现在的内容（只读用）；源码模式下以编辑器里的源码为准
    fn agent_layout(&self, ix: usize, cx: &App) -> (Layout<'_>, String) {
        if ix == self.active_tab && self.mode != EditorViewMode::Wysiwyg {
            let text = self.current_markdown(cx);
            match Layout::parse(&text) {
                Some(layout) => (layout, text),
                None => Layout::from_doc(RichDoc::from_markdown(&text, None)),
            }
        } else {
            Layout::from_doc_ref(self.tab_doc(ix))
        }
    }

    /// 白板工具要放到后台做的部分。写入前后都在界面线程上，这里先挡掉明显写不进去的
    fn agent_board_job(&self, tool: &str, ix: usize, a: &Args, cx: &App) -> Result<BoardJob, ToolError> {
        if tool != "read_board" {
            let mut args = if tool == "draw_board" { board_ops::draw_args(a)? } else { board_ops::edit_args(a)? };
            if let Some(r) = args.board_ref()
                && let Some(canvas) = self.agent_canvas(ix, r, cx)?
            {
                self.agent_check_canvas(ix, &canvas, cx)?;
                args.use_canvas(canvas.read(cx).agent_board());
                return Ok(BoardJob::Write(args));
            }
            self.agent_check_writable(ix)?;
            if args.board_ref().is_some() {
                let (layout, norm) = self.agent_layout(ix, cx);
                args.look_up(&layout, &norm)?;
            }
            return Ok(BoardJob::Write(args));
        }
        let args = board_ops::read_board_args(a)?;
        let doc = self.tab_doc(ix);
        let r = a.opt_str("ref")?;
        if let Some(canvas) = self.agent_canvas(ix, r, cx)? {
            let found = Found::One { r: r.unwrap_or(OPEN_BOARD).to_string(), content: Content::Live(Box::new(canvas.read(cx).agent_board())) };
            return Ok(BoardJob::Read { found, args, meta: self.agent_canvas_meta(ix, &canvas, cx) });
        }
        let (layout, norm) = self.agent_layout(ix, cx);
        let found = board_ops::find(&layout, &norm, r)?;
        let path = doc.file_path.as_deref().map(|p| paths::display(&canonical_display(p)));
        Ok(BoardJob::Read { found, args, meta: json!({ "path": path, "mode": "live", "unsaved": doc.dirty }) })
    }

    /// `r` 指的白板正在这个标签上打开着时，是哪个画布。没写 `r` 就是打开着的这块
    fn agent_canvas(&self, ix: usize, r: Option<&str>, cx: &App) -> Result<Option<Entity<WhiteboardSession>>, ToolError> {
        let Some((canvas, block)) = (ix == self.active_tab).then(|| self.open_whiteboard()).flatten() else {
            if r == Some(OPEN_BOARD) {
                return Err(ToolError::invalid("No whiteboard of this document is open in Plume; pass the `ref` of its block"));
            }
            return Ok(None);
        };
        if let Some(r) = r.filter(|r| *r != OPEN_BOARD) {
            let (layout, norm) = self.agent_layout(ix, cx);
            let index = layout.resolve_ref(&norm, r)?;
            // 源码模式下白板编辑器开不起来，块 ID 和内存文档是同一份
            if block.is_none_or(|block| layout.doc.blocks[index].id() != block) {
                return Ok(None);
            }
        }
        Ok(Some(canvas))
    }

    fn agent_canvas_meta(&self, ix: usize, canvas: &Entity<WhiteboardSession>, cx: &App) -> Value {
        let path = self.tab_doc(ix).file_path.as_deref().map(|p| paths::display(&canonical_display(p)));
        json!({ "path": path, "mode": "canvas", "unsaved": self.tab_doc(ix).dirty || canvas.read(cx).unsaved() })
    }

    /// 现在能不能往打开着的画布上写
    fn agent_check_canvas(&self, ix: usize, canvas: &Entity<WhiteboardSession>, cx: &App) -> Result<(), ToolError> {
        if let Some(p) = self.tab_doc(ix).file_path.as_deref() {
            paths::ensure_writable(p)?;
        }
        let canvas = canvas.read(cx);
        if canvas.agent_busy() {
            return Err(ToolError::new("busy", "The user is drawing or typing on this whiteboard. Retry in a few seconds."));
        }
        if self.prefs.agent_strict_unsaved && (self.tab_doc(ix).dirty || canvas.user_changed()) {
            return Err(ToolError::new(
                "unsaved_conflict",
                "The user has unsaved changes on this whiteboard, and Plume is set to refuse AI edits in that case. Ask the user to finish the whiteboard, then retry.",
            ));
        }
        Ok(())
    }

    /// 把画好、改好的写到打开着的画布上。后台画图期间画布可能又变了，所以在现在的内容上重新做一遍
    fn agent_edit_canvas(&mut self, ix: usize, a: &Args, client: Option<&str>, drawn: Box<Drawn>, cx: &mut Context<Self>) -> Result<Value, ToolError> {
        let canvas = self.agent_canvas(ix, a.opt_str("ref")?, cx)?.ok_or_else(closed_meanwhile)?;
        self.agent_check_canvas(ix, &canvas, cx)?;
        if drawn.replaces() && !canvas.read(cx).agent_board().replaceable() {
            return Err(board_ops::edited_by_user());
        }
        let notice = Self::locale(cx).format("wb_agent_changed", "client", &friendly_client_name(client));
        let done = canvas.update(cx, |canvas, cx| canvas.agent_revise(drawn.revision(), notice, cx)).map_err(board_ops::not_changed)?;
        let mut out = self.agent_canvas_meta(ix, &canvas, cx);
        out["changed_count"] = json!(1);
        out["saved"] = json!(false);
        out["note"] = json!("Changed on the whiteboard the user has open; it goes into the document together with their own changes when they close the whiteboard. They can undo it with one Ctrl+Z.");
        Ok(drawn.finish_live(done, out))
    }

    /// 后台画好（读好）之后回到界面线程：画好的图写进文档。期间标签可能关了或切走了，重新找一遍
    pub(in crate::workspace) fn agent_finish_board_call(
        &mut self,
        meta: AgentDiskMeta,
        done: Result<BoardDone, ToolError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, ToolError> {
        let empty = Map::new();
        let a = Args(meta.args.as_object().unwrap_or(&empty));
        let result = match done {
            Ok(BoardDone::Read(value)) => Ok(value),
            Ok(BoardDone::Drawn(drawn)) => match a.str("path").and_then(|p| self.agent_target(p, &self.agent_env())) {
                Ok(Some(ix)) if drawn.live() => self.agent_edit_canvas(ix, &a, meta.client.as_deref(), drawn, cx),
                Ok(Some(ix)) => self.agent_edit_open(&meta.tool, ix, &a, Some(&drawn), window, cx).map(|mut out| {
                    drawn.finish(&mut out);
                    out
                }),
                Ok(None) => Err(closed_meanwhile()),
                Err(err) => Err(err),
            },
            Err(err) => Err(err),
        };
        if tools::is_write(&meta.tool)
            && let Some(dir) = activity::default_dir()
        {
            activity::append(&dir, &headless::log_entry("live", meta.session, &meta.tool, meta.client.as_deref(), &a, &result));
        }
        self.agent_record(&meta.tool, meta.client.as_deref(), meta.session, &a, &result, None);
        cx.notify();
        result
    }

    /// 设置要求先确认这次调用时，把请求放到编辑区底部的审阅条上，返回请求编号和答复通道
    pub(in crate::workspace) fn agent_ask_confirmation(
        &mut self,
        tool: &str,
        args: &Value,
        client: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(u64, oneshot::Receiver<bool>)> {
        if tool.starts_with("__") || !self.prefs.agent_enabled || !self.prefs.agent_confirm.requires(tool) {
            return None;
        }
        let locale = Self::locale(cx);
        let name_of = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(|p| Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned()))
                .unwrap_or_default()
        };
        let what = match tool {
            "create_doc" => locale.text("agent_confirm_create"),
            "rename_doc" => locale.text("agent_confirm_rename"),
            "delete_doc" => locale.text("agent_confirm_delete"),
            _ => locale.text("agent_confirm_edit"),
        }
        .replace("{name}", &name_of("path"))
        .replace("{new}", &name_of("new_path"));
        let client = friendly_client_name(client);

        self.agent.confirm_seq += 1;
        let key = self.agent.confirm_seq;
        let (tx, rx) = oneshot::channel();
        // 上一个请求还挂着（不该发生：调用是排队执行的）就算拒绝
        if let Some(old) = self.agent.confirm.take() {
            old.answer(false);
        }
        if !window.is_window_active() {
            // 窗口在后台时发一条系统通知，免得用户看不到、白等 60 秒；答复仍在窗口里的审阅条上
            let title = locale.format("agent_confirm_title", "client", &client);
            window.push_notification(Notification::warning(what.clone()).title(title).system(), cx);
        }
        self.agent.confirm = Some(PendingConfirm { key, client, what, reply: Rc::new(RefCell::new(Some(tx))) });
        // 审阅条只在编辑区显示：在主页或设置页上就把请求放到右侧面板里
        if self.show_home {
            self.set_agent_panel_open(true, window, cx);
        }
        cx.notify();
        Some((key, rx))
    }

    /// 审阅条上点了允许或拒绝
    pub(in crate::workspace) fn agent_answer_confirm(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(c) = self.agent.confirm.take() {
            c.answer(allow);
            cx.notify();
        }
    }

    /// 请求超时：从审阅条上撤下（只撤这一个）
    pub(in crate::workspace) fn agent_clear_confirm(&mut self, key: u64, cx: &mut Context<Self>) {
        if self.agent.confirm.as_ref().is_some_and(|c| c.key == key) {
            self.agent.confirm = None;
            cx.notify();
        }
    }

    /// 用户拒绝或没在时限内确认：记一条失败的活动
    pub(in crate::workspace) fn agent_note_declined(
        &mut self,
        tool: &str,
        args: &Value,
        client: Option<&str>,
        session: Option<u32>,
        err: &ToolError,
    ) {
        let empty = Map::new();
        let a = Args(args.as_object().unwrap_or(&empty));
        let result = Err(ToolError::new(err.code, err.message.clone()));
        if let Some(dir) = activity::default_dir() {
            activity::append(&dir, &headless::log_entry("live", session, tool, client, &a, &result));
        }
        self.agent_record(tool, client, session, &a, &result, None);
    }

    /// 记一条活动（活动页显示）
    fn agent_record(
        &mut self,
        tool: &str,
        client: Option<&str>,
        session: Option<u32>,
        a: &Args,
        result: &Result<Value, ToolError>,
        progress: Option<headless::Progress>,
    ) {
        let mut item = AgentLogItem::new(tool, "live", friendly_client_name(client), session);
        let mut review = None;
        let display = |s: &str| PathBuf::from(s);
        match result {
            Ok(out) => {
                item.path = out["path"].as_str().map(display).or_else(|| a.opt_str("path").ok().flatten().map(display));
                item.new_path = out["new_path"].as_str().map(display);
                item.changed = out["changed_count"].as_u64().or_else(|| out["replaced"].as_u64());
                item.removed = out["removed_count"].as_u64();
                item.saved = out["saved"].as_bool();
                item.trace = self.agent.last_edit.take();
                if let Some(d) = item.trace.as_ref().and_then(|t| t.diff.as_ref()) {
                    item.words = Some((d.words_added, d.words_removed));
                    item.excerpt = d.excerpt.clone();
                }
                review = item.trace.clone().filter(|t| {
                    !t.source_mode && (!t.blocks.is_empty() || t.diff.as_ref().is_some_and(|d| !d.ghosts.is_empty()))
                });
            }
            Err(err) => {
                item.ok = false;
                item.code = Some(err.code.to_string());
                item.path = a.opt_str("path").ok().flatten().map(display);
            }
        }
        item.progress_done = progress.as_ref().is_some_and(|p| p.done);
        item.message = progress.map(|p| p.message);
        let client_name = item.client.clone();
        let saved = item.saved == Some(true);
        self.agent.push_item(item);
        // 改了已打开的标签：正文里标出来等用户审阅（只删了整块时，标在删掉的内容旁边那块上）
        if let Some(mut t) = review {
            let mut anchors = Vec::new();
            if let Some(d) = &t.diff {
                for g in &d.ghosts {
                    let (GhostAnchor::Before(id) | GhostAnchor::After(id)) = g.anchor;
                    if !t.blocks.contains(&id) {
                        t.blocks.push(id);
                        anchors.push(id);
                    }
                }
            }
            self.agent.reviews.push(ReviewChange {
                item_id: self.agent.next_item_id - 1,
                tab_id: t.tab_id,
                client: client_name,
                blocks: t.blocks,
                revision: t.revision,
                undo_depth: t.undo_depth,
                saved,
                diff: t.diff.unwrap_or_default(),
                anchors,
            });
        }
    }

    /// 允许访问的范围：当前工作区和用户登记过的工作区（打开着的文件另外放行，见 `agent_target`）
    fn agent_env(&self) -> HeadlessEnv {
        let mut roots: Vec<PathBuf> = self.folder_root.iter().cloned().collect();
        roots.extend(self.prefs.workspaces.iter().map(PathBuf::from));
        HeadlessEnv {
            roots: paths::canonical_roots(roots),
            new_file_crlf: self.prefs.default_line_ending == storage::DefaultLineEnding::Crlf,
            enabled: self.prefs.agent_enabled,
            // 窗口里已经确认过（见 `agent_needs_confirmation`）
            confirm: storage::AgentConfirmLevel::Relaxed,
        }
    }

    /// 已加载标签的内存内容（路径已规范化）
    fn agent_open_texts(&self, cx: &App) -> Vec<(PathBuf, String)> {
        (0..self.tabs.len())
            .filter(|&ix| ix == self.active_tab || !self.tabs[ix].is_lazy())
            .filter_map(|ix| {
                let path = self.tab_doc(ix).file_path.as_deref()?;
                let canon = std::fs::canonicalize(path).ok()?;
                let text = if ix == self.active_tab { self.current_markdown(cx) } else { self.tabs[ix].doc.to_markdown() };
                Some((canon, text))
            })
            .collect()
    }

    /// 找到工具要操作的已加载标签。返回 `None` 表示文件没打开（或还没加载），走磁盘。
    /// 打开着的文件即使不在工作区里也放行（设计文档 9.2：“和当前打开的文件”）。
    fn agent_target(&self, arg: &str, env: &HeadlessEnv) -> Result<Option<usize>, ToolError> {
        let given = Path::new(arg.trim());
        let loaded = |ix: usize| ix == self.active_tab || !self.tabs[ix].is_lazy();
        let find = |target: &Path| -> Option<usize> {
            let target = canonical_display(target);
            (0..self.tabs.len()).find(|&ix| {
                self.tab_doc(ix)
                    .file_path
                    .as_deref()
                    .or(self.tabs[ix].lazy_path())
                    .is_some_and(|p| sidebar::same_path(&canonical_display(p), &target))
            })
        };
        if given.is_absolute()
            && let Some(ix) = find(given)
        {
            return Ok(loaded(ix).then_some(ix));
        }
        let path = paths::resolve_existing_markdown(arg, &env.roots)?;
        Ok(find(&path).filter(|&ix| loaded(ix)))
    }

    fn agent_status(&self, window: &Window) -> Value {
        let open: Vec<String> = (0..self.tabs.len())
            .filter_map(|ix| self.tab_doc(ix).file_path.clone().or_else(|| self.tabs[ix].lazy_path().map(Path::to_path_buf)))
            .map(|p| canonical_display(&p).to_string_lossy().into_owned())
            .collect();
        json!({
            "workspace_root": self.folder_root.as_deref().map(|r| canonical_display(r).to_string_lossy().into_owned()),
            "open_files": open,
            "active": window.is_window_active(),
            "last_active_ms": self.agent.last_active_ms,
        })
    }

    fn agent_context(&self, env: &HeadlessEnv, cx: &App) -> Value {
        let tabs: Vec<Value> = (0..self.tabs.len())
            .map(|ix| {
                let doc = self.tab_doc(ix);
                let path = doc.file_path.clone().or_else(|| self.tabs[ix].lazy_path().map(Path::to_path_buf));
                json!({
                    "path": path.as_deref().map(|p| paths::display(&canonical_display(p))),
                    "title": self.tab_title(ix, Self::locale(cx)),
                    "unsaved": ix == self.active_tab && doc.dirty || !self.tabs[ix].is_lazy() && doc.dirty,
                    "active": ix == self.active_tab && !self.show_home,
                    "source_mode": ix == self.active_tab && self.mode != EditorViewMode::Wysiwyg,
                })
            })
            .collect();
        let selection = (!self.show_home && self.mode == EditorViewMode::Wysiwyg)
            .then_some(self.cursor_leaf)
            .flatten()
            .and_then(|leaf| {
                let i = leaf.block_index();
                self.doc.blocks.get(i).map(|b| json!({ "path": self.doc.file_path.as_deref().map(|p| paths::display(&canonical_display(p))), "block_ref": block_ref(i, b) }))
            });
        let canvas = (!self.show_home).then(|| self.open_whiteboard()).flatten().map(|(_, block)| {
            let at = block.and_then(|block| self.doc.blocks.iter().position(|b| b.id() == block));
            json!({
                "path": self.doc.file_path.as_deref().map(|p| paths::display(&canonical_display(p))),
                "ref": OPEN_BOARD,
                "block_ref": at.map(|i| block_ref(i, &self.doc.blocks[i])),
            })
        });
        json!({
            "open_whiteboard": canvas,
            "plume_version": env!("CARGO_PKG_VERSION"),
            "mode": "live",
            "workspaces": env.roots.iter().map(|r| paths::display(r)).collect::<Vec<_>>(),
            "workspace_root": self.folder_root.as_deref().map(|r| paths::display(&canonical_display(r))),
            "open_tabs": tabs,
            "selection": selection,
        })
    }

    fn agent_read_open(&self, ix: usize, a: &Args, cx: &App) -> Result<Value, ToolError> {
        let ra = headless::read_args(a)?;
        let doc = self.tab_doc(ix);
        let path = doc.file_path.clone().unwrap_or_default();
        let source_mode = ix == self.active_tab && self.mode != EditorViewMode::Wysiwyg;
        let text = if source_mode { self.current_markdown(cx) } else { doc.to_markdown() };
        let meta = json!({
            "mode": "live",
            "unsaved": doc.dirty,
            "bytes": text.len(),
            "line_ending": if doc.file_format.crlf { "crlf" } else { "lf" },
            "bom": doc.file_format.bom,
        });
        // 所见即所得：块引用按内存文档算，和之后 edit_doc 定位用的同一份；源码模式按源码解析
        headless::read_output(&canonical_display(&path), &text, (!source_mode).then_some(doc), &ra, meta)
    }

    /// 把一次修改换算成拼接
    fn agent_plan<'a>(tool: &str, a: &Args, board: Option<&Drawn>, layout: Layout<'a>, norm: String) -> Result<Plan<'a>, ToolError> {
        let splices = match (board, tool) {
            (Some(board), _) => board.splices(&layout, &norm)?,
            (None, "edit_doc") => {
                let edits = headless::parse_edits(a.get("edits"))?;
                doc_ops::block_edits_to_splices(&layout, &norm, &edits)?
            }
            (None, "replace_text") => doc_ops::replace_text_splices(
                &norm,
                a.str("old_text")?,
                a.str("new_text")?,
                a.opt_usize("expected_count")?.unwrap_or(1).max(1),
            )?,
            _ => vec![doc_ops::append_splice(&layout, &norm, a.str("markdown")?, a.opt_str("after_heading")?)?],
        };
        Ok(Plan { layout, norm, splices })
    }

    /// 这个标签现在能不能让 AI 写：文件类型、用户是不是正在输入或画白板、未保存时的设置
    fn agent_check_writable(&self, ix: usize) -> Result<(), ToolError> {
        let active = ix == self.active_tab;
        // 与无界面模式保持一致：即使已打开非 .md/.markdown 文件（如 .txt/.mdx），AI 写操作仍必须拒绝
        if let Some(p) = self.tab_doc(ix).file_path.as_deref() {
            paths::ensure_writable(p)?;
        }
        if active && self.ime_marked_range.is_some() {
            return Err(ToolError::new("busy", "The user is typing with an input method in this document. Retry in a few seconds."));
        }
        if active && self.whiteboard_editor.is_some() {
            return Err(ToolError::new(
                "busy",
                "The user has a whiteboard open in this document, so its text cannot be changed until they close it. To change the \
                 open whiteboard itself, use `edit_board`, or `draw_board` with `position: \"add\"`, both with `ref: \"open\"`.",
            ));
        }
        if self.prefs.agent_strict_unsaved && self.tab_doc(ix).dirty {
            return Err(ToolError::new(
                "unsaved_conflict",
                "The document has unsaved changes in Plume, and Plume is set to refuse AI edits to documents with unsaved changes. Ask the user to save or discard their changes, then retry.",
            ));
        }
        Ok(())
    }

    /// `board` 是 `draw_board` 已经画好的图
    fn agent_edit_open(
        &mut self,
        tool: &str,
        ix: usize,
        a: &Args,
        board: Option<&Drawn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, ToolError> {
        self.agent_check_writable(ix)?;
        let active = ix == self.active_tab;
        if active && self.mode != EditorViewMode::Wysiwyg {
            return self.agent_edit_source(tool, a, board, window, cx);
        }
        let path = self.tab_doc(ix).file_path.clone();
        let (rebuilt, mut out, pairs, diff, changed) = {
            let doc = self.tab_doc(ix);
            let (layout, norm) = Layout::from_doc_ref(doc);
            let plan = Self::agent_plan(tool, a, board, layout, norm)?;
            let (rebuilt, new_norm, pairs) = doc_ops::rebuild(&plan.layout.doc, &plan.norm, &plan.splices);
            let mut out = doc_ops::change_summary_with(&plan.layout.doc, &rebuilt, &pairs);
            out["path"] = json!(path.as_deref().map(|p| paths::display(&canonical_display(p))));
            out["mode"] = json!("live");
            if tool == "replace_text" {
                out["replaced"] = json!(plan.splices.len());
            }
            if new_norm == plan.norm {
                out["saved"] = json!(!doc.dirty);
                out["note"] = json!("The document already had this content; nothing changed.");
                return Ok(out);
            }
            let diff = Rc::new(change_diff(&plan.layout, &plan.norm, &rebuilt, &pairs));
            let kept: HashSet<usize> = pairs.iter().map(|&(_, n)| n).collect();
            let changed: HashSet<u64> =
                (0..rebuilt.blocks.len()).filter(|n| !kept.contains(n)).map(|n| rebuilt.blocks[n].id()).collect();
            (rebuilt, out, pairs, diff, changed)
        };
        let tab_id = self.tabs[ix].id;

        let was_dirty = self.tab_doc(ix).dirty;
        self.adopt_rebuilt_doc(ix, rebuilt, &pairs, cx);

        let failed = match path.as_deref() {
            Some(p) if !was_dirty => self.agent_save_tab(ix, p, cx).err().map(|e| not_saved_note(&e)),
            _ => Some(UNSAVED_NOTE.to_string()),
        };
        out["saved"] = json!(failed.is_none());
        if let Some(note) = failed {
            out["note"] = json!(note);
        }
        // 按文档里的顺序记下改过的块（审阅条按这个顺序逐处跳）
        let ordered: Vec<u64> =
            self.tab_doc(ix).blocks.iter().map(|b| b.id()).filter(|id| changed.contains(id)).collect();
        self.agent.last_edit = Some(EditTrace {
            tab_id,
            revision: self.tab_doc(ix).revision,
            undo_depth: self.tab_doc(ix).undo_depth(),
            blocks: ordered,
            source_mode: false,
            diff: Some(diff),
        });
        self.agent.flash = Some(AgentFlash { tab_id, blocks: changed, started: Instant::now(), reduced_motion: cx.reduce_motion() });
        window.refresh();
        Ok(out)
    }

    /// 用 [`doc_ops::rebuild`] 得到的新文档换掉一个已加载标签的正文，记一步撤销。
    /// 光标跟着块走：所在块没变就原地不动，被改掉了就落到改动处开头
    pub(in crate::workspace) fn adopt_rebuilt_doc(&mut self, ix: usize, rebuilt: RichDoc, pairs: &[(usize, usize)], cx: &mut Context<Self>) {
        let active = ix == self.active_tab;
        let new_len = rebuilt.blocks.len();
        if active {
            // 撤销时光标回到用户原来的位置
            self.sync_doc_cursor();
        }
        let doc = if active { &mut self.doc } else { &mut self.tabs[ix].doc };
        doc.push_undo();
        let old = doc.adopt_content(rebuilt);
        doc.dirty = true;
        cx.background_executor().spawn(async move { drop(old) }).detach();
        self.tabs[ix].preview = false;
        if active {
            if let Some(leaf) = self.cursor_leaf {
                let (new_leaf, exact) = remap_leaf(leaf, pairs, new_len);
                let anchor = self.anchor_leaf.map(|l| remap_leaf(l, pairs, new_len));
                self.cursor_leaf = Some(new_leaf);
                if exact && anchor.is_none_or(|(_, e)| e) {
                    self.anchor_leaf = anchor.map(|(l, _)| l);
                } else {
                    self.anchor_leaf = None;
                    self.cursor_anchor = 0;
                    self.cursor_head = Caret::new(0);
                }
            }
            self.clamp_cursor_after_doc_change();
            self.sync_doc_cursor();
            self.refresh_search(cx);
        } else {
            self.tabs[ix].remap_cursor(&|leaf| remap_leaf(leaf, pairs, new_len));
        }
    }

    /// 停在主页且源码编辑器已清空：先载入，算出的偏移才和编辑器里的文本对得上；改完再排一次主页回收
    pub(in crate::workspace) fn load_parked_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.parked.is_some() {
            self.ensure_source_loaded(window, cx);
            if self.show_home {
                self.memory.home_idle_trimmed = false;
                self.schedule_memory_reclaim(ReclaimTier::HomeIdle, window, cx);
            }
        }
    }

    /// 把一批拼接合成一次替换交给源码编辑器（一步撤销），用户的选区按偏移挪回去。返回新文本
    pub(in crate::workspace) fn splice_source_editor(&mut self, norm: &str, splices: &[Splice], window: &mut Window, cx: &mut Context<Self>) -> String {
        let (_, new_text) = doc_ops::Source::from_text(norm.to_string()).apply(splices);
        // [start, end) 换成新文本里对应的那段
        let start = splices.first().map_or(0, |s| s.range.start);
        let end = splices.last().map_or(0, |s| s.range.end);
        let delta = new_text.len() as isize - norm.len() as isize;
        let new_end = (end as isize + delta) as usize;
        let replacement = new_text[start..new_end].to_string();
        self.source_editor.update(cx, |ed, cx| {
            let user = ed.selections();
            ed.set_selected_range(start..end, cx);
            ed.replace(replacement, window, cx);
            let shift = |pos: usize| {
                if pos <= start {
                    pos
                } else if pos >= end {
                    (pos as isize + delta) as usize
                } else {
                    new_end
                }
            };
            ed.set_selections(user.into_iter().map(|(r, rev)| (shift(r.start)..shift(r.end), rev)).collect(), cx);
        });
        new_text
    }

    /// 源码模式的当前标签：在源码文本上拼接
    fn agent_edit_source(
        &mut self,
        tool: &str,
        a: &Args,
        board: Option<&Drawn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, ToolError> {
        self.load_parked_source(window, cx);
        let text = self.current_markdown(cx);
        let layout = match Layout::parse(&text) {
            Some(l) => l,
            None if tool == "replace_text" => Layout::from_doc(RichDoc::from_markdown(&text, None)).0,
            None => return Err(headless::unmappable()),
        };
        let path = self.doc.file_path.clone();
        let plan = Self::agent_plan(tool, a, board, layout, text)?;
        let (_, new_text) = doc_ops::Source::from_text(plan.norm.clone()).apply(&plan.splices);
        let mut out = doc_ops::change_summary(&plan.layout.doc, &new_text);
        out["path"] = json!(path.as_deref().map(|p| paths::display(&canonical_display(p))));
        out["mode"] = json!("live");
        if new_text == plan.norm {
            out["saved"] = json!(!self.doc.dirty);
            out["note"] = json!("The document already had this content; nothing changed.");
            return Ok(out);
        }
        let was_dirty = self.doc.dirty;
        let new_text = self.splice_source_editor(&plan.norm, &plan.splices, window, cx);
        let failed = match path.as_deref() {
            Some(p) if !was_dirty => {
                if tabs::file_disk_stamp(p) == self.active_disk_stamp {
                    history::write_detached(p, fileio::encode(&self.meeting_merged_markdown(&new_text, cx), self.doc.file_format)).err().map(|e| not_saved_note(&e))
                } else {
                    Some(not_saved_note(&"the file was changed on disk by another program"))
                }
            }
            _ => Some(UNSAVED_NOTE.to_string()),
        };
        let saved = failed.is_none();
        if saved && let Some(p) = path.as_deref() {
            let id = self.tabs[self.active_tab].id;
            self.set_tab_disk_stamp(id, tabs::file_disk_stamp(p));
            storage::clear_recovery_for(Some(&p.to_string_lossy()));
            // 编辑器的修改事件稍后才到，会把文档标成未保存；到时仍停留在同一标签且内容一致才清掉
            let saved_text = new_text.clone();
            cx.defer_in(window, move |this, _window, cx| {
                if this.active_tab_id() == id
                    && this.mode != EditorViewMode::Wysiwyg
                    && this.current_markdown(cx) == saved_text
                {
                    this.doc.dirty = false;
                    cx.notify();
                }
            });
        }
        out["saved"] = json!(saved);
        if let Some(note) = failed {
            out["note"] = json!(note);
        }
        self.agent.last_edit = Some(EditTrace {
            tab_id: self.tabs[self.active_tab].id,
            revision: 0,
            undo_depth: 0,
            blocks: Vec::new(),
            source_mode: true,
            diff: None,
        });
        Ok(out)
    }

    /// 磁盘上的文件被别的程序改过时不写，免得把那边的修改盖掉；标签留在未保存状态，由冲突提示交给用户处理。
    /// 写盘并把标签记成已保存（磁盘快照跟着更新，免得 `disk_sync` 把自己的写入当成外部修改）
    pub(in crate::workspace) fn agent_save_tab(&mut self, ix: usize, path: &Path, cx: &App) -> std::io::Result<()> {
        if tabs::file_disk_stamp(path) != self.tab_disk_stamp(ix) {
            return Err(std::io::Error::other("the file was changed on disk by another program"));
        }
        let doc = self.tab_doc(ix);
        let mut content = doc.to_markdown();
        if ix == self.active_tab {
            content = self.meeting_merged_markdown(&content, cx);
        }
        history::write_detached(path, fileio::encode(&content, doc.file_format))?;
        let id = self.tabs[ix].id;
        self.set_tab_disk_stamp(id, tabs::file_disk_stamp(path));
        storage::clear_recovery_for(Some(&path.to_string_lossy()));
        self.tabs[ix].forget_recovery();
        if ix == self.active_tab {
            self.doc.dirty = false;
            self.last_recovery_hash = None;
            self.last_recovery_rev = None;
        } else {
            self.tabs[ix].doc.dirty = false;
        }
        Ok(())
    }

    /// 新建的文档在后台标签里打开（延迟加载，不抢焦点、不切标签）
    fn agent_open_in_background(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.find_tab_by_path(&path).is_some() {
            return;
        }
        let id = self.alloc_tab_id();
        let at = (self.active_tab + 1).min(self.tabs.len());
        self.tabs.insert(at, tabs::DocTab::lazy(id, path));
        self.save_session();
        self.refresh_workspace_tree(None, cx);
    }

    fn agent_after_rename(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        // 标签和按路径存的恢复数据、最近文件都跟着挪
        self.after_entry_moved(from, to, cx);
        if let Some(ix) = self.find_tab_by_path(to) {
            let id = self.tabs[ix].id;
            self.set_tab_disk_stamp(id, tabs::file_disk_stamp(to));
        }
        self.refresh_workspace_tree(None, cx);
    }

    fn agent_after_delete(&mut self, path: &Path, cx: &mut Context<Self>) {
        // 打开着的标签保留内存里的正文，标签名划掉（和在目录树里删除一样）
        self.detach_deleted_tabs(path, cx);
        self.save_session();
        self.prefs.forget_files(path);
        storage::save_prefs(&self.prefs);
        self.refresh_workspace_tree(None, cx);
    }

    fn agent_open_doc(&mut self, a: &Args, env: &HeadlessEnv, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, ToolError> {
        let arg = a.str("path")?;
        let r = a.opt_str("ref")?;
        let path = match self.agent_target(arg, env)? {
            Some(ix) => self.tab_doc(ix).file_path.clone().unwrap_or_default(),
            None => paths::resolve_existing_markdown(arg, &env.roots)?,
        };
        let path = canonical_display(&path);
        self.open_file_from_path(path.clone(), window, cx);
        // 不抢焦点（设计文档 7.2）：用户可能正在 AI 客户端里打字，抢过来会把字打进文档。
        // 窗口在后台时只让任务栏按钮闪烁
        if !window.is_window_active() {
            crate::platform::flash_taskbar(window);
        }
        let mut out = json!({ "path": paths::display(&path), "mode": "live", "opened": true });
        if let Some(r) = r {
            // 文件可能在后台异步加载；已经是当前文档时直接定位
            let current = self.doc.file_path.as_deref().is_some_and(|p| sidebar::same_path(&canonical_display(p), &path));
            if current && self.mode == EditorViewMode::Wysiwyg {
                let index = {
                    let (layout, norm) = Layout::from_doc_ref(&self.doc);
                    layout.resolve_ref(&norm, r)?
                };
                self.agent_reveal_block(index, window, cx);
            } else {
                out["note"] = json!("The document is opening; scrolling to the block was skipped.");
            }
        }
        Ok(out)
    }

    /// 滚动到第 `index` 块并闪一下
    fn agent_reveal_block(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.doc.blocks.get(index) else {
            return;
        };
        let id = block.id();
        let leaf = LeafAddr::Block(index);
        self.pending_scroll_leaf = Some((leaf, Some(0.3)));
        let tab_id = self.tabs[self.active_tab].id;
        self.agent.flash = Some(AgentFlash {
            tab_id,
            blocks: HashSet::from([id]),
            started: Instant::now(),
            reduced_motion: cx.reduce_motion(),
        });
        window.refresh();
    }

    /// 记下这次操作（审阅条显示“正在修改”和进度），过一阵没有新调用就自动收起
    fn note_agent_activity(
        &mut self,
        client: Option<&str>,
        tool: &str,
        path: Option<&str>,
        progress: Option<&headless::Progress>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = friendly_client_name(client);
        self.agent.used_this_run = true;
        let previous = self.agent.activity.take();
        // 进度跟着同一个客户端的后续操作一起显示，直到报了“完成”
        let progress = match progress {
            Some(p) => Some(ProgressNote { message: p.message.clone(), step: p.step, total: p.total, done: p.done }),
            None => previous.filter(|a| a.client == client).and_then(|a| a.progress).filter(|p| !p.done),
        };
        let file = path.and_then(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned());
        self.agent.activity = Some(AgentActivity {
            client,
            writing: tools::is_write(tool),
            file: if tool == "report_progress" { None } else { file },
            progress,
            at: Instant::now(),
        });
        self.agent.activity_epoch = self.agent.activity_epoch.wrapping_add(1);
        let epoch = self.agent.activity_epoch;
        for delay in [ACTIVE_FOR, PROGRESS_FOR] {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay + Duration::from_millis(50)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.agent.activity_epoch == epoch {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// 某块当前的 AI 修改闪烁强度
    pub(in crate::workspace) fn agent_flash_intensity(&self, block_id: u64, now: Instant) -> f32 {
        self.agent
            .flash
            .as_ref()
            .filter(|f| f.tab_id == self.active_tab_id() && f.blocks.contains(&block_id))
            .map_or(0.0, |f| f.intensity_at(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff_of(old: &str, new: &str) -> (ChangeDiff, RichDoc) {
        let layout = Layout::parse(old).expect("parses");
        let new_doc = RichDoc::from_markdown(new, None);
        let pairs = doc_ops::match_blocks(&layout.doc.blocks, &new_doc.blocks);
        (change_diff(&layout, old, &new_doc, &pairs), new_doc)
    }

    #[test]
    fn change_diff_pairs_edits_and_keeps_deleted_blocks_as_ghosts() {
        let old = "# T\n\nShip it today.\n\nGone paragraph.\n\n今天开会\n";
        let new = "# T\n\nShip it tomorrow.\n\n明天开会\n";
        let (d, doc) = diff_of(old, new);
        // “Ship it …”和中文段配对比较，“Gone paragraph.”整块删掉
        let edited = d.blocks.iter().find(|b| b.new_text.starts_with("Ship")).unwrap();
        assert_eq!(&edited.new_text[edited.inserted[0].clone()], "tomorrow");
        assert_eq!(&edited.old_text[edited.deleted[0].clone()], "today");
        assert_eq!(d.ghosts.len(), 1);
        assert_eq!(d.ghosts[0].text, "Gone paragraph.");
        // 删掉的块排在“Ship it tomorrow.”后面
        assert_eq!(d.ghosts[0].anchor, GhostAnchor::After(doc.blocks[1].id()));
        let cjk = d.blocks.iter().find(|b| b.new_text.contains("开会")).unwrap();
        assert_eq!(&cjk.new_text[cjk.inserted[0].clone()], "明");
        assert_eq!(d.words_added, 2);
        assert_eq!(d.words_removed, 5, "today + Gone paragraph . + 今");
        assert_eq!(d.excerpt, Some(("tomorrow".to_string(), false)));
    }

    #[test]
    fn change_diff_marks_the_table_cells_that_changed() {
        let table = |rows: &str| format!("| 名称 | 数量 |\n| --- | --- |\n{rows}");
        let (d, doc) = diff_of(&table("| 苹果 | 1 |\n| 梨 | 2 |\n"), &table("| 苹果 | 25 |\n| 香蕉 | 3 |\n| 梨 | 2 |\n"));
        let now: Vec<_> = d.cells.iter().filter_map(|c| Some((c.now?, c.text.as_str()))).collect();
        let id = doc.blocks[0].id();
        assert_eq!(now, [((id, Some(0), 1), "25"), ((id, Some(1), 0), "香蕉"), ((id, Some(1), 1), "3")]);
        let old: Vec<_> = d.cells.iter().filter(|c| c.now.is_none()).map(|c| c.text.as_str()).collect();
        assert_eq!(old, ["1"]);
    }

    #[test]
    fn change_diff_compares_whiteboards_by_their_texts() {
        use crate::whiteboard::figure::{self, Look, Palette, Recipe, Source};
        let doc = |flow: &str| {
            let recipe = Recipe { source: Source::Mermaid(flow.into()), palette: Palette::Soft, look: Look::Paper };
            let json = figure::scene(&recipe, &figure::compile(&recipe).unwrap());
            format!("# T\n\n```excalidraw\n{json}\n```\n")
        };
        let old = doc("flowchart LR\n A[load data] --> B[train model] --> C[report]");
        // 改了一处字：按画面里的字算，不按场景 JSON 算，改前那张图留着审阅时画
        let (d, _) = diff_of(&old, &doc("flowchart LR\n A[load data] --> B[train big model] --> C[report]"));
        assert_eq!((d.words_added, d.words_removed, d.blocks.len(), d.ghosts.len()), (1, 0, 1, 0));
        assert!(d.blocks[0].old.block.is_whiteboard() && !d.blocks[0].new_text.contains('{'));
        // 只改了布局：字没变，仍然配成一对
        let (d, _) = diff_of(&old, &doc("flowchart TD\n A[load data] --> B[train model] --> C[report]"));
        assert_eq!((d.words_added, d.words_removed, d.blocks.len(), d.ghosts.len()), (0, 0, 1, 0));
    }

    #[test]
    fn change_diff_of_a_pure_insertion_has_no_ghosts() {
        let (d, _) = diff_of("# T\n\nA.\n", "# T\n\nA.\n\nNew words here.\n");
        assert!(d.ghosts.is_empty());
        assert_eq!(d.words_added, 4);
        assert_eq!(d.excerpt, Some(("New words here.".to_string(), false)));
    }

    #[test]
    fn change_diff_of_a_full_rewrite_stays_fast_and_complete() {
        // 每段几百个常用字、互相都有点像：最费时的情形
        let text = |mut seed: u64| -> String {
            (0..150)
                .map(|_| {
                    let words: String = (0..300)
                        .map(|_| {
                            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                            char::from_u32(0x4E00 + (seed >> 33) as u32 % 400).unwrap()
                        })
                        .collect();
                    format!("{words}\n\n")
                })
                .collect()
        };
        let started = std::time::Instant::now();
        let (d, doc) = diff_of(&text(1), &text(2));
        let took = started.elapsed();
        println!("rewrite of 150 paragraphs: {took:?}");
        assert_eq!(doc.blocks.len(), 150);
        assert_eq!(d.blocks.len() + d.ghosts.len(), 150, "every old block is either paired or shown as deleted");
        assert!(took.as_secs() < 20, "{took:?}");
    }

    #[test]
    fn cursor_follows_its_block() {
        // 旧 0,1,2,3 → 新：0 不变、1 被替换、2/3 往后挪了一位（前面插入了一块）
        let pairs = [(0, 0), (2, 3), (3, 4)];
        assert_eq!(remap_leaf(LeafAddr::Block(0), &pairs, 5), (LeafAddr::Block(0), true));
        assert_eq!(remap_leaf(LeafAddr::Block(1), &pairs, 5), (LeafAddr::Block(1), false));
        assert_eq!(remap_leaf(LeafAddr::Block(3), &pairs, 5), (LeafAddr::Block(4), true));
        assert_eq!(
            remap_leaf(LeafAddr::TableCell { block: 2, row: Some(1), col: 1 }, &pairs, 5),
            (LeafAddr::TableCell { block: 3, row: Some(1), col: 1 }, true)
        );
        assert_eq!(remap_leaf(LeafAddr::TableCell { block: 1, row: Some(1), col: 1 }, &pairs, 5), (LeafAddr::Block(1), false));
        // 末尾几块全删了：落在最后一块
        assert_eq!(remap_leaf(LeafAddr::Block(9), &[(0, 0)], 1), (LeafAddr::Block(0), false));
    }
}
