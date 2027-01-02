//! 版本历史的操作：打开浮层、算所选版本和现在的差异、恢复到某个版本。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::{Context, ScrollStrategy, Window};

use crate::agent::doc_ops::{Layout, match_blocks};
use crate::agent::word_diff;
use crate::markdown::richtext::RichDoc;
use crate::storage::{fileio, history, sidebar};
use crate::workspace::ops::agent_ops::{block_text, change_diff};
use crate::workspace::ops::git_history_ops::with_repo;
use crate::workspace::ops::sync_ops::git_error_text;
use crate::workspace::substates::agent::GhostAnchor;
use crate::workspace::substates::{DiffRow, HistoryDiff, HistoryTab};
use crate::workspace::types::EditorViewMode;
use crate::workspace::MarkdownWorkspace;

/// 改动上下各留几块没变的内容
const CONTEXT_BLOCKS: usize = 1;
/// 一块在差异里最多显示多少字符；内嵌图片之类的块可能有几 MB
const MAX_BLOCK_CHARS: usize = 4_000;
/// Git 里的旧版本最大对比多少，和本机版本历史的上限一致
const MAX_GIT_VERSION_BYTES: usize = 16 * 1024 * 1024;

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_BLOCK_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// `old` 是所选版本，`new` 是现在的内容。按块比较：没变的块折起来，改过的块标出具体的字。
/// 完全相同时返回空
pub(in crate::workspace) fn diff_rows(old: &str, new: &str) -> Vec<DiffRow> {
    if old == new {
        return Vec::new();
    }
    let (old, old_norm) = Layout::from_doc(RichDoc::from_markdown(old, None));
    let (new, new_norm) = Layout::from_doc(RichDoc::from_markdown(new, None));
    let pairs = match_blocks(&old.doc.blocks, &new.doc.blocks);
    let diff = change_diff(&old, &old_norm, &new.doc, &pairs);
    let mut ghosts: HashMap<GhostAnchor, Vec<DiffRow>> = HashMap::new();
    for g in &diff.ghosts {
        ghosts.entry(g.anchor).or_default().push(DiffRow::Removed(clip(&g.text)));
    }
    let mut removed = |anchor: GhostAnchor| ghosts.remove(&anchor).unwrap_or_default();
    let edits: HashMap<u64, _> = diff.blocks.iter().map(|d| (d.block, d)).collect();
    let kept: HashSet<usize> = pairs.iter().map(|&(_, n)| n).collect();
    // 先全部展开，再把离改动远的没变的块折起来
    let mut rows = Vec::new();
    for (ix, block) in new.doc.blocks.iter().enumerate() {
        rows.extend(removed(GhostAnchor::Before(block.id())));
        let text = || block_text(&new.doc, ix, Some(new.block_markdown(&new_norm, ix)));
        rows.push(if let Some(d) = edits.get(&block.id()) {
            if d.old_text == d.new_text {
                // 只有格式或图片地址变了，文字一样：显示 Markdown 原文才看得出差别
                let before = old.block_markdown(&old_norm, d.old_index).trim_end().to_string();
                let after = new.block_markdown(&new_norm, ix).trim_end().to_string();
                let words = word_diff::diff_words_within(&before, &after, &mut word_diff::LCS_CELLS.clone());
                DiffRow::Changed { old: before, deleted: words.deleted, new: after, inserted: words.inserted }
            } else {
                DiffRow::Changed {
                    old: d.old_text.clone(),
                    deleted: d.deleted.clone(),
                    new: d.new_text.clone(),
                    inserted: d.inserted.clone(),
                }
            }
        } else if kept.contains(&ix) {
            DiffRow::Same(clip(&text()))
        } else {
            DiffRow::Added(clip(&text()))
        });
        rows.extend(removed(GhostAnchor::After(block.id())));
    }
    fold_unchanged(rows)
}

