//! 已打开文档的外部磁盘变更同步：
//! - 外部删除已打开文档：自动标为已删除（划掉原名、保留内存正文、标为未保存），避免静默丢稿
//! - 外部修改已打开文档：若标签无未保存改动（`!dirty`）且内容确有变化，静默自动重载并轻提示；
//!   若存在未保存改动则保留用户输入，仅提示磁盘已有更新

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::{Context, Styled, Window};
use gpui_kit::prelude::*;

use crate::markdown::richtext::RichDoc;
use crate::storage::{self, fileio};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::agent_ops::remap_leaf;
use crate::workspace::substates::agent::{AgentFlash, AgentLogItem};
use crate::workspace::tabs::{DiskStamp, file_disk_stamp, same_path};
use crate::workspace::types::{EditorViewMode, action_button, lucide_icon};

struct ExternalConflictNotice;

#[allow(clippy::large_enum_variant)] // 每次外部改动只产生一个，装箱省不下什么
enum ExternalTabChange {
    Deleted {
        tab_id: u64,
        path: PathBuf,
    },
    Reloaded {
        tab_id: u64,
        path: PathBuf,
        expected_stamp: Option<DiskStamp>,
        stamp: Option<DiskStamp>,
        text: String,
        doc: RichDoc,
    },
    Conflict {
        tab_id: u64,
        path: PathBuf,
        stamp: Option<DiskStamp>,
    },
}

/// `(标签 id, 路径, 已知的磁盘快照, 是否有未保存改动, 是否延迟未加载)`
type TabProbe = (u64, PathBuf, Option<DiskStamp>, bool, bool);

/// 文件看起来被删时，隔多久再查一次
const DELETE_RECHECK_DELAY: Duration = Duration::from_millis(400);

/// 后台核对单个标签的磁盘状态：没变化返回 `None`，否则连同原始探测参数一起返回（判定删除时要重查）。
fn probe_tab(probe: TabProbe) -> Option<(ExternalTabChange, TabProbe)> {
    let (tab_id, path, known_stamp, dirty, is_lazy) = probe.clone();
    if !path.is_file() {
        return Some((ExternalTabChange::Deleted { tab_id, path }, probe));
    }
    // 尚未切过去加载的延迟标签无需提前读盘解析，切过去时会直接读磁盘最新版本
    if is_lazy {
        return None;
    }
    let cur_stamp = file_disk_stamp(&path);
    if known_stamp.is_some() && cur_stamp == known_stamp {
        return None;
    }
    let change = if dirty {
        ExternalTabChange::Conflict {
            tab_id,
            path,
            stamp: cur_stamp,
        }
    } else {
        let (text, format) = fileio::read(&path).ok()?;
        let mut doc = RichDoc::from_markdown(&text, Some(path.clone()));
        doc.file_format = format;
        doc.dirty = false;
        ExternalTabChange::Reloaded {
            tab_id,
            path,
            expected_stamp: known_stamp,
            stamp: cur_stamp,
            text,
            doc,
        }
    };
    Some((change, probe))
}

