//! 恢复数据：定时把没保存的正文、白板和后台标签写下来，保存或丢弃后清掉。

use gpui_kit::{App, Context};
use gpui_kit::prelude::*;

use crate::platform;
use crate::storage::{self, RecoveryData};
use crate::workspace::{MarkdownWorkspace, content_hash};

impl MarkdownWorkspace {
    /// 当前文档的路径（恢复数据按它区分），未命名为 `None`。
    pub(super) fn doc_path_key(&self) -> Option<String> {
        self.doc
            .file_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
    }

    /// 当前文档的恢复存储键：已保存文档用文件路径，未命名文档用当前标签独立槽位 ID。
    pub(super) fn doc_recovery_key(&self) -> Option<String> {
        self.doc_path_key().or_else(|| {
            self.tabs
                .get(self.active_tab)
                .and_then(|t| t.untitled_recovery_id.clone())
        })
    }

    pub(super) fn recovery_data(&self, cx: &App) -> RecoveryData {
        self.recovery_data_with(self.current_markdown_for_save(cx))
    }

    /// 当前标签的恢复数据，正文用给出的这份
    pub(super) fn recovery_data_with(&self, content: String) -> RecoveryData {
        let file_path = self.doc_path_key();
        let untitled_id = if file_path.is_none() {
            self.tabs
                .get(self.active_tab)
                .and_then(|t| t.untitled_recovery_id.clone())
        } else {
            None
        };
        RecoveryData {
            file_path,
            untitled_id,
            content,
            saved_at: platform::now_string(),
            bom: self.doc.file_format.bom,
            crlf: self.doc.file_format.crlf,
            encoding: self.doc.file_format.encoding,
        }
    }

    /// 每 2 秒一次：当前标签、正在画的白板、后台标签里没保存的修改都写进恢复数据
    pub(super) fn autosave_recovery(&mut self, cx: &mut Context<Self>) {
        self.settle_meeting_dirty();
        if !self.autosave_whiteboard(cx) {
            self.autosave_active_doc(cx);
        }
        self.autosave_background_tabs(cx);
    }

    /// 后台标签也会有没落盘的修改：全局替换、AI 编辑，或刚改完不到 2 秒就切走了。
    /// 序列化在界面线程上做，一次最多占用几毫秒，剩下的留到下个周期
    fn autosave_background_tabs(&mut self, cx: &mut Context<Self>) {
        const BUDGET: std::time::Duration = std::time::Duration::from_millis(8);
        let started = std::time::Instant::now();
        for ix in 0..self.tabs.len() {
            if ix == self.active_tab || !self.tabs[ix].needs_recovery_write() {
                continue;
            }
            let data = self.stashed_recovery_data(ix);
            let hash = content_hash(&data.content);
            let tab = &mut self.tabs[ix];
            tab.recovery_rev = Some(tab.doc.revision);
            if tab.recovery_hash != Some(hash) {
                tab.recovery_hash = Some(hash);
                let tab_id = tab.id;
                let epoch = storage::reserve_recovery_write(data.storage_key());
                cx.spawn(async move |this, cx| {
                    let saved = cx
                        .background_spawn(async move { storage::save_recovery_reserved(&data, epoch) })
                        .await;
                    if saved.is_err() {
                        let _ = this.update(cx, |this, _| {
                            if let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id)
                                && tab.recovery_hash == Some(hash)
                            {
                                tab.forget_recovery();
                            }
                        });
                    }
                })
                .detach();
            }
            if started.elapsed() > BUDGET {
                break;
            }
        }
    }

    fn autosave_active_doc(&mut self, cx: &mut Context<Self>) {
        if !self.doc.dirty {
            return;
        }
        // 正文在文档里（WYSIWYG，或源码编辑器已清空）且未变化时直接 O(1) 跳过，避免每 2 秒全量序列化文档
        let in_doc = !self.source_editor_live();
        // 会议中用源码模式记纪要时，正文要和逐字稿合并，不能只写编辑器里的文本
        if !in_doc && !self.in_meeting_mode() {
            self.autosave_source_text(cx);
            return;
        }
        if in_doc && self.last_recovery_rev == Some(self.doc.revision) {
            return;
        }
        let rev = Some(self.doc.revision);
        let data = self.recovery_data(cx);
        let hash = content_hash(&data.content);
        if self.last_recovery_hash == Some(hash) {
            self.last_recovery_rev = rev;
            return;
        }
        self.last_recovery_hash = Some(hash);
        self.last_recovery_rev = rev;
        // 写盘放到后台线程，避免大文档 JSON 序列化与原子替换阻塞 UI 线程。
        // 先领取代数：写盘前这份恢复数据若已被保存/放弃删掉，或有更新的写入，这次就不落盘
        let epoch = storage::reserve_recovery_write(data.storage_key());
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move { storage::save_recovery_reserved(&data, epoch) })
                .await;
            if saved.is_err() {
                // 写盘失败：清掉记下的哈希，下个周期即使内容没变也会重试
                let _ = this.update(cx, |this, _| {
                    if this.last_recovery_hash == Some(hash) {
                        this.last_recovery_hash = None;
                        this.last_recovery_rev = None;
                    }
                });
            }
        })
        .detach();
    }

    /// 源码编辑器里的正文。整篇拼成字符串、算哈希都在后台做，界面线程只复制一份共享的文本结构；
    /// 编辑器上次之后没有任何动静就什么都不做。
    fn autosave_source_text(&mut self, cx: &mut Context<Self>) {
        let known = self.last_recovery_hash;
        // 上一次还没写完就等下个周期，免得先后顺序乱了
        if self.source_autosaving || (known.is_some() && !self.source_touched) {
            return;
        }
        self.source_touched = false;
        self.source_autosaving = true;
        let text = self.source_editor.read(cx).text().clone();
        let mut data = self.recovery_data_with(String::new());
        let epoch = storage::reserve_recovery_write(data.storage_key());
        let tab_id = self.active_tab_id();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    data.content = text.to_string();
                    let hash = content_hash(&data.content);
                    let current = known == Some(hash) || storage::save_recovery_reserved(&data, epoch).unwrap_or(false);
                    current.then_some(hash)
                })
                .await;
            let _ = this.update(cx, |this, _| {
                this.source_autosaving = false;
                // 期间保存过、放弃过或者换了标签，记下的哈希已经不是这篇的了
                if this.last_recovery_hash == known && this.active_tab_id() == tab_id && this.source_editor_live() && this.doc.dirty {
                    this.last_recovery_hash = saved;
                    this.last_recovery_rev = None;
                }
            });
        })
        .detach();
    }

    /// 丢弃当前文档的恢复数据（保存成功、选择不保存、换文档时）。
    pub(super) fn discard_recovery(&mut self) {
        storage::clear_recovery_for(self.doc_recovery_key().as_deref());
        self.last_recovery_hash = None;
        self.last_recovery_rev = None;
    }
}
