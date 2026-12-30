//! AI 改动的正文内审阅（设计文档 7.2）：被 AI 改过的块左侧一道色条加淡底色，一直留到用户“保留”或“撤销”；
//! 编辑区底部居中浮出审阅条（参照 VS Code 的编辑区浮条和 Zed 的 agent diff 工具栏，只放图标和两个按钮）：
//! AI 操作期间一个转圈图标（说明在提示里）、逐处跳转、保留、撤销、下一个文件；需要确认的操作也在这里问。
//! 只在编辑区显示，主页和设置页上的确认请求转到右侧 AI 面板。
//!
//! 改动已经按保存策略生效：“保留”只是清掉标记，“撤销”沿用一次修改一步的撤销。

use std::collections::HashSet;
use std::time::Instant;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Selectable, Sizable, WindowExt, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, HighlightStyle, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StrikethroughStyle, Styled, StyledText, TestSupportExt, Window, div, px,
};

use crate::markdown::richtext::LeafAddr;
use crate::markdown::style::BodyWeight;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::chrome::agent_panel::step_text;
use crate::workspace::substates::agent::{AgentFlash, GhostAnchor, ReviewChange};
use crate::workspace::types::lucide_icon;
use crate::workspace::{EditorViewMode, MarkdownWorkspace};

/// 审阅条离编辑区底边的距离（在状态栏上面）
const BAR_BOTTOM: f32 = 40.;
/// 审阅条的高度
const BAR_H: f32 = 36.;
/// 审阅条显示时正文底部要留的空白：条高 + 离底边距离 + 一点余量
pub(in crate::workspace) const BAR_CLEARANCE: f32 = BAR_H + BAR_BOTTOM + 48.;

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

/// 正文里显示的一段旧文字（改前的版本或整块删掉的内容）：不是文档内容，不能编辑、不会保存
pub(in crate::workspace) struct Ghost {
    pub(in crate::workspace) text: String,
    /// 划掉的部分；整块删掉时是整段
    pub(in crate::workspace) struck: Vec<std::ops::Range<usize>>,
    /// 整块删掉的内容（整块淡红底）
    pub(in crate::workspace) whole: bool,
}

/// 当前文档这一帧要显示的前后对比
#[derive(Default)]
pub(in crate::workspace) struct DiffView {
    /// 新加的字（按叶子键，字节区间）
    pub(in crate::workspace) inserts: std::collections::HashMap<u64, Vec<std::ops::Range<usize>>>,
    /// 显示在某块上面 / 下面的旧文字
    pub(in crate::workspace) above: std::collections::HashMap<u64, Vec<Ghost>>,
    pub(in crate::workspace) below: std::collections::HashMap<u64, Vec<Ghost>>,
}

impl DiffView {
    /// 某块上下的旧文字，按顺序画成划掉的灰字
    pub(in crate::workspace) fn ghosts(&self, block: u64, above: bool) -> Option<&Vec<Ghost>> {
        if above { self.above.get(&block) } else { self.below.get(&block) }
    }
}

/// 一段旧文字：删去的部分淡红底加删除线（和 VS Code 一样红删绿增），其余淡灰；整块删掉的内容整块淡红底
pub(in crate::workspace) fn render_ghost(g: &Ghost, pal: Palette, dark: bool, font_size: f32, line_height: f32, weight: &BodyWeight) -> AnyElement {
    let struck = HighlightStyle {
        color: Some(pal.text),
        background_color: (!g.whole).then(|| pal.diff_removed.opacity(if dark { 0.28 } else { 0.18 })),
        strikethrough: Some(StrikethroughStyle { thickness: px(1.), color: Some(pal.diff_removed) }),
        ..Default::default()
    };
    weight
        .apply(div())
        .relative()
        .w_full()
        .my(px(2.))
        .text_size(px(font_size))
        .line_height(px(line_height))
        .text_color(pal.text_dimmed)
        // 旧内容左侧一道系统红竖条，和新内容的绿条对齐
        .child(div().absolute().left(px(-6.)).top(px(0.)).bottom(px(0.)).w(px(3.)).rounded_full().bg(pal.diff_removed))
        .when(g.whole, |d| d.rounded(px(4.)).bg(pal.diff_removed.opacity(if dark { 0.16 } else { 0.10 })))
        .child(StyledText::new(SharedString::from(g.text.clone())).with_highlights(g.struck.iter().map(|r| (r.clone(), struck))))
        .into_any_element()
}

