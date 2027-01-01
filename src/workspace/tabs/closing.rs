//! 关闭标签和窗口：未保存时先问，答复之后接着关，以及重新打开最近关闭的标签。

use std::path::PathBuf;

use gpui_kit::{Context, ParentElement, Point, Styled, Window, px};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, WindowExt, h_flex};
use gpui_kit::component::button::ButtonVariants;

use crate::markdown::richtext::LeafAddr;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::action_button;

use super::{DocTab, placeholder_doc, same_path};

/// 等“是否保存”问完之后要关的东西
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum PendingClose {
    Window,
    Tab(u64),
}

impl MarkdownWorkspace {
    /// 关闭标签：有未保存的修改先问
    pub(in crate::workspace) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix == self.active_tab {
            self.close_whiteboard_editor_if_open(window, cx);
            self.end_meeting_if_active(window, cx);
            self.finish_dictation_in_place(window, cx);
        }
        if ix >= self.tabs.len() {
            return;
        }
        if self.tab_doc(ix).dirty {
            let id = self.tabs[ix].id;
            self.switch_tab(ix, window, cx);
            self.prompt_unsaved(PendingClose::Tab(id), window, cx);
            return;
        }
        self.remove_tab(ix, window, cx);
    }

    pub(in crate::workspace) fn close_tab_by_id(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == id) {
            if ix == self.active_tab {
                self.close_whiteboard_editor_if_open(window, cx);
            }
            self.remove_tab(ix, window, cx);
        }
    }

    /// 记下刚关闭的文件路径（供 `Ctrl+Shift+T` 恢复，去重并保留最近 20 条）
    fn record_closed_tab(&mut self, path: PathBuf) {
        self.closed_tabs.retain(|p| !same_path(p, &path));
        self.closed_tabs.push(path);
        if self.closed_tabs.len() > 20 {
            let overflow = self.closed_tabs.len() - 20;
            self.closed_tabs.drain(..overflow);
        }
    }

    /// 重新打开最近关闭的文件标签（`Ctrl+Shift+T`）
    pub(in crate::workspace) fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(path) = self.closed_tabs.pop() {
            if !path.is_file() {
                continue;
            }
            self.open_file_from_path(path, window, cx);
            return;
        }
    }

    /// 直接移除标签（不问是否保存）。最后一个标签关掉后留一个空白文档并回到主页
    pub(super) fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix == self.active_tab {
            self.close_whiteboard_editor_if_open(window, cx);
            self.end_meeting_if_active(window, cx);
            self.finish_dictation_in_place(window, cx);
        }
        if let Some(path) = self.tab_doc(ix).file_path.clone() {
            self.record_closed_tab(path);
        }
        self.release_tab_uploads(ix, window, cx);
        if self.tabs.len() == 1 {
            let id = self.alloc_tab_id();
            let old_tab = std::mem::replace(&mut self.tabs[0], DocTab::new(id, placeholder_doc(), false));
            let old_doc = std::mem::replace(&mut self.doc, placeholder_doc());
            let old_measured = std::mem::take(&mut *self.view_cache.measured.borrow_mut());
            // 将旧文档 AST 与测量缓存移至后台线程析构，避免大文档关闭阻塞 UI 帧
            cx.background_executor()
                .spawn(async move { drop((old_tab, old_doc, old_measured)) })
                .detach();
            self.active_disk_stamp = None;
            self.collapsed_code_blocks.clear();
            self.last_recovery_hash = None;
            self.cursor_leaf = Some(LeafAddr::Block(0));
            self.anchor_leaf = None;
            self.cursor_anchor = 0;
            self.cursor_head = Caret::new(0);
            self.reset_doc_view_state();
            self.scroll_handle.set_offset(Point::default());
            self.reclaim_closed_doc_media(true, window);
            self.flush_upload_cleanup(false, cx);
            self.after_doc_swapped(true, window, cx);
            self.show_home = true;
            self.clear_unused_source_editor(window, cx);
            self.memory.note_entered_home();
            self.home.ensure_browse_dir(self.folder_root.as_ref());
            self.refresh_home_data(cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::HomeIdle, window, cx);
            cx.notify();
            return;
        }
        if ix == self.active_tab {
            // 先释放被关文档的 AST、测量缓存与独享媒体，再载入下一个标签，彻底消除关标签瞬时内存反向飙升
            self.memory.cancel_scroll();
            let old_doc = std::mem::replace(&mut self.doc, placeholder_doc());
            let old_measured = std::mem::take(&mut *self.view_cache.measured.borrow_mut());
            let removed_tab = self.tabs.remove(ix);
            cx.background_executor()
                .spawn(async move { drop((old_doc, old_measured, removed_tab)) })
                .detach();
            let next = ix.min(self.tabs.len() - 1);
            self.reclaim_media_for_tab_index(next, window);
            self.load_tab(next, true, window, cx);
            self.flush_upload_cleanup(false, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
        } else {
            let removed_tab = self.tabs.remove(ix);
            cx.background_executor()
                .spawn(async move { drop(removed_tab) })
                .detach();
            if ix < self.active_tab {
                self.active_tab -= 1;
            }
            self.reclaim_closed_doc_media(false, window);
            self.flush_upload_cleanup(false, cx);
            self.schedule_memory_reclaim(crate::workspace::substates::ReclaimTier::PostTabClose, window, cx);
            self.save_session();
            cx.notify();
        }
    }

    /// 关窗或关标签前问“是否保存”
    pub(in crate::workspace) fn prompt_unsaved(&mut self, pending: PendingClose, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.pending_close = Some(pending);
        self.dismiss_centered_overlays();
        // 问的是哪个标签：对话框开着时，资源管理器打开文件、大文档载入完成、AI 打开文档都会换掉当前标签
        let asked = self.tabs[self.active_tab].id;
        let locale = Self::locale(cx);
        let doc_title = self.document_title(locale);
        let save_weak = cx.entity().downgrade();
        let discard_weak = cx.entity().downgrade();
        let cancel_weak = cx.entity().downgrade();
        let save_label = locale.text("close_save");
        // gpui-kit 1.1 起回车先交给聚焦的按钮，而默认聚焦的第一个按钮是“不保存”
        let save_focus = cx.focus_handle();
        Self::open_confirm_alert_dialog(
            locale.format("unsaved_title", "name", &doc_title),
            Some(save_focus.clone()),
            move |footer, _, cx| {
                let danger_c = cx.theme().danger;
                let save_w = save_weak.clone();
                let discard_w = discard_weak.clone();
                let cancel_w = cancel_weak.clone();
                footer
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        action_button("close-discard")
                            .ghost()
                            .text_color(danger_c)
                            .label(locale.text("close_discard"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = discard_w.update(cx, |this, cx| {
                                    if !this.return_to_asked_tab(asked, window, cx) {
                                        return;
                                    }
                                    this.discard_recovery();
                                    this.doc.dirty = false;
                                    this.continue_pending_close(window, cx);
                                });
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                action_button("close-cancel")
                                    .outline()
                                    .label(locale.text("cancel"))
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = cancel_w.update(cx, |this, _| this.pending_close = None);
                                    }),
                            )
                            .child(
                                action_button("close-save")
                                    .track_focus(&save_focus)
                                    .primary()
                                    .label(save_label)
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = save_w.update(cx, |this, cx| {
                                            if this.return_to_asked_tab(asked, window, cx) {
                                                this.save_file(false, true, window, cx);
                                            }
                                        });
                                    }),
                            ),
                    )
            },
            window,
            cx,
        );
    }

    /// “是否保存”有了答复：保存和放弃都作用在当前标签上，所以先切回当时问的那个标签。
    /// 它已经不在了就不再关任何东西，返回 `false`
    fn return_to_asked_tab(&mut self, asked: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.tabs.iter().position(|t| t.id == asked) else {
            self.pending_close = None;
            return false;
        };
        if ix != self.active_tab {
            self.switch_tab(ix, window, cx);
        }
        true
    }

    /// 当前文档保存或放弃之后，接着关窗口 / 关标签
    pub(in crate::workspace) fn continue_pending_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pending_close.take() {
            Some(PendingClose::Tab(id)) => self.close_tab_by_id(id, window, cx),
            Some(PendingClose::Window) => {
                // 还有别的标签没保存：切过去接着问
                if let Some(ix) = (0..self.tabs.len()).find(|&ix| self.tab_doc(ix).dirty) {
                    self.switch_tab(ix, window, cx);
                    let weak = cx.entity().downgrade();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.prompt_unsaved(PendingClose::Window, window, cx));
                    });
                } else {
                    self.flush_upload_cleanup(true, cx);
                    self.save_session();
                    window.remove_window();
                }
            }
            None => {}
        }
    }

    /// 关窗：所有标签都保存了就直接关，否则从第一个没保存的开始挨个问
    pub(in crate::workspace) fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.hot_handoff_exiting {
            return true;
        }
        // 关窗前先将未关闭的白板会话写回文档，使后续未保存确认框能完整接住修改
        self.close_whiteboard_editor_if_open(window, cx);
        self.end_meeting_if_active(window, cx);
        self.finish_dictation_in_place(window, cx);
        let Some(ix) = (0..self.tabs.len()).find(|&ix| self.tab_doc(ix).dirty) else {
            self.flush_upload_cleanup(true, cx);
            self.save_session();
            return true;
        };
        if window.has_active_dialog(cx) {
            return false;
        }
        self.switch_tab(ix, window, cx);
        self.prompt_unsaved(PendingClose::Window, window, cx);
        false
    }
}
