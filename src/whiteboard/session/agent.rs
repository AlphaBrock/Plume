//! AI 读写正打开着的画布。改动交给这里的编辑器，一次调用一步撤销；用户正在拖动、打字时不动手。
//! 关闭白板时和用户自己画的一起写回文档。

use gpui_kit::{Context, SharedString};

use super::{WhiteboardSession, save_output_hash};
use crate::whiteboard::figure::{self, Board, Revised, Revision, Untouched};

impl WhiteboardSession {
    /// 用户正在画、正在打字，或者开着对话框
    pub fn agent_busy(&self) -> bool {
        self.editor.is_busy() || self.pressed.is_some() || self.mermaid.is_some() || self.formula.is_some() || self.export.is_some()
    }

    /// 画布上现在的内容
    pub fn agent_board(&self) -> Board {
        let (extras, untouched) = self.extras_now();
        let mut board = Board::of(self.editor.elements.clone(), extras);
        // 指纹照存盘再读回来的样子算，画布上的可能差一点零头；上面已经核对过了
        board.edited &= !untouched;
        board
    }

    /// 画布和打开时不一样了，还没写回文档
    pub fn unsaved(&self) -> bool {
        self.output_hash() != self.initial_save_hash
    }

    /// 打开以后用户自己改过画布（AI 改的不算，撤销回打开时的样子也不算）
    pub fn user_changed(&self) -> bool {
        ![self.agent_hash, self.initial_save_hash].contains(&self.output_hash())
    }

    /// 写到画布上。做不了时说明为什么，画布不变。`notice` 是底部的提示。
    pub fn agent_revise(&mut self, revision: &Revision, notice: impl Into<SharedString>, cx: &mut Context<Self>) -> Result<Revised, String> {
        let before = self.agent_board();
        let quiet = !self.user_changed();
        let mut done = Ok(Revised::default());
        self.glide_change(cx, |editor, viewport| {
            done = figure::revise(editor, revision, before.palette(), viewport);
            if matches!(revision, Revision::Replace { .. }) && done.is_ok() {
                // 整张都换了，给用户看全
                editor.fit(viewport);
            }
        });
        let done = done?;
        if figure::restamp(&mut self.extras, revision, &before, &self.editor.elements) {
            // 之后用户又撤销回去，来历也跟着回去，所以旧的那份留着
            self.untouched.extend(Untouched::stamped(&self.editor.elements, &self.extras));
        }
        if quiet {
            self.agent_hash = self.output_hash();
        }
        self.after(cx);
        self.notify_user(notice, cx);
        Ok(done)
    }

    /// 现在存盘会写出的内容的哈希
    pub(super) fn output_hash(&self) -> u64 {
        save_output_hash(&self.editor.elements, &self.extras_now().0)
    }

    /// 现在存盘会写出的附加数据：撤销、重做以后，来历跟着画面走。画面还是 AI 画的那张时第二项为真
    fn extras_now(&self) -> (super::SceneExtras, bool) {
        let mut extras = self.extras.clone();
        let untouched = self.keep_stamp(&self.editor.elements, &mut extras);
        (extras, untouched)
    }

    /// 还是 AI 画的某一张图（只整张切换过样式也算）时，把来历换成那张的，返回真。最近的先看
    pub(super) fn keep_stamp(&self, elements: &[super::Element], extras: &mut super::SceneExtras) -> bool {
        self.untouched.iter().rev().any(|figure| figure.keep_stamp(elements, extras))
    }
}
