//! 全局搜索浮层的操作：发起后台搜索（输入防抖、新搜索取消旧搜索）、点结果跳到文件里的位置并闪烁定位、跨文件全部替换。
//!
//! 已加载的标签按内存里的 Markdown 搜索和替换（替换记撤销、标为已修改，由用户自己保存）；
//! 没打开的文件和休眠的标签直接改磁盘，只动命中的字节，BOM 和换行符原样保留。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::RopeExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AppContext, Context, ScrollStrategy, Window};

use crate::markdown::richtext::clamp_str_boundary;
use crate::search::{self, OpenDocText};
use crate::storage::sidebar::same_path;
use std::sync::Arc;

use crate::workspace::substates::{GlobalSearchRow, PendingSearchJump, SearchPreview, SearchQuery};
use crate::workspace::tabs;
use crate::workspace::types::EditorViewMode;
use crate::workspace::{MarkdownWorkspace, WysiwygJumpBeacon};

/// 输入停顿多久后才发起搜索
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(220);

impl MarkdownWorkspace {
    /// Ctrl+Shift+F：打开全局搜索浮层并聚焦搜索框（源码模式下选中的单行短词、主页搜索框里的词预填进去）；已打开时关掉
    pub(in crate::workspace) fn open_global_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.global_search.open {
            self.close_global_search(true, window, cx);
            return;
        }
        self.close_command_palette(false, window, cx);
        // 斜杠菜单、脚注批注这些延迟浮层画在普通图层之上，不收起会盖住搜索结果
        self.close_anchored_overlays();
        self.global_search.open = true;
        // 上次搜的是别的工作区时不先显示旧结果
        if self.global_search.query.as_ref().is_some_and(|q| q.root != self.folder_root) {
            self.global_search.clear(None);
        }
        if self.show_home {
            let typed = self.home_search_input.read(cx).value().trim().to_string();
            if !self.home.settings_open && !typed.is_empty() {
                let query = self.global_search.opts.query_for(&typed);
                self.global_search_input
                    .update(cx, |s, cx| s.set_value(query, window, cx));
            }
        } else if self.mode != EditorViewMode::Wysiwyg {
            let selected = self.source_editor.read(cx).selected_text().to_string();
            if !selected.is_empty() && !selected.contains(['\n', '\r']) && selected.len() <= 120 {
                let query = self.global_search.opts.query_for(&selected);
                self.global_search_input
                    .update(cx, |s, cx| s.set_value(query, window, cx));
            }
        }
        self.global_search_input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.run_global_search(cx);
    }

    pub(in crate::workspace) fn close_global_search(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.global_search.close() {
            return;
        }
        if restore_focus {
            if self.show_home {
                window.focus(&self.focus_handle, cx);
            } else {
                self.focus_active_editor(window, cx);
            }
        }
        cx.notify();
    }

    /// 方向键在命中行之间移动选中项，并让它保持在视野里
    pub(in crate::workspace) fn move_global_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(sel) = self.global_search.move_selection(delta) {
            self.select_global_hit(sel, cx);
        }
    }

    pub(in crate::workspace) fn select_global_hit(&mut self, sel: (usize, usize), cx: &mut Context<Self>) {
        self.global_search.selected = Some(sel);
        if let Some(row) = self.global_search.rows().iter().position(|r| *r == GlobalSearchRow::Line(sel.0, sel.1)) {
            self.global_search_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.load_global_preview(cx);
        cx.notify();
    }

    /// 回车：打开选中的命中。刚改了查询、结果还是旧的时只立即开搜，不打开旧命中
    pub(in crate::workspace) fn confirm_global_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.global_search_input.read(cx).value().to_string();
        if self.global_search.answers(&text) {
            self.open_selected_global_hit(window, cx);
        } else if !self.global_search.searching_for(&text) {
            self.run_global_search(cx);
        }
    }

    /// 回车或双击：打开选中的命中并关掉浮层
    pub(in crate::workspace) fn open_selected_global_hit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((fi, li)) = self.global_search.selected else {
            return;
        };
        let Some((path, line, col)) = self.global_search.results.as_ref().and_then(|r| {
            let f = r.files.get(fi)?;
            let h = f.lines.get(li)?;
            Some((f.path.clone(), h.line, h.char_col))
        }) else {
            return;
        };
        self.close_global_search(false, window, cx);
        self.open_global_search_hit(path, line, col, window, cx);
    }

    /// 选中命中所在文件的全文，给预览区用：已加载的标签取内存，其余后台读盘
    fn load_global_preview(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.global_search.selected.and_then(|(fi, _)| {
            self.global_search.results.as_ref()?.files.get(fi).map(|f| f.path.clone())
        }) else {
            return;
        };
        if self.global_search.preview.as_ref().is_some_and(|p| p.path == path) {
            return;
        }
        self.global_search.preview_seq = self.global_search.preview_seq.wrapping_add(1);
        let seq = self.global_search.preview_seq;
        let in_memory = self.find_tab_by_path(&path).and_then(|ix| self.loaded_tab_text(ix, cx));
        cx.spawn(async move |this, cx| {
            let lines = cx
                .background_spawn(async move {
                    let text = match in_memory {
                        Some(t) => t,
                        None => std::fs::read(&path)
                            .map(|b| {
                                crate::storage::fileio::decode_text(b)
                                    .map_or_else(|b| String::from_utf8_lossy(&b).into_owned(), |(t, _)| t)
                            })
                            .unwrap_or_default(),
                    };
                    // 命中位置是不算 BOM 的
                    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                    (path, text.lines().map(str::to_string).collect::<Vec<_>>())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.global_search.preview_seq == seq {
                    this.global_search.preview = Some(SearchPreview { path: lines.0, lines: Arc::new(lines.1) });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 一个标签的内存内容；休眠标签没有加载，返回 `None`
    pub(in crate::workspace) fn loaded_tab_text(&self, ix: usize, cx: &App) -> Option<String> {
        if ix == self.active_tab {
            Some(self.current_markdown(cx))
        } else {
            let tab = self.tabs.get(ix)?;
            (!tab.is_lazy()).then(|| tab.doc.to_markdown())
        }
    }

    /// 已打开的文档（未命名的不算）。只有未保存的才把内存内容转成文字，其余按磁盘搜：
    /// 每次搜索都在界面线程上转换所有大文档会卡
    pub(in crate::workspace) fn open_doc_texts(&self, cx: &App) -> Vec<OpenDocText> {
        (0..self.tabs.len())
            .filter_map(|ix| {
                let doc = self.tab_doc(ix);
                let path = doc.file_path.clone()?;
                if ix != self.active_tab && self.tabs[ix].is_lazy() {
                    return None;
                }
                let text = if doc.dirty { Some(self.loaded_tab_text(ix, cx)?) } else { None };
                Some(OpenDocText { path, text })
            })
            .collect()
    }

    /// 输入变化后防抖再搜
    pub(in crate::workspace) fn schedule_global_search(&mut self, cx: &mut Context<Self>) {
        // 确认条说的是旧查询的命中数，查询一改就收起
        self.global_search.confirm_replace = false;
        self.global_search.debounce = self.global_search.debounce.wrapping_add(1);
        let seq = self.global_search.debounce;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                let text = this.global_search_input.read(cx).value().to_string();
                if this.global_search.debounce == seq && !this.global_search.up_to_date(&text) {
                    this.run_global_search(cx);
                }
            });
        })
        .detach();
    }

    /// 立即在后台搜索整个工作区；进行中的旧搜索随之作废
    pub(in crate::workspace) fn run_global_search(&mut self, cx: &mut Context<Self>) {
        self.global_search.debounce = self.global_search.debounce.wrapping_add(1);
        self.global_search.confirm_replace = false;
        let text = self.global_search_input.read(cx).value().to_string();
        let query = match SearchQuery::new(text, &self.global_search.opts, self.folder_root.clone()) {
            Ok(Some(q)) => q,
            Ok(None) => {
                self.global_search.clear(None);
                cx.notify();
                return;
            }
            Err(err) => {
                self.global_search.clear(Some(err));
                cx.notify();
                return;
            }
        };
        let matcher = query.matcher.clone();
        let generation = self.global_search.begin(query);
        let current = self.global_search.generation.clone();
        let root = self.folder_root.clone();
        let open_docs = self.open_doc_texts(cx);
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    let cancelled = || current.load(Ordering::Relaxed) != generation;
                    search::search_workspace(root.as_deref(), &matcher, &open_docs, &cancelled)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.global_search.finish(generation, results) {
                    // 选中项回到第一条，列表跟着回到开头
                    this.global_search_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    // 文件可能变了，预览跟着重读
                    this.global_search.preview = None;
                    this.load_global_preview(cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// 点了一条结果：打开（或切到）文件，光标放到命中处并闪烁定位
    pub(in crate::workspace) fn open_global_search_hit(
        &mut self,
        path: PathBuf,
        line: usize,
        char_col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_active = !self.show_home
            && self.doc.file_path.as_deref().is_some_and(|p| same_path(p, &path));
        if !already_active {
            // 已打开的标签（含休眠标签）是同步切过去的；没打开的文件读完盘后在 `apply_opened_document` 里接着跳
            self.open_file_from_path(path.clone(), window, cx);
        }
        // 在打开之后才记：打开新文件会取消上一个在途的打开，连同它的跳转一起清掉
        self.global_search.pending_jump = Some(PendingSearchJump { path, line, char_col });
        self.consume_pending_search_jump(window, cx);
    }

    /// 当前文档正是待跳转的文件时执行跳转
    pub(in crate::workspace) fn consume_pending_search_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let matches = self.global_search.pending_jump.as_ref().is_some_and(|j| {
            !self.show_home && self.doc.file_path.as_deref().is_some_and(|p| same_path(p, &j.path))
        });
        if !matches {
            return;
        }
        let Some(jump) = self.global_search.pending_jump.take() else {
            return;
        };
        if self.mode != EditorViewMode::Wysiwyg {
            let total_lines = self.source_editor.read(cx).text().lines_len().max(1);
            self.scroll_source_editor_to_target(
                jump.line,
                jump.char_col,
                jump.line..jump.line + 1,
                total_lines,
                0.30,
                true,
                window,
                cx,
            );
            self.source_editor.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.cancel_smooth_scroll();
            self.overlay.slash_menu = None;
            self.selected_image = None;
            self.editing_mermaid_id = None;
            self.editing_html_id = None;
            let (addr, disp_off) = self.doc.wysiwyg_target_for_source_position(jump.line, jump.char_col);
            let text = self.doc.leaf_rendered_text(addr);
            let off = clamp_str_boundary(&text, disp_off.min(text.len()));
            self.place_caret(addr, Caret::new(off), false);
            if let Some(block) = self.doc.blocks.get(addr.block_index()) {
                self.wysiwyg_jump_beacon = Some(WysiwygJumpBeacon {
                    block_id: block.id(),
                    started: Instant::now(),
                    reduced_motion: cx.reduce_motion(),
                });
            }
            window.focus(&self.focus_handle, cx);
            self.scroll_to_leaf_at_rel_y(addr, 0.30, window, cx);
        }
        cx.notify();
    }

    /// 把当前结果里的所有命中替换掉。已加载的标签改内存（可撤销），其余文件后台改磁盘。
    pub(in crate::workspace) fn replace_all_global(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.global_search.confirm_replace = false;
        // 按产生这批结果的查询替换：输入框可能刚改过、新的搜索还没开始
        let (Some(results), Some(query)) = (self.global_search.results.clone(), self.global_search.query.as_ref()) else {
            return;
        };
        let matcher = query.matcher.clone();
        // 结果被截断时还有文件没列出来，全部替换会漏掉它们，不做
        if self.global_search.replacing || results.files.is_empty() || results.truncated {
            return;
        }
        let replacement = self.global_replace_input.read(cx).value().to_string();
        let mut in_memory = 0usize;
        let mut files_changed = 0usize;
        let mut on_disk: Vec<PathBuf> = Vec::new();
        for file in &results.files {
            match self.find_tab_by_path(&file.path) {
                Some(ix) if ix == self.active_tab => {
                    let md = self.current_markdown(cx);
                    let edits = matcher.edits(&md, &replacement);
                    let n = edits.len();
                    if n > 0 {
                        // 源码模式进编辑器自己的撤销栈，整篇换掉的话按 Ctrl+Z 撤不回来
                        if self.source_editor_live() {
                            self.apply_source_edits(edits, window, cx);
                        } else {
                            self.replace_active_markdown(search::apply_edits(&md, &edits), window, cx);
                        }
                        in_memory += n;
                        files_changed += 1;
                    }
                }
                Some(ix) if !self.tabs[ix].is_lazy() => {
                    let md = self.tabs[ix].doc.to_markdown();
                    let (new_md, n) = search::replace_in_text(&md, &matcher, &replacement);
                    if n > 0 {
                        let doc = &mut self.tabs[ix].doc;
                        doc.replace_from_markdown(&new_md);
                        doc.dirty = true;
                        self.tabs[ix].preview = false;
                        in_memory += n;
                        files_changed += 1;
                    }
                }
                _ => on_disk.push(file.path.clone()),
            }
        }
        if in_memory > 0 {
            self.refresh_search(cx);
        }
        self.global_search.replacing = true;
        let locale = Self::locale(cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let mut written = Vec::new();
                    let mut failed = Vec::new();
                    let mut count = 0usize;
                    for path in on_disk {
                        match search::replace_in_file(&path, &matcher, &replacement) {
                            Ok(0) => {}
                            Ok(n) => {
                                count += n;
                                let stamp = tabs::file_disk_stamp(&path);
                                written.push((path, stamp));
                            }
                            Err(err) => failed.push((path, err.to_string())),
                        }
                    }
                    (count, written, failed)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let (disk_count, written, failed) = outcome;
                // 仅对仍处于休眠状态的标签更新磁盘快照，避免替换期间已被唤醒的标签被错误盖掉外部修改检测
                for (path, stamp) in &written {
                    if let Some(ix) = this.find_tab_by_path(path)
                        && ix != this.active_tab
                        && this.tabs[ix].is_lazy()
                    {
                        this.tabs[ix].disk_stamp = *stamp;
                    }
                }
                this.global_search.replacing = false;
                let total = in_memory + disk_count;
                let files = files_changed + written.len();
                if failed.is_empty() {
                    window.push_notification(
                        Notification::success(
                            locale
                                .text("global_replaced_notice")
                                .replace("{count}", &total.to_string())
                                .replace("{files}", &files.to_string()),
                        ),
                        cx,
                    );
                } else {
                    let names = failed
                        .iter()
                        .map(|(p, e)| {
                            let name = p.file_name().map_or_else(
                                || p.to_string_lossy().into_owned(),
                                |n| n.to_string_lossy().into_owned(),
                            );
                            format!("{name}: {e}")
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    window.push_notification(
                        Notification::error(locale.format("global_replace_failed", "files", &names)),
                        cx,
                    );
                }
                // 替换期间浮层可能已经关了，再打开时会重新搜
                if this.global_search.open {
                    this.run_global_search(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }
}
