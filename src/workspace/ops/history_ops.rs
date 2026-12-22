//! 版本历史的操作：打开浮层、算所选版本和现在的差异、恢复到某个版本。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::{Context, ScrollStrategy, Window};

use crate::agent::doc_ops::{Layout, match_blocks};
use crate::agent::word_diff;
use crate::markdown::richtext::RichDoc;
use crate::storage::{fileio, history};
use crate::workspace::ops::agent_ops::{block_text, change_diff};
use crate::workspace::substates::agent::GhostAnchor;
use crate::workspace::substates::{DiffRow, HistoryDiff};
use crate::workspace::types::EditorViewMode;
use crate::workspace::MarkdownWorkspace;

/// 改动上下各留几块没变的内容
const CONTEXT_BLOCKS: usize = 1;
/// 一块在差异里最多显示多少字符；内嵌图片之类的块可能有几 MB
const MAX_BLOCK_CHARS: usize = 4_000;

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
    let mut changed_old = changed_markdown(&old, &old_norm, &pairs);
    // 先全部展开，再把离改动远的没变的块折起来
    let mut rows = Vec::new();
    for (ix, block) in new.doc.blocks.iter().enumerate() {
        rows.extend(removed(GhostAnchor::Before(block.id())));
        let text = || block_text(&new.doc, ix, Some(new.block_markdown(&new_norm, ix)));
        rows.push(if let Some(d) = edits.get(&block.id()) {
            if d.old_text == d.new_text {
                // 只有格式变了，文字一样：显示 Markdown 原文才看得出差别
                match changed_old.remove(&d.old_text) {
                    Some(before) => {
                        let after = new.block_markdown(&new_norm, ix).trim_end().to_string();
                        let words = word_diff::diff_words_within(&before, &after, &mut word_diff::LCS_CELLS.clone());
                        DiffRow::Changed { old: before, deleted: words.deleted, new: after, inserted: words.inserted }
                    }
                    None => DiffRow::Added(clip(&text())),
                }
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

/// 改过的旧块：显示文字 → Markdown 原文
fn changed_markdown(old: &Layout<'_>, norm: &str, pairs: &[(usize, usize)]) -> HashMap<String, String> {
    let kept: HashSet<usize> = pairs.iter().map(|&(o, _)| o).collect();
    let changed = (0..old.doc.blocks.len()).filter(|i| !kept.contains(i));
    changed
        .map(|i| {
            let markdown = old.block_markdown(norm, i);
            (block_text(&old.doc, i, Some(markdown)), markdown.trim_end().to_string())
        })
        .collect()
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
        self.history.generation = self.history.generation.wrapping_add(1);
        let generation = self.history.generation;
        window.focus(&self.history_focus, cx);
        let (text, format) = (self.current_markdown(cx), self.doc.file_format);
        cx.spawn(async move |this, cx| {
            let (versions, first) = cx
                .background_spawn(async move {
                    let versions = history::versions(&path);
                    // 刚保存过时最新的版本就是现在的内容，先选中第一个不同的
                    let now = history::content_hash(&fileio::encode(&text, format));
                    let first = versions.iter().position(|v| v.hash != now).unwrap_or(0);
                    (versions, first)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.history.generation == generation {
                    this.history.versions = Some(Rc::new(versions));
                    this.select_history(first, cx);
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
        let len = self.history.versions.as_ref().map_or(0, |v| v.len());
        let next = self.history.selected.saturating_add_signed(delta).min(len.saturating_sub(1));
        if next != self.history.selected {
            self.select_history(next, cx);
        }
    }

    /// 选中一个版本，后台算它和现在的内容差在哪
    pub(in crate::workspace) fn select_history(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.history.selected = ix;
        self.history.versions_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.history.generation = self.history.generation.wrapping_add(1);
        let generation = self.history.generation;
        cx.notify();
        let Some(version) = self.history.selected_version() else { return };
        let path = self.history.path.clone();
        let current = self.current_markdown(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let (old, _) = fileio::decode(history::load(&path, &version)?)?;
                    Ok::<_, std::io::Error>(diff_rows(&old, &current))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.history.generation != generation {
                    return;
                }
                this.history.diff = match result {
                    Ok(rows) => {
                        this.history.rows.reset(rows.len());
                        HistoryDiff::Rows(Rc::new(rows))
                    }
                    Err(err) => HistoryDiff::Failed(err.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// 把文档换成所选版本的内容。只改内存，记一步撤销，由用户决定存不存盘；编码和换行符沿用现在的
    pub(in crate::workspace) fn restore_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(version) = self.history.selected_version() else { return };
        let path = self.history.path.clone();
        let tab_id = self.tabs[self.active_tab].id;
        self.close_history(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { fileio::decode(history::load(&path, &version)?).map(|(text, _)| text) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.tabs[this.active_tab].id != tab_id {
                    return;
                }
                let locale = Self::locale(cx);
                let note = match result {
                    Ok(text) => {
                        this.replace_document_text(text, window, cx);
                        Notification::success(locale.text("history_restored"))
                    }
                    Err(err) => Notification::error(locale.format("error_notice", "error", &err)),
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
            self.replace_active_markdown(text, window, cx);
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
        let rows = diff_rows("", "new text\n");
        assert!(!rows.is_empty());
        let rows = diff_rows("old text\n", "");
        assert!(rows.iter().any(|r| matches!(r, DiffRow::Removed(t) if t == "old text")), "{rows:?}");
    }
}
