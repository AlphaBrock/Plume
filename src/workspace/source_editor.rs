//! 源码编辑器的正文与文档之间的同步：载入、清空和从主页回来时放回原处。

use gpui_kit::{Context, Window};

use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::{ParkedSourceView, rescaled_source_scroll};
use crate::workspace::types::EditorViewMode;

impl MarkdownWorkspace {
    /// 编程式更新输入框值时临时屏蔽 `InputEvent::Change` 反向写回（支持嵌套调用，杜绝早退漏复位）。
    pub(super) fn with_sync_suppressed<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.suppress_sync;
        self.suppress_sync = true;
        let out = f(self);
        self.suppress_sync = prev;
        out
    }

    /// 将指定 Markdown 文本同步到源码编辑器：若 `(tab_id, doc.revision)` 已同步且未经编辑，
    /// 直接跳过 `set_value`（避免重建 Rope、重置高亮器与软换行排版），实现毫秒级切换。
    pub(super) fn sync_source_editor_with_markdown(
        &mut self,
        md: String,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = self.doc_cache_key();
        if self.source.synced_key == Some(key) && !self.source.edited_since_sync {
            if focus {
                self.source_editor.update(cx, |s, cx| s.focus(window, cx));
            }
            return;
        }
        self.source.prev_len.set(md.len());
        let parked = self.source.note_loaded(key);
        self.source.drawn_line_ratio.set(0.0);
        let (font_size, line_ratio) = (self.font_size(), self.source_line_height());
        self.with_sync_suppressed(|this| {
            this.source_editor.update(cx, |s, cx| {
                s.set_value(md, window, cx);
                // 主页上清空过：光标、选区和滚动放回原处（文档变短了由编辑器自己夹到末尾）
                if let Some(view) = parked {
                    s.set_selections(view.selections, cx);
                    s.set_scroll_y_f64(rescaled_source_scroll(view.scroll_y, font_size, view.line_ratio, line_ratio), cx);
                }
                if focus {
                    s.focus(window, cx);
                }
            });
        });
    }

    /// 改了行高后第一次画源码编辑器之前，把滚动位置换算到新行高，看着的内容留在原处。
    /// 软换行只看宽度，行高变了行数不变，按行换算就是准的
    pub(in crate::workspace) fn keep_source_rows_in_place(&mut self, cx: &mut Context<Self>) {
        if self.mode == EditorViewMode::Wysiwyg {
            self.source.drawn_line_ratio.set(0.0);
            return;
        }
        if self.source.parked.is_some() {
            return;
        }
        let ratio = self.source_line_height();
        let drawn = self.source.drawn_line_ratio.replace(ratio);
        if drawn > 0.0 && drawn != ratio {
            let font_size = self.font_size();
            self.source_editor.update(cx, |ed, cx| {
                let y = rescaled_source_scroll(ed.scroll_y_f64(), font_size, drawn, ratio);
                ed.set_scroll_y_f64(y, cx);
            });
        }
    }

    /// 源码编辑器里现在是不是当前文档的正文。所见即所得下，或主页久置后被清空时都不是，正文以 `doc` 为准。
    /// 要读源码正文的地方看它（或直接用 `current_markdown`），不能只看 `mode`
    pub(super) fn source_editor_live(&self) -> bool {
        self.mode != EditorViewMode::Wysiwyg && self.source.parked.is_none()
    }

    /// 源码编辑器在主页上被清空过就从文档重新载入，光标和滚动放回原处；没清空过是 O(1) 空操作。
    /// 要显示源码编辑器、或往里面写东西之前调用
    pub(super) fn ensure_source_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditorViewMode::Wysiwyg || self.source.parked.is_none() {
            return;
        }
        self.load_source_editor_from_doc(false, window, cx);
        self.refresh_search(cx);
    }

    /// 将当前文档内容同步到源码编辑器（不触发反向脏标记）。
    pub(super) fn sync_source_editor_from_doc(
        &mut self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 停在主页且编辑器已清空（磁盘重载、白板写回等）：正文已在文档里，等离开主页再载入
        if self.show_home && self.source.parked.is_some() {
            return;
        }
        self.load_source_editor_from_doc(focus, window, cx);
    }

    fn load_source_editor_from_doc(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.doc_cache_key();
        if self.source.synced_key == Some(key) && !self.source.edited_since_sync {
            if focus {
                self.source_editor.update(cx, |s, cx| s.focus(window, cx));
            }
            return;
        }
        let sync = self
            .doc
            .emit_with_source_sync(crate::markdown::richtext::LeafAddr::Block(0), 0, None);
        self.source.heading_lines = sync.heading_lines;
        self.sync_source_editor_with_markdown(sync.markdown, focus, window, cx);
    }

    /// 处于 WYSIWYG 模式或主页时，清空 `source_editor` 里滞留的旧文档 Rope/高亮缓冲，
    /// 消除“切过源码模式后关闭大文档永久常驻数 MB”的内存残留。
    ///
    /// 源码模式停在主页时，先把还没解析进文档的编辑同步回 `doc`，再记为已清空（`source.parked`）；
    /// 离开主页时由 `show_editor_area` 重新载入。
    pub(in crate::workspace) fn clear_unused_source_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.show_home && self.mode != EditorViewMode::Wysiwyg {
            return;
        }
        if self.source_editor.read(cx).text().len() == 0 && self.source.synced_key.is_none() {
            return;
        }
        if self.source_editor_live() {
            self.sync_source_into_doc(cx);
            let view = {
                let ed = self.source_editor.read(cx);
                // 在设置里改过行高但还没回去画过的，滚动位置对应的仍是上一帧的行高
                ParkedSourceView {
                    selections: ed.selections(),
                    scroll_y: ed.scroll_y_f64(),
                    line_ratio: self.source.drawn_line_ratio.get(),
                }
            };
            self.source.park(view);
        } else {
            self.source.note_cleared();
        }
        self.with_sync_suppressed(|this| {
            this.source_editor.update(cx, |s, cx| {
                s.set_value(String::new(), window, cx);
            });
        });
        self.source.clear_beacon(cx);
    }
}