impl MarkdownWorkspace {
    /// 当前文档要显示的前后对比；没有待审阅的改动、关了对比或不在所见即所得模式时返回 `None`（不做任何计算）
    pub(in crate::workspace) fn agent_diff_view(&self) -> Option<DiffView> {
        if self.agent.reviews.is_empty() || self.agent.hide_diff || self.show_home || self.mode != EditorViewMode::Wysiwyg {
            return None;
        }
        let reviews = self.agent_tab_reviews(self.active_tab);
        if reviews.is_empty() {
            return None;
        }
        let index: std::collections::HashMap<u64, usize> =
            self.doc.blocks.iter().enumerate().map(|(i, b)| (b.id(), i)).collect();
        let mut view = DiffView::default();
        for r in &reviews {
            for d in &r.diff.blocks {
                let Some(&ix) = index.get(&d.block) else { continue };
                // 用户之后又改过这块：新加的字不再准确，只留旧版本
                if !d.inserted.is_empty()
                    && self.doc.leaf_rendered_text(LeafAddr::Block(ix)) == d.new_text
                    && let Some(key) = self.doc.leaf_key_for(LeafAddr::Block(ix))
                {
                    view.inserts.entry(key).or_default().extend(d.inserted.iter().cloned());
                }
                if !d.deleted.is_empty() {
                    view.above.entry(d.block).or_default().push(Ghost { text: d.old_text.clone(), struck: d.deleted.clone(), whole: false });
                }
            }
            for g in &r.diff.ghosts {
                let ghost = Ghost { text: g.text.clone(), struck: std::iter::once(0..g.text.len()).collect(), whole: true };
                match g.anchor {
                    GhostAnchor::Before(id) if index.contains_key(&id) => view.above.entry(id).or_default().push(ghost),
                    GhostAnchor::After(id) if index.contains_key(&id) => view.below.entry(id).or_default().push(ghost),
                    _ => {}
                }
            }
        }
        Some(view)
    }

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

