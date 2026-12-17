//! AI 工具接入的窗口侧（设计文档 6 / 7.1 / 7.2 / 8.4）：桥接进程经命名管道转来的工具调用在 UI 线程执行。
//!
//! - 打开着（已加载）的标签改内存文档：一次调用一个撤销步骤，没变的块沿用块 ID（界面不闪、光标跟着块走），
//!   原本没有未保存修改的立即保存，有未保存修改的只改内存不保存（用户的决定，见设计文档 6.4 / 14）；
//! - 源码模式的当前标签改源码编辑器里的文本，交给编辑器自己的撤销栈；
//! - 没打开的文件（含延迟加载、已休眠的标签）走和无界面模式相同的磁盘实现。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::{App, Context, Window};
use serde_json::{Map, Value, json};

use crate::agent::doc_ops::{self, Layout, Splice};
use crate::agent::headless::{self, Ctx, HeadlessEnv};
use crate::agent::pipe::STATUS_TOOL;
use crate::agent::tools::{self, Args, ToolError, block_ref};
use crate::agent::{activity, paths};
use gpui_kit::base::text::editor_host::Caret;
use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::storage::{self, fileio, sidebar};
use crate::workspace::substates::agent::{AgentActivity, AgentFlash, PILL_DOT, PILL_EXPANDED, friendly_client_name};
use crate::workspace::{EditorViewMode, MarkdownWorkspace, tabs};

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

fn canonical_display(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).map_or_else(|_| path.to_path_buf(), |p| PathBuf::from(paths::display(&p)))
}

/// 一次修改要做的事：拼接，以及拼接所基于的文本和布局
struct Plan {
    layout: Layout,
    norm: String,
    splices: Vec<Splice>,
}