fn fold_unchanged(rows: Vec<DiffRow>) -> Vec<DiffRow> {
    let same: Vec<bool> = rows.iter().map(|r| matches!(r, DiffRow::Same(_))).collect();
    let near = |i: usize| {
        let (from, to) = (i.saturating_sub(CONTEXT_BLOCKS), (i + CONTEXT_BLOCKS + 1).min(same.len()));
        same[from..to].contains(&false)
    };
    let mut out = Vec::new();
    for (i, row) in rows.into_iter().enumerate() {
        if !same[i] || near(i) {
            out.push(row);
        } else if let Some(DiffRow::Skipped(n)) = out.last_mut() {
            *n += 1;
        } else {
            out.push(DiffRow::Skipped(1));
        }
    }
    out
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.doc.file_path.clone().filter(|_| !self.show_home) else { return };
        self.dismiss_centered_overlays();
        self.close_anchored_overlays();
        self.history.release();
        self.history.open = true;
        self.history.path = path.clone();
        // 只有开启了 Git 同步的工作区才运行 Git
        let uses_git = |root: &&PathBuf| self.prefs.uses_git_sync(root) && sidebar::path_within(&path, root);
        self.history.git.root = self.folder_root.as_ref().filter(uses_git).cloned();
        self.history.generation = self.history.generation.wrapping_add(1);
        let generation = self.history.generation;
        window.focus(&self.history_focus, cx);
        let (text, format) = (self.current_markdown(cx), self.doc.file_format);
        let opened = path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (versions, first) = cx
                .background_spawn(async move {
                    let versions = history::versions(&path);
                    // 刚保存过时最新的版本就是现在的内容，先选中第一个不同的
                    let now = history::content_hash(&fileio::encode(&text, format));
                    let first = versions.iter().position(|v| v.hash != now).unwrap_or(0);
                    (versions, first)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let state = &mut this.history;
                // 读的时候可能已经换到 Git 那一页了
                if !state.open || state.path != opened {
                    return;
                }
                let count = versions.len();
                state.versions = Some(Rc::new(versions));
                state.selected = first;
                if state.generation != generation {
                    return;
                }
                // 本机还没有记过版本：直接看 Git 里的
                if count == 0 && state.git.root.is_some() {
                    this.show_history_tab(HistoryTab::Git, window, cx);
                } else {
                    this.show_history(first, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::workspace) fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.close() {
            self.focus_active_editor(window, cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn move_history_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let (len, selected) = self.history.position();
        let next = selected.saturating_add_signed(delta).min(len.saturating_sub(1));
        if next != selected {
            self.select_history(next, cx);
        }
    }

    pub(in crate::workspace) fn show_history_tab(&mut self, tab: HistoryTab, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.history_focus, cx);
        if self.history.tab == tab {
            return;
        }
        self.history.tab = tab;
        self.history.diff = HistoryDiff::Loading;
        let (_, selected) = self.history.position();
        self.show_history(selected, cx);
        if tab == HistoryTab::Git {
            self.load_file_log(cx);
        }
    }

    /// 用户选了一个版本
    pub(in crate::workspace) fn select_history(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.history.git.auto = false;
        self.show_history(ix, cx);
    }

    /// 显示一个版本，后台算它和现在的内容差在哪
    pub(in crate::workspace) fn show_history(&mut self, ix: usize, cx: &mut Context<Self>) {
        let state = &mut self.history;
        let (selected, scroll) = match state.tab {
            HistoryTab::Local => (&mut state.selected, &state.versions_scroll),
            HistoryTab::Git => (&mut state.git.selected, &state.git.scroll),
        };
        *selected = ix;
        scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        cx.notify();
        let Some(load) = self.history_loader(cx) else { return };
        let current = self.current_markdown(cx);
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { load().map(|old| diff_rows(&old, &current)) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.history.generation != generation {
                    return;
                }
                let same = result.as_ref().is_ok_and(Vec::is_empty);
                if same && this.history.tab == HistoryTab::Git && this.history.git.auto && ix + 1 < this.history.git.versions.len() {
                    this.show_history(ix + 1, cx);
                    return;
                }
                this.history.diff = match result {
                    Ok(rows) => {
                        this.history.rows.reset(rows.len());
                        HistoryDiff::Rows(Rc::new(rows))
                    }
                    Err(err) => HistoryDiff::Failed(err),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// 在后台读出所选版本的文字；读不到时给出说明
    fn history_loader(&self, cx: &mut Context<Self>) -> Option<Box<dyn FnOnce() -> Result<String, String> + Send>> {
        let locale = Self::locale(cx);
        let path = self.history.path.clone();
        let decoded = move |bytes: Vec<u8>| {
            fileio::decode(bytes).map(|(text, _)| text).map_err(|err| locale.format("error_notice", "error", &err))
        };
        let git = &self.history.git;
        Some(match self.history.tab {
            HistoryTab::Local => {
                let version = *self.history.versions.as_ref()?.get(self.history.selected)?;
                Box::new(move || {
                    let bytes = history::load(&path, &version).map_err(|err| locale.format("error_notice", "error", &err))?;
                    decoded(bytes)
                })
            }
            HistoryTab::Git => {
                let (version, root) = (git.versions.get(git.selected)?.clone(), git.root.clone()?);
                let found = self.sync.git.git.clone();
                Box::new(move || {
                    if version.deleted {
                        return Err(locale.text("history_git_deleted").into());
                    }
                    let run = AtomicBool::new(false);
                    let bytes = with_repo(found, &root, &run, |repo| repo.content(Some(&version.commit.id), &version.path))
                        .map_err(|err| git_error_text(locale, &err))?
                        .ok_or_else(|| locale.text("history_git_unreadable").to_string())?;
                    if bytes.len() > MAX_GIT_VERSION_BYTES {
                        return Err(locale.text("history_git_too_large").into());
                    }
                    decoded(bytes)
                })
            }
        })
    }

    /// 把文档换成所选版本的内容。只改内存，记一步撤销，由用户决定存不存盘；编码和换行符沿用现在的
    pub(in crate::workspace) fn restore_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(load) = self.history_loader(cx) else { return };
        let tab_id = self.tabs[self.active_tab].id;
        self.close_history(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { load() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.tabs[this.active_tab].id != tab_id {
                    return;
                }
                let note = match result {
                    Ok(text) => {
                        this.replace_document_text(text, window, cx);
                        Notification::success(Self::locale(cx).text("history_restored"))
                    }
                    Err(err) => Notification::error(err),
                };
                window.push_notification(note, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 整篇换成 `text`，可以一步撤销
    fn replace_document_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_markdown(cx) == text {
            return;
        }
        if self.mode == EditorViewMode::Wysiwyg {
            self.replace_active_markdown(&text);
            return;
        }
        // 源码模式用编辑器自己的撤销栈
        self.source_editor.update(cx, |ed, cx| {
            let len = ed.text().len();
            ed.set_selected_range(0..len, cx);
            ed.replace(text, window, cx);
            ed.set_selected_range(0..0, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_blocks_are_folded_around_the_change() {
        let old = "# T\n\none\n\ntwo\n\nthe quick brown fox\n\nfour\n\nfive\n\nsix\n";
        let new = "# T\n\none\n\ntwo\n\nthe slow brown fox\n\nfour\n\nfive\n\nsix\n\nseven\n";
        let rows = diff_rows(old, new);
        assert!(matches!(&rows[..], [
            DiffRow::Skipped(2),
            DiffRow::Same(a),
            DiffRow::Changed { old: o, deleted, new: n, inserted },
            DiffRow::Same(b),
            DiffRow::Skipped(1),
            DiffRow::Same(c),
            DiffRow::Added(d),
        ] if a == "two" && b == "four" && c == "six" && d == "seven"
            && &o[deleted[0].clone()] == "quick" && &n[inserted[0].clone()] == "slow"), "{rows:?}");
    }

    #[test]
    fn removed_blocks_tables_and_format_only_changes_show_up() {
        assert!(diff_rows("a\n", "a\n").is_empty());
        assert_eq!(diff_rows("a\n\nb\n", "a\n\n\n\nb\n"), [DiffRow::Skipped(2)]);
        let rows = diff_rows("a\n\ngone for good\n\nb\n", "a\n\nb\n");
        assert_eq!(rows, [DiffRow::Same("a".into()), DiffRow::Removed("gone for good".into()), DiffRow::Same("b".into())]);
        let rows = diff_rows("a\n", "a\n\n| x | y |\n| --- | --- |\n| 1 | 2 |\n");
        assert!(matches!(&rows[1], DiffRow::Added(t) if t.contains("| 1 | 2 |")), "{rows:?}");
        // 只加粗：文字一样，也要看得出改了什么
        let rows = diff_rows("some words here\n", "some **words** here\n");
        assert!(matches!(&rows[..], [DiffRow::Changed { old, new, .. }] if old == "some words here" && new == "some **words** here"), "{rows:?}");
        // 几张图都换了地址、几段一样的字都改了格式：各配各的
        let rows = diff_rows("![](a.png)\n\n![](b.png)\n", "![](https://x/1.png)\n\n![](https://x/2.png)\n");
        assert!(matches!(&rows[..], [DiffRow::Changed { old: a, new: x, .. }, DiffRow::Changed { old: b, new: y, .. }]
            if a == "![](a.png)" && x == "![](https://x/1.png)" && b == "![](b.png)" && y == "![](https://x/2.png)"), "{rows:?}");
        let rows = diff_rows("*same*\n\n~~same~~\n", "**same**\n\n`same`\n");
        assert!(matches!(&rows[..], [DiffRow::Changed { old: a, .. }, DiffRow::Changed { old: b, .. }] if a == "*same*" && b == "~~same~~"), "{rows:?}");
        let rows = diff_rows("", "new text\n");
        assert!(!rows.is_empty());
        let rows = diff_rows("old text\n", "");
        assert!(rows.iter().any(|r| matches!(r, DiffRow::Removed(t) if t == "old text")), "{rows:?}");
    }
}
