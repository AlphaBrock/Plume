//! 文档间链接的操作：打开双链、跳到链接里的标题、扫描反向链接、改名或移动后提示更新链接。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::{Context, ParentElement, ScrollStrategy, Styled, Window, px};

use crate::links::{self, Files, Relocation};
use crate::markdown::richtext::LeafAddr;
use crate::search;
use crate::storage::sidebar::same_path;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::tabs;
use crate::workspace::types::{EditorViewMode, SidebarTab, action_button};

/// 连着切换文档、文件连着变化时等停下来再扫反向链接
const SCAN_DELAY: Duration = Duration::from_millis(400);

impl MarkdownWorkspace {
    /// 打开双链指向的文档。文件清单在后台现扫，扫完再打开
    pub(in crate::workspace) fn open_wiki_link(
        &mut self,
        target: &str,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.is_empty() {
            if let Some(h) = heading {
                self.open_document_link(&format!("#{h}"), None, window, cx);
            }
            return;
        }
        let root = self.folder_root.clone();
        let from = self.doc.file_path.clone().unwrap_or_default();
        let (target, heading) = (target.to_string(), heading.map(str::to_string));
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn({
                    let target = target.clone();
                    async move {
                        let files = Files::scan(root.as_deref(), &|| false);
                        files.resolve_wiki(&target, &from).map(Path::to_path_buf)
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Some(path) => this.open_link_target(path, heading, window, cx),
                None => {
                    let msg = Self::locale(cx).format("link_target_not_found", "path", &target);
                    window.push_notification(Notification::warning(msg), cx);
                }
            });
        })
        .detach();
    }

    /// 打开链接指向的 Markdown 文档；带标题的打开后跳过去
    pub(in crate::workspace) fn open_link_target(
        &mut self,
        path: PathBuf,
        heading: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_home || !self.doc.file_path.as_deref().is_some_and(|cur| same_path(cur, &path)) {
            self.open_file_from_path(path.clone(), window, cx);
        }
        self.links.pending_heading = heading.map(|h| (path, h));
        self.consume_pending_heading(window, cx);
    }

    /// 当前文档正是刚打开的链接目标时，跳到链接里写的标题
    pub(in crate::workspace) fn consume_pending_heading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = !self.show_home
            && self.links.pending_heading.as_ref().is_some_and(|(path, _)| {
                self.doc.file_path.as_deref().is_some_and(|p| same_path(p, path))
            });
        if !here {
            return;
        }
        let Some(ix) = self.links.pending_heading.take().and_then(|(_, h)| self.heading_index(&h)) else {
            return;
        };
        if self.mode != EditorViewMode::Wysiwyg {
            self.jump_to_outline_block(ix, window, cx);
            return;
        }
        // 刚打开的文档还没排版，滑动没有目标位置可用，等排好直接到位
        let addr = LeafAddr::Block(ix);
        self.place_caret(addr, Caret::new(0), false);
        window.focus(&self.focus_handle, cx);
        self.scroll_to_leaf_at_rel_y(addr, 0.1, window, cx);
        cx.notify();
    }

    /// 大纲页显示着时让底部的反向链接跟上当前文档；没显示时不扫。每帧调用，不需要扫描时什么也不做
    pub(in crate::workspace) fn sync_backlinks(&mut self, visible: bool, cx: &mut Context<Self>) {
        let target = self.doc.file_path.clone().filter(|_| visible && self.sidebar_tab == SidebarTab::Outline);
        let Some(target) = target else {
            self.links.backlinks.release();
            return;
        };
        let switched = self.links.backlinks.target.as_ref() != Some(&target);
        let Some((generation, known)) = self.links.backlinks.begin(&target) else {
            return;
        };
        if switched {
            self.backlinks_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        let current = self.links.backlinks.generation.clone();
        let root = self.folder_root.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SCAN_DELAY).await;
            let open_docs = this.update(cx, |this, cx| {
                let current = this.links.backlinks.generation.load(Ordering::Relaxed) == generation;
                current.then(|| this.open_doc_texts(cx))
            });
            let Ok(Some(open_docs)) = open_docs else {
                return;
            };
            let found = cx
                .background_spawn(async move {
                    let cancelled = || current.load(Ordering::Relaxed) != generation;
                    links::backlinks(&target, root.as_deref(), &open_docs, &known, &cancelled)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.links.backlinks.finish(generation, found) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 文件（夹）改名或移动之后：后台数一数有多少处链接要改，有就问一句
    pub(in crate::workspace) fn offer_link_updates(
        &mut self,
        old: PathBuf,
        new: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.folder_root.clone();
        let open_docs = self.open_doc_texts(cx);
        cx.spawn_in(window, async move |this, cx| {
            let (relocation, count, files) = cx
                .background_spawn(async move {
                    let relocation = Relocation::scan(&old, &new, root.as_deref());
                    let (mut count, mut files) = (0, 0);
                    for path in relocation.documents() {
                        let in_memory = open_docs.iter().find(|d| same_path(&d.path, path)).and_then(|d| d.text.clone());
                        let Some(text) = in_memory.or_else(|| search::read_text(path)) else {
                            continue;
                        };
                        let n = relocation.edits(text.strip_prefix('\u{feff}').unwrap_or(&text), path).len();
                        count += n;
                        files += usize::from(n > 0);
                    }
                    (Arc::new(relocation), count, files)
                })
                .await;
            if count == 0 {
                return;
            }
            let _ = this.update_in(cx, |_, window, cx| {
                let locale = Self::locale(cx);
                let title = locale
                    .text("wiki_update_title")
                    .replace("{count}", &count.to_string())
                    .replace("{files}", &files.to_string());
                let weak = cx.entity().downgrade();
                Self::open_confirm_alert_dialog(
                    title,
                    None,
                    move |footer, _, _| {
                        let (weak, relocation) = (weak.clone(), relocation.clone());
                        footer
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                action_button("wiki-update-skip")
                                    .outline()
                                    .label(locale.text("wiki_update_skip"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                action_button("wiki-update-ok")
                                    .primary()
                                    .label(locale.text("wiki_update_ok"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let relocation = relocation.clone();
                                        let _ = weak.update(cx, |this, cx| this.update_links(relocation, window, cx));
                                    }),
                            )
                    },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// 更新链接。和全局替换一样：已加载的标签改内存（可撤销，由用户保存），其余文件后台改磁盘
    fn update_links(&mut self, relocation: Arc<Relocation>, window: &mut Window, cx: &mut Context<Self>) {
        let mut on_disk = Vec::new();
        let mut in_memory = 0usize;
        for path in relocation.documents() {
            match self.find_tab_by_path(path) {
                Some(ix) if ix == self.active_tab || !self.tabs[ix].is_lazy() => {
                    let Some(text) = self.loaded_tab_text(ix, cx) else { continue };
                    let edits = relocation.edits(&text, path);
                    if edits.is_empty() {
                        continue;
                    }
                    in_memory += edits.len();
                    if ix == self.active_tab {
                        self.apply_active_edits(&text, edits, window, cx);
                    } else {
                        let tab = &mut self.tabs[ix];
                        tab.doc.replace_from_markdown(&search::apply_edits(&text, &edits));
                        tab.doc.dirty = true;
                        tab.preview = false;
                    }
                }
                _ => on_disk.push(path.clone()),
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            let (count, written, failed) = cx
                .background_spawn(async move {
                    let (mut count, mut written, mut failed) = (0usize, Vec::new(), Vec::new());
                    for path in on_disk {
                        // 编码认不出或太大的文件搜索时就跳过了，这里也不算失败
                        if search::read_text(&path).is_none() {
                            continue;
                        }
                        match search::edit_file(&path, |text| relocation.rewrite(text, &path)) {
                            Ok(0) => {}
                            Ok(n) => {
                                count += n;
                                let stamp = tabs::file_disk_stamp(&path);
                                written.push((path, stamp));
                            }
                            Err(err) => failed.push(format!(
                                "{}: {err}",
                                path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                            )),
                        }
                    }
                    (count, written, failed)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                for (path, stamp) in written {
                    if let Some(ix) = this.find_tab_by_path(&path)
                        && ix != this.active_tab
                        && this.tabs[ix].is_lazy()
                    {
                        this.tabs[ix].disk_stamp = stamp;
                    }
                }
                this.links.backlinks.stale = true;
                let locale = Self::locale(cx);
                let note = if failed.is_empty() {
                    Notification::success(locale.format("wiki_updated_notice", "count", &(in_memory + count)))
                } else {
                    Notification::error(locale.format("global_replace_failed", "files", &failed.join("\n")))
                };
                window.push_notification(note, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