impl MarkdownWorkspace {
    /// 执行一个工具调用（UI 线程）
    pub(in crate::workspace) fn agent_call(
        &mut self,
        tool: &str,
        args: &Value,
        client: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, ToolError> {
        if tool == STATUS_TOOL {
            return Ok(self.agent_status(window));
        }
        let empty = Map::new();
        let a = Args(args.as_object().unwrap_or(&empty));
        if tools::is_known(tool) {
            self.note_agent_activity(client, tool, a.opt_str("path").ok().flatten(), window, cx);
        }
        let env = self.agent_env();
        let log_dir = activity::default_dir();
        let result = match tool {
            "get_context" => Ok(self.agent_context(&env, cx)),
            "read_doc" => match self.agent_target(a.str("path")?, &env)? {
                Some(ix) => self.agent_read_open(ix, &a, cx),
                None => self.agent_disk(tool, args, client, &env, cx),
            },
            "edit_doc" | "replace_text" | "append_doc" => match self.agent_target(a.str("path")?, &env)? {
                Some(ix) => {
                    let result = self.agent_edit_open(tool, ix, &a, window, cx);
                    if let Some(dir) = log_dir.as_deref() {
                        activity::append(dir, &headless::log_entry("live", tool, client, &a, &result));
                    }
                    result
                }
                None => self.agent_disk(tool, args, client, &env, cx),
            },
            "create_doc" => {
                let result = self.agent_disk(tool, args, client, &env, cx);
                if let Ok(out) = &result
                    && a.opt_bool("open").ok().flatten() != Some(false)
                    && let Some(path) = out["path"].as_str()
                {
                    self.agent_open_in_background(PathBuf::from(path), cx);
                }
                result.map(|mut out| {
                    out["opened"] = json!(a.opt_bool("open").ok().flatten() != Some(false));
                    out
                })
            }
            "rename_doc" => {
                let result = self.agent_disk(tool, args, client, &env, cx);
                if let Ok(out) = &result
                    && let (Some(from), Some(to)) = (out["path"].as_str(), out["new_path"].as_str())
                {
                    self.agent_after_rename(Path::new(from), Path::new(to), cx);
                }
                result
            }
            "delete_doc" => {
                let result = self.agent_disk(tool, args, client, &env, cx);
                if let Ok(out) = &result
                    && let Some(path) = out["path"].as_str()
                {
                    self.agent_after_delete(Path::new(path), cx);
                }
                result
            }
            "open_doc" => self.agent_open_doc(&a, &env, window, cx),
            _ => self.agent_disk(tool, args, client, &env, cx),
        };
        cx.notify();
        result
    }

    /// 允许访问的范围：当前工作区和用户登记过的工作区（打开着的文件另外放行，见 `agent_target`）
    fn agent_env(&self) -> HeadlessEnv {
        let mut roots: Vec<PathBuf> = self.folder_root.iter().cloned().collect();
        roots.extend(self.prefs.workspaces.iter().map(PathBuf::from));
        HeadlessEnv {
            roots: paths::canonical_roots(roots),
            new_file_crlf: self.prefs.default_line_ending == storage::DefaultLineEnding::Crlf,
        }
    }

    /// 没打开的文件：用无界面模式的磁盘实现，搜索时已打开的文档用内存内容
    fn agent_disk(&self, tool: &str, args: &Value, client: Option<&str>, env: &HeadlessEnv, cx: &App) -> Result<Value, ToolError> {
        let overlay: Vec<(PathBuf, String)> = if tool == "search" { self.agent_open_texts(cx) } else { Vec::new() };
        let log_dir = activity::default_dir();
        let ctx = Ctx { env, client, log_dir: log_dir.as_deref(), mode: "live", overlay: &overlay };
        headless::call(tool, args, &ctx)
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
        json!({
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
    fn agent_plan(tool: &str, a: &Args, layout: Layout, norm: String) -> Result<Plan, ToolError> {
        let splices = match tool {
            "edit_doc" => {
                let edits = headless::parse_edits(a.get("edits"))?;
                doc_ops::block_edits_to_splices(&layout, &norm, &edits)?
            }
            "replace_text" => doc_ops::replace_text_splices(
                &norm,
                a.str("old_text")?,
                a.str("new_text")?,
                a.opt_usize("expected_count")?.unwrap_or(1).max(1),
            )?,
            _ => vec![doc_ops::append_splice(&layout, &norm, a.str("markdown")?, a.opt_str("after_heading")?)?],
        };
        Ok(Plan { layout, norm, splices })
    }

    fn agent_edit_open(&mut self, tool: &str, ix: usize, a: &Args, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, ToolError> {
        let active = ix == self.active_tab;
        if active && (self.ime_marked_range.is_some() || self.whiteboard_editor.is_some()) {
            return Err(ToolError::new(
                "busy",
                "The user is typing with an input method or editing a whiteboard in this document. Retry in a few seconds.",
            ));
        }
        if active && self.mode != EditorViewMode::Wysiwyg {
            return self.agent_edit_source(tool, a, window, cx);
        }
        let doc = self.tab_doc(ix);
        let path = doc.file_path.clone();
        let (layout, norm) = Layout::from_doc(doc.clone());
        let plan = Self::agent_plan(tool, a, layout, norm)?;
        let (rebuilt, new_norm, pairs) = doc_ops::rebuild(&plan.layout.doc, &plan.norm, &plan.splices);
        let mut out = doc_ops::change_summary_with(&plan.layout.doc, &rebuilt, &pairs);
        out["path"] = json!(path.as_deref().map(|p| paths::display(&canonical_display(p))));
        out["mode"] = json!("live");
        if tool == "replace_text" {
            out["replaced"] = json!(plan.splices.len());
        }
        if new_norm == plan.norm {
            out["saved"] = json!(!self.tab_doc(ix).dirty);
            out["note"] = json!("The document already had this content; nothing changed.");
            return Ok(out);
        }
        let kept: HashSet<usize> = pairs.iter().map(|&(_, n)| n).collect();
        let changed: HashSet<u64> =
            (0..rebuilt.blocks.len()).filter(|n| !kept.contains(n)).map(|n| rebuilt.blocks[n].id()).collect();
        let new_len = rebuilt.blocks.len();
        let tab_id = self.tabs[ix].id;

        if active {
            // 撤销时光标回到用户原来的位置
            self.sync_doc_cursor();
        }
        let doc = if active { &mut self.doc } else { &mut self.tabs[ix].doc };
        let was_dirty = doc.dirty;
        doc.push_undo();
        let old = doc.adopt_content(rebuilt);
        doc.dirty = true;
        cx.background_executor().spawn(async move { drop(old) }).detach();
        self.tabs[ix].preview = false;

        // 光标跟着块走：所在块没变就原地不动，被改掉了就落到改动处开头
        if active {
            if let Some(leaf) = self.cursor_leaf {
                let (new_leaf, exact) = remap_leaf(leaf, &pairs, new_len);
                let anchor = self.anchor_leaf.map(|l| remap_leaf(l, &pairs, new_len));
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
            self.tabs[ix].remap_cursor(&|leaf| remap_leaf(leaf, &pairs, new_len));
        }

        let saved = !was_dirty && path.as_deref().is_some_and(|p| self.agent_save_tab(ix, p).is_ok());
        out["saved"] = json!(saved);
        if !saved {
            out["note"] = json!(if was_dirty {
                "The document has unsaved changes in Plume, so the edit was applied in the editor but not saved. The file on disk still has the old content."
            } else {
                "The edit was applied in the editor but could not be saved; the file on disk still has the old content."
            });
        }
        self.agent.flash = Some(AgentFlash { tab_id, blocks: changed, started: Instant::now(), reduced_motion: cx.reduce_motion() });
        window.refresh();
        Ok(out)
    }

    /// 源码模式的当前标签：在源码文本上拼接，合成一次替换交给编辑器（一步撤销），用户的选区按偏移挪回去
    fn agent_edit_source(&mut self, tool: &str, a: &Args, window: &mut Window, cx: &mut Context<Self>) -> Result<Value, ToolError> {
        let text = self.current_markdown(cx);
        let layout = match Layout::parse(&text) {
            Some(l) => l,
            None if tool == "replace_text" => Layout::from_doc(RichDoc::from_markdown(&text, None)).0,
            None => return Err(headless::unmappable()),
        };
        let path = self.doc.file_path.clone();
        let plan = Self::agent_plan(tool, a, layout, text)?;
        let (_, new_text) = doc_ops::Source::from_text(plan.norm.clone()).apply(&plan.splices);
        let mut out = doc_ops::change_summary(&plan.layout.doc, &new_text);
        out["path"] = json!(path.as_deref().map(|p| paths::display(&canonical_display(p))));
        out["mode"] = json!("live");
        if new_text == plan.norm {
            out["saved"] = json!(!self.doc.dirty);
            out["note"] = json!("The document already had this content; nothing changed.");
            return Ok(out);
        }
        // 所有拼接合成一段：[start, end) 换成新文本里对应的那段
        let start = plan.splices.first().map_or(0, |s| s.range.start);
        let end = plan.splices.last().map_or(0, |s| s.range.end);
        let delta = new_text.len() as isize - plan.norm.len() as isize;
        let new_end = (end as isize + delta) as usize;
        let replacement = new_text[start..new_end].to_string();
        let was_dirty = self.doc.dirty;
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
        let saved = !was_dirty
            && path.as_deref().is_some_and(|p| fileio::write(p, &new_text, self.doc.file_format).is_ok());
        if saved && let Some(p) = path.as_deref() {
            let id = self.tabs[self.active_tab].id;
            self.set_tab_disk_stamp(id, tabs::file_disk_stamp(p));
            storage::clear_recovery_for(Some(&p.to_string_lossy()));
            // 编辑器的修改事件稍后才到，会把文档标成未保存；到时内容仍和刚写进磁盘的一样就清掉
            let saved_text = new_text.clone();
            cx.defer_in(window, move |this, _window, cx| {
                if this.mode != EditorViewMode::Wysiwyg && this.current_markdown(cx) == saved_text {
                    this.doc.dirty = false;
                    cx.notify();
                }
            });
        }
        out["saved"] = json!(saved);
        if !saved {
            out["note"] = json!("The document has unsaved changes in Plume, so the edit was applied in the editor but not saved. The file on disk still has the old content.");
        }
        Ok(out)
    }

    /// 写盘并把标签记成已保存（磁盘快照跟着更新，免得 `disk_sync` 把自己的写入当成外部修改）
    fn agent_save_tab(&mut self, ix: usize, path: &Path) -> std::io::Result<()> {
        let doc = self.tab_doc(ix);
        fileio::write(path, &doc.to_markdown(), doc.file_format)?;
        let id = self.tabs[ix].id;
        self.set_tab_disk_stamp(id, tabs::file_disk_stamp(path));
        storage::clear_recovery_for(Some(&path.to_string_lossy()));
        self.tabs[ix].recovery_hash = None;
        if ix == self.active_tab {
            self.doc.dirty = false;
            self.last_recovery_hash = None;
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
        let gone = |s: &String| sidebar::path_within(Path::new(s), path);
        self.prefs.recent_files.retain(|s| !gone(s));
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
        crate::platform::bring_window_to_front(window);
        window.activate_window();
        let mut out = json!({ "path": paths::display(&path), "mode": "live", "opened": true });
        if let Some(r) = r {
            // 文件可能在后台异步加载；已经是当前文档时直接定位
            let current = self.doc.file_path.as_deref().is_some_and(|p| sidebar::same_path(&canonical_display(p), &path));
            if current && self.mode == EditorViewMode::Wysiwyg {
                let (layout, norm) = Layout::from_doc(self.doc.clone());
                let index = layout.resolve_ref(&norm, r)?;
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

    /// 顶栏状态胶囊：记下这次操作，10 秒后收成小圆点，再过一阵消失
    fn note_agent_activity(&mut self, client: Option<&str>, tool: &str, path: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let file = path.and_then(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned());
        self.agent.activity = Some(AgentActivity {
            client: friendly_client_name(client),
            writing: tools::is_write(tool),
            file,
            at: Instant::now(),
        });
        self.agent.pill_epoch = self.agent.pill_epoch.wrapping_add(1);
        let epoch = self.agent.pill_epoch;
        for delay in [PILL_EXPANDED, PILL_EXPANDED + PILL_DOT] {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay + Duration::from_millis(50)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.agent.pill_epoch == epoch {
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
