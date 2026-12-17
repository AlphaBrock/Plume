//! AI 改动的正文内审阅（设计文档 7.2）：被 AI 改过的块左侧一道色条加淡底色，一直留到用户“保留”或“撤销”；
//! 编辑区底部居中浮出审阅条——逐处跳转、保留、撤销、下一个文件，AI 操作期间同时显示进度，
//! 需要确认的操作也在这里问。
//!
//! 改动已经按保存策略生效：“保留”只是清掉标记，“撤销”沿用一次修改一步的撤销。

use std::collections::HashSet;
use std::time::Instant;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Icon, Sizable, WindowExt, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled,
    TestSupportExt, Window, div, px,
};

use crate::markdown::richtext::LeafAddr;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::chrome::agent_panel::step_text;
use crate::workspace::substates::agent::{AgentFlash, ReviewChange};
use crate::workspace::types::lucide_icon;
use crate::workspace::{EditorViewMode, MarkdownWorkspace};

/// 审阅条离编辑区底边的距离（在状态栏上面）
const BAR_BOTTOM: f32 = 40.;

/// 把文档里标着的块按位置连成一处处改动（相邻的块算一处），返回每处的块序号
pub(in crate::workspace) fn group_hunks(marked: &[bool]) -> Vec<Vec<usize>> {
    let mut hunks: Vec<Vec<usize>> = Vec::new();
    for (ix, on) in marked.iter().enumerate() {
        if !on {
            continue;
        }
        match hunks.last_mut() {
            Some(h) if h.last() == Some(&(ix - 1)) => h.push(ix),
            _ => hunks.push(vec![ix]),
        }
    }
    hunks
}

impl MarkdownWorkspace {
    /// 某个标签里还标着的改动
    fn agent_tab_reviews(&self, ix: usize) -> Vec<ReviewChange> {
        let Some(tab_id) = self.tabs.get(ix).map(|t| t.id) else {
            return Vec::new();
        };
        if !self.agent.reviews.iter().any(|r| r.tab_id == tab_id) {
            return Vec::new();
        }
        let present: HashSet<u64> = self.tab_doc(ix).blocks.iter().map(|b| b.id()).collect();
        let present = |b: u64| present.contains(&b);
        self.agent.reviews_for(tab_id, &present).cloned().collect()
    }

    /// 某个标签里标着的块
    fn agent_marked_ids(&self, ix: usize) -> HashSet<u64> {
        self.agent_tab_reviews(ix).into_iter().flat_map(|r| r.blocks).collect()
    }

    /// 当前文档里标着的块（正文渲染用；源码模式和主页上不标）
    pub(in crate::workspace) fn agent_review_block_set(&self) -> HashSet<u64> {
        if self.show_home || self.mode != EditorViewMode::Wysiwyg || self.agent.reviews.is_empty() {
            return HashSet::new();
        }
        self.agent_marked_ids(self.active_tab)
    }

    /// 某个标签里的一处处改动（块序号）
    pub(in crate::workspace) fn agent_review_hunks(&self, ix: usize) -> Vec<Vec<usize>> {
        let marked = self.agent_marked_ids(ix);
        if marked.is_empty() {
            return Vec::new();
        }
        let flags: Vec<bool> = self.tab_doc(ix).blocks.iter().map(|b| marked.contains(&b.id())).collect();
        group_hunks(&flags)
    }

    /// 标签上要不要显示“有待审阅的改动”的小圆点
    pub(in crate::workspace) fn tab_has_reviews(&self, ix: usize) -> bool {
        !self.agent_tab_reviews(ix).is_empty()
    }

    /// 滚到这些块并闪一下
    pub(in crate::workspace) fn agent_reveal_blocks(&mut self, blocks: &[u64], window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.doc.blocks.iter().position(|b| blocks.contains(&b.id())) else {
            return;
        };
        self.pending_scroll_leaf = Some((LeafAddr::Block(index), Some(0.3)));
        self.agent.flash = Some(AgentFlash {
            tab_id: self.active_tab_id(),
            blocks: blocks.iter().copied().collect(),
            started: Instant::now(),
            reduced_motion: cx.reduce_motion(),
        });
        window.refresh();
        cx.notify();
    }

    /// 审阅条上的 ‹ ›：跳到上一处 / 下一处（`delta == 0` 跳到当前这处）
    pub(in crate::workspace) fn agent_review_jump(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let hunks = self.agent_review_hunks(self.active_tab);
        if hunks.is_empty() {
            return;
        }
        let n = hunks.len() as isize;
        let cur = (self.agent.review_cursor as isize).min(n - 1);
        let next = (cur + delta).rem_euclid(n) as usize;
        self.agent.review_cursor = next;
        let ids: Vec<u64> = hunks[next].iter().map(|&i| self.doc.blocks[i].id()).collect();
        self.agent_reveal_blocks(&ids, window, cx);
    }

    /// “保留”：清掉当前文档的标记
    pub(in crate::workspace) fn agent_keep_active_reviews(&mut self, cx: &mut Context<Self>) {
        let tab_id = self.active_tab_id();
        self.agent.keep_reviews(tab_id);
        cx.notify();
    }