    /// 当前文档里新加或改过的块（左侧画绿色竖条；源码模式和主页上不标）。
    /// 只因为旁边整块删掉了内容才算进审阅的块不画，删掉的内容自己用红色显示
    pub(in crate::workspace) fn agent_review_block_set(&self) -> HashSet<u64> {
        if self.show_home || self.mode != EditorViewMode::Wysiwyg || self.agent.reviews.is_empty() {
            return HashSet::new();
        }
        self.agent_tab_reviews(self.active_tab)
            .into_iter()
            .flat_map(|r| r.blocks.into_iter().filter(move |b| !r.anchors.contains(b)))
            .collect()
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

    /// AI 正在操作时的一句话说明（审阅条上转圈图标的提示、右侧面板“进行中”共用）
    pub(in crate::workspace) fn agent_busy_text(&self, cx: &Context<Self>) -> Option<String> {
        let a = self.agent.activity.as_ref().filter(|a| a.active_at(Instant::now()))?;
        let locale = Self::locale(cx);
        let mut text = match (&a.file, a.writing) {
            (Some(f), true) => locale.format("agent_status_writing", "file", f),
            (Some(f), false) => locale.format("agent_status_reading", "file", f),
            (None, _) => locale.text("agent_status_working").to_string(),
        };
        text = format!("{} {text}", a.client);
        if let Some(p) = &a.progress {
            if let Some(s) = step_text(p, locale) {
                text = format!("{text} · {s}");
            }
            text = format!("{text} · {}", p.message);
        }
        Some(text)
    }

    /// 本帧审阅条该显示什么；只在编辑区显示，主页和设置页上什么都不显示（确认请求转到右侧面板）
    fn agent_bar_model(&self, cx: &Context<Self>) -> Option<BarModel> {
        if !self.prefs.agent_enabled || self.chrome_hidden() || self.show_home {
            return None;
        }
        if let Some(c) = &self.agent.confirm {
            return Some(BarModel::Confirm { key: c.key, client: c.client.clone(), what: c.what.clone() });
        }
        let busy = self.agent_busy_text(cx);
        let hunks = if self.mode == EditorViewMode::Wysiwyg { self.agent_review_hunks(self.active_tab).len() } else { 0 };
        if busy.is_none() && hunks == 0 {
            return None;
        }
        Some(BarModel::Review {
            busy,
            hunks,
            cursor: self.agent.review_cursor.min(hunks.saturating_sub(1)),
            next_file: hunks > 0 && self.agent_next_review_tab().is_some(),
        })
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
        // 离开编辑区（主页、设置页）时立刻撤下，不播退场
        if self.show_home || self.chrome_hidden() {
            self.agent.bar_last = None;
            self.agent.bar_shown = false;
            return None;
        }
        let model = self.agent_bar_model(cx);
        self.agent.bar_shown = model.is_some();
        let presence = motion::overlay_presence("agent-review-bar", model.is_some(), window, cx);
        if let Some(m) = &model {
            self.agent.bar_last = Some(m.clone());
        }
        if !presence.visible() {
            return None;
        }
        // 退场时按最后一帧的内容淡出，不留空壳
        let model = model.or_else(|| self.agent.bar_last.clone())?;
        // 编辑区太窄时先去掉“1/3”计数，保留和撤销留着
        let editor_w = f32::from(self.editor_area_bounds.get().size.width);
        let compact = editor_w > 1.0 && editor_w < 360.0;
        let bar = self.render_bar_model(&model, compact, presence.open, pal, cx);
        let bar = presence.apply(div().max_w_full().min_w_0().flex().child(bar), motion::PopoverDirection::Up(10.0));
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

    fn render_bar_model(&self, model: &BarModel, compact: bool, live: bool, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let locale = Self::locale(cx);
        let confirm = matches!(model, BarModel::Confirm { .. });
        let shell = h_flex()
            .id("agent-review-bar")
            .h(px(BAR_H))
            .max_w(px(640.))
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(2.))
            .px(px(4.))
            .rounded_full()
            .bg(pal.card_surface)
            .border_1()
            .border_color(if confirm { pal.accent.opacity(0.45) } else { pal.border })
            .when(confirm, |d| d.bg(pal.accent.opacity(0.08)).pl(px(12.)))
            .text_size(px(13.))
            .text_color(pal.text)
            .when(live, |d| d.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()));
        let bar = match model {
            // 确认请求要说清是谁、要做什么，这是审阅条上唯一带文字说明的情况
            BarModel::Confirm { key, client, what } => shell
                .child(Icon::default().path("icons/shield-alert.svg").size(px(15.)).flex_none().text_color(pal.accent))
                .child(div().pl(px(4.)).flex_none().font_weight(FontWeight::SEMIBOLD).child(client.clone()))
                .child(div().pl(px(4.)).min_w_0().truncate().text_color(pal.text_muted).child(what.clone()))
                .child(div().w(px(8.)).flex_none())
                .child(
                    Button::new(("agent-confirm-allow", *key))
                        .primary()
                        .small()
                        .rounded_full()
                        .label(locale.text("agent_confirm_allow"))
                        .on_click(cx.listener(|this, _, _, cx| this.agent_answer_confirm(true, cx))),
                )
                .child(
                    Button::new(("agent-confirm-deny", *key))
                        .ghost()
                        .small()
                        .rounded_full()
                        .label(locale.text("agent_confirm_deny"))
                        .on_click(cx.listener(|this, _, _, cx| this.agent_answer_confirm(false, cx))),
                ),
            BarModel::Review { busy, hunks, cursor, next_file } => {
                let icon_btn = |id: &'static str, icon: &'static str, tip: &'static str| {
                    Button::new(id).ghost().small().compact().rounded_full().icon(lucide_icon(icon)).tooltip(tip)
                };
                let reduce = cx.reduce_motion();
                shell
                    // AI 还在操作：只放一个转圈图标，说明在提示里，点它打开右侧面板
                    .when_some(busy.clone(), |d, text| {
                        d.child(
                            Button::new("agent-bar-busy")
                                .ghost()
                                .small()
                                .compact()
                                .rounded_full()
                                .tooltip(text)
                                .child(if reduce {
                                    Icon::default().path("icons/loader.svg").size(px(14.)).text_color(pal.accent).into_any_element()
                                } else {
                                    Spinner::new().small().color(pal.accent).into_any_element()
                                })
                                .on_click(cx.listener(|this, _, window, cx| this.open_agent_panel(window, cx))),
                        )
                    })
                    .when(*hunks > 0, |d| {
                        d.child(
                            icon_btn("agent-review-prev", "icons/chevron-left.svg", locale.text("agent_review_prev"))
                                .on_click(cx.listener(|this, _, window, cx| this.agent_review_jump(-1, window, cx))),
                        )
                        .when(!compact, |d| {
                            d.child(
                                div()
                                    .id("agent-review-count")
                                    .flex_none()
                                    .px(px(2.))
                                    .text_color(pal.text_muted)
                                    .child(format!("{}/{}", cursor + 1, hunks)),
                            )
                        })
                        .child(
                            icon_btn("agent-review-next", "icons/chevron-right.svg", locale.text("agent_review_next"))
                                .on_click(cx.listener(|this, _, window, cx| this.agent_review_jump(1, window, cx))),
                        )
                        .child(
                            Button::new("agent-review-diff")
                                .ghost()
                                .small()
                                .compact()
                                .rounded_full()
                                .icon(lucide_icon("icons/diff.svg"))
                                .selected(!self.agent.hide_diff)
                                .tooltip(locale.text("agent_review_toggle_diff"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agent.hide_diff = !this.agent.hide_diff;
                                    cx.notify();
                                })),
                        )
                        .child(div().w(px(4.)).flex_none())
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
                        .when(*next_file, |d| {
                            d.child(
                                icon_btn("agent-review-next-file", "icons/file-symlink.svg", locale.text("agent_review_next_file"))
                                    .on_click(cx.listener(|this, _, window, cx| this.agent_open_next_review_file(window, cx))),
                            )
                        })
                    })
            }
        };
        bar.test_support().into_any_element()
    }
}

/// 审阅条一帧的内容（退场动画按最后一帧重画，所以单独存一份）
#[derive(Clone, Debug)]
pub(in crate::workspace) enum BarModel {
    Confirm { key: u64, client: String, what: String },
    Review {
        /// AI 正在操作时的说明（转圈图标的提示）
        busy: Option<String>,
        hunks: usize,
        cursor: usize,
        next_file: bool,
    },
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