impl MarkdownWorkspace {
    /// 后台检查所有已打开的磁盘文件标签：零阻塞对比 `(mtime, len)`，仅对真正变化的干净文档读盘重载。
    pub(in crate::workspace) fn sync_open_tabs_from_disk(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let probes: Vec<TabProbe> = (0..self.tabs.len())
            .filter_map(|ix| {
                let doc = self.tab_doc(ix);
                let path = doc.file_path.clone()?;
                let is_lazy = ix != self.active_tab && self.tabs[ix].is_lazy();
                Some((self.tabs[ix].id, path, self.tab_disk_stamp(ix), doc.dirty, is_lazy))
            })
            .collect();
        if probes.is_empty() {
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let first = cx
                .background_spawn(async move {
                    probes.into_iter().filter_map(probe_tab).collect::<Vec<_>>()
                })
                .await;

            // 有的编辑器保存时先删原文件再把临时文件改名回来，文件会短暂不存在。
            // 看起来被删的标签隔一会儿再查两次，确实一直不在才算删除；文件回来了就按修改处理
            let (mut changes, mut missing): (Vec<_>, Vec<_>) = first
                .into_iter()
                .partition(|(change, _)| !matches!(change, ExternalTabChange::Deleted { .. }));
            for _ in 0..2 {
                if missing.is_empty() {
                    break;
                }
                cx.background_executor().timer(DELETE_RECHECK_DELAY).await;
                let retry: Vec<TabProbe> = missing.into_iter().map(|(_, probe)| probe).collect();
                let rechecked = cx
                    .background_spawn(async move {
                        retry.into_iter().filter_map(probe_tab).collect::<Vec<_>>()
                    })
                    .await;
                let (back, still_missing): (Vec<_>, Vec<_>) = rechecked
                    .into_iter()
                    .partition(|(change, _)| !matches!(change, ExternalTabChange::Deleted { .. }));
                changes.extend(back);
                missing = still_missing;
            }
            changes.extend(missing);
            let changes: Vec<ExternalTabChange> = changes.into_iter().map(|(change, _)| change).collect();

            if changes.is_empty() {
                return;
            }

            let _ = this.update_in(cx, |this, window, cx| {
                this.apply_external_tab_changes(changes, window, cx);
            });
        })
        .detach();
    }

    fn apply_external_tab_changes(
        &mut self,
        changes: Vec<ExternalTabChange>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let mut session_changed = false;
        let mut ui_changed = false;

        for change in changes {
            match change {
                ExternalTabChange::Deleted { tab_id, path } => {
                    let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
                        continue;
                    };
                    if !self
                        .tab_doc(ix)
                        .file_path
                        .as_deref()
                        .is_some_and(|p| same_path(p, &path))
                        || path.is_file()
                    {
                        continue;
                    }
                    self.detach_tab_at(ix, cx);
                    session_changed = true;
                    ui_changed = true;
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    window.push_notification(
                        Notification::warning(locale.format("tab_deleted_externally_notice", "name", &name)),
                        cx,
                    );
                }
                ExternalTabChange::Reloaded {
                    tab_id,
                    path,
                    expected_stamp,
                    stamp,
                    text,
                    doc: reloaded,
                } => {
                    let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
                        continue;
                    };
                    // 探测期间若发生过本机保存/重载，已知快照已前进，忽略陈旧的后台重载结果，避免覆盖刚保存的新内容
                    if self.tab_disk_stamp(ix) != expected_stamp {
                        continue;
                    }
                    {
                        let doc = self.tab_doc(ix);
                        if doc.dirty
                            || !doc
                                .file_path
                                .as_deref()
                                .is_some_and(|p| same_path(p, &path))
                        {
                            continue;
                        }
                    }
                    self.set_tab_disk_stamp(tab_id, stamp);
                    let current_md = if ix == self.active_tab {
                        self.current_markdown_for_save(cx)
                    } else {
                        self.tab_doc(ix).to_markdown()
                    };
                    if current_md == text {
                        // 正文没变，但编码或换行符可能被别的程序改了：记下来，之后按新的格式保存
                        let format = reloaded.file_format;
                        if let Some((_, doc)) = self.tab_doc_mut_by_id(tab_id)
                            && doc.file_format != format
                        {
                            doc.file_format = format;
                            ui_changed = true;
                        }
                        continue;
                    }
                    // 和重载前按块比较：没变的块沿用原来的块 ID（排版缓存不失效、页面不跳），变了的块闪一下，
                    // 活动页记一条“外部修改”（AI 没用 Plume 的工具、直接改文件时也能看到改了哪里，设计文档 6.6）
                    let mut reloaded = reloaded;
                    let (pairs, changed_ids, old_len) = {
                        let old = self.tab_doc(ix);
                        let pairs = crate::agent::doc_ops::match_blocks(&old.blocks, &reloaded.blocks);
                        reloaded.reuse_block_ids(old, &pairs);
                        let kept: HashSet<usize> = pairs.iter().map(|&(_, n)| n).collect();
                        let changed: HashSet<u64> = (0..reloaded.blocks.len())
                            .filter(|n| !kept.contains(n))
                            .map(|n| reloaded.blocks[n].id())
                            .collect();
                        (pairs, changed, old.blocks.len())
                    };
                    let new_len = reloaded.blocks.len();
                    let mut item = AgentLogItem::new("external", "external", String::new(), None);
                    item.path = Some(path.clone());
                    item.changed = Some(changed_ids.len() as u64);
                    item.removed = Some(old_len.saturating_sub(pairs.len()) as u64);
                    self.agent.push_item(item);
                    if ix == self.active_tab {
                        // 正在编辑白板时先同步写回；若写回导致文档变脏则放弃静默覆盖，保护用户画作
                        if self.whiteboard_editor.is_some() {
                            self.close_whiteboard_editor_if_open(window, cx);
                            if self.doc.dirty {
                                // 磁盘快照已前进到外部版本：必须按冲突提示用户，否则下次保存会无提示覆盖外部修改
                                self.push_external_conflict_notice(tab_id, path, window, cx);
                                ui_changed = true;
                                continue;
                            }
                        }
                        let prev_scroll = self.scroll_handle.offset();
                        // 版本号接着数：放映等按它判断内容变了没有
                        reloaded.revision = self.doc.revision.wrapping_add(1);
                        self.doc = reloaded;
                        // 块 ID 沿用了，按 ID 存的实测高度和折叠状态仍然有效，不清
                        self.reset_doc_view_state();
                        if let Some(leaf) = self.cursor_leaf {
                            let (new_leaf, exact) = remap_leaf(leaf, &pairs, new_len);
                            self.cursor_leaf = Some(new_leaf);
                            if !exact {
                                self.anchor_leaf = None;
                                self.cursor_anchor = 0;
                                self.cursor_head = gpui_kit::base::text::editor_host::Caret::new(0);
                            }
                        }
                        self.clamp_cursor_after_doc_change();
                        self.scroll_handle.set_offset(prev_scroll);
                        if self.mode != EditorViewMode::Wysiwyg {
                            self.sync_source_editor_from_doc(false, window, cx);
                        } else if !changed_ids.is_empty() {
                            self.agent.flash = Some(AgentFlash {
                                tab_id,
                                blocks: changed_ids,
                                started: std::time::Instant::now(),
                                reduced_motion: cx.reduce_motion(),
                            });
                        }
                    } else {
                        self.tabs[ix].doc = reloaded;
                        self.tabs[ix].remap_cursor(&|leaf| remap_leaf(leaf, &pairs, new_len));
                    }
                    ui_changed = true;
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    window.push_notification(
                        Notification::info(locale.format("tab_reloaded_externally_notice", "name", &name)),
                        cx,
                    );
                }
                ExternalTabChange::Conflict {
                    tab_id,
                    path,
                    stamp,
                } => {
                    let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
                        continue;
                    };
                    if !self
                        .tab_doc(ix)
                        .file_path
                        .as_deref()
                        .is_some_and(|p| same_path(p, &path))
                    {
                        continue;
                    }
                    self.set_tab_disk_stamp(tab_id, stamp);
                    self.push_external_conflict_notice(tab_id, path, window, cx);
                }
            }
        }

        if session_changed {
            self.save_session();
        }
        if ui_changed {
            cx.notify();
        }
    }

    /// 外部修改与本地未保存修改冲突：弹出带「重新加载」按钮的常驻提示（同一标签只保留一条）。
    fn push_external_conflict_notice(
        &mut self,
        tab_id: u64,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let msg = locale.format("tab_external_conflict_notice", "name", &name);
        let reload_label = locale.text("tab_external_reload_action");
        let ws_weak = cx.entity().downgrade();
        let reload_path = path;
        window.push_notification(
            Notification::warning(msg)
                .id1::<ExternalConflictNotice>(tab_id)
                .items_center()
                .action(move |_, _, cx| {
                    let ws = ws_weak.clone();
                    let p = reload_path.clone();
                    action_button(("ext-reload", tab_id))
                        .outline()
                        .icon(lucide_icon("icons/refresh-cw.svg"))
                        .label(reload_label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            let p_inner = p.clone();
                            let _ = ws.update(cx, |workspace, cx| {
                                workspace.reload_tab_from_disk(tab_id, p_inner, window, cx);
                            });
                            this.dismiss(window, cx);
                        }))
                }),
            cx,
        );
    }

    /// 用户在外部修改冲突提示中点击「重新加载」后，从磁盘强制重载指定标签（保留滚动位置并清除冲突脏标记）。
    pub(in crate::workspace) fn reload_tab_from_disk(
        &mut self,
        tab_id: u64,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if tab_id == self.active_tab_id() {
            self.close_whiteboard_editor_if_open(window, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let stamp = file_disk_stamp(&path);
                    let (text, format) = fileio::read(&path).map_err(|e| (path.clone(), e.to_string()))?;
                    let mut doc = RichDoc::from_markdown(&text, Some(path.clone()));
                    doc.file_format = format;
                    doc.dirty = false;
                    Ok::<_, (PathBuf, String)>((path, stamp, doc))
                })
                .await;
            let (path, stamp, mut reloaded) = match loaded {
                Ok(ok) => ok,
                Err((_, err)) => {
                    let _ = this.update_in(cx, |_, window, cx| {
                        let msg = Self::locale(cx).format("error_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(ix) = this.tabs.iter().position(|t| t.id == tab_id) else {
                    return;
                };
                if !this
                    .tab_doc(ix)
                    .file_path
                    .as_deref()
                    .is_some_and(|p| same_path(p, &path))
                {
                    return;
                }
                this.set_tab_disk_stamp(tab_id, stamp);
                if ix == this.active_tab {
                    let prev_scroll = this.scroll_handle.offset();
                    this.discard_recovery();
                    reloaded.revision = this.doc.revision.wrapping_add(1);
                    this.doc = reloaded;
                    this.view_cache.measured.borrow_mut().blocks.clear();
                    this.collapsed_code_blocks.clear();
                    this.reset_doc_view_state();
                    this.clamp_cursor_after_doc_change();
                    this.scroll_handle.set_offset(prev_scroll);
                    if this.mode != EditorViewMode::Wysiwyg {
                        this.sync_source_editor_from_doc(false, window, cx);
                    }
                } else {
                    storage::clear_recovery_for(Some(&path.to_string_lossy()));
                    this.tabs[ix].forget_recovery();
                    this.tabs[ix].doc = reloaded;
                    this.tabs[ix].measured.blocks.clear();
                    this.tabs[ix].collapsed_code_blocks.clear();
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let notice = Self::locale(cx).format("tab_reloaded_externally_notice", "name", &name);
                window.push_notification(Notification::info(notice), cx);
                cx.notify();
            });
        })
        .detach();
    }
}