    /// “撤销”：从最近的一次起，逐次撤销当前文档里 AI 的修改；某次之后用户又改过就停下
    pub(in crate::workspace) fn agent_undo_active_reviews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            return;
        }
        let mut list = self.agent_tab_reviews(self.active_tab);
        list.sort_by_key(|r| std::cmp::Reverse(r.undo_depth));
        let Some(first) = list.first() else {
            return;
        };
        if self.doc.revision != first.revision {
            let msg = Self::locale(cx).text("agent_undo_unavailable");
            window.push_notification(Notification::warning(msg), cx);
            return;
        }
        let mut all_saved = true;
        for (i, r) in list.iter().enumerate() {
            if i > 0 && self.doc.undo_depth() != r.undo_depth {
                break;
            }
            all_saved &= r.saved;
            self.do_undo(window, cx);
            self.agent.reviews.retain(|x| x.item_id != r.item_id);
            if let Some(item) = self.agent.log.iter_mut().find(|x| x.id == r.item_id) {
                item.undone = true;
            }
        }
        self.agent.review_cursor = 0;
        self.agent_save_after_undo(all_saved);
        cx.notify();
    }

    /// AI 的修改当时自动存了盘：撤销后也存盘，磁盘上回到改之前（之前就有未保存修改的不动）
    pub(in crate::workspace) fn agent_save_after_undo(&mut self, all_saved: bool) {
        if !all_saved || !self.doc.dirty {
            return;
        }
        if let Some(path) = self.doc.file_path.clone() {
            let _ = self.agent_save_tab(self.active_tab, &path);
        }
    }

    /// 下一个有待审阅改动的标签
    fn agent_next_review_tab(&self) -> Option<usize> {
        let n = self.tabs.len();
        (1..n).map(|d| (self.active_tab + d) % n).find(|&ix| self.tab_has_reviews(ix))
    }

    pub(in crate::workspace) fn agent_open_next_review_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.agent_next_review_tab() {
            self.switch_tab(ix, window, cx);
            self.agent.review_cursor = 0;
            self.agent_review_jump(0, window, cx);
        }
    }

    /// 编辑区底部的审阅条；没有可显示的内容、退场动画也播完时返回 `None`
    pub(in crate::workspace) fn render_agent_review_bar(
        &mut self,
        pal: Palette,
        left_offset: f32,
        right_offset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let content = self.agent_review_bar_content(pal, window, cx);
        let presence = motion::overlay_presence("agent-review-bar", content.is_some(), window, cx);
        if let Some((_, confirm)) = &content {
            self.agent.bar_was_confirm = *confirm;
        }
        if !presence.visible() {
            return None;
        }
        // 退场时内容已经没了：留一个空条淡出
        let bar = match content {
            Some((bar, _)) => bar,
            None => self.agent_bar_shell(pal, self.agent.bar_was_confirm).w(px(240.)).into_any_element(),
        };
        let bar = presence.apply(div().max_w_full().min_w_0().flex().child(bar), motion::PopoverDirection::Up(12.0));
        Some(
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(BAR_BOTTOM))
                .px(px(crate::ui::theme::GAP))
                .when(left_offset > 0.5, |d| d.child(div().flex_none().w(px(left_offset))))
                .child(div().flex_1().min_w_0().px(px(12.)).flex().justify_center().child(bar))
                .when(right_offset > 0.5, |d| d.child(div().flex_none().w(px(right_offset))))
                .into_any_element(),
        )
    }

    /// 审阅条的外框：确认请求用强调色淡底
    fn agent_bar_shell(&self, pal: Palette, confirm: bool) -> gpui_kit::Stateful<gpui_kit::Div> {
        h_flex()
            .id("agent-review-bar")
            .h(px(40.))
            .max_w(px(760.))
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(4.))
            .pl(px(14.))
            .pr(px(6.))
            .rounded_full()
            .bg(pal.card_surface)
            .border_1()
            .border_color(if confirm { pal.accent.opacity(0.45) } else { pal.border })
            .when(confirm, |d| d.bg(pal.accent.opacity(0.08)))
            .text_size(px(13.))
            .text_color(pal.text)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    /// 本帧审阅条的内容和它是不是确认请求；什么都不用显示时返回 `None`
    fn agent_review_bar_content(&self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<(AnyElement, bool)> {
        let _ = window;
        if !self.prefs.agent_enabled || self.chrome_hidden() {
            return None;
        }
        let locale = Self::locale(cx);
        let sep = || div().px(px(4.)).text_color(pal.text_dimmed).child("·");

        // 确认请求优先
        if let Some(c) = &self.agent.confirm {
            let bar = self
                .agent_bar_shell(pal, true)
                .child(Icon::default().path("icons/shield-alert.svg").size(px(15.)).text_color(pal.accent))
                .child(div().pl(px(4.)).font_weight(FontWeight::SEMIBOLD).child(c.client.clone()))
                .child(div().min_w_0().truncate().text_color(pal.text_muted).child(c.what.clone()))
                .child(div().w(px(8.)))
                .child(
                    Button::new(("agent-confirm-allow", c.key))
                        .primary()
                        .small()
                        .rounded_full()
                        .label(locale.text("agent_confirm_allow"))
                        .on_click(cx.listener(|this, _, _, cx| this.agent_answer_confirm(true, cx))),
                )
                .child(
                    Button::new(("agent-confirm-deny", c.key))
                        .ghost()
                        .small()
                        .rounded_full()
                        .label(locale.text("agent_confirm_deny"))
                        .on_click(cx.listener(|this, _, _, cx| this.agent_answer_confirm(false, cx))),
                )
                .test_support()
                .into_any_element();
            return Some((bar, true));
        }

        // 主页和设置页上只问确认，进度和审阅留在编辑区
        if self.show_home {
            return None;
        }
        let activity = self.agent.activity.as_ref().filter(|a| a.active_at(Instant::now()));
        let reviewing = !self.show_home && self.mode == EditorViewMode::Wysiwyg;
        let hunks = if reviewing { self.agent_review_hunks(self.active_tab) } else { Vec::new() };
        if activity.is_none() && hunks.is_empty() {
            return None;
        }

        let mut bar = self.agent_bar_shell(pal, false);
        // AI 还在操作：谁在做什么、第几步
        if let Some(a) = activity {
            let mut text = match (&a.file, a.writing) {
                (Some(f), true) => locale.format("agent_status_writing", "file", f),
                (Some(f), false) => locale.format("agent_status_reading", "file", f),
                (None, _) => locale.text("agent_status_working").to_string(),
            };
            if let Some(p) = &a.progress {
                if let Some(s) = step_text(p, locale) {
                    text = format!("{text} · {s}");
                }
                text = format!("{text} · {}", p.message);
            }
            bar = bar
                .child(div().size(px(7.)).flex_none().rounded_full().bg(pal.accent))
                .child(
                    div()
                        .id("agent-bar-status")
                        .pl(px(4.))
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| this.open_agent_panel(window, cx)))
                        .child(a.client.clone()),
                )
                .child(div().flex_1().min_w_0().max_w(px(300.)).truncate().text_color(pal.text_muted).child(text));
            if !hunks.is_empty() {
                bar = bar.child(sep());
            } else {
                bar = bar.pr(px(14.));
            }
        }

        if !hunks.is_empty() {
            let total = hunks.len();
            let cur = self.agent.review_cursor.min(total - 1) + 1;
            let client = self
                .agent
                .reviews
                .iter()
                .rev()
                .find(|r| r.tab_id == self.active_tab_id())
                .map(|r| r.client.clone())
                .unwrap_or_default();
            let nav = |id: &'static str, icon: &'static str, tip: &'static str, delta: isize| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .compact()
                    .rounded_full()
                    .icon(lucide_icon(icon))
                    .tooltip(tip)
                    .on_click(cx.listener(move |this, _, window, cx| this.agent_review_jump(delta, window, cx)))
            };
            bar = bar
                .when(activity.is_none(), |d| d.child(div().size(px(7.)).flex_none().rounded_full().bg(pal.accent)))
                .child(
                    div()
                        .pl(px(4.))
                        .flex_none()
                        .whitespace_nowrap()
                        .child(locale.text("agent_review_summary").replace("{client}", &client).replace("{count}", &total.to_string())),
                )
                .child(sep())
                .child(nav("agent-review-prev", "icons/chevron-left.svg", locale.text("agent_review_prev"), -1))
                .child(div().flex_none().text_color(pal.text_muted).child(format!("{cur}/{total}")))
                .child(nav("agent-review-next", "icons/chevron-right.svg", locale.text("agent_review_next"), 1))
                .child(div().w(px(6.)))
                .child(
                    Button::new("agent-review-keep")
                        .primary()
                        .small()
                        .rounded_full()
                        .label(locale.text("agent_review_keep"))
                        .on_click(cx.listener(|this, _, _, cx| this.agent_keep_active_reviews(cx))),
                )
                .child(
                    Button::new("agent-review-undo")
                        .ghost()
                        .small()
                        .rounded_full()
                        .label(locale.text("agent_review_undo"))
                        .on_click(cx.listener(|this, _, window, cx| this.agent_undo_active_reviews(window, cx))),
                )
                .when(self.agent_next_review_tab().is_some(), |d| {
                    d.child(
                        Button::new("agent-review-next-file")
                            .ghost()
                            .small()
                            .rounded_full()
                            .label(locale.text("agent_review_next_file"))
                            .on_click(cx.listener(|this, _, window, cx| this.agent_open_next_review_file(window, cx))),
                    )
                });
        }
        Some((bar.test_support().into_any_element(), false))
    }
}

#[cfg(test)]
mod tests {
    use super::group_hunks;

    #[test]
    fn adjacent_marked_blocks_form_one_hunk() {
        let flags = [false, true, true, false, true, false, false, true];
        assert_eq!(group_hunks(&flags), vec![vec![1, 2], vec![4], vec![7]]);
        assert!(group_hunks(&[false, false]).is_empty());
        assert_eq!(group_hunks(&[true]), vec![vec![0]]);
    }
}
